//! Isolated `controls.toml` persistence, action category catalog, and
//! bidirectional `ControlsConfig` <-> `InputConflictSolver` conversion.
//!
//! Writes ONLY to `<coop_mod_dir>/controls.toml` via temp-file + atomic rename;
//! NEVER touches LUTT's stock `user_0.sav` or `GameUserSettings.ini`.

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use lutt_assets::ActionCategory;
use lutt_protocol::config::ControlsConfig;
use lutt_protocol::input_conflict::{ActionSlot, DeviceSlot, ImcContext, InputConflictSolver};

use crate::logger;
use crate::win32::GetCurrentProcessId;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Metadata for a single user-remappable binding slot across LUTT's 4 IMCs.
#[derive(Debug, Clone, Copy)]
pub struct ActionCatalogEntry {
    pub category: ActionCategory,
    pub display_name: &'static str,
    pub imc: ImcContext,
    pub action: &'static str,
    pub slot_id: &'static str,
    pub device: DeviceSlot,
    pub stock_key: Option<&'static str>,
}

impl ActionCatalogEntry {
    pub fn to_slot(&self) -> ActionSlot {
        ActionSlot::new(self.imc, self.action, self.slot_id, self.device)
    }

    pub fn config_key(&self) -> String {
        format!("{}:{}", self.action, self.slot_id)
    }
}

/// Complete catalog of bindable action slots aligned 1:1 with `InputConflictSolver::with_stock_defaults()`.
pub const ACTION_CATALOG: &[ActionCatalogEntry] = &[
    // Movement (HolidayDefault + linked PhotoMode)
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Move Forward", imc: ImcContext::HolidayDefault, action: "IA_Move_H", slot_id: "kbm_up", device: DeviceSlot::Kbm, stock_key: Some("W") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Move Backward", imc: ImcContext::HolidayDefault, action: "IA_Move_H", slot_id: "kbm_down", device: DeviceSlot::Kbm, stock_key: Some("S") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Move Left", imc: ImcContext::HolidayDefault, action: "IA_Move_H", slot_id: "kbm_left", device: DeviceSlot::Kbm, stock_key: Some("A") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Move Right", imc: ImcContext::HolidayDefault, action: "IA_Move_H", slot_id: "kbm_right", device: DeviceSlot::Kbm, stock_key: Some("D") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Jump", imc: ImcContext::HolidayDefault, action: "IA_Jump_H", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("SpaceBar") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Jump", imc: ImcContext::HolidayDefault, action: "IA_Jump_H", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Bottom") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Run / Sprint", imc: ImcContext::HolidayDefault, action: "IA_Run", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("LeftShift") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Run / Sprint", imc: ImcContext::HolidayDefault, action: "IA_Run", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_LeftThumbstick") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Bike Mode", imc: ImcContext::HolidayDefault, action: "IA_ToggleBikeMode", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("B") },
    ActionCatalogEntry { category: ActionCategory::Movement, display_name: "Bike Mode", imc: ImcContext::HolidayDefault, action: "IA_ToggleBikeMode", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: None },
    // Decorating
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Throw / Place", imc: ImcContext::HolidayDefault, action: "IA_ThrowDecoration", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("LeftMouseButton") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Throw / Place", imc: ImcContext::HolidayDefault, action: "IA_ThrowDecoration", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_RightTrigger") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Cut / Scissors", imc: ImcContext::HolidayDefault, action: "IA_Cut", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("X") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Cut / Scissors", imc: ImcContext::HolidayDefault, action: "IA_Cut", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Right") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Undo", imc: ImcContext::HolidayDefault, action: "IA_Undo", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("Z") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Undo", imc: ImcContext::HolidayDefault, action: "IA_Undo", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Top") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Decoration Panel", imc: ImcContext::HolidayDefault, action: "IA_CloseDecPanel", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("V") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Decoration Panel", imc: ImcContext::HolidayDefault, action: "IA_CloseDecPanel", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Left") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Next Category", imc: ImcContext::HolidayDefault, action: "IA_TabForward", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("Tab") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Next Category", imc: ImcContext::HolidayDefault, action: "IA_TabForward", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_RightShoulder") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Previous Category", imc: ImcContext::HolidayDefault, action: "IA_TabBackward", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: None },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Previous Category", imc: ImcContext::HolidayDefault, action: "IA_TabBackward", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_LeftShoulder") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Flip Hanging Decor", imc: ImcContext::DecorationUserAdjustment, action: "IA_UA_AdjustHangingMeshOrientation", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("O") },
    ActionCatalogEntry { category: ActionCategory::Decorating, display_name: "Flip Hanging Decor", imc: ImcContext::DecorationUserAdjustment, action: "IA_UA_AdjustHangingMeshOrientation", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Top") },
    // Camera & View
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Aim / Zoom", imc: ImcContext::HolidayDefault, action: "IA_ToggleAimMode", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("RightMouseButton") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Aim / Zoom", imc: ImcContext::HolidayDefault, action: "IA_ToggleAimMode", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_LeftTrigger") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Switch View", imc: ImcContext::HolidayDefault, action: "IA_SwitchView", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("Q") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Switch View", imc: ImcContext::HolidayDefault, action: "IA_SwitchView", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_RightThumbstick") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Mode", imc: ImcContext::HolidayDefault, action: "IA_TogglePhotoMode", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("P") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Mode", imc: ImcContext::HolidayDefault, action: "IA_TogglePhotoMode", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: None },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Ascend", imc: ImcContext::PhotoMode, action: "IA_PM_Ascend", slot_id: "kbm_pos", device: DeviceSlot::Kbm, stock_key: Some("E") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Descend", imc: ImcContext::PhotoMode, action: "IA_PM_Ascend", slot_id: "kbm_neg", device: DeviceSlot::Kbm, stock_key: Some("Q") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Ascend", imc: ImcContext::PhotoMode, action: "IA_PM_Ascend", slot_id: "gamepad_pos", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_RightTriggerAxis") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Descend", imc: ImcContext::PhotoMode, action: "IA_PM_Ascend", slot_id: "gamepad_neg", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_LeftTriggerAxis") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Zoom In", imc: ImcContext::PhotoMode, action: "IA_PM_Zoom", slot_id: "kbm_pos", device: DeviceSlot::Kbm, stock_key: Some("LeftMouseButton") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Zoom Out", imc: ImcContext::PhotoMode, action: "IA_PM_Zoom", slot_id: "kbm_neg", device: DeviceSlot::Kbm, stock_key: Some("RightMouseButton") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Focus", imc: ImcContext::PhotoMode, action: "IA_PM_Focus", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("F") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Focus", imc: ImcContext::PhotoMode, action: "IA_PM_Focus", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Left") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Capture", imc: ImcContext::PhotoMode, action: "IA_PM_Capture", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("SpaceBar") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Capture", imc: ImcContext::PhotoMode, action: "IA_PM_Capture", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Bottom") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Gallery", imc: ImcContext::PhotoMode, action: "IA_PM_OpenGallery", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("G") },
    ActionCatalogEntry { category: ActionCategory::CameraView, display_name: "Photo Gallery", imc: ImcContext::PhotoMode, action: "IA_PM_OpenGallery", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_Special_Left") },
    // World & Tools
    ActionCatalogEntry { category: ActionCategory::WorldTools, display_name: "Interact", imc: ImcContext::HolidayDefault, action: "IA_Interact", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("E") },
    ActionCatalogEntry { category: ActionCategory::WorldTools, display_name: "Interact", imc: ImcContext::HolidayDefault, action: "IA_Interact", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Left") },
    ActionCatalogEntry { category: ActionCategory::WorldTools, display_name: "Open Map", imc: ImcContext::HolidayDefault, action: "IA_OpenMap", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("M") },
    ActionCatalogEntry { category: ActionCategory::WorldTools, display_name: "Open Map", imc: ImcContext::HolidayDefault, action: "IA_OpenMap", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_Special_Left") },
    ActionCatalogEntry { category: ActionCategory::WorldTools, display_name: "Tips / Help", imc: ImcContext::HolidayDefault, action: "IA_OpenHelpMenu", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("H") },
    ActionCatalogEntry { category: ActionCategory::WorldTools, display_name: "Tips / Help", imc: ImcContext::HolidayDefault, action: "IA_OpenHelpMenu", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_Special_Left") },
    // Menus & UI
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Pause", imc: ImcContext::HolidayDefault, action: "IA_Pause", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("Escape") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Pause", imc: ImcContext::HolidayDefault, action: "IA_Pause", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_Special_Right") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Menu Confirm", imc: ImcContext::UserInterface, action: "IA_UI_Confirm", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("Enter") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Menu Confirm", imc: ImcContext::UserInterface, action: "IA_UI_Confirm", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Bottom") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Cancel / Back", imc: ImcContext::UserInterface, action: "IA_UI_Cancel", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("Escape") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Cancel / Back", imc: ImcContext::UserInterface, action: "IA_UI_Cancel", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_FaceButton_Right") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Menu Unpause", imc: ImcContext::UserInterface, action: "IA_UI_Unpause", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_Special_Right") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Menu Tab Left", imc: ImcContext::UserInterface, action: "IA_UI_TabLeft", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: None },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Menu Tab Left", imc: ImcContext::UserInterface, action: "IA_UI_TabLeft", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_LeftShoulder") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Menu Tab Right", imc: ImcContext::UserInterface, action: "IA_UI_TabRight", slot_id: "kbm", device: DeviceSlot::Kbm, stock_key: Some("Tab") },
    ActionCatalogEntry { category: ActionCategory::MenusUi, display_name: "Menu Tab Right", imc: ImcContext::UserInterface, action: "IA_UI_TabRight", slot_id: "gamepad", device: DeviceSlot::Gamepad, stock_key: Some("Gamepad_RightShoulder") },
];

/// Return the isolated controls TOML path (`<coop_mod_dir>/controls.toml`).
pub fn controls_toml_path(coop_mod_dir: &Path) -> PathBuf {
    coop_mod_dir.join("controls.toml")
}

/// Map a serialized IMC name back to `ImcContext`.
pub fn parse_imc_context(name: &str) -> Option<ImcContext> {
    match name {
        "IMC_HolidayDefault" => Some(ImcContext::HolidayDefault),
        "IMC_PhotoMode" => Some(ImcContext::PhotoMode),
        "IMC_UserInterface" => Some(ImcContext::UserInterface),
        "IMC_DecorationUserAdjustment" => Some(ImcContext::DecorationUserAdjustment),
        _ => None,
    }
}

/// Infer `DeviceSlot` from a slot identifier (`kbm*` vs `gamepad*`).
pub fn device_from_slot_id(slot_id: &str) -> DeviceSlot {
    if slot_id.starts_with("gamepad") {
        DeviceSlot::Gamepad
    } else {
        DeviceSlot::Kbm
    }
}

/// Classify any LUTT `UInputAction` name into its UI `ActionCategory`.
pub fn category_for_action(action: &str) -> ActionCategory {
    if let Some(entry) = ACTION_CATALOG.iter().find(|e| e.action == action) {
        return entry.category;
    }
    if action.starts_with("IA_PM_") || action == "IA_Cursor" {
        ActionCategory::CameraView
    } else if action.starts_with("IA_UI_") || action == "IA_Pause" {
        ActionCategory::MenusUi
    } else if action.starts_with("IA_UA_") {
        ActionCategory::Decorating
    } else {
        ActionCategory::Movement
    }
}

/// Atomically persist `controls.toml` via temp file + `sync_all` + rename.
pub fn save_controls_atomic(path: &Path, cfg: &ControlsConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create controls dir {}: {e}", parent.display()))?;
    }
    let mut sanitized = cfg.clone();
    sanitized.sanitize();
    let body = sanitized
        .to_toml_string()
        .map_err(|e| format!("failed to serialize controls.toml: {e}"))?;

    let pid = unsafe { GetCurrentProcessId() };
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("controls.toml.tmp.{pid}.{seq}");
    let tmp_path = path.with_file_name(tmp_name);

    {
        let mut f = File::create(&tmp_path)
            .map_err(|e| format!("failed to create {}: {e}", tmp_path.display()))?;
        f.write_all(body.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", tmp_path.display()))?;
        f.flush()
            .map_err(|e| format!("failed to flush {}: {e}", tmp_path.display()))?;
        let _ = f.sync_all();
    }

    let mut last_err = None;
    for attempt in 0..3 {
        match fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp_path);
    Err(format!(
        "failed to atomically replace {}: {}",
        path.display(),
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// Load `controls.toml` from `path`, creating sanitized defaults on first launch
/// or backing up corrupt files without crashing.
pub fn load_or_create_controls(path: &Path) -> ControlsConfig {
    match fs::read_to_string(path) {
        Ok(raw) => match ControlsConfig::from_toml_str(&raw) {
            Ok(mut cfg) => {
                cfg.sanitize();
                cfg
            }
            Err(e) => {
                logger::warn(
                    "INPUT_CFG",
                    &format!("corrupt controls.toml at {}: {e}; resetting to defaults", path.display()),
                );
                let backup = path.with_file_name("controls.toml.corrupt");
                let _ = fs::copy(path, &backup);
                let def = ControlsConfig::default();
                let _ = save_controls_atomic(path, &def);
                def
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let def = ControlsConfig::default();
            if let Err(save_err) = save_controls_atomic(path, &def) {
                logger::warn("INPUT_CFG", &format!("initial controls.toml save skipped: {save_err}"));
            }
            def
        }
        Err(e) => {
            logger::warn(
                "INPUT_CFG",
                &format!("failed to read {}: {e}; using defaults", path.display()),
            );
            ControlsConfig::default()
        }
    }
}

/// Construct an `InputConflictSolver` seeded with stock LUTT defaults + `cfg.bindings` overrides.
pub fn solver_from_config(cfg: &ControlsConfig) -> InputConflictSolver {
    let mut solver = InputConflictSolver::with_stock_defaults();
    for (imc_name, entries) in &cfg.bindings {
        let Some(imc) = parse_imc_context(imc_name) else {
            continue;
        };
        for (action_slot, key_str) in entries {
            let Some((action, slot_id)) = action_slot.split_once(':') else {
                continue;
            };
            let device = device_from_slot_id(slot_id);
            let slot = ActionSlot::new(imc, action, slot_id, device);
            let trimmed = key_str.trim();
            let key_opt = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("None") {
                None
            } else {
                Some(trimmed)
            };
            // Apply saved overrides directly with conflict swap permitted so valid saved swaps reload cleanly.
            let _ = solver.apply_bind(&slot, key_opt, true);
        }
    }
    solver
}

/// Write only non-default overrides from `solver` into `cfg.bindings` (omitting stock defaults).
pub fn sync_config_bindings_from_solver(cfg: &mut ControlsConfig, solver: &InputConflictSolver) {
    let mut map: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for entry in ACTION_CATALOG {
        let slot = entry.to_slot();
        let current = solver.get(&slot);
        if current != entry.stock_key {
            let stored = current.unwrap_or("None").to_string();
            map.entry(entry.imc.asset_name().to_string())
                .or_default()
                .insert(entry.config_key(), stored);
        }
    }
    cfg.bindings = map;
}

/// Reset all bindings belonging to `category` back to stock defaults and return the rebuilt solver.
pub fn reset_category_in_config(
    cfg: &mut ControlsConfig,
    category: ActionCategory,
) -> InputConflictSolver {
    for entry in ACTION_CATALOG.iter().filter(|e| e.category == category) {
        if let Some(imc_map) = cfg.bindings.get_mut(entry.imc.asset_name()) {
            imc_map.remove(&entry.config_key());
        }
    }
    cfg.bindings.retain(|_, v| !v.is_empty());
    let solver = solver_from_config(cfg);
    sync_config_bindings_from_solver(cfg, &solver);
    solver
}

/// Resolve effective `IA_UI_Confirm` & `IA_UI_Cancel` gamepad keys honoring `nintendo_ab_swap`.
pub fn effective_ui_confirm_cancel_gamepad(
    solver: &InputConflictSolver,
    nintendo_ab_swap: bool,
) -> (Option<String>, Option<String>) {
    let confirm_slot = ActionSlot::new(
        ImcContext::UserInterface,
        "IA_UI_Confirm",
        "gamepad",
        DeviceSlot::Gamepad,
    );
    let cancel_slot = ActionSlot::new(
        ImcContext::UserInterface,
        "IA_UI_Cancel",
        "gamepad",
        DeviceSlot::Gamepad,
    );
    let confirm = solver.get(&confirm_slot).map(str::to_string);
    let cancel = solver.get(&cancel_slot).map(str::to_string);
    if nintendo_ab_swap {
        (cancel, confirm)
    } else {
        (confirm, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lutt_protocol::config::{PromptPlatform, SprintMode};

    fn unique_test_dir(tag: &str) -> PathBuf {
        let pid = unsafe { GetCurrentProcessId() };
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("lutt_input_cfg_{tag}_{pid}_{seq}"))
    }

    #[test]
    fn atomic_save_and_reload_roundtrip_and_corrupt_recovery() {
        let dir = unique_test_dir("roundtrip");
        let path = controls_toml_path(&dir);

        let mut cfg = load_or_create_controls(&path);
        assert!(path.exists());
        assert_eq!(cfg.prompts.platform, PromptPlatform::Auto);

        cfg.prompts.platform = PromptPlatform::PlayStation;
        cfg.look.controller_invert_y = true;
        cfg.accessibility.sprint_mode = SprintMode::ToggleAutoStop;
        cfg.accessibility.scissor_hold_seconds = 0.25;
        save_controls_atomic(&path, &cfg).expect("atomic save");

        let reloaded = load_or_create_controls(&path);
        assert_eq!(reloaded.prompts.platform, PromptPlatform::PlayStation);
        assert!(reloaded.look.controller_invert_y);
        assert_eq!(reloaded.accessibility.sprint_mode, SprintMode::ToggleAutoStop);
        assert!((reloaded.accessibility.scissor_hold_seconds - 0.25).abs() < 1e-4);

        // Corrupt file recovery resets to defaults and backs up corrupt copy.
        fs::write(&path, "[[not valid toml===").unwrap();
        let recovered = load_or_create_controls(&path);
        assert_eq!(recovered.prompts.platform, PromptPlatform::Auto);
        assert!(dir.join("controls.toml.corrupt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn solver_config_overrides_and_category_reset() {
        let mut cfg = ControlsConfig::default();
        let mut solver = solver_from_config(&cfg);

        let jump = ActionSlot::new(ImcContext::HolidayDefault, "IA_Jump_H", "kbm", DeviceSlot::Kbm);
        let cut = ActionSlot::new(ImcContext::HolidayDefault, "IA_Cut", "kbm", DeviceSlot::Kbm);
        solver.apply_bind(&jump, Some("F"), false).unwrap();
        solver.apply_bind(&cut, Some("C"), false).unwrap();
        sync_config_bindings_from_solver(&mut cfg, &solver);

        let rebuilt = solver_from_config(&cfg);
        assert_eq!(rebuilt.get(&jump), Some("F"));
        assert_eq!(rebuilt.get(&cut), Some("C"));

        // Reset only Movement -> Jump returns to SpaceBar while Cut stays C.
        let after_reset = reset_category_in_config(&mut cfg, ActionCategory::Movement);
        assert_eq!(after_reset.get(&jump), Some("SpaceBar"));
        assert_eq!(after_reset.get(&cut), Some("C"));
    }

    #[test]
    fn nintendo_ab_swap_exchanges_confirm_and_cancel() {
        let solver = InputConflictSolver::with_stock_defaults();
        let normal = effective_ui_confirm_cancel_gamepad(&solver, false);
        assert_eq!(normal.0.as_deref(), Some("Gamepad_FaceButton_Bottom"));
        assert_eq!(normal.1.as_deref(), Some("Gamepad_FaceButton_Right"));

        let swapped = effective_ui_confirm_cancel_gamepad(&solver, true);
        assert_eq!(swapped.0.as_deref(), Some("Gamepad_FaceButton_Right"));
        assert_eq!(swapped.1.as_deref(), Some("Gamepad_FaceButton_Bottom"));
    }
}
