//! *Light Up The Town* domain helpers on top of `GvasFile`:
//! - `UserOptions` slicer/grafter (preserving solo graphics/audio/sensitivity across co-op sessions)
//! - Single-option reverse mirroring (`UpdateUserOptionWithNewValue` -> solo `user_0.sav`)
//! - Summary extractors for `Save_User_C` and `Save_Level_C` (Host disk zone seeding).

use crate::{GvasError, GvasFile, GvasString, PropertyTag, PropertyValue};

pub const PROP_USER_OPTIONS: &str = "UserOptions";

/// Extracts a cloned copy of the `UserOptions` `PropertyTag` from a `Save_User_C` GVAS file.
pub fn extract_user_options(save: &GvasFile) -> Option<PropertyTag> {
    save.find_property(PROP_USER_OPTIONS).cloned()
}

/// Removes and returns `UserOptions` from a `Save_User_C` file (e.g., before Host streams
/// a co-op campaign `user_0.sav` to a joining Guest so Guest's settings are never overwritten).
pub fn strip_user_options(save: &mut GvasFile) -> Option<PropertyTag> {
    let idx = save
        .properties
        .iter()
        .position(|p| p.name.as_str() == PROP_USER_OPTIONS)?;
    Some(save.properties.remove(idx))
}

/// Grafts a player's local `UserOptions` `PropertyTag` into a target co-op `Save_User_C` file,
/// replacing any existing `UserOptions` tag in place or appending it cleanly.
pub fn graft_user_options(target_coop_user: &mut GvasFile, user_options: PropertyTag) {
    if let Some(pos) = target_coop_user
        .properties
        .iter()
        .position(|p| p.name.as_str() == PROP_USER_OPTIONS)
    {
        target_coop_user.properties[pos] = user_options;
    } else {
        target_coop_user.properties.push(user_options);
    }
}

/// Lists all option keys currently stored in `Save_User_C.UserOptions`.
pub fn list_user_option_keys(save: &GvasFile) -> Vec<String> {
    let Some(tag) = save.find_property(PROP_USER_OPTIONS) else {
        return Vec::new();
    };
    let PropertyValue::Map { entries, .. } = &tag.value else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(k, _)| match k {
            PropertyValue::Str(s) => Some(s.text.clone()),
            _ => None,
        })
        .collect()
}

/// Upserts a single `Struct_OptionSave` entry inside `Save_User_C.UserOptions`.
/// Used to mirror vanilla option changes made in co-op back into solo `user_0.sav`.
pub fn upsert_single_user_option(
    save: &mut GvasFile,
    option_key: &str,
    option_value: PropertyValue,
) -> Result<(), GvasError> {
    let tag = save
        .find_property_mut(PROP_USER_OPTIONS)
        .ok_or(GvasError::MissingUserOptionsMap)?;
    let PropertyValue::Map { entries, .. } = &mut tag.value else {
        return Err(GvasError::MissingUserOptionsMap);
    };
    if let Some((_, existing_val)) = entries.iter_mut().find(|(k, _)| match k {
        PropertyValue::Str(s) => s.as_str() == option_key,
        _ => false,
    }) {
        *existing_val = option_value;
    } else {
        entries.push((PropertyValue::Str(GvasString::from(option_key)), option_value));
    }
    Ok(())
}

/// High-level summary of a `Save_User_C` save file for catalog display and Host bootstrap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserSaveSummary {
    pub user_id: String,
    pub current_location: String,
    pub save_system_version: i32,
    pub unlocked_locations: Vec<String>,
    pub completed_flags: Vec<String>,
    pub owned_decorations_count: usize,
    pub owned_clothing_count: usize,
    pub coins_count: usize,
    pub spent_coins_count: usize,
    pub level_saves_count: usize,
    pub level_saves_keys_to_remove: usize,
    pub user_options_count: usize,
}

/// Extracts campaign metadata from a parsed `Save_User_C` file.
pub fn extract_user_summary(save: &GvasFile) -> UserSaveSummary {
    let mut s = UserSaveSummary::default();
    for prop in &save.properties {
        match (prop.name.as_str(), &prop.value) {
            ("UserId", PropertyValue::Str(v)) => s.user_id = v.text.clone(),
            ("CurrentLocation", PropertyValue::Str(v)) => s.current_location = v.text.clone(),
            ("SaveSystemVersion", PropertyValue::Int32(v)) => s.save_system_version = *v,
            ("UnlockedLocations", PropertyValue::Array(arr)) => {
                s.unlocked_locations = extract_strings(arr);
            }
            ("CompletedFlags", PropertyValue::Array(arr)) => {
                s.completed_flags = extract_strings(arr);
            }
            ("OwnedDecorations", PropertyValue::Array(arr)) => s.owned_decorations_count = arr.len(),
            ("OwnedClothing", PropertyValue::Array(arr)) => s.owned_clothing_count = arr.len(),
            ("Coins", PropertyValue::Array(arr)) => s.coins_count = arr.len(),
            ("SpentCoins", PropertyValue::Array(arr)) => s.spent_coins_count = arr.len(),
            (
                "LevelSaves",
                PropertyValue::Map {
                    keys_to_remove,
                    entries,
                },
            ) => {
                s.level_saves_keys_to_remove = keys_to_remove.len();
                s.level_saves_count = entries.len();
            }
            ("UserOptions", PropertyValue::Map { entries, .. }) => {
                s.user_options_count = entries.len();
            }
            _ => {}
        }
    }
    s
}

/// High-level summary of a `Save_Level_C` save file (`<LevelName>_<N>.sav`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LevelSaveSummary {
    pub save_slot_name: String,
    pub self_guid: [u8; 16],
    pub decoration_guids: Vec<[u8; 16]>,
    pub decorations_with_adjustments: usize,
    pub total_cable_particles: usize,
}

/// Extracts decoration inventory summary from a parsed `Save_Level_C` file.
pub fn extract_level_summary(save: &GvasFile) -> LevelSaveSummary {
    let mut s = LevelSaveSummary::default();
    for prop in &save.properties {
        match (prop.name.as_str(), &prop.value) {
            ("SaveSlotName", PropertyValue::Str(v)) => s.save_slot_name = v.text.clone(),
            ("SelfGUID", PropertyValue::Guid(g)) => s.self_guid = *g,
            ("Decorations", PropertyValue::Map { entries, .. }) => {
                for (k, v) in entries {
                    if let PropertyValue::Guid(g) = k {
                        s.decoration_guids.push(*g);
                    }
                    if let PropertyValue::Struct(fields) = v {
                        for f in fields {
                            if f.name.as_str().starts_with("UserAttacherAdjustment_") {
                                if let PropertyValue::Map { entries: adj, .. } = &f.value {
                                    if !adj.is_empty() {
                                        s.decorations_with_adjustments += 1;
                                    }
                                }
                            } else if f.name.as_str().starts_with("ParticlePositions_") {
                                if let PropertyValue::Array(pts) = &f.value {
                                    s.total_cable_particles += pts.len();
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    s
}

fn extract_strings(arr: &[PropertyValue]) -> Vec<String> {
    arr.iter()
        .filter_map(|v| match v {
            PropertyValue::Str(s) | PropertyValue::Name(s) | PropertyValue::Object(s) => {
                Some(s.text.clone())
            }
            _ => None,
        })
        .collect()
}
