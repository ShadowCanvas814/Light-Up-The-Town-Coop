//! Pure-Rust Unreal Engine 5.4.4 GVAS (`.sav`) codec and *Light Up The Town* save helpers.
//!
//! Verified byte-for-byte against live Steam AppID 3419910 UE `5.4.4-35576357` saves:
//! - Handles the UE 5.4 `+1 byte` (`0x00`) prefix immediately following `SaveGameClassName`.
//! - Handles recursive UE 5.4 `FPropertyTypeName` (`CompleteTypeName`) tags and flag bits.
//! - Handles `MapProperty` & `SetProperty` `NumKeysToRemove` serialized keys before `NumEntries`.
//! - Handles `ByteProperty<Enum>` serialized as `FString` inside maps, and LWC `f64` vectors/quats.

pub mod lutt_ops;
mod reader;
mod writer;

use std::fmt;

pub use reader::decode;
pub use writer::encode;

/// Magic bytes starting every UE GVAS save file.
pub const GVAS_MAGIC: [u8; 4] = *b"GVAS";

/// `FPropertyTag` flag bits verified on UE 5.4.4 `SaveGameFileVersion = 3`.
pub mod tag_flags {
    pub const HAS_ARRAY_INDEX: u8 = 0x01;
    pub const HAS_PROPERTY_GUID: u8 = 0x02;
    pub const HAS_PROPERTY_EXTENSIONS: u8 = 0x04;
    pub const HAS_BINARY_OR_NATIVE_SERIALIZE: u8 = 0x08;
    pub const BOOL_TRUE: u8 = 0x10;
}

/// Errors returned while decoding or manipulating GVAS saves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GvasError {
    UnexpectedEof { needed: usize, offset: usize },
    InvalidMagic([u8; 4]),
    UnsupportedFileVersion(i32),
    InvalidStringLength { length: i32, offset: usize },
    InvalidUtf16 { offset: usize },
    InvalidCount { count: i32, offset: usize },
    UnsupportedPropertyExtension { ext: u8, offset: usize },
    SizeMismatch { prop: String, expected: usize, consumed: usize },
    MissingTypeParameter { prop_type: String },
    RecursionLimitExceeded { max_depth: usize, offset: usize },
    MissingUserOptionsMap,
}

impl fmt::Display for GvasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof { needed, offset } => {
                write!(f, "unexpected EOF needing {needed} bytes at offset 0x{offset:x}")
            }
            Self::InvalidMagic(m) => write!(f, "invalid GVAS magic: {m:?}"),
            Self::UnsupportedFileVersion(v) => write!(f, "unsupported GVAS file version: {v}"),
            Self::InvalidStringLength { length, offset } => {
                write!(f, "invalid FString length {length} at offset 0x{offset:x}")
            }
            Self::InvalidUtf16 { offset } => write!(f, "invalid UTF-16LE FString at offset 0x{offset:x}"),
            Self::InvalidCount { count, offset } => {
                write!(f, "invalid negative/huge count {count} at offset 0x{offset:x}")
            }
            Self::UnsupportedPropertyExtension { ext, offset } => {
                write!(f, "unsupported FPropertyTag extension 0x{ext:02x} at offset 0x{offset:x}")
            }
            Self::SizeMismatch { prop, expected, consumed } => {
                write!(f, "property {prop:?} size mismatch: consumed {consumed} != expected {expected}")
            }
            Self::MissingTypeParameter { prop_type } => {
                write!(f, "property type {prop_type:?} missing required inner type parameter")
            }
            Self::RecursionLimitExceeded { max_depth, offset } => {
                write!(f, "GVAS recursion depth exceeded {max_depth} at offset 0x{offset:x}")
            }
            Self::MissingUserOptionsMap => write!(f, "save does not contain a UserOptions MapProperty"),
        }
    }
}

impl std::error::Error for GvasError {}

/// UE `FString` preserving exact encoding (`empty`, `Latin-1/ASCII`, or `UTF-16LE`) on round-trip.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GvasString {
    pub text: String,
    pub is_utf16: bool,
}

impl GvasString {
    pub fn new(text: impl Into<String>) -> Self {
        let s = text.into();
        let is_utf16 = !s.is_ascii();
        Self { text: s, is_utf16 }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl From<&str> for GvasString {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for GvasString {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}

/// Custom version entry inside `FSaveGameHeader`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomVersion {
    pub guid: [u8; 16],
    pub version: i32,
}

/// UE 5.4.4 `FSaveGameHeader` including the post-class `+1 byte` prefix (`0x00`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GvasHeader {
    pub save_game_file_version: i32,
    pub package_version_ue4: i32,
    pub package_version_ue5: i32,
    pub engine_major: u16,
    pub engine_minor: u16,
    pub engine_patch: u16,
    pub engine_changelist: u32,
    pub engine_branch: GvasString,
    pub custom_version_format: i32,
    pub custom_versions: Vec<CustomVersion>,
    pub save_game_class_name: GvasString,
    /// UE 5.4 includes a 1-byte prefix (`0x00`) immediately after `SaveGameClassName`.
    pub header_prefix_byte: u8,
}

/// Recursive UE 5.4 `FPropertyTypeName` (`CompleteTypeName`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyTypeName {
    pub name: GvasString,
    pub inners: Vec<PropertyTypeName>,
}

impl PropertyTypeName {
    pub fn simple(name: &str) -> Self {
        Self {
            name: GvasString::from(name),
            inners: Vec::new(),
        }
    }

    pub fn struct_name(&self) -> Option<&str> {
        self.inners.first().map(|n| n.name.as_str())
    }
}

/// Complete UE 5.4.4 `FPropertyTag` with parsed value.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyTag {
    pub name: GvasString,
    pub type_name: PropertyTypeName,
    pub flags: u8,
    pub array_index: Option<i32>,
    pub property_guid: Option<[u8; 16]>,
    pub extensions: Option<u8>,
    pub value: PropertyValue,
}

/// Structured representation of UE 5.4.4 property payloads.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    Bool(bool),
    Int8(i8),
    Byte(u8),
    ByteEnum(GvasString),
    Enum(GvasString),
    Int16(i16),
    UInt16(u16),
    Int32(i32),
    UInt32(u32),
    Int64(i64),
    UInt64(u64),
    Float(f32),
    Double(f64),
    Str(GvasString),
    Name(GvasString),
    Object(GvasString),
    SoftObject {
        asset_path: GvasString,
        sub_path: GvasString,
    },
    /// Native CoreUObject binary structs (`flags & 0x08` or inside native containers).
    Guid([u8; 16]),
    Vector([f64; 3]),
    Rotator([f64; 3]),
    Quat([f64; 4]),
    Vector2D([f64; 2]),
    Color([u8; 4]),
    LinearColor([f32; 4]),
    DateTime(i64),
    Timespan(i64),
    IntPoint([i32; 2]),
    IntVector([i32; 3]),
    NativeBytes(Vec<u8>),
    /// Tagged struct (`Transform`, `Struct_DecorationSaveInfo`, `Struct_OptionSave`, etc.).
    Struct(Vec<PropertyTag>),
    /// Homogeneous `TArray<T>`.
    Array(Vec<PropertyValue>),
    /// `TMap<K, V>` preserving UE 5.4 `NumKeysToRemove` serialized keys before `NumEntries`.
    Map {
        keys_to_remove: Vec<PropertyValue>,
        entries: Vec<(PropertyValue, PropertyValue)>,
    },
    /// `TSet<K>` preserving UE 5.4 `NumKeysToRemove` serialized keys before `NumEntries`.
    Set {
        keys_to_remove: Vec<PropertyValue>,
        entries: Vec<PropertyValue>,
    },
    /// Lossless fallback for any unrecognized exotic UE property type.
    Raw(Vec<u8>),
}

/// Parsed UE 5.4.4 GVAS save file.
#[derive(Debug, Clone, PartialEq)]
pub struct GvasFile {
    pub header: GvasHeader,
    pub properties: Vec<PropertyTag>,
    /// Trailing bytes after top-level `"None"` terminator (typically `00 00 00 00`).
    pub trailer: Vec<u8>,
}

impl GvasFile {
    /// Finds a top-level property by exact UE property name.
    pub fn find_property(&self, name: &str) -> Option<&PropertyTag> {
        self.properties.iter().find(|p| p.name.as_str() == name)
    }

    /// Finds a mutable top-level property by exact UE property name.
    pub fn find_property_mut(&mut self, name: &str) -> Option<&mut PropertyTag> {
        self.properties.iter_mut().find(|p| p.name.as_str() == name)
    }

    /// Encodes this GVAS file back into UE 5.4.4 binary bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        writer::encode(self)
    }
}

/// Returns true for CoreUObject structs that serialize in compact native binary form
/// (without `FPropertyTag` headers) when nested inside arrays/maps/sets or with `flags & 0x08`.
pub(crate) fn is_native_binary_struct(struct_name: &str) -> bool {
    matches!(
        struct_name,
        "Guid"
            | "Vector"
            | "Rotator"
            | "Quat"
            | "Vector2D"
            | "Color"
            | "LinearColor"
            | "DateTime"
            | "Timespan"
            | "IntPoint"
            | "IntVector"
    )
}
