//! Context-aware Enhanced Input conflict solver across all 4 LUTT `UInputMappingContext`s,
//! multi-context auto-linking, anti-softlock guard, and 4-way Look Invert `UInputModifierNegate` truth table.

use crate::config::LookConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// All 4 binary-verified `UInputMappingContext` assets in *Light Up The Town*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ImcContext {
    HolidayDefault,
    PhotoMode,
    UserInterface,
    DecorationUserAdjustment,
}

impl ImcContext {
    pub const fn asset_name(self) -> &'static str {
        match self {
            Self::HolidayDefault => "IMC_HolidayDefault",
            Self::PhotoMode => "IMC_PhotoMode",
            Self::UserInterface => "IMC_UserInterface",
            Self::DecorationUserAdjustment => "IMC_DecorationUserAdjustment",
        }
    }
}

/// Binding device family (`KB+M` vs `Gamepad`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DeviceSlot {
    Kbm,
    Gamepad,
}

/// Unique keybind target identified by `(IMC, ActionName, SlotId, Device)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ActionSlot {
    pub imc: ImcContext,
    pub action: String,
    pub slot_id: String,
    pub device: DeviceSlot,
}

impl ActionSlot {
    pub fn new(imc: ImcContext, action: &str, slot_id: &str, device: DeviceSlot) -> Self {
        Self {
            imc,
            action: action.to_string(),
            slot_id: slot_id.to_string(),
            device,
        }
    }
}

/// Result of checking a prospective key assignment before applying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindCheck {
    Clean,
    /// Intentionally shared vanilla pair (e.g. `IA_Interact` + `IA_CloseDecPanel` on X).
    SoftSharedPair(Vec<ActionSlot>),
    /// Real conflict in the same context group; offers 1-click Swap or Cancel.
    Conflict(Vec<ActionSlot>),
    /// Would leave `IA_UI_Confirm` unbound, or both `IA_Pause` and `IA_UI_Cancel` unbound, on this device.
    AntiSoftlockBlocked,
}

/// Core actions duplicated across `IMC_HolidayDefault` and `IMC_PhotoMode` that stay auto-linked.
pub const AUTO_LINKED_GAMEPLAY_PHOTO_ACTIONS: &[&str] = &[
    "IA_Move_H",
    "IA_Jump_H",
    "IA_Run",
    "IA_Pause",
    "IA_TogglePhotoMode",
    "IA_ToggleAimMode",
    "IA_OpenHelpMenu",
    "IA_TabForward",
    "IA_TabBackward",
];

/// Vanilla contextual pairs that intentionally share a button in `IMC_HolidayDefault`.
pub const ALLOW_SHARED_PAIRS: &[(&str, &str)] = &[
    ("IA_Interact", "IA_CloseDecPanel"),
    ("IA_OpenMap", "IA_OpenHelpMenu"),
];

fn is_allowed_shared_pair(a: &str, b: &str) -> bool {
    ALLOW_SHARED_PAIRS
        .iter()
        .any(|&(x, y)| (a == x && b == y) || (a == y && b == x))
}

/// Exact `UInputModifierNegate` booleans (`bX +0x28`, `bY +0x29`, `bZ +0x2A`) for `IA_Cursor`.
///
/// Note on vanilla LUTT bindings:
/// Vanilla `IMC_HolidayDefault[08]` & `IMC_PhotoMode[05]` ship `Gamepad_Right2D` with
/// `UInputModifierNegate(bX=false, bY=true, bZ=false)`. Therefore:
/// - `gamepad_b_y = !cfg.controller_invert_y` (`true` = Normal, `false` = Inverted!)
/// - `mouse_b_y   =  cfg.mouse_invert_y`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LookNegatePlan {
    pub mouse_b_x: bool,
    pub mouse_b_y: bool,
    pub mouse_needs_negate_modifier: bool,
    pub gamepad_b_x: bool,
    pub gamepad_b_y: bool,
    pub invert_25d_stick_cursor: bool,
}

pub fn resolve_look_invert_negate(cfg: &LookConfig) -> LookNegatePlan {
    LookNegatePlan {
        mouse_b_x: cfg.mouse_invert_x,
        mouse_b_y: cfg.mouse_invert_y,
        mouse_needs_negate_modifier: cfg.mouse_invert_x || cfg.mouse_invert_y,
        gamepad_b_x: cfg.controller_invert_x,
        gamepad_b_y: !cfg.controller_invert_y,
        invert_25d_stick_cursor: cfg.invert_25d_stick_cursor,
    }
}

/// Stateful binding table & conflict resolver seeded with LUTT's stock bindings.
#[derive(Debug, Clone)]
pub struct InputConflictSolver {
    bindings: BTreeMap<ActionSlot, Option<String>>,
}

impl Default for InputConflictSolver {
    fn default() -> Self {
        Self::with_stock_defaults()
    }
}

impl InputConflictSolver {
    /// Seeds all primary bindable slots across all 4 IMCs with verified stock LUTT keys.
    pub fn with_stock_defaults() -> Self {
        use DeviceSlot::{Gamepad, Kbm};
        use ImcContext::{DecorationUserAdjustment, HolidayDefault, PhotoMode, UserInterface};
        let mut bindings = BTreeMap::new();
        let mut add = |imc, action, slot, dev, key: Option<&str>| {
            bindings.insert(ActionSlot::new(imc, action, slot, dev), key.map(str::to_string));
        };

        // IMC_HolidayDefault
        for imc in [HolidayDefault, PhotoMode] {
            add(imc, "IA_Move_H", "kbm_up", Kbm, Some("W"));
            add(imc, "IA_Move_H", "kbm_down", Kbm, Some("S"));
            add(imc, "IA_Move_H", "kbm_left", Kbm, Some("A"));
            add(imc, "IA_Move_H", "kbm_right", Kbm, Some("D"));
            add(imc, "IA_Jump_H", "kbm", Kbm, Some("SpaceBar"));
            add(imc, "IA_Jump_H", "gamepad", Gamepad, Some("Gamepad_FaceButton_Bottom"));
            add(imc, "IA_Run", "kbm", Kbm, Some("LeftShift"));
            add(imc, "IA_Run", "gamepad", Gamepad, Some("Gamepad_LeftThumbstick"));
            add(imc, "IA_ToggleAimMode", "kbm", Kbm, Some("RightMouseButton"));
            add(imc, "IA_ToggleAimMode", "gamepad", Gamepad, Some("Gamepad_LeftTrigger"));
            add(imc, "IA_OpenHelpMenu", "kbm", Kbm, Some("H"));
            add(imc, "IA_OpenHelpMenu", "gamepad", Gamepad, Some("Gamepad_Special_Left"));
            add(imc, "IA_TogglePhotoMode", "kbm", Kbm, Some("P"));
            add(imc, "IA_TogglePhotoMode", "gamepad", Gamepad, None);
            add(imc, "IA_TabForward", "kbm", Kbm, Some("Tab"));
            add(imc, "IA_TabForward", "gamepad", Gamepad, Some("Gamepad_RightShoulder"));
            add(imc, "IA_TabBackward", "kbm", Kbm, None);
            add(imc, "IA_TabBackward", "gamepad", Gamepad, Some("Gamepad_LeftShoulder"));
            add(imc, "IA_Pause", "kbm", Kbm, Some("Escape"));
            add(imc, "IA_Pause", "gamepad", Gamepad, Some("Gamepad_Special_Right"));
        }

        // Gameplay-only bindings
        add(HolidayDefault, "IA_SwitchView", "kbm", Kbm, Some("Q"));
        add(HolidayDefault, "IA_SwitchView", "gamepad", Gamepad, Some("Gamepad_RightThumbstick"));
        add(HolidayDefault, "IA_ThrowDecoration", "kbm", Kbm, Some("LeftMouseButton"));
        add(HolidayDefault, "IA_ThrowDecoration", "gamepad", Gamepad, Some("Gamepad_RightTrigger"));
        add(HolidayDefault, "IA_Cut", "kbm", Kbm, Some("X"));
        add(HolidayDefault, "IA_Cut", "gamepad", Gamepad, Some("Gamepad_FaceButton_Right"));
        add(HolidayDefault, "IA_Undo", "kbm", Kbm, Some("Z"));
        add(HolidayDefault, "IA_Undo", "gamepad", Gamepad, Some("Gamepad_FaceButton_Top"));
        add(HolidayDefault, "IA_CloseDecPanel", "kbm", Kbm, Some("V"));
        add(HolidayDefault, "IA_CloseDecPanel", "gamepad", Gamepad, Some("Gamepad_FaceButton_Left"));
        add(HolidayDefault, "IA_Interact", "kbm", Kbm, Some("E"));
        add(HolidayDefault, "IA_Interact", "gamepad", Gamepad, Some("Gamepad_FaceButton_Left"));
        add(HolidayDefault, "IA_OpenMap", "kbm", Kbm, Some("M"));
        add(HolidayDefault, "IA_OpenMap", "gamepad", Gamepad, Some("Gamepad_Special_Left"));
        add(HolidayDefault, "IA_ToggleBikeMode", "kbm", Kbm, Some("B"));
        add(HolidayDefault, "IA_ToggleBikeMode", "gamepad", Gamepad, None);

        // PhotoMode-only bindings (independent from Decorating)
        add(PhotoMode, "IA_PM_Ascend", "kbm_pos", Kbm, Some("E"));
        add(PhotoMode, "IA_PM_Ascend", "kbm_neg", Kbm, Some("Q"));
        add(PhotoMode, "IA_PM_Ascend", "gamepad_pos", Gamepad, Some("Gamepad_RightTriggerAxis"));
        add(PhotoMode, "IA_PM_Ascend", "gamepad_neg", Gamepad, Some("Gamepad_LeftTriggerAxis"));
        add(PhotoMode, "IA_PM_Zoom", "kbm_pos", Kbm, Some("LeftMouseButton"));
        add(PhotoMode, "IA_PM_Zoom", "kbm_neg", Kbm, Some("RightMouseButton"));
        add(PhotoMode, "IA_PM_Focus", "kbm", Kbm, Some("F"));
        add(PhotoMode, "IA_PM_Focus", "gamepad", Gamepad, Some("Gamepad_FaceButton_Left"));
        add(PhotoMode, "IA_PM_Capture", "kbm", Kbm, Some("SpaceBar"));
        add(PhotoMode, "IA_PM_Capture", "gamepad", Gamepad, Some("Gamepad_FaceButton_Bottom"));
        add(PhotoMode, "IA_PM_OpenGallery", "kbm", Kbm, Some("G"));
        add(PhotoMode, "IA_PM_OpenGallery", "gamepad", Gamepad, Some("Gamepad_Special_Left"));

        // UserInterface bindings
        add(UserInterface, "IA_UI_Confirm", "kbm", Kbm, Some("Enter"));
        add(UserInterface, "IA_UI_Confirm", "gamepad", Gamepad, Some("Gamepad_FaceButton_Bottom"));
        add(UserInterface, "IA_UI_Cancel", "kbm", Kbm, Some("Escape"));
        add(UserInterface, "IA_UI_Cancel", "gamepad", Gamepad, Some("Gamepad_FaceButton_Right"));
        add(UserInterface, "IA_UI_Unpause", "gamepad", Gamepad, Some("Gamepad_Special_Right"));
        add(UserInterface, "IA_UI_TabLeft", "kbm", Kbm, None);
        add(UserInterface, "IA_UI_TabLeft", "gamepad", Gamepad, Some("Gamepad_LeftShoulder"));
        add(UserInterface, "IA_UI_TabRight", "kbm", Kbm, Some("Tab"));
        add(UserInterface, "IA_UI_TabRight", "gamepad", Gamepad, Some("Gamepad_RightShoulder"));

        // DecorationUserAdjustment bindings
        add(DecorationUserAdjustment, "IA_UA_AdjustHangingMeshOrientation", "kbm", Kbm, Some("O"));
        add(DecorationUserAdjustment, "IA_UA_AdjustHangingMeshOrientation", "gamepad", Gamepad, Some("Gamepad_FaceButton_Top"));

        Self { bindings }
    }

    pub fn get(&self, slot: &ActionSlot) -> Option<&str> {
        self.bindings.get(slot).and_then(|o| o.as_deref())
    }

    /// Checks whether binding `new_key` (`None` = unbind) to `target` is clean, soft-shared,
    /// conflicting, or blocked by the anti-softlock guard (`IA_Pause` + `IA_UI_Cancel`, and `IA_UI_Confirm`).
    pub fn check_bind(&self, target: &ActionSlot, new_key: Option<&str>) -> BindCheck {
        let Some(key) = new_key else {
            if self.would_softlock_unbind(target) {
                return BindCheck::AntiSoftlockBlocked;
            }
            return BindCheck::Clean;
        };

        let mut hard = Vec::new();
        let mut soft = Vec::new();
        for (slot, bound) in &self.bindings {
            if slot == target || slot.imc != target.imc || slot.device != target.device {
                continue;
            }
            if bound.as_deref() == Some(key) {
                if slot.imc == ImcContext::HolidayDefault
                    && is_allowed_shared_pair(&target.action, &slot.action)
                {
                    soft.push(slot.clone());
                } else {
                    hard.push(slot.clone());
                }
            }
        }
        if !hard.is_empty() {
            BindCheck::Conflict(hard)
        } else if !soft.is_empty() {
            BindCheck::SoftSharedPair(soft)
        } else {
            BindCheck::Clean
        }
    }

    /// Applies a bind (optionally swapping keys atomically with conflicting slots) and
    /// synchronizes auto-linked actions across `IMC_HolidayDefault` <-> `IMC_PhotoMode`.
    pub fn apply_bind(
        &mut self,
        target: &ActionSlot,
        new_key: Option<&str>,
        swap_conflicts: bool,
    ) -> Result<Vec<ActionSlot>, BindCheck> {
        let check = self.check_bind(target, new_key);
        let swapped = match check {
            BindCheck::AntiSoftlockBlocked => return Err(BindCheck::AntiSoftlockBlocked),
            BindCheck::Conflict(ref others) if !swap_conflicts => {
                return Err(BindCheck::Conflict(others.clone()));
            }
            BindCheck::Conflict(others) => others,
            BindCheck::Clean | BindCheck::SoftSharedPair(_) => Vec::new(),
        };

        let old_key = self.bindings.get(target).cloned().flatten();
        if swap_conflicts {
            if old_key.is_none()
                && swapped
                    .iter()
                    .any(|conflict_slot| self.would_softlock_unbind(conflict_slot))
            {
                return Err(BindCheck::AntiSoftlockBlocked);
            }
            for conflict_slot in &swapped {
                self.set_with_linked(conflict_slot, old_key.clone());
            }
        }
        self.set_with_linked(target, new_key.map(str::to_string));
        Ok(swapped)
    }

    fn set_with_linked(&mut self, slot: &ActionSlot, key: Option<String>) {
        self.bindings.insert(slot.clone(), key.clone());
        if AUTO_LINKED_GAMEPLAY_PHOTO_ACTIONS.contains(&slot.action.as_str()) {
            let sibling_imc = match slot.imc {
                ImcContext::HolidayDefault => Some(ImcContext::PhotoMode),
                ImcContext::PhotoMode => Some(ImcContext::HolidayDefault),
                _ => None,
            };
            if let Some(imc) = sibling_imc {
                let mut twin = slot.clone();
                twin.imc = imc;
                if self.bindings.contains_key(&twin) {
                    self.bindings.insert(twin, key);
                }
            }
        }
    }

    fn would_softlock_unbind(&self, target: &ActionSlot) -> bool {
        if target.action == "IA_UI_Confirm" {
            let other_confirm_bound = self.bindings.iter().any(|(slot, bound)| {
                slot != target
                    && slot.device == target.device
                    && slot.action == "IA_UI_Confirm"
                    && bound.is_some()
            });
            return !other_confirm_bound;
        }
        let is_escape_action = target.action == "IA_Pause" || target.action == "IA_UI_Cancel";
        if !is_escape_action {
            return false;
        }
        let other_bound = self.bindings.iter().any(|(slot, bound)| {
            slot != target
                && slot.device == target.device
                && (slot.action == "IA_Pause" || slot.action == "IA_UI_Cancel")
                && !(slot.action == target.action
                    && AUTO_LINKED_GAMEPLAY_PHOTO_ACTIONS.contains(&target.action.as_str()))
                && bound.is_some()
        });
        !other_bound
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anti_softlock_blocks_ui_confirm_unbind_and_swap_to_none() {
        let mut solver = InputConflictSolver::with_stock_defaults();
        let confirm_kbm = ActionSlot::new(
            ImcContext::UserInterface,
            "IA_UI_Confirm",
            "kbm",
            DeviceSlot::Kbm,
        );
        let confirm_gp = ActionSlot::new(
            ImcContext::UserInterface,
            "IA_UI_Confirm",
            "gamepad",
            DeviceSlot::Gamepad,
        );
        let tab_left_kbm = ActionSlot::new(
            ImcContext::UserInterface,
            "IA_UI_TabLeft",
            "kbm",
            DeviceSlot::Kbm,
        );

        // Unbinding IA_UI_Confirm on KB+M or Gamepad must be blocked.
        assert_eq!(
            solver.check_bind(&confirm_kbm, None),
            BindCheck::AntiSoftlockBlocked
        );
        assert_eq!(
            solver.apply_bind(&confirm_kbm, None, false),
            Err(BindCheck::AntiSoftlockBlocked)
        );
        assert_eq!(
            solver.check_bind(&confirm_gp, None),
            BindCheck::AntiSoftlockBlocked
        );
        assert_eq!(solver.get(&confirm_kbm), Some("Enter"));

        // Swapping an unbound slot onto Enter must not leave IA_UI_Confirm unbound.
        assert_eq!(solver.get(&tab_left_kbm), None);
        assert_eq!(
            solver.apply_bind(&tab_left_kbm, Some("Enter"), true),
            Err(BindCheck::AntiSoftlockBlocked)
        );
        assert_eq!(solver.get(&confirm_kbm), Some("Enter"));

        // Rebinding IA_UI_Confirm to another key remains allowed.
        assert!(solver.apply_bind(&confirm_kbm, Some("SpaceBar"), false).is_ok());
        assert_eq!(solver.get(&confirm_kbm), Some("SpaceBar"));
    }
}
