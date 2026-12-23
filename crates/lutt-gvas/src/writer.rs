//! UE 5.4.4 GVAS binary writer (byte-exact round-trip with automatic `ValueSize` recomputation).

use crate::{
    tag_flags, GvasFile, GvasString, PropertyTag, PropertyTypeName, PropertyValue, GVAS_MAGIC,
};

/// Encodes a `GvasFile` into UE 5.4.4 binary bytes.
pub fn encode(file: &GvasFile) -> Vec<u8> {
    let mut out = Vec::with_capacity(4096);
    let h = &file.header;

    out.extend_from_slice(&GVAS_MAGIC);
    write_i32(&mut out, h.save_game_file_version);
    write_i32(&mut out, h.package_version_ue4);
    write_i32(&mut out, h.package_version_ue5);
    out.extend_from_slice(&h.engine_major.to_le_bytes());
    out.extend_from_slice(&h.engine_minor.to_le_bytes());
    out.extend_from_slice(&h.engine_patch.to_le_bytes());
    out.extend_from_slice(&h.engine_changelist.to_le_bytes());
    write_fstring(&mut out, &h.engine_branch);
    write_i32(&mut out, h.custom_version_format);
    write_i32(&mut out, h.custom_versions.len() as i32);
    for cv in &h.custom_versions {
        out.extend_from_slice(&cv.guid);
        write_i32(&mut out, cv.version);
    }
    write_fstring(&mut out, &h.save_game_class_name);
    out.push(h.header_prefix_byte);

    write_tagged_properties(&mut out, &file.properties);
    out.extend_from_slice(&file.trailer);
    out
}

fn write_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_fstring(out: &mut Vec<u8>, s: &GvasString) {
    if s.text.is_empty() {
        write_i32(out, 0);
        return;
    }
    // Match UE 5.4 TCString::IsPureAnsi (<= 0x7F): any char in 0x80..=0xFF or above must
    // serialize as negative-length UTF-16LE.
    if s.is_utf16 || !s.text.is_ascii() {
        let units: Vec<u16> = s.text.encode_utf16().collect();
        let neg_len = -((units.len() + 1) as i32);
        write_i32(out, neg_len);
        for u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    } else {
        let bytes = s.text.as_bytes();
        write_i32(out, (bytes.len() + 1) as i32);
        out.extend_from_slice(bytes);
        out.push(0);
    }
}

fn write_type_node(out: &mut Vec<u8>, tn: &PropertyTypeName) {
    write_fstring(out, &tn.name);
    write_i32(out, tn.inners.len() as i32);
    for child in &tn.inners {
        write_type_node(out, child);
    }
}

fn write_tagged_properties(out: &mut Vec<u8>, props: &[PropertyTag]) {
    for tag in props {
        write_fstring(out, &tag.name);
        write_type_node(out, &tag.type_name);

        let mut flags = tag.flags;
        let payload = if let PropertyValue::Bool(b) = &tag.value {
            if *b {
                flags |= tag_flags::BOOL_TRUE;
            } else {
                flags &= !tag_flags::BOOL_TRUE;
            }
            Vec::new()
        } else {
            let mut buf = Vec::new();
            write_value(&mut buf, &tag.value, false);
            buf
        };

        write_i32(out, payload.len() as i32);
        out.push(flags);
        if (flags & tag_flags::HAS_ARRAY_INDEX) != 0 {
            write_i32(out, tag.array_index.unwrap_or(0));
        }
        if (flags & tag_flags::HAS_PROPERTY_GUID) != 0 {
            out.extend_from_slice(&tag.property_guid.unwrap_or([0u8; 16]));
        }
        if (flags & tag_flags::HAS_PROPERTY_EXTENSIONS) != 0 {
            out.push(tag.extensions.unwrap_or(0));
        }
        out.extend_from_slice(&payload);
    }
    write_fstring(out, &GvasString::from("None"));
}

fn write_value(out: &mut Vec<u8>, val: &PropertyValue, untagged_container: bool) {
    match val {
        PropertyValue::Bool(b) => {
            if untagged_container {
                out.push(u8::from(*b));
            }
        }
        PropertyValue::Int8(v) => out.push(*v as u8),
        PropertyValue::Byte(v) => out.push(*v),
        PropertyValue::ByteEnum(s) | PropertyValue::Enum(s) => write_fstring(out, s),
        PropertyValue::Int16(v) => out.extend_from_slice(&v.to_le_bytes()),
        PropertyValue::UInt16(v) => out.extend_from_slice(&v.to_le_bytes()),
        PropertyValue::Int32(v) => write_i32(out, *v),
        PropertyValue::UInt32(v) => out.extend_from_slice(&v.to_le_bytes()),
        PropertyValue::Int64(v) => out.extend_from_slice(&v.to_le_bytes()),
        PropertyValue::UInt64(v) => out.extend_from_slice(&v.to_le_bytes()),
        PropertyValue::Float(v) => out.extend_from_slice(&v.to_le_bytes()),
        PropertyValue::Double(v) => out.extend_from_slice(&v.to_le_bytes()),
        PropertyValue::Str(s) | PropertyValue::Name(s) | PropertyValue::Object(s) => {
            write_fstring(out, s)
        }
        PropertyValue::SoftObject {
            asset_path,
            sub_path,
        } => {
            write_fstring(out, asset_path);
            write_fstring(out, sub_path);
        }
        PropertyValue::Guid(g) => out.extend_from_slice(g),
        PropertyValue::Vector(v) | PropertyValue::Rotator(v) => {
            for c in v {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        PropertyValue::Quat(q) => {
            for c in q {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        PropertyValue::Vector2D(v) => {
            for c in v {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        PropertyValue::Color(c) => out.extend_from_slice(c),
        PropertyValue::LinearColor(c) => {
            for x in c {
                out.extend_from_slice(&x.to_le_bytes());
            }
        }
        PropertyValue::DateTime(v) | PropertyValue::Timespan(v) => {
            out.extend_from_slice(&v.to_le_bytes());
        }
        PropertyValue::IntPoint(p) => {
            write_i32(out, p[0]);
            write_i32(out, p[1]);
        }
        PropertyValue::IntVector(v) => {
            write_i32(out, v[0]);
            write_i32(out, v[1]);
            write_i32(out, v[2]);
        }
        PropertyValue::NativeBytes(b) | PropertyValue::Raw(b) => out.extend_from_slice(b),
        PropertyValue::Struct(props) => write_tagged_properties(out, props),
        PropertyValue::Array(elems) => {
            write_i32(out, elems.len() as i32);
            for e in elems {
                write_value(out, e, true);
            }
        }
        PropertyValue::Map {
            keys_to_remove,
            entries,
        } => {
            write_i32(out, keys_to_remove.len() as i32);
            for k in keys_to_remove {
                write_value(out, k, true);
            }
            write_i32(out, entries.len() as i32);
            for (k, v) in entries {
                write_value(out, k, true);
                write_value(out, v, true);
            }
        }
        PropertyValue::Set {
            keys_to_remove,
            entries,
        } => {
            write_i32(out, keys_to_remove.len() as i32);
            for k in keys_to_remove {
                write_value(out, k, true);
            }
            write_i32(out, entries.len() as i32);
            for e in entries {
                write_value(out, e, true);
            }
        }
    }
}
