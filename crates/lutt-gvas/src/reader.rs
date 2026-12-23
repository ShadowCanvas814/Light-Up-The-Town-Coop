//! UE 5.4.4 GVAS binary reader.

use crate::{
    is_native_binary_struct, tag_flags, CustomVersion, GvasError, GvasFile, GvasHeader, GvasString,
    PropertyTag, PropertyTypeName, PropertyValue, GVAS_MAGIC,
};

const MAX_SANITY_COUNT: usize = 10_000_000;
const MAX_RECURSION_DEPTH: usize = 64;
const MAX_PREALLOC_ELEMS: usize = 4096;

#[inline]
fn bounded_capacity(count: usize, remaining_bytes: usize, min_elem_bytes: usize) -> usize {
    let max_by_bytes = remaining_bytes / min_elem_bytes.max(1);
    count.min(max_by_bytes).min(MAX_PREALLOC_ELEMS)
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], GvasError> {
        if self.remaining() < n {
            return Err(GvasError::UnexpectedEof {
                needed: n,
                offset: self.pos,
            });
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, GvasError> {
        Ok(self.take(1)?[0])
    }

    fn read_i8(&mut self) -> Result<i8, GvasError> {
        Ok(self.read_u8()? as i8)
    }

    fn read_u16(&mut self) -> Result<u16, GvasError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn read_i16(&mut self) -> Result<i16, GvasError> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn read_u32(&mut self) -> Result<u32, GvasError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn read_i32(&mut self) -> Result<i32, GvasError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn read_u64(&mut self) -> Result<u64, GvasError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn read_i64(&mut self) -> Result<i64, GvasError> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn read_f32(&mut self) -> Result<f32, GvasError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn read_f64(&mut self) -> Result<f64, GvasError> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn read_guid(&mut self) -> Result<[u8; 16], GvasError> {
        Ok(self.take(16)?.try_into().unwrap())
    }

    fn read_count(&mut self) -> Result<usize, GvasError> {
        let off = self.pos;
        let c = self.read_i32()?;
        if c < 0 || (c as usize) > MAX_SANITY_COUNT {
            return Err(GvasError::InvalidCount {
                count: c,
                offset: off,
            });
        }
        Ok(c as usize)
    }

    fn read_fstring(&mut self) -> Result<GvasString, GvasError> {
        let off = self.pos;
        let len = self.read_i32()?;
        if len == 0 {
            return Ok(GvasString {
                text: String::new(),
                is_utf16: false,
            });
        }
        if len > 0 {
            let byte_len = len as usize;
            if byte_len > MAX_SANITY_COUNT {
                return Err(GvasError::InvalidStringLength {
                    length: len,
                    offset: off,
                });
            }
            let raw = self.take(byte_len)?;
            let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
            let text: String = trimmed.iter().map(|&b| b as char).collect();
            Ok(GvasString {
                text,
                is_utf16: false,
            })
        } else {
            let char_count = len.checked_neg().ok_or(GvasError::InvalidStringLength {
                length: len,
                offset: off,
            })? as usize;
            if char_count > MAX_SANITY_COUNT {
                return Err(GvasError::InvalidStringLength {
                    length: len,
                    offset: off,
                });
            }
            let raw = self.take(char_count * 2)?;
            let mut units = Vec::with_capacity(char_count);
            for pair in raw.chunks_exact(2) {
                units.push(u16::from_le_bytes([pair[0], pair[1]]));
            }
            if units.last() == Some(&0) {
                units.pop();
            }
            // Decode lossily so unpaired UTF-16 surrogates (e.g. truncated emoji Steam names)
            // replace with U+FFFD instead of failing GVAS parsing.
            let text = String::from_utf16_lossy(&units);
            Ok(GvasString {
                text,
                is_utf16: true,
            })
        }
    }

    fn read_type_node(&mut self, depth: usize) -> Result<PropertyTypeName, GvasError> {
        if depth >= MAX_RECURSION_DEPTH {
            return Err(GvasError::RecursionLimitExceeded {
                max_depth: MAX_RECURSION_DEPTH,
                offset: self.pos,
            });
        }
        let name = self.read_fstring()?;
        let inner_count = self.read_count()?;
        let mut inners = Vec::with_capacity(bounded_capacity(inner_count, self.remaining(), 8));
        for _ in 0..inner_count {
            inners.push(self.read_type_node(depth + 1)?);
        }
        Ok(PropertyTypeName { name, inners })
    }

    fn read_tagged_properties(&mut self, depth: usize) -> Result<Vec<PropertyTag>, GvasError> {
        if depth >= MAX_RECURSION_DEPTH {
            return Err(GvasError::RecursionLimitExceeded {
                max_depth: MAX_RECURSION_DEPTH,
                offset: self.pos,
            });
        }
        let mut props = Vec::new();
        loop {
            let name = self.read_fstring()?;
            if name.as_str() == "None" {
                break;
            }
            let type_name = self.read_type_node(depth + 1)?;
            let value_size = self.read_count()?;
            let flags = self.read_u8()?;
            let array_index = if (flags & tag_flags::HAS_ARRAY_INDEX) != 0 {
                Some(self.read_i32()?)
            } else {
                None
            };
            let property_guid = if (flags & tag_flags::HAS_PROPERTY_GUID) != 0 {
                Some(self.read_guid()?)
            } else {
                None
            };
            let extensions = if (flags & tag_flags::HAS_PROPERTY_EXTENSIONS) != 0 {
                let ext_off = self.pos;
                let ext = self.read_u8()?;
                if ext != 0 {
                    return Err(GvasError::UnsupportedPropertyExtension {
                        ext,
                        offset: ext_off,
                    });
                }
                Some(ext)
            } else {
                None
            };

            let payload = self.take(value_size)?;
            let value = parse_tagged_value(&name.text, &type_name, flags, payload, depth + 1)?;
            props.push(PropertyTag {
                name,
                type_name,
                flags,
                array_index,
                property_guid,
                extensions,
                value,
            });
        }
        Ok(props)
    }
}

/// Decodes a complete UE 5.4.4 GVAS `.sav` byte slice.
pub fn decode(bytes: &[u8]) -> Result<GvasFile, GvasError> {
    let mut cur = Cursor::new(bytes);
    let magic: [u8; 4] = cur.take(4)?.try_into().unwrap();
    if magic != GVAS_MAGIC {
        return Err(GvasError::InvalidMagic(magic));
    }

    let save_game_file_version = cur.read_i32()?;
    if save_game_file_version != 3 {
        return Err(GvasError::UnsupportedFileVersion(save_game_file_version));
    }
    let package_version_ue4 = cur.read_i32()?;
    let package_version_ue5 = cur.read_i32()?;
    let engine_major = cur.read_u16()?;
    let engine_minor = cur.read_u16()?;
    let engine_patch = cur.read_u16()?;
    let engine_changelist = cur.read_u32()?;
    let engine_branch = cur.read_fstring()?;
    let custom_version_format = cur.read_i32()?;
    let cv_count = cur.read_count()?;
    let mut custom_versions = Vec::with_capacity(bounded_capacity(cv_count, cur.remaining(), 20));
    for _ in 0..cv_count {
        let guid = cur.read_guid()?;
        let version = cur.read_i32()?;
        custom_versions.push(CustomVersion { guid, version });
    }
    let save_game_class_name = cur.read_fstring()?;
    let header_prefix_byte = cur.read_u8()?;

    let properties = cur.read_tagged_properties(0)?;
    let trailer = cur.data[cur.pos..].to_vec();

    Ok(GvasFile {
        header: GvasHeader {
            save_game_file_version,
            package_version_ue4,
            package_version_ue5,
            engine_major,
            engine_minor,
            engine_patch,
            engine_changelist,
            engine_branch,
            custom_version_format,
            custom_versions,
            save_game_class_name,
            header_prefix_byte,
        },
        properties,
        trailer,
    })
}

fn parse_tagged_value(
    prop_name: &str,
    type_name: &PropertyTypeName,
    flags: u8,
    payload: &[u8],
    depth: usize,
) -> Result<PropertyValue, GvasError> {
    if depth >= MAX_RECURSION_DEPTH {
        return Err(GvasError::RecursionLimitExceeded {
            max_depth: MAX_RECURSION_DEPTH,
            offset: 0,
        });
    }
    if type_name.name.as_str() == "BoolProperty" {
        if !payload.is_empty() {
            return Err(GvasError::SizeMismatch {
                prop: prop_name.to_string(),
                expected: 0,
                consumed: payload.len(),
            });
        }
        return Ok(PropertyValue::Bool((flags & tag_flags::BOOL_TRUE) != 0));
    }

    let mut sub = Cursor::new(payload);
    let val = match type_name.name.as_str() {
        "StructProperty" => {
            if (flags & tag_flags::HAS_BINARY_OR_NATIVE_SERIALIZE) != 0 {
                read_native_struct(&mut sub, type_name, payload.len())?
            } else {
                PropertyValue::Struct(sub.read_tagged_properties(depth + 1)?)
            }
        }
        "ArrayProperty" => {
            let elem_ty = type_name.inners.first().ok_or_else(|| {
                GvasError::MissingTypeParameter {
                    prop_type: "ArrayProperty".into(),
                }
            })?;
            let count = sub.read_count()?;
            let mut elems = Vec::with_capacity(bounded_capacity(count, sub.remaining(), 1));
            for _ in 0..count {
                if sub.remaining() == 0 {
                    return Err(GvasError::UnexpectedEof {
                        needed: 1,
                        offset: sub.pos,
                    });
                }
                elems.push(read_untagged_value(&mut sub, elem_ty, depth + 1)?);
            }
            PropertyValue::Array(elems)
        }
        "MapProperty" => {
            if type_name.inners.len() < 2 {
                return Err(GvasError::MissingTypeParameter {
                    prop_type: "MapProperty".into(),
                });
            }
            let key_ty = &type_name.inners[0];
            let val_ty = &type_name.inners[1];
            let n_rem = sub.read_count()?;
            let mut keys_to_remove =
                Vec::with_capacity(bounded_capacity(n_rem, sub.remaining(), 1));
            for _ in 0..n_rem {
                if sub.remaining() == 0 {
                    return Err(GvasError::UnexpectedEof {
                        needed: 1,
                        offset: sub.pos,
                    });
                }
                keys_to_remove.push(read_untagged_value(&mut sub, key_ty, depth + 1)?);
            }
            let n_ent = sub.read_count()?;
            let mut entries = Vec::with_capacity(bounded_capacity(n_ent, sub.remaining(), 2));
            for _ in 0..n_ent {
                if sub.remaining() == 0 {
                    return Err(GvasError::UnexpectedEof {
                        needed: 1,
                        offset: sub.pos,
                    });
                }
                let k = read_untagged_value(&mut sub, key_ty, depth + 1)?;
                if sub.remaining() == 0 {
                    return Err(GvasError::UnexpectedEof {
                        needed: 1,
                        offset: sub.pos,
                    });
                }
                let v = read_untagged_value(&mut sub, val_ty, depth + 1)?;
                entries.push((k, v));
            }
            PropertyValue::Map {
                keys_to_remove,
                entries,
            }
        }
        "SetProperty" => {
            let key_ty = type_name.inners.first().ok_or_else(|| {
                GvasError::MissingTypeParameter {
                    prop_type: "SetProperty".into(),
                }
            })?;
            let n_rem = sub.read_count()?;
            let mut keys_to_remove =
                Vec::with_capacity(bounded_capacity(n_rem, sub.remaining(), 1));
            for _ in 0..n_rem {
                if sub.remaining() == 0 {
                    return Err(GvasError::UnexpectedEof {
                        needed: 1,
                        offset: sub.pos,
                    });
                }
                keys_to_remove.push(read_untagged_value(&mut sub, key_ty, depth + 1)?);
            }
            let n_ent = sub.read_count()?;
            let mut entries = Vec::with_capacity(bounded_capacity(n_ent, sub.remaining(), 1));
            for _ in 0..n_ent {
                if sub.remaining() == 0 {
                    return Err(GvasError::UnexpectedEof {
                        needed: 1,
                        offset: sub.pos,
                    });
                }
                entries.push(read_untagged_value(&mut sub, key_ty, depth + 1)?);
            }
            PropertyValue::Set {
                keys_to_remove,
                entries,
            }
        }
        _ => read_primitive_or_raw(&mut sub, type_name, payload.len())?,
    };

    if sub.pos != payload.len() {
        return Err(GvasError::SizeMismatch {
            prop: prop_name.to_string(),
            expected: payload.len(),
            consumed: sub.pos,
        });
    }
    Ok(val)
}

fn read_untagged_value(
    cur: &mut Cursor<'_>,
    type_name: &PropertyTypeName,
    depth: usize,
) -> Result<PropertyValue, GvasError> {
    if depth >= MAX_RECURSION_DEPTH {
        return Err(GvasError::RecursionLimitExceeded {
            max_depth: MAX_RECURSION_DEPTH,
            offset: cur.pos,
        });
    }
    match type_name.name.as_str() {
        "BoolProperty" => Ok(PropertyValue::Bool(cur.read_u8()? != 0)),
        "StructProperty" => {
            let sname = type_name.struct_name().unwrap_or("");
            if is_native_binary_struct(sname) {
                read_native_struct(cur, type_name, cur.remaining())
            } else {
                Ok(PropertyValue::Struct(cur.read_tagged_properties(depth + 1)?))
            }
        }
        _ => read_primitive_or_raw(cur, type_name, cur.remaining()),
    }
}

fn read_primitive_or_raw(
    cur: &mut Cursor<'_>,
    type_name: &PropertyTypeName,
    max_raw: usize,
) -> Result<PropertyValue, GvasError> {
    match type_name.name.as_str() {
        "Int8Property" => Ok(PropertyValue::Int8(cur.read_i8()?)),
        "ByteProperty" => {
            if type_name.inners.is_empty() {
                Ok(PropertyValue::Byte(cur.read_u8()?))
            } else {
                Ok(PropertyValue::ByteEnum(cur.read_fstring()?))
            }
        }
        "EnumProperty" => Ok(PropertyValue::Enum(cur.read_fstring()?)),
        "Int16Property" => Ok(PropertyValue::Int16(cur.read_i16()?)),
        "UInt16Property" => Ok(PropertyValue::UInt16(cur.read_u16()?)),
        "IntProperty" => Ok(PropertyValue::Int32(cur.read_i32()?)),
        "UInt32Property" => Ok(PropertyValue::UInt32(cur.read_u32()?)),
        "Int64Property" => Ok(PropertyValue::Int64(cur.read_i64()?)),
        "UInt64Property" => Ok(PropertyValue::UInt64(cur.read_u64()?)),
        "FloatProperty" => Ok(PropertyValue::Float(cur.read_f32()?)),
        "DoubleProperty" => Ok(PropertyValue::Double(cur.read_f64()?)),
        "StrProperty" => Ok(PropertyValue::Str(cur.read_fstring()?)),
        "NameProperty" => Ok(PropertyValue::Name(cur.read_fstring()?)),
        "ObjectProperty" => Ok(PropertyValue::Object(cur.read_fstring()?)),
        "SoftObjectProperty" => Ok(PropertyValue::SoftObject {
            asset_path: cur.read_fstring()?,
            sub_path: cur.read_fstring()?,
        }),
        _ => Ok(PropertyValue::Raw(cur.take(max_raw)?.to_vec())),
    }
}

fn read_native_struct(
    cur: &mut Cursor<'_>,
    type_name: &PropertyTypeName,
    fallback_len: usize,
) -> Result<PropertyValue, GvasError> {
    match type_name.struct_name().unwrap_or("") {
        "Guid" => Ok(PropertyValue::Guid(cur.read_guid()?)),
        "Vector" => Ok(PropertyValue::Vector([
            cur.read_f64()?,
            cur.read_f64()?,
            cur.read_f64()?,
        ])),
        "Rotator" => Ok(PropertyValue::Rotator([
            cur.read_f64()?,
            cur.read_f64()?,
            cur.read_f64()?,
        ])),
        "Quat" => Ok(PropertyValue::Quat([
            cur.read_f64()?,
            cur.read_f64()?,
            cur.read_f64()?,
            cur.read_f64()?,
        ])),
        "Vector2D" => Ok(PropertyValue::Vector2D([cur.read_f64()?, cur.read_f64()?])),
        "Color" => Ok(PropertyValue::Color(cur.take(4)?.try_into().unwrap())),
        "LinearColor" => Ok(PropertyValue::LinearColor([
            cur.read_f32()?,
            cur.read_f32()?,
            cur.read_f32()?,
            cur.read_f32()?,
        ])),
        "DateTime" => Ok(PropertyValue::DateTime(cur.read_i64()?)),
        "Timespan" => Ok(PropertyValue::Timespan(cur.read_i64()?)),
        "IntPoint" => Ok(PropertyValue::IntPoint([cur.read_i32()?, cur.read_i32()?])),
        "IntVector" => Ok(PropertyValue::IntVector([
            cur.read_i32()?,
            cur.read_i32()?,
            cur.read_i32()?,
        ])),
        _ => Ok(PropertyValue::NativeBytes(cur.take(fallback_len)?.to_vec())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_byte_unknown_array_element_count_bomb() {
        let mut b = Vec::new();
        b.extend_from_slice(&GVAS_MAGIC);
        b.extend_from_slice(&3i32.to_le_bytes());
        b.extend_from_slice(&522i32.to_le_bytes());
        b.extend_from_slice(&1012i32.to_le_bytes());
        b.extend_from_slice(&5u16.to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&3i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.push(0);
        let push_str = |out: &mut Vec<u8>, s: &str| {
            out.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
            out.push(0);
        };
        push_str(&mut b, "EvilArr");
        push_str(&mut b, "ArrayProperty");
        b.extend_from_slice(&1i32.to_le_bytes());
        push_str(&mut b, "UnknownZeroByteProp");
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&4i32.to_le_bytes()); // payload = 4 bytes (just count)
        b.push(0);
        b.extend_from_slice(&10_000_000i32.to_le_bytes()); // 10M elements, 0 remaining bytes!
        assert!(matches!(decode(&b), Err(GvasError::UnexpectedEof { .. })));
    }
}
