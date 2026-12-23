//! Local `UserOptions` GVAS grafting and single-option reverse mirroring.
//!
//! LUTT stores 16 graphics/audio/sensitivity/subtitle settings inside `user_0.sav`'s
//! `UserOptions: TMap<FString, Struct_OptionSave>`. To ensure joining or hosting co-op
//! never overwrites a player's local preferences:
//! - On co-op enter / guest bootstrap unpack: extract `UserOptions` from local solo
//!   `user_0.sav` and graft it into the co-op `user_0.sav`.
//! - On `GameInstance_LUTT_C::UpdateUserOptionWithNewValue` during co-op: mirror the
//!   updated vanilla option back into solo `user_0.sav` via atomic `.tmp` -> rename.

use std::fs;
use std::path::Path;

use lutt_gvas::lutt_ops::{
    extract_user_options, graft_user_options, strip_user_options, upsert_single_user_option,
};
use lutt_gvas::{decode, encode, GvasString, PropertyTag, PropertyTypeName, PropertyValue};

use crate::sync::save_isolation::{atomic_write_bytes, SaveIsolationError};

/// Verified field names of `/Game/UserInterface/Options/SaveGame/Struct_OptionSave`
/// from live UE 5.4.4 `user_0.sav`.
pub const OPT_FIELD_STRING: &str = "String_10_975B7B7748458B67F1AD61BDDE4D4E9B";
pub const OPT_FIELD_FLOAT: &str = "Float_11_8AC068B9433A4C507EAC55B6A91BC35E";
pub const OPT_FIELD_INT: &str = "Int_12_31FBA0F442C6A5DBB501089159405075";
pub const OPT_FIELD_BOOL: &str = "Bool_9_2D885F624DD9B46D8AAD8DB0B88F645B";
pub const OPT_FIELD_COLOR: &str = "Color_20_301D4D1A4900676A4E0A09B295B71C04";
pub const OPT_FIELD_VECTOR: &str = "Vector_21_4C80B9334EDBE2F971843999160E41BE";
pub const OPT_FIELD_CHOICE_ID: &str = "ChoiceID_19_35F474A14F86BC25BBA40691BE3E9294";

/// Typed Rust representation of LUTT's `Struct_OptionSave` entry inside `UserOptions`.
#[derive(Debug, Clone, PartialEq)]
pub struct OptionSaveValue {
    pub string_val: String,
    pub float_val: f64,
    pub int_val: i32,
    pub bool_val: bool,
    pub color_bgra: [u8; 4],
    pub vector_val: [f64; 3],
    pub choice_id: String,
}

impl Default for OptionSaveValue {
    fn default() -> Self {
        Self {
            string_val: String::new(),
            float_val: 0.0,
            int_val: 0,
            bool_val: false,
            color_bgra: [0, 0, 0, 255],
            vector_val: [0.0, 0.0, 0.0],
            choice_id: String::new(),
        }
    }
}

impl OptionSaveValue {
    /// Convert into an exact UE 5.4.4 `PropertyValue::Struct` matching `Struct_OptionSave`.
    pub fn to_property_value(&self) -> PropertyValue {
        build_struct_option_save_value(
            &self.string_val,
            self.float_val,
            self.int_val,
            self.bool_val,
            self.color_bgra,
            self.vector_val,
            &self.choice_id,
        )
    }
}

/// Build an exact UE 5.4.4 `PropertyValue::Struct` matching `Struct_OptionSave`.
pub fn build_struct_option_save_value(
    string_val: &str,
    float_val: f64,
    int_val: i32,
    bool_val: bool,
    color_bgra: [u8; 4],
    vector_val: [f64; 3],
    choice_id: &str,
) -> PropertyValue {
    let color_type = PropertyTypeName {
        name: GvasString::from("StructProperty"),
        inners: vec![PropertyTypeName {
            name: GvasString::from("Color"),
            inners: vec![PropertyTypeName::simple("/Script/CoreUObject")],
        }],
    };
    let vector_type = PropertyTypeName {
        name: GvasString::from("StructProperty"),
        inners: vec![PropertyTypeName {
            name: GvasString::from("Vector"),
            inners: vec![PropertyTypeName::simple("/Script/CoreUObject")],
        }],
    };
    let bool_flags = if bool_val {
        lutt_gvas::tag_flags::BOOL_TRUE
    } else {
        0
    };

    PropertyValue::Struct(vec![
        PropertyTag {
            name: GvasString::from(OPT_FIELD_STRING),
            type_name: PropertyTypeName::simple("StrProperty"),
            flags: 0,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Str(GvasString::new(string_val)),
        },
        PropertyTag {
            name: GvasString::from(OPT_FIELD_FLOAT),
            type_name: PropertyTypeName::simple("DoubleProperty"),
            flags: 0,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Double(float_val),
        },
        PropertyTag {
            name: GvasString::from(OPT_FIELD_INT),
            type_name: PropertyTypeName::simple("IntProperty"),
            flags: 0,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Int32(int_val),
        },
        PropertyTag {
            name: GvasString::from(OPT_FIELD_BOOL),
            type_name: PropertyTypeName::simple("BoolProperty"),
            flags: bool_flags,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Bool(bool_val),
        },
        PropertyTag {
            name: GvasString::from(OPT_FIELD_COLOR),
            type_name: color_type,
            flags: lutt_gvas::tag_flags::HAS_BINARY_OR_NATIVE_SERIALIZE,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Color(color_bgra),
        },
        PropertyTag {
            name: GvasString::from(OPT_FIELD_VECTOR),
            type_name: vector_type,
            flags: lutt_gvas::tag_flags::HAS_BINARY_OR_NATIVE_SERIALIZE,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Vector(vector_val),
        },
        PropertyTag {
            name: GvasString::from(OPT_FIELD_CHOICE_ID),
            type_name: PropertyTypeName::simple("StrProperty"),
            flags: 0,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Str(GvasString::new(choice_id)),
        },
    ])
}

/// Returns true for mod-internal option keys that must NEVER be mirrored into solo `user_0.sav`.
pub fn is_mod_internal_option_key(key: &str) -> bool {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return true;
    }
    let upper = trimmed.to_ascii_uppercase();
    upper.starts_with("LUTT_MOD_") || upper.starts_with("LUTT_COOP_")
}

/// Strip `UserOptions` from a serialized `Save_User_C` GVAS buffer (used by Host before
/// packing a bootstrap bundle so Host settings never overwrite Guest settings).
/// Returns `(encoded_bytes, had_user_options)`.
pub fn strip_user_options_from_bytes(user_bytes: &[u8]) -> Result<(Vec<u8>, bool), SaveIsolationError> {
    let mut gvas = decode(user_bytes)
        .map_err(|e| SaveIsolationError::Gvas(format!("decode user_0.sav for strip: {e}")))?;
    let stripped = strip_user_options(&mut gvas).is_some();
    Ok((encode(&gvas), stripped))
}

/// Extract `UserOptions` from `solo_user_bytes` and graft them into `target_user_bytes`.
/// Returns `(encoded_bytes, grafted)` where `grafted == false` if solo has no `UserOptions`.
pub fn graft_user_options_bytes(
    solo_user_bytes: &[u8],
    target_user_bytes: &[u8],
) -> Result<(Vec<u8>, bool), SaveIsolationError> {
    let solo = decode(solo_user_bytes)
        .map_err(|e| SaveIsolationError::Gvas(format!("decode solo user_0.sav: {e}")))?;
    let Some(solo_opts) = extract_user_options(&solo) else {
        return Ok((target_user_bytes.to_vec(), false));
    };
    let mut target = decode(target_user_bytes)
        .map_err(|e| SaveIsolationError::Gvas(format!("decode target user_0.sav: {e}")))?;
    graft_user_options(&mut target, solo_opts);
    Ok((encode(&target), true))
}

/// Graft local solo `SaveGames/user_0.sav`'s `UserOptions` into `<coop_dir>/user_0.sav`
/// atomically (strictly read-only on solo `user_0.sav`).
/// Returns `Ok(true)` if grafted, `Ok(false)` if either file or `UserOptions` is absent.
pub fn graft_local_user_options_into_coop(
    save_games_dir: &Path,
    coop_dir: &Path,
) -> Result<bool, SaveIsolationError> {
    let solo_path = save_games_dir.join("user_0.sav");
    let coop_path = coop_dir.join("user_0.sav");
    if !solo_path.is_file() || !coop_path.is_file() {
        return Ok(false);
    }
    let solo_bytes = fs::read(&solo_path).map_err(|e| {
        SaveIsolationError::Io(format!("read solo {}: {e}", solo_path.display()))
    })?;
    let coop_bytes = fs::read(&coop_path).map_err(|e| {
        SaveIsolationError::Io(format!("read coop {}: {e}", coop_path.display()))
    })?;
    let (merged, grafted) = graft_user_options_bytes(&solo_bytes, &coop_bytes)?;
    if !grafted {
        return Ok(false);
    }
    atomic_write_bytes(&coop_path, &merged)?;
    Ok(true)
}

/// Reverse-mirror a single vanilla `UserOptions` update made during co-op back into
/// `<save_games_dir>/user_0.sav` atomically (`.tmp` -> `MoveFileExW`).
///
/// Rejects mod-internal option keys (`LUTT_MOD_*`, `LUTT_COOP_*`, empty) and gracefully
/// returns `Ok(false)` if solo `user_0.sav` does not exist in `save_games_dir`.
pub fn mirror_user_option_to_solo(
    save_games_dir: &Path,
    option_key: &str,
    option_value: PropertyValue,
) -> Result<bool, SaveIsolationError> {
    if is_mod_internal_option_key(option_key) {
        return Ok(false);
    }
    let solo_path = save_games_dir.join("user_0.sav");
    if !solo_path.is_file() {
        return Ok(false);
    }
    let solo_bytes = fs::read(&solo_path).map_err(|e| {
        SaveIsolationError::Io(format!("read solo {} for mirror: {e}", solo_path.display()))
    })?;
    let mut solo = decode(&solo_bytes)
        .map_err(|e| SaveIsolationError::Gvas(format!("decode solo user_0.sav for mirror: {e}")))?;
    upsert_single_user_option(&mut solo, option_key, option_value).map_err(|e| {
        SaveIsolationError::Gvas(format!("upsert UserOptions[{option_key:?}]: {e}"))
    })?;
    let encoded = encode(&solo);
    atomic_write_bytes(&solo_path, &encoded)?;
    crate::sync::save_isolation::record_option_mirror();
    Ok(true)
}
