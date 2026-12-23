//! Co-op campaign slot catalog (`SaveGames/Coop/coop_catalog.json`) CRUD.
//!
//! All solo save reads (`clone_solo_to_slot`) are strictly read-only on
//! `SaveGames/*.sav`. All catalog & slot writes use atomic `.tmp` -> `MoveFileExW`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use lutt_gvas::decode;
use lutt_gvas::lutt_ops::extract_user_summary;
use serde::{Deserialize, Serialize};

use crate::sync::save_isolation::{
    active_campaign_id, atomic_write_bytes, coop_campaign_dir, coop_root_dir, is_coop_save_active,
    resolve_save_games_dir, validate_campaign_id, SaveIsolationError,
};

pub const CATALOG_SCHEMA_VERSION: u32 = 1;
pub const CATALOG_FILE_NAME: &str = "coop_catalog.json";

/// Persistent metadata for a single isolated co-op campaign slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoopSlotMeta {
    pub campaign_id: String,
    pub display_name: String,
    pub created_unix_ms: u64,
    pub last_played_unix_ms: u64,
    pub host_steam_id: u64,
    pub current_location: String,
    pub unlocked_locations_count: usize,
    pub player_roster: Vec<String>,
    pub cloned_from_solo: bool,
    pub is_guest_cache: bool,
}

/// Root document stored in `<SaveGames>/Coop/coop_catalog.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoopCatalog {
    pub schema_version: u32,
    pub slots: Vec<CoopSlotMeta>,
}

impl Default for CoopCatalog {
    fn default() -> Self {
        Self {
            schema_version: CATALOG_SCHEMA_VERSION,
            slots: Vec::new(),
        }
    }
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Path to `<save_games_dir>/Coop/coop_catalog.json`.
pub fn catalog_path(save_games_dir: &Path) -> PathBuf {
    coop_root_dir(save_games_dir).join(CATALOG_FILE_NAME)
}

/// Load `coop_catalog.json` (returns empty default catalog if not yet created).
pub fn load_catalog_in(save_games_dir: &Path) -> Result<CoopCatalog, SaveIsolationError> {
    let path = catalog_path(save_games_dir);
    if !path.is_file() {
        return Ok(CoopCatalog::default());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| SaveIsolationError::Io(format!("read {}: {e}", path.display())))?;
    serde_json::from_str(&raw)
        .map_err(|e| SaveIsolationError::Catalog(format!("parse {}: {e}", path.display())))
}

/// Atomically persist `coop_catalog.json`.
pub fn save_catalog_in(
    save_games_dir: &Path,
    catalog: &CoopCatalog,
) -> Result<(), SaveIsolationError> {
    let path = catalog_path(save_games_dir);
    let json = serde_json::to_string_pretty(catalog)
        .map_err(|e| SaveIsolationError::Catalog(format!("serialize catalog: {e}")))?;
    atomic_write_bytes(&path, json.as_bytes())
}

/// Inspect `<dir>/user_0.sav` (read-only) to extract `(current_location, unlocked_locations_count)`.
fn read_user_summary_hint(dir: &Path) -> (String, usize) {
    let user_sav = dir.join("user_0.sav");
    let Ok(bytes) = fs::read(&user_sav) else {
        return (String::new(), 0);
    };
    let Ok(gvas) = decode(&bytes) else {
        return (String::new(), 0);
    };
    let summary = extract_user_summary(&gvas);
    (summary.current_location, summary.unlocked_locations.len())
}

/// List all co-op slots in `save_games_dir`, sorted most-recently-played first.
pub fn list_slots_in(save_games_dir: &Path) -> Result<Vec<CoopSlotMeta>, SaveIsolationError> {
    let mut slots = load_catalog_in(save_games_dir)?.slots;
    slots.sort_by(|a, b| {
        b.last_played_unix_ms
            .cmp(&a.last_played_unix_ms)
            .then_with(|| a.campaign_id.cmp(&b.campaign_id))
    });
    Ok(slots)
}

/// Create a fresh empty co-op campaign slot directory & catalog entry.
pub fn create_slot_in(
    save_games_dir: &Path,
    campaign_id: &str,
    display_name: &str,
    host_steam_id: u64,
) -> Result<CoopSlotMeta, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    let mut catalog = load_catalog_in(save_games_dir)?;
    if catalog.slots.iter().any(|s| s.campaign_id.eq_ignore_ascii_case(&id)) {
        return Err(SaveIsolationError::SlotAlreadyExists(id));
    }
    let dir = coop_campaign_dir(save_games_dir, &id)?;
    fs::create_dir_all(&dir)
        .map_err(|e| SaveIsolationError::Io(format!("create {}: {e}", dir.display())))?;

    let now = now_unix_ms();
    let clean_name = if display_name.trim().is_empty() {
        id.clone()
    } else {
        display_name.trim().to_string()
    };
    let meta = CoopSlotMeta {
        campaign_id: id,
        display_name: clean_name,
        created_unix_ms: now,
        last_played_unix_ms: now,
        host_steam_id,
        current_location: String::new(),
        unlocked_locations_count: 0,
        player_roster: Vec::new(),
        cloned_from_solo: false,
        is_guest_cache: false,
    };
    catalog.slots.push(meta.clone());
    save_catalog_in(save_games_dir, &catalog)?;
    Ok(meta)
}

/// 1-click clone of top-level solo `SaveGames/*.sav` files into an isolated co-op slot.
///
/// Strictly READ-ONLY on `<save_games_dir>/*.sav`; ignores subdirectories like `Coop/`.
pub fn clone_solo_to_slot_in(
    save_games_dir: &Path,
    campaign_id: &str,
    display_name: &str,
    host_steam_id: u64,
) -> Result<CoopSlotMeta, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    let mut catalog = load_catalog_in(save_games_dir)?;
    if catalog.slots.iter().any(|s| s.campaign_id.eq_ignore_ascii_case(&id)) {
        return Err(SaveIsolationError::SlotAlreadyExists(id));
    }

    // Collect top-level *.sav files from solo SaveGames (strictly read-only).
    let mut solo_files = Vec::new();
    if save_games_dir.is_dir() {
        let entries = fs::read_dir(save_games_dir).map_err(|e| {
            SaveIsolationError::Io(format!("read_dir {}: {e}", save_games_dir.display()))
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    if ext.eq_ignore_ascii_case("sav") {
                        solo_files.push(path);
                    }
                }
            }
        }
    }
    if solo_files.is_empty() {
        return Err(SaveIsolationError::SoloSaveNotFound(
            save_games_dir.display().to_string(),
        ));
    }
    solo_files.sort();

    let target_dir = coop_campaign_dir(save_games_dir, &id)?;
    fs::create_dir_all(&target_dir)
        .map_err(|e| SaveIsolationError::Io(format!("create {}: {e}", target_dir.display())))?;

    for src in &solo_files {
        let Some(fname) = src.file_name() else {
            continue;
        };
        let bytes = fs::read(src)
            .map_err(|e| SaveIsolationError::Io(format!("read solo {}: {e}", src.display())))?;
        let dst = target_dir.join(fname);
        atomic_write_bytes(&dst, &bytes)?;
    }

    let (current_location, unlocked_locations_count) = read_user_summary_hint(&target_dir);
    let now = now_unix_ms();
    let clean_name = if display_name.trim().is_empty() {
        format!("{id} (Solo Clone)")
    } else {
        display_name.trim().to_string()
    };
    let meta = CoopSlotMeta {
        campaign_id: id,
        display_name: clean_name,
        created_unix_ms: now,
        last_played_unix_ms: now,
        host_steam_id,
        current_location,
        unlocked_locations_count,
        player_roster: Vec::new(),
        cloned_from_solo: true,
        is_guest_cache: false,
    };
    catalog.slots.push(meta.clone());
    save_catalog_in(save_games_dir, &catalog)?;
    Ok(meta)
}

/// Delete a co-op campaign slot directory and its catalog entry.
/// Refuses deletion if the slot is currently active, and validates `campaign_id` strictly.
pub fn delete_slot_in(
    save_games_dir: &Path,
    campaign_id: &str,
    enforce_active_guard: bool,
) -> Result<bool, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    if enforce_active_guard
        && is_coop_save_active()
        && active_campaign_id()
            .as_deref()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(&id))
    {
        return Err(SaveIsolationError::SlotCurrentlyActive(id));
    }

    let mut catalog = load_catalog_in(save_games_dir)?;
    let before = catalog.slots.len();
    catalog
        .slots
        .retain(|s| !s.campaign_id.eq_ignore_ascii_case(&id));
    let removed_meta = catalog.slots.len() < before;

    let dir = coop_campaign_dir(save_games_dir, &id)?;
    let mut removed_dir = false;
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| SaveIsolationError::Io(format!("remove {}: {e}", dir.display())))?;
        removed_dir = true;
    }

    if removed_meta {
        save_catalog_in(save_games_dir, &catalog)?;
    }
    Ok(removed_meta || removed_dir)
}

/// Refresh `last_played_unix_ms`, save summary hints, and optional player roster for an existing slot.
pub fn touch_slot_played_in(
    save_games_dir: &Path,
    campaign_id: &str,
    roster: Option<&[String]>,
) -> Result<bool, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    let mut catalog = load_catalog_in(save_games_dir)?;
    let Some(slot) = catalog
        .slots
        .iter_mut()
        .find(|s| s.campaign_id.eq_ignore_ascii_case(&id))
    else {
        return Ok(false);
    };
    slot.last_played_unix_ms = now_unix_ms();
    if let Ok(dir) = coop_campaign_dir(save_games_dir, &id) {
        let (loc, unlocked) = read_user_summary_hint(&dir);
        if !loc.is_empty() {
            slot.current_location = loc;
        }
        if unlocked > 0 {
            slot.unlocked_locations_count = unlocked;
        }
    }
    if let Some(names) = roster {
        slot.player_roster = names.to_vec();
    }
    save_catalog_in(save_games_dir, &catalog)?;
    Ok(true)
}

// --- Top-level wrappers honoring resolved SaveGames directory ---

pub fn list_slots() -> Result<Vec<CoopSlotMeta>, SaveIsolationError> {
    list_slots_in(&resolve_save_games_dir())
}

pub fn create_slot(
    campaign_id: &str,
    display_name: &str,
    host_steam_id: u64,
) -> Result<CoopSlotMeta, SaveIsolationError> {
    create_slot_in(&resolve_save_games_dir(), campaign_id, display_name, host_steam_id)
}

pub fn clone_solo_to_slot(
    campaign_id: &str,
    display_name: &str,
    host_steam_id: u64,
) -> Result<CoopSlotMeta, SaveIsolationError> {
    clone_solo_to_slot_in(&resolve_save_games_dir(), campaign_id, display_name, host_steam_id)
}

pub fn delete_slot(campaign_id: &str) -> Result<bool, SaveIsolationError> {
    delete_slot_in(&resolve_save_games_dir(), campaign_id, true)
}
