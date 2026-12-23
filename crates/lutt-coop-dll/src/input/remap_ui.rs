//! Native Pause-Menu & `UI_Options`-style Controls Remapper UI (`remap_ui.rs`).
//!
//! Pure single-DLL runtime UMG / CommonUI injection (zero `.pak`):
//! - Injects a native `"controls"` button into `Widget_Pause_C` (`UI_LUTT_Button_Generic_C`
//!   + LUTT fonts/materials + Wwise SFX) and extends `UI_TabBody_Controls_C::VerticalBox_210`
//!   with native `UI_Row_*` rows protected by `ModUiRegistry`'s Save-Pollution Guard
//!   (suppressing `UpdateUserOptionWithNewValue` / `ApplyAndSaveResult` on mod rows so
//!   `user_0.sav` stays 100% clean).
//! - Mounts a cozy starry winter night-sky 2-column Controls & Keybinds modal directly via
//!   a plain `/Script/UMG.UserWidget` + `AddToViewport(100)` + `RemoveFromParent()` (bypassing
//!   `BP_UI_Manager_C::PushMenuF` so `W_MainMenu_C` always remains visible & active on close):
//!   - Platform dropdown (`Auto` / `KB+M` / `Xbox` / `PlayStation` / `Nintendo`),
//!     Nintendo A/B swap toggle, and guarded Reset Defaults confirmation (`UI_PromptGeneric_C`).
//!   - Left column: color-coded categorized action list (Primary/Secondary KB+M & Gamepad),
//!     4-way Look Invert toggles, and Accessibility Hold/Toggle controls.
//!   - Right column: interactive glowing hardware diagram (`lutt_assets::diagram`) with
//!     per-hotspot `M_UI_Glow` / radial halo overlays animating at 60 fps across Idle
//!     category colors, Hover callout, Amber listening, Mint bind flash, and Coral conflict
//!     with 1-click Swap.
//!   - Raw input capture via `APlayerController::IsInputKeyDown` with UI nav suppression
//!     and 0.6s Escape/Menu hold-to-cancel.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

use lutt_assets::{
    ActionCategory, DiagramPlatform, COLOR_CONFLICT_CORAL, COLOR_LISTEN_AMBER, COLOR_SUCCESS_MINT,
};
use lutt_protocol::config::{
    ControlsConfig, CutsceneSkipInputMode, HoldToggleMode, PromptPlatform, SprintMode,
};
use lutt_protocol::input_conflict::{
    ActionSlot, BindCheck, DeviceSlot, ImcContext, InputConflictSolver,
};
use lutt_ue5::{
    slate_visibility, text_justify, EngineGlobals, FLinearColor, FName, FWeakObjectPtr, UObject,
};

use crate::boot::MOD_VERSION;
use crate::logger;
use crate::rpc::json_str;

// ---------------------------------------------------------------------------
// LUTT UI & Wwise asset paths
// ---------------------------------------------------------------------------

pub const MOD_OPTION_ROW_PREFIX: &str = "LUTT_MOD_";

const PATH_BUTTON_GENERIC: &str = "/Game/UserInterface/CommonUI/UI_LUTT_Button_Generic.UI_LUTT_Button_Generic_C";
const PATH_ROW_LINE: &str = "/Game/UserInterface/Options/Rows/UI_RowLine.UI_RowLine_C";
const PATH_MAT_BORDER_TEXTBG: &str = "/Game/UserInterface/Materials/M_UI_Border_TextBG.M_UI_Border_TextBG";
const PATH_MAT_UI_GLOW: &str = "/Game/UserInterface/Misc/M_UI_Glow.M_UI_Glow";
const PATH_FONT_PALLY_BOLD: &str = "/Game/UserInterface/Fonts/Pally-Bold_Font.Pally-Bold_Font";
const PATH_FONT_PALLY_MEDIUM: &str = "/Game/UserInterface/Fonts/Pally-Medium_Font.Pally-Medium_Font";

// Cozy Night-Sky Constellation UI colors in UE5 LINEAR FLinearColor space (IEC 61966-2-1 sRGB -> linear).
// sRGB #3B2B23 (espresso ink on bright active pastel/mint/amber pills & native pause buttons) -> linear
const COLOR_TEXT_ESPRESSO: FLinearColor = FLinearColor { r: 0.0437, g: 0.0242, b: 0.0168, a: 1.0 };
// sRGB #B8CAE4 (soothing moonlight blue-silver secondary headers & hints on night sky) -> linear
const COLOR_TEXT_SUBTITLE: FLinearColor = FLinearColor { r: 0.480, g: 0.591, b: 0.776, a: 1.0 };
// sRGB #FFF8E7 (warm cream text on coral action buttons) -> linear
const COLOR_TEXT_CREAM: FLinearColor = FLinearColor { r: 1.0, g: 0.941, b: 0.800, a: 1.0 };
// sRGB #1A253A @ 82% translucent midnight-glass panel surface (status banner, options card, inspector)
const COLOR_TWILIGHT_CARD: FLinearColor = FLinearColor { r: 0.0108, g: 0.0194, b: 0.0423, a: 0.82 };
// sRGB #1A253A @ 82% twilight midnight-glass callout card
const COLOR_CALLOUT_BG: FLinearColor = COLOR_TWILIGHT_CARD;
// sRGB #FFD67A warm fairy-light gold headers, active borders & idle status ink (>11:1 on night sky)
const COLOR_TEXT_WARM_GOLD: FLinearColor = FLinearColor { r: 1.0, g: 0.672, b: 0.195, a: 1.0 };
// sRGB #FFF6E5 luminous warm starlight-cream primary text on midnight-glass panels/rows/pills (>13:1)
const COLOR_TEXT_STARLIGHT: FLinearColor = FLinearColor { r: 1.0, g: 0.922, b: 0.784, a: 1.0 };
// sRGB #4D3D22 @ 90% warm golden fairy-light twilight row highlight when linked diagram bulb is hovered
const COLOR_ROW_HIGHLIGHT: FLinearColor = FLinearColor { r: 0.0742, g: 0.0467, b: 0.0168, a: 0.90 };
// Warm starlight-white twinkle burst for live physical key/mouse/gamepad mirror
const COLOR_INPUT_BURST_WHITE: [f32; 4] = [1.0, 0.94, 0.78, 1.0];
// Alternating translucent midnight-glass action row cards (#1A253A / #23324D @ 78%)
const COLOR_ROW_EVEN: FLinearColor = FLinearColor { r: 0.0108, g: 0.0194, b: 0.0423, a: 0.78 };
const COLOR_ROW_ODD: FLinearColor = FLinearColor { r: 0.0176, g: 0.0319, b: 0.0742, a: 0.78 };
// Translucent midnight-glass pills (#23324D inactive, #2D4568 active sapphire, #344A6E gamepad slate)
const COLOR_PILL_INACTIVE: FLinearColor = FLinearColor { r: 0.0176, g: 0.0319, b: 0.0742, a: 0.86 };
const COLOR_PILL_ACTIVE_DARK: FLinearColor = FLinearColor { r: 0.0262, g: 0.0595, b: 0.1384, a: 0.95 };
const COLOR_GAMEPAD_PILL: FLinearColor = FLinearColor { r: 0.0343, g: 0.0685, b: 0.1559, a: 0.90 };
// Delicate warm-gold hairline divider & glass-panel accent (#FFD67A @ 28%)
const COLOR_DIVIDER: FLinearColor = FLinearColor { r: 1.0, g: 0.672, b: 0.195, a: 0.28 };
// Deep winter-night outer scrim framing the rounded starry modal backdrop (full 1.0 opacity
// masks stock W_MainMenu corner badges behind the rounded outer corners).
const COLOR_SCRIM: FLinearColor = FLinearColor { r: 0.0035, g: 0.0060, b: 0.0135, a: 1.0 };

const SFX_HOVER: &str = "/Game/WwiseAudio/Events/Default_Work_Unit/Play_Hover_TinySnow01.Play_Hover_TinySnow01";
const SFX_CLICK: &str = "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_Bubble01.Play_UI_Bubble01";
const SFX_POP: &str = "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_Pop_Tiny.Play_UI_Pop_Tiny";
const SFX_OPEN: &str = "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_WhooshLight01.Play_UI_WhooshLight01";
const SFX_CLOSE: &str = "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_WhooshLight02.Play_UI_WhooshLight02";
const SFX_TAB: &str = "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_PageFlip1.Play_UI_PageFlip1";
const SFX_TRASH: &str = "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_SnapTrash.Play_UI_SnapTrash";

/// Duration (seconds) holding Esc or Menu cancels key capture instead of binding it.
pub const CANCEL_CAPTURE_HOLD_SECS: f32 = 0.60;
/// Duration (seconds) for the sparkling Mint bind-success bloom burst (1.35x -> 1.0x over 0.45s).
pub const SUCCESS_FLASH_DURATION_SECS: f32 = 0.45;
/// Duration (seconds) for live physical key/mouse/gamepad input mirror twinkle burst (1.25x -> 1.0x).
pub const INPUT_MIRROR_BURST_SECS: f32 = 0.18;

/// Complete categorized action catalog mirrored across LUTT's 4 `UInputMappingContext`s.
#[derive(Debug, Clone, Copy)]
pub struct ActionRowDef {
    pub id: &'static str,
    pub display_name: &'static str,
    pub category: ActionCategory,
    pub imc: ImcContext,
    pub action: &'static str,
    pub kbm_slot: Option<&'static str>,
    pub gamepad_slot: Option<&'static str>,
    pub badge_kind: Option<&'static str>,
}

pub const ACTION_CATALOG: &[ActionRowDef] = &[
    // Movement (#6EC6FF)
    ActionRowDef { id: "move_up", display_name: "Move Forward", category: ActionCategory::Movement, imc: ImcContext::HolidayDefault, action: "IA_Move_H", kbm_slot: Some("kbm_up"), gamepad_slot: None, badge_kind: None },
    ActionRowDef { id: "move_down", display_name: "Move Backward", category: ActionCategory::Movement, imc: ImcContext::HolidayDefault, action: "IA_Move_H", kbm_slot: Some("kbm_down"), gamepad_slot: None, badge_kind: None },
    ActionRowDef { id: "move_left", display_name: "Move Left", category: ActionCategory::Movement, imc: ImcContext::HolidayDefault, action: "IA_Move_H", kbm_slot: Some("kbm_left"), gamepad_slot: None, badge_kind: None },
    ActionRowDef { id: "move_right", display_name: "Move Right", category: ActionCategory::Movement, imc: ImcContext::HolidayDefault, action: "IA_Move_H", kbm_slot: Some("kbm_right"), gamepad_slot: None, badge_kind: None },
    ActionRowDef { id: "jump", display_name: "Jump", category: ActionCategory::Movement, imc: ImcContext::HolidayDefault, action: "IA_Jump_H", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "sprint", display_name: "Run / Sprint", category: ActionCategory::Movement, imc: ImcContext::HolidayDefault, action: "IA_Run", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: Some("sprint") },
    ActionRowDef { id: "bike", display_name: "Bike Mode", category: ActionCategory::Movement, imc: ImcContext::HolidayDefault, action: "IA_ToggleBikeMode", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    // Decorating (#FFD166)
    ActionRowDef { id: "throw", display_name: "Throw / Adjust", category: ActionCategory::Decorating, imc: ImcContext::HolidayDefault, action: "IA_ThrowDecoration", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: Some("throw") },
    ActionRowDef { id: "cut", display_name: "Cut / Scissors", category: ActionCategory::Decorating, imc: ImcContext::HolidayDefault, action: "IA_Cut", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "undo", display_name: "Undo Decoration", category: ActionCategory::Decorating, imc: ImcContext::HolidayDefault, action: "IA_Undo", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "tab_fwd", display_name: "Next Category", category: ActionCategory::Decorating, imc: ImcContext::HolidayDefault, action: "IA_TabForward", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "tab_back", display_name: "Previous Category", category: ActionCategory::Decorating, imc: ImcContext::HolidayDefault, action: "IA_TabBackward", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "dec_panel", display_name: "Decoration Panel", category: ActionCategory::Decorating, imc: ImcContext::HolidayDefault, action: "IA_CloseDecPanel", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "hang_orient", display_name: "Flip Hanging Decor", category: ActionCategory::Decorating, imc: ImcContext::DecorationUserAdjustment, action: "IA_UA_AdjustHangingMeshOrientation", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    // Camera & View (#7CE8B5)
    ActionRowDef { id: "aim", display_name: "Aim / Zoom", category: ActionCategory::CameraView, imc: ImcContext::HolidayDefault, action: "IA_ToggleAimMode", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: Some("aim") },
    ActionRowDef { id: "switch_view", display_name: "Switch Camera View", category: ActionCategory::CameraView, imc: ImcContext::HolidayDefault, action: "IA_SwitchView", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "photo_mode", display_name: "Photo Mode", category: ActionCategory::CameraView, imc: ImcContext::HolidayDefault, action: "IA_TogglePhotoMode", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "pm_ascend", display_name: "Photo Ascend", category: ActionCategory::CameraView, imc: ImcContext::PhotoMode, action: "IA_PM_Ascend", kbm_slot: Some("kbm_pos"), gamepad_slot: Some("gamepad_pos"), badge_kind: None },
    ActionRowDef { id: "pm_descend", display_name: "Photo Descend", category: ActionCategory::CameraView, imc: ImcContext::PhotoMode, action: "IA_PM_Ascend", kbm_slot: Some("kbm_neg"), gamepad_slot: Some("gamepad_neg"), badge_kind: None },
    ActionRowDef { id: "pm_zoom_in", display_name: "Photo Zoom In", category: ActionCategory::CameraView, imc: ImcContext::PhotoMode, action: "IA_PM_Zoom", kbm_slot: Some("kbm_pos"), gamepad_slot: None, badge_kind: None },
    ActionRowDef { id: "pm_zoom_out", display_name: "Photo Zoom Out", category: ActionCategory::CameraView, imc: ImcContext::PhotoMode, action: "IA_PM_Zoom", kbm_slot: Some("kbm_neg"), gamepad_slot: None, badge_kind: None },
    ActionRowDef { id: "pm_focus", display_name: "Photo Focus", category: ActionCategory::CameraView, imc: ImcContext::PhotoMode, action: "IA_PM_Focus", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "pm_capture", display_name: "Photo Capture", category: ActionCategory::CameraView, imc: ImcContext::PhotoMode, action: "IA_PM_Capture", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "pm_gallery", display_name: "Photo Gallery", category: ActionCategory::CameraView, imc: ImcContext::PhotoMode, action: "IA_PM_OpenGallery", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    // World & Tools (#FF8C7A)
    ActionRowDef { id: "interact", display_name: "Interact", category: ActionCategory::WorldTools, imc: ImcContext::HolidayDefault, action: "IA_Interact", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "map", display_name: "Open Map", category: ActionCategory::WorldTools, imc: ImcContext::HolidayDefault, action: "IA_OpenMap", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "tips", display_name: "Tips / Help", category: ActionCategory::WorldTools, imc: ImcContext::HolidayDefault, action: "IA_OpenHelpMenu", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: Some("tips") },
    // Menus & UI (#C9A7FF)
    ActionRowDef { id: "pause", display_name: "Pause Menu", category: ActionCategory::MenusUi, imc: ImcContext::HolidayDefault, action: "IA_Pause", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "ui_confirm", display_name: "Menu Confirm", category: ActionCategory::MenusUi, imc: ImcContext::UserInterface, action: "IA_UI_Confirm", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "ui_cancel", display_name: "Cancel / Back", category: ActionCategory::MenusUi, imc: ImcContext::UserInterface, action: "IA_UI_Cancel", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "ui_unpause", display_name: "Menu Unpause", category: ActionCategory::MenusUi, imc: ImcContext::UserInterface, action: "IA_UI_Unpause", kbm_slot: None, gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "ui_tab_l", display_name: "Menu Tab Left", category: ActionCategory::MenusUi, imc: ImcContext::UserInterface, action: "IA_UI_TabLeft", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
    ActionRowDef { id: "ui_tab_r", display_name: "Menu Tab Right", category: ActionCategory::MenusUi, imc: ImcContext::UserInterface, action: "IA_UI_TabRight", kbm_slot: Some("kbm"), gamepad_slot: Some("gamepad"), badge_kind: None },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagramHighlightMode {
    Idle,
    Hover,
    Listening,
    Success,
    Conflict,
}

impl DiagramHighlightMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Hover => "hover",
            Self::Listening => "listening",
            Self::Success => "success",
            Self::Conflict => "conflict",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureState {
    Inactive,
    Listening {
        target_slot: ActionSlot,
        action_label: String,
        cancel_hold_secs: f32,
        elapsed_secs: f32,
    },
    PendingConflict {
        target_slot: ActionSlot,
        new_key: String,
        conflicts: Vec<ActionSlot>,
    },
    PendingResetConfirm,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HotspotGlowOutput {
    pub ue_key: &'static str,
    pub display_label: &'static str,
    pub color_rgba: [f32; 4],
    pub opacity: f32,
    pub scale: f32,
    pub state_tag: &'static str,
    pub bound_actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModWidgetRole {
    PauseControlsButton,
    ControlsTabOpenModalButton,
    ControlsTabOptionRow(String),
    ModalCategoryTab(ActionCategory),
    ModalPlatformPill(PromptPlatform),
    ModalNintendoSwapToggle,
    ModalInvertToggle(&'static str),
    ModalAccessibilityToggle(&'static str),
    ModalActionBindButton { row_index: usize, device: DeviceSlot },
    ModalDiagramHotspot(String),
    ModalSwapConfirmYes,
    ModalSwapConfirmNo,
    ModalResetCategoryButton,
    ModalResetDefaultsButton,
    ModalUnbindSelectedButton,
    ModalCloseButton,
    ModalPromptGeneric,
    ModalResetConfirmYes,
    ModalResetConfirmNo,
}

#[derive(Debug, Clone)]
enum PendingUiCommand {
    OpenModal,
    CloseModal,
    RefreshVisuals,
    Action(UiAction),
}

#[derive(Debug, Clone)]
enum UiAction {
    OpenModal,
    CloseModal,
    SelectCategory(ActionCategory),
    SelectPlatform(PromptPlatform),
    ToggleNintendoSwap,
    ToggleInvert(&'static str),
    CycleAccessibility(&'static str),
    StartCaptureForRow(usize, DeviceSlot),
    ClickHotspot(String),
    ConfirmConflictSwap,
    CancelConflictSwap,
    RequestResetDefaults,
    ConfirmResetDefaults,
    CancelResetDefaults,
    ResetCurrentCategory,
    UnbindSelected,
}

/// GC-safe registry mapping live `UObject::internal_index` -> `(FWeakObjectPtr, ModWidgetRole)`.
#[derive(Default)]
struct ModUiRegistry {
    entries: HashMap<i32, (FWeakObjectPtr, ModWidgetRole)>,
    injected_pause_widgets: Vec<FWeakObjectPtr>,
    injected_controls_tabs: Vec<FWeakObjectPtr>,
}

impl ModUiRegistry {
    fn register(&mut self, weak: FWeakObjectPtr, role: ModWidgetRole) {
        if !weak.is_explicitly_null() {
            self.entries.insert(weak.object_index, (weak, role));
        }
    }

    #[allow(dead_code)]
    fn lookup_raw(&self, obj: *mut UObject) -> Option<&ModWidgetRole> {
        if obj.is_null() {
            return None;
        }
        let idx = unsafe { (*obj).internal_index };
        let (_, role) = self.entries.get(&idx)?;
        Some(role)
    }

    unsafe fn lookup_live(&self, g: &EngineGlobals, obj: *mut UObject) -> Option<&ModWidgetRole> {
        if obj.is_null() {
            return None;
        }
        let idx = (*obj).internal_index;
        let (weak, role) = self.entries.get(&idx)?;
        if ue_bridge::resolve_weak(g, *weak) == Some(obj) {
            Some(role)
        } else {
            None
        }
    }

    fn clear_reset_confirm_entries(&mut self) {
        self.entries.retain(|_, (_, role)| {
            !matches!(
                role,
                ModWidgetRole::ModalPromptGeneric
                    | ModWidgetRole::ModalResetConfirmYes
                    | ModWidgetRole::ModalResetConfirmNo
            )
        });
    }

    fn contains_index(&self, internal_index: i32) -> bool {
        self.entries.contains_key(&internal_index)
    }

    fn clear_modal_entries(&mut self) {
        self.entries.retain(|_, (_, role)| {
            matches!(
                role,
                ModWidgetRole::PauseControlsButton
                    | ModWidgetRole::ControlsTabOpenModalButton
                    | ModWidgetRole::ControlsTabOptionRow(_)
            )
        });
    }

    fn clear_diagram_hotspots(&mut self) {
        self.entries
            .retain(|_, (_, role)| !matches!(role, ModWidgetRole::ModalDiagramHotspot(_)));
    }

    fn clear_action_row_buttons(&mut self) {
        self.entries
            .retain(|_, (_, role)| !matches!(role, ModWidgetRole::ModalActionBindButton { .. }));
    }
}

#[derive(Clone)]
struct ModalButtonVisual {
    btn: FWeakObjectPtr,
    pill_bg: FWeakObjectPtr,
    label_txt: FWeakObjectPtr,
    last_label: String,
    base_col: FLinearColor,
    text_col: FLinearColor,
}

#[derive(Default)]
struct LiveModalHandles {
    modal_root: FWeakObjectPtr,
    inner_canvas: FWeakObjectPtr,
    action_rows_canvas: FWeakObjectPtr,
    rendered_category: Option<ActionCategory>,
    status_banner_border: FWeakObjectPtr,
    status_banner_text: FWeakObjectPtr,
    callout_text: FWeakObjectPtr,
    diagram_canvas: FWeakObjectPtr,
    diagram_base_image: FWeakObjectPtr,
    rendered_diagram: Option<DiagramPlatform>,
    hotspot_glows: Vec<(String, FWeakObjectPtr)>,
    category_tabs: Vec<(ActionCategory, ModalButtonVisual)>,
    platform_pills: Vec<(PromptPlatform, ModalButtonVisual)>,
    nintendo_ab_btn: Option<ModalButtonVisual>,
    invert_buttons: Vec<(&'static str, ModalButtonVisual)>,
    accessibility_buttons: Vec<(&'static str, ModalButtonVisual)>,
    swap_confirm_yes: Option<ModalButtonVisual>,
    swap_confirm_no: Option<ModalButtonVisual>,
    static_modal_buttons: Vec<ModalButtonVisual>,
    action_row_buttons: Vec<(usize, DeviceSlot, ModalButtonVisual)>,
    action_row_bgs: Vec<(usize, FWeakObjectPtr, FLinearColor)>,
    action_row_name_texts: Vec<(usize, FWeakObjectPtr, String)>,
    post_mount_refresh_ticks: u8,
    prompt_modal: FWeakObjectPtr,
    mounted_via: &'static str,
    last_banner_text: String,
    last_callout_text: String,
}

struct InjectedNativeButton {
    btn: FWeakObjectPtr,
    owner_widget: FWeakObjectPtr,
    owner_requires_viewport: bool,
    label: &'static str,
    base: FLinearColor,
    shadow: FLinearColor,
    style_cache: crate::ui::registry::ButtonStyleCache,
}

struct UiState {
    initialized: bool,
    modal_open: bool,
    active_diagram: DiagramPlatform,
    active_category: ActionCategory,
    highlight_mode: DiagramHighlightMode,
    hover_key: Option<String>,
    hover_keys: Vec<String>,
    hovered_row: Option<usize>,
    highlighted_rows: Vec<usize>,
    selected_row: Option<usize>,
    conflict_key: Option<String>,
    success_key: Option<String>,
    success_secondary_key: Option<String>,
    success_flash_remaining: f32,
    input_bursts: HashMap<String, f32>,
    mirror_prev_pressed: Vec<String>,
    mirror_sfx_cooldown: f32,
    last_mirrored_key: Option<String>,
    pulse_phase: f32,
    twinkle_ticks: u64,
    live_scale_min: f32,
    live_scale_max: f32,
    live_alpha_min: f32,
    live_alpha_max: f32,
    twinkle_distinct_scales: usize,
    row_hover_events: u64,
    diagram_hover_events: u64,
    diagram_click_remap_starts: u64,
    input_mirror_burst_count: u64,
    swap_dual_sparkle_count: u64,
    scan_cooldown_secs: f32,
    status_banner: String,
    callout_tooltip: String,
    capture_state: CaptureState,
    registry: ModUiRegistry,
    handles: LiveModalHandles,
    rooted_textures: HashMap<String, FWeakObjectPtr>,
    pending_cmds: VecDeque<PendingUiCommand>,
    pause_menu_detected: bool,
    pause_button_injections: u64,
    controls_tab_injections: u64,
    injected_native_buttons: Vec<InjectedNativeButton>,
    cancel_key_was_down: bool,
    modal_esc_was_down: bool,
    click_dedup: crate::ui::registry::ClickDeduplicator,
    last_pressed_keys: Vec<String>,
    visuals_dirty: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            initialized: false,
            modal_open: false,
            active_diagram: DiagramPlatform::KbmAnsi,
            active_category: ActionCategory::Movement,
            highlight_mode: DiagramHighlightMode::Idle,
            hover_key: None,
            hover_keys: Vec::new(),
            hovered_row: None,
            highlighted_rows: Vec::new(),
            selected_row: Some(0),
            conflict_key: None,
            success_key: None,
            success_secondary_key: None,
            success_flash_remaining: 0.0,
            input_bursts: HashMap::new(),
            mirror_prev_pressed: Vec::new(),
            mirror_sfx_cooldown: 0.0,
            last_mirrored_key: None,
            pulse_phase: 0.0,
            twinkle_ticks: 0,
            live_scale_min: 1.0,
            live_scale_max: 1.0,
            live_alpha_min: 0.0,
            live_alpha_max: 0.0,
            twinkle_distinct_scales: 0,
            row_hover_events: 0,
            diagram_hover_events: 0,
            diagram_click_remap_starts: 0,
            input_mirror_burst_count: 0,
            swap_dual_sparkle_count: 0,
            scan_cooldown_secs: 0.0,
            status_banner: "hover or click any action or button to remap".to_string(),
            callout_tooltip: "WASD / L-Stick: Movement  •  LMB / RT: Decorating".to_string(),
            capture_state: CaptureState::Inactive,
            registry: ModUiRegistry::default(),
            handles: LiveModalHandles::default(),
            rooted_textures: HashMap::new(),
            pending_cmds: VecDeque::new(),
            pause_menu_detected: false,
            pause_button_injections: 0,
            controls_tab_injections: 0,
            injected_native_buttons: Vec::new(),
            cancel_key_was_down: false,
            modal_esc_was_down: false,
            click_dedup: crate::ui::registry::ClickDeduplicator::default(),
            last_pressed_keys: Vec::new(),
            visuals_dirty: true,
        }
    }
}

static UI_GLOBALS: OnceLock<&'static EngineGlobals> = OnceLock::new();
static UI_STATE: OnceLock<Mutex<UiState>> = OnceLock::new();
static CAPTURE_ACTIVE_FLAG: AtomicBool = AtomicBool::new(false);
static REMAP_MODAL_OPEN_FLAG: AtomicBool = AtomicBool::new(false);
static MOD_ROW_INTERACTION_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Lock-free check for whether the Night-Sky Controls Remapper modal is currently open.
pub fn is_modal_open_fast() -> bool {
    REMAP_MODAL_OPEN_FLAG.load(Ordering::Acquire)
}
static SAVE_POLLUTION_SUPPRESSED: AtomicU64 = AtomicU64::new(0);
static CAPTURE_NAV_SUPPRESSED: AtomicU64 = AtomicU64::new(0);
static UI_LIVE_TICKS: AtomicU64 = AtomicU64::new(0);

type RemapClickReq = (String, std::sync::mpsc::SyncSender<Result<String, String>>);
static PENDING_REMAP_CLICKS: OnceLock<Mutex<VecDeque<RemapClickReq>>> = OnceLock::new();

fn pending_remap_clicks() -> &'static Mutex<VecDeque<RemapClickReq>> {
    PENDING_REMAP_CLICKS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn remap_role_matches_query(role: &ModWidgetRole, query: &str) -> bool {
    if let Some(rest) = query.strip_prefix("bind_row:") {
        let mut parts = rest.split(':');
        if let (Some(idx_s), Some(dev_s)) = (parts.next(), parts.next()) {
            if let Ok(idx) = idx_s.parse::<usize>() {
                let want_dev = match dev_s {
                    "kbm" | "kb" | "keyboard" => Some(DeviceSlot::Kbm),
                    "gamepad" | "gp" | "pad" => Some(DeviceSlot::Gamepad),
                    _ => None,
                };
                if let Some(d) = want_dev {
                    return matches!(
                        role,
                        ModWidgetRole::ModalActionBindButton { row_index, device }
                            if *row_index == idx && *device == d
                    );
                }
            }
        }
        return false;
    }
    if let Some(spot) = query.strip_prefix("hotspot:") {
        return matches!(role, ModWidgetRole::ModalDiagramHotspot(k) if k.eq_ignore_ascii_case(spot));
    }
    match query {
        "open_remapper" => matches!(
            role,
            ModWidgetRole::PauseControlsButton | ModWidgetRole::ControlsTabOpenModalButton
        ),
        "pause_controls" => matches!(role, ModWidgetRole::PauseControlsButton),
        "controls_tab_open" => matches!(role, ModWidgetRole::ControlsTabOpenModalButton),
        "cat_movement" => matches!(role, ModWidgetRole::ModalCategoryTab(ActionCategory::Movement)),
        "cat_decorating" => matches!(role, ModWidgetRole::ModalCategoryTab(ActionCategory::Decorating)),
        "cat_camera" => matches!(role, ModWidgetRole::ModalCategoryTab(ActionCategory::CameraView)),
        "cat_world" => matches!(role, ModWidgetRole::ModalCategoryTab(ActionCategory::WorldTools)),
        "cat_menus" => matches!(role, ModWidgetRole::ModalCategoryTab(ActionCategory::MenusUi)),
        "reset_defaults" => matches!(role, ModWidgetRole::ModalResetDefaultsButton),
        "reset_category" => matches!(role, ModWidgetRole::ModalResetCategoryButton),
        "unbind_selected" => matches!(role, ModWidgetRole::ModalUnbindSelectedButton),
        "reset_confirm_yes" => matches!(role, ModWidgetRole::ModalResetConfirmYes),
        "reset_confirm_no" => matches!(role, ModWidgetRole::ModalResetConfirmNo),
        "swap_confirm_yes" => matches!(role, ModWidgetRole::ModalSwapConfirmYes),
        "swap_confirm_no" => matches!(role, ModWidgetRole::ModalSwapConfirmNo),
        "close" => matches!(role, ModWidgetRole::ModalCloseButton),
        "nintendo_ab_toggle" => matches!(role, ModWidgetRole::ModalNintendoSwapToggle),
        "invert_mouse_y" => matches!(role, ModWidgetRole::ModalInvertToggle("mouse_y")),
        "invert_mouse_x" => matches!(role, ModWidgetRole::ModalInvertToggle("mouse_x")),
        "invert_ctrl_y" => matches!(role, ModWidgetRole::ModalInvertToggle("ctrl_y")),
        "invert_ctrl_x" => matches!(role, ModWidgetRole::ModalInvertToggle("ctrl_x")),
        "invert_stick_25d" => matches!(role, ModWidgetRole::ModalInvertToggle("stick_25d")),
        "acc_sprint" => matches!(role, ModWidgetRole::ModalAccessibilityToggle("sprint")),
        "acc_aim" => matches!(role, ModWidgetRole::ModalAccessibilityToggle("aim")),
        "acc_tips" => matches!(role, ModWidgetRole::ModalAccessibilityToggle("tips")),
        "acc_skip" => matches!(role, ModWidgetRole::ModalAccessibilityToggle("skip")),
        "acc_throw" => matches!(role, ModWidgetRole::ModalAccessibilityToggle("throw")),
        "acc_auto_swap" => matches!(role, ModWidgetRole::ModalAccessibilityToggle("auto_swap")),
        "platform_auto" => matches!(role, ModWidgetRole::ModalPlatformPill(PromptPlatform::Auto)),
        "platform_kbm" => matches!(role, ModWidgetRole::ModalPlatformPill(PromptPlatform::Kbm)),
        "platform_xbox" => matches!(role, ModWidgetRole::ModalPlatformPill(PromptPlatform::Xbox)),
        "platform_ps" => matches!(role, ModWidgetRole::ModalPlatformPill(PromptPlatform::PlayStation)),
        "platform_switch" => matches!(role, ModWidgetRole::ModalPlatformPill(PromptPlatform::Nintendo)),
        _ => false,
    }
}
static UI_CMD_GEN: AtomicU64 = AtomicU64::new(0);
static UI_APPLIED_GEN: AtomicU64 = AtomicU64::new(0);

fn wait_for_ui_cmd_barrier(target_gen: u64) {
    if UI_LIVE_TICKS.load(Ordering::Acquire) == 0 {
        return;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(150);
    while UI_APPLIED_GEN.load(Ordering::Acquire) < target_gen
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
}

fn ui_lock() -> &'static Mutex<UiState> {
    UI_STATE.get_or_init(|| Mutex::new(UiState::default()))
}

// ---------------------------------------------------------------------------
// Parsing, Formatting & 60 FPS Glowing Hardware Diagram Computation
// ---------------------------------------------------------------------------

pub fn parse_diagram_platform(raw: &str) -> Option<DiagramPlatform> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "kbm" | "kbm_ansi" | "keyboard" | "pc" | "mouse" => Some(DiagramPlatform::KbmAnsi),
        "xbox" | "xbox_series" | "xb" | "generic" => Some(DiagramPlatform::XboxSeries),
        "ps" | "ps5" | "ps5_dualsense" | "playstation" | "dualsense" | "ds4" => {
            Some(DiagramPlatform::Ps5DualSense)
        }
        "switch" | "switch_pro" | "nintendo" | "ns" => Some(DiagramPlatform::SwitchPro),
        _ => None,
    }
}

pub const fn diagram_platform_str(p: DiagramPlatform) -> &'static str {
    match p {
        DiagramPlatform::KbmAnsi => "kbm_ansi",
        DiagramPlatform::XboxSeries => "xbox_series",
        DiagramPlatform::Ps5DualSense => "ps5_dualsense",
        DiagramPlatform::SwitchPro => "switch_pro",
    }
}

pub const fn prompt_platform_to_diagram(p: PromptPlatform) -> DiagramPlatform {
    match p {
        PromptPlatform::Auto | PromptPlatform::Kbm => DiagramPlatform::KbmAnsi,
        PromptPlatform::Xbox => DiagramPlatform::XboxSeries,
        PromptPlatform::PlayStation => DiagramPlatform::Ps5DualSense,
        PromptPlatform::Nintendo => DiagramPlatform::SwitchPro,
    }
}

pub fn parse_action_category(raw: &str) -> Option<ActionCategory> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "movement" | "move" | "gameplay" => Some(ActionCategory::Movement),
        "decorating" | "decorate" | "dec" => Some(ActionCategory::Decorating),
        "cameraview" | "camera_view" | "camera" | "photo" | "camera & view" => {
            Some(ActionCategory::CameraView)
        }
        "worldtools" | "world_tools" | "world" | "tools" | "world & tools" => {
            Some(ActionCategory::WorldTools)
        }
        "menusui" | "menus_ui" | "menus" | "ui" | "menus & ui" => Some(ActionCategory::MenusUi),
        _ => None,
    }
}

pub fn parse_highlight_mode(raw: &str) -> Option<DiagramHighlightMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "idle" => Some(DiagramHighlightMode::Idle),
        "hover" | "focus" | "selected" => Some(DiagramHighlightMode::Hover),
        "listening" | "listen" | "capture" | "amber" => Some(DiagramHighlightMode::Listening),
        "success" | "bound" | "mint" => Some(DiagramHighlightMode::Success),
        "conflict" | "swap" | "coral" => Some(DiagramHighlightMode::Conflict),
        _ => None,
    }
}

pub fn format_accessibility_badge(kind: Option<&str>, cfg: &ControlsConfig) -> &'static str {
    match kind {
        Some("sprint") => match cfg.accessibility.sprint_mode {
            SprintMode::Hold => "[HOLD]",
            SprintMode::Toggle => "[TOGGLE]",
            SprintMode::ToggleAutoStop => "[TOGGLE+AUTO]",
        },
        Some("aim") => match cfg.accessibility.aim_mode {
            HoldToggleMode::Hold => "[HOLD]",
            HoldToggleMode::Toggle => "[TOGGLE]",
        },
        Some("tips") => match cfg.accessibility.tips_mode {
            HoldToggleMode::Hold => "[HOLD]",
            HoldToggleMode::Toggle => "[TOGGLE]",
        },
        Some("throw") => {
            if cfg.accessibility.throw_adjust_toggle {
                "[TOGGLE]"
            } else {
                "[HOLD]"
            }
        }
        Some("skip") => match cfg.accessibility.cutscene_skip_mode {
            CutsceneSkipInputMode::Hold => "[HOLD]",
            CutsceneSkipInputMode::SinglePress => "[SINGLE]",
        },
        _ => "",
    }
}

fn key_matches_hotspot(bound_key: &str, hotspot_key: &str) -> bool {
    if bound_key == hotspot_key {
        return true;
    }
    matches!(
        (bound_key, hotspot_key),
        ("Gamepad_LeftTriggerAxis", "Gamepad_LeftTrigger")
            | ("Gamepad_LeftTrigger", "Gamepad_LeftTriggerAxis")
            | ("Gamepad_RightTriggerAxis", "Gamepad_RightTrigger")
            | ("Gamepad_RightTrigger", "Gamepad_RightTriggerAxis")
            | ("Gamepad_Left2D", "Gamepad_LeftThumbstick")
            | ("Gamepad_Right2D", "Gamepad_RightThumbstick")
            | ("Minus", "Hyphen")
            | ("Hyphen", "Minus")
    )
}

fn canonical_hotspot_key_for_platform(platform: DiagramPlatform, raw_key: &str) -> Option<&'static str> {
    lutt_assets::diagram(platform)
        .hotspots
        .iter()
        .find(|h| key_matches_hotspot(raw_key, h.ue_key))
        .map(|h| h.ue_key)
}

fn effective_bound_key(
    solver: &InputConflictSolver,
    slot: &ActionSlot,
    nintendo_ab_swap: bool,
) -> Option<String> {
    if nintendo_ab_swap
        && slot.device == DeviceSlot::Gamepad
        && slot.imc == ImcContext::UserInterface
        && matches!(slot.action.as_str(), "IA_UI_Confirm" | "IA_UI_Cancel")
    {
        let (eff_confirm, eff_cancel) =
            crate::input::config::effective_ui_confirm_cancel_gamepad(solver, true);
        return if slot.action == "IA_UI_Confirm" { eff_confirm } else { eff_cancel };
    }
    solver.get(slot).map(str::to_string)
}

fn format_action_slot_badge(
    solver: &InputConflictSolver,
    slot: &ActionSlot,
    active_diagram: DiagramPlatform,
    nintendo_ab_swap: bool,
) -> String {
    let eff = effective_bound_key(solver, slot, nintendo_ab_swap);
    let raw = eff.as_deref().unwrap_or("Unbound");
    let plat = match slot.device {
        DeviceSlot::Kbm => DiagramPlatform::KbmAnsi,
        DeviceSlot::Gamepad => active_diagram,
    };
    format_key_badge(raw, plat)
}

fn find_actions_for_key(
    solver: &InputConflictSolver,
    platform: DiagramPlatform,
    ue_key: &str,
) -> (Option<ActionCategory>, Vec<String>) {
    find_actions_for_key_with_swap(
        solver,
        platform,
        ue_key,
        crate::input::get_config_snapshot().prompts.nintendo_ab_swap,
    )
}

fn find_actions_for_key_with_swap(
    solver: &InputConflictSolver,
    platform: DiagramPlatform,
    ue_key: &str,
    nintendo_ab_swap: bool,
) -> (Option<ActionCategory>, Vec<String>) {
    let want_dev = if platform == DiagramPlatform::KbmAnsi {
        DeviceSlot::Kbm
    } else {
        DeviceSlot::Gamepad
    };
    let mut primary_cat: Option<ActionCategory> = None;
    let mut names = Vec::new();
    for def in ACTION_CATALOG {
        let slot_id = match want_dev {
            DeviceSlot::Kbm => def.kbm_slot,
            DeviceSlot::Gamepad => def.gamepad_slot,
        };
        let Some(sid) = slot_id else {
            continue;
        };
        let slot = ActionSlot::new(def.imc, def.action, sid, want_dev);
        if effective_bound_key(solver, &slot, nintendo_ab_swap)
            .as_deref()
            .is_some_and(|bound| key_matches_hotspot(bound, ue_key))
        {
            if primary_cat.is_none() {
                primary_cat = Some(def.category);
            }
            names.push(format!("{} ({})", def.display_name, def.category.label()));
        }
    }
    (primary_cat, names)
}

pub fn find_action_row_indices_for_key(
    solver: &InputConflictSolver,
    platform: DiagramPlatform,
    ue_key: &str,
) -> Vec<usize> {
    let nintendo_ab_swap = crate::input::get_config_snapshot().prompts.nintendo_ab_swap;
    let want_dev = if platform == DiagramPlatform::KbmAnsi {
        DeviceSlot::Kbm
    } else {
        DeviceSlot::Gamepad
    };
    let mut rows = Vec::new();
    for (idx, def) in ACTION_CATALOG.iter().enumerate() {
        let slot_id = match want_dev {
            DeviceSlot::Kbm => def.kbm_slot,
            DeviceSlot::Gamepad => def.gamepad_slot,
        };
        let Some(sid) = slot_id else {
            continue;
        };
        let slot = ActionSlot::new(def.imc, def.action, sid, want_dev);
        if effective_bound_key(solver, &slot, nintendo_ab_swap)
            .as_deref()
            .is_some_and(|bound| key_matches_hotspot(bound, ue_key))
        {
            rows.push(idx);
        }
    }
    rows
}

fn find_bound_keys_for_row(
    solver: &InputConflictSolver,
    platform: DiagramPlatform,
    row_idx: usize,
) -> Vec<String> {
    let Some(def) = ACTION_CATALOG.get(row_idx) else {
        return Vec::new();
    };
    let nintendo_ab_swap = crate::input::get_config_snapshot().prompts.nintendo_ab_swap;
    let want_dev = if platform == DiagramPlatform::KbmAnsi {
        DeviceSlot::Kbm
    } else {
        DeviceSlot::Gamepad
    };
    let mut keys = Vec::new();
    let slot_id = match want_dev {
        DeviceSlot::Kbm => def.kbm_slot,
        DeviceSlot::Gamepad => def.gamepad_slot,
    };
    if let Some(sid) = slot_id {
        let slot = ActionSlot::new(def.imc, def.action, sid, want_dev);
        if let Some(bound) = effective_bound_key(solver, &slot, nintendo_ab_swap) {
            if let Some(canon) = canonical_hotspot_key_for_platform(platform, &bound) {
                keys.push(canon.to_string());
            } else {
                keys.push(bound);
            }
        }
    }
    keys
}

/// Deterministic per-bulb twinkle phase offset so adjacent fairy lights shimmer organically out of phase.
fn bulb_twinkle_phase_offset(ue_key: &str, index: usize) -> f32 {
    let mut h: u32 = 2166136261;
    for b in ue_key.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16777619);
    }
    (index as f32) * 1.173 + ((h % 360) as f32) * 0.01745329
}

/// Full 60 FPS Christmas-light constellation glow evaluator supporting staggered per-bulb twinkle,
/// bidirectional hover, live physical input-mirror bursts (1.25x -> 1.0x / 0.18s), golden-amber
/// breathing Listening (0.96..1.16), sparkling mint bloom (1.35x -> 1.0x / 0.45s, dual on swap),
/// and coral double-pulse Conflict.
#[allow(clippy::too_many_arguments)]
pub fn compute_hotspot_glows_animated(
    platform: DiagramPlatform,
    solver: &InputConflictSolver,
    mode: DiagramHighlightMode,
    hover_key: Option<&str>,
    hover_keys: &[String],
    conflict_key: Option<&str>,
    success_key: Option<&str>,
    success_secondary_key: Option<&str>,
    success_flash_remaining: f32,
    input_bursts: &HashMap<String, f32>,
    pulse_phase: f32,
) -> Vec<HotspotGlowOutput> {
    let asset = lutt_assets::diagram(platform);
    let mut out = Vec::with_capacity(asset.hotspots.len());
    for (idx, spot) in asset.hotspots.iter().enumerate() {
        let (bound_cat, bound_actions) = find_actions_for_key(solver, platform, spot.ue_key);
        let offset = bulb_twinkle_phase_offset(spot.ue_key, idx);
        let is_hover = hover_key.is_some_and(|k| key_matches_hotspot(k, spot.ue_key))
            || hover_keys.iter().any(|k| key_matches_hotspot(k, spot.ue_key));
        let is_conflict = conflict_key.is_some_and(|k| key_matches_hotspot(k, spot.ue_key));
        let is_success = success_flash_remaining > 0.0
            && (success_key.is_some_and(|k| key_matches_hotspot(k, spot.ue_key))
                || success_secondary_key.is_some_and(|k| key_matches_hotspot(k, spot.ue_key)));
        let burst_rem = input_bursts
            .iter()
            .find(|(k, v)| **v > 0.0 && key_matches_hotspot(k, spot.ue_key))
            .map(|(_, v)| *v)
            .unwrap_or(0.0);

        let (color_rgba, opacity, scale, state_tag) = if burst_rem > 0.0 {
            let t = (burst_rem / INPUT_MIRROR_BURST_SECS).clamp(0.0, 1.0);
            (
                COLOR_INPUT_BURST_WHITE,
                0.45 + 0.55 * t,
                1.0 + 0.25 * t,
                "input_mirror",
            )
        } else if mode == DiagramHighlightMode::Conflict && (is_conflict || is_hover) {
            // Distinct coral double-pulse heartbeat on colliding bulb(s)
            let cyc = (pulse_phase * 2.2).rem_euclid(1.0);
            let beat1 = (-((cyc - 0.16) / 0.075).powi(2)).exp();
            let beat2 = (-((cyc - 0.38) / 0.075).powi(2)).exp();
            let dbl = (beat1 + 0.85 * beat2).clamp(0.0, 1.0);
            (
                COLOR_CONFLICT_CORAL,
                0.72 + 0.28 * dbl,
                1.00 + 0.20 * dbl,
                "conflict",
            )
        } else if mode == DiagramHighlightMode::Listening && is_hover {
            // Unmistakable warm golden-amber breathing pulse (scale 0.96..=1.16, strong amber floor)
            let breath = 0.5 + 0.5 * (pulse_phase * 5.2).sin();
            (
                COLOR_LISTEN_AMBER,
                0.86 + 0.14 * breath,
                0.96 + 0.20 * breath,
                "listening",
            )
        } else if (mode == DiagramHighlightMode::Success && is_hover) || is_success {
            // Sparkling mint bloom burst (1.35x -> 1.0x over 0.45s)
            let t = if success_flash_remaining > 0.0 {
                (success_flash_remaining / SUCCESS_FLASH_DURATION_SECS).clamp(0.0, 1.0)
            } else {
                0.95
            };
            let ease = t * (2.0 - t);
            let sparkle = 0.92 + 0.08 * (pulse_phase * 18.0 + offset).sin();
            (
                COLOR_SUCCESS_MINT,
                (0.95 * ease * sparkle).clamp(0.20, 1.0),
                1.00 + 0.35 * ease,
                "success",
            )
        } else if is_hover {
            let col = bound_cat
                .map(ActionCategory::linear_rgba)
                .unwrap_or(COLOR_LISTEN_AMBER);
            let shimmer = 0.5 + 0.5 * (pulse_phase * 5.5 + offset).sin();
            (col, 0.88 + 0.10 * shimmer, 1.06 + 0.08 * shimmer, "hover")
        } else if let Some(cat) = bound_cat {
            // Per-bulb staggered Christmas fairy-light twinkle (scale 0.97..=1.05, alpha 0.14..=0.30)
            let w1 = (pulse_phase * 2.4 + offset).sin();
            let w2 = (pulse_phase * 3.9 + offset * 1.618).cos();
            let tw = (0.5 + 0.38 * w1 + 0.12 * w2).clamp(0.0, 1.0);
            (
                cat.linear_rgba(),
                0.30 + 0.10 * tw,
                0.97 + 0.08 * tw,
                "idle_bound",
            )
        } else {
            ([0.0, 0.0, 0.0, 0.0], 0.0, 1.0, "unbound")
        };

        out.push(HotspotGlowOutput {
            ue_key: spot.ue_key,
            display_label: spot.display_label,
            color_rgba,
            opacity: opacity.clamp(0.0, 1.0),
            scale,
            state_tag,
            bound_actions,
        });
    }
    out
}

/// Pure 60 fps glow state evaluator for all hotspots on `platform`.
pub fn compute_hotspot_glows(
    platform: DiagramPlatform,
    solver: &InputConflictSolver,
    mode: DiagramHighlightMode,
    hover_key: Option<&str>,
    conflict_key: Option<&str>,
    success_key: Option<&str>,
    success_flash_remaining: f32,
    pulse_phase: f32,
) -> Vec<HotspotGlowOutput> {
    let empty_bursts = HashMap::new();
    compute_hotspot_glows_animated(
        platform,
        solver,
        mode,
        hover_key,
        &[],
        conflict_key,
        success_key,
        None,
        success_flash_remaining,
        &empty_bursts,
        pulse_phase,
    )
}

/// Maps logical `compute_hotspot_glows` opacity into cozy winter-night Christmas fairy-light
/// visual overlay alphas on the `#141C2B` constellation sky:
/// - `idle_bound`: gentle staggered shimmer `0.14..=0.30`
/// - `hover`: luminous warm bulb halo `~0.49..0.56`
/// - `input_mirror`: crisp warm-white live physical press twinkle burst `~0.32..0.72`
/// - `listening`: warm golden-amber breathing pulse `~0.39..0.55`
/// - `success`: sparkling mint bloom `~0.12..0.58`
/// - `conflict`: clear coral double-pulse `~0.42..0.58`
pub fn soft_glow_visual_alpha(state_tag: &str, logical_opacity: f32) -> f32 {
    match state_tag {
        "idle_bound" => {
            if logical_opacity <= 0.0 {
                0.0
            } else {
                let t = ((logical_opacity - 0.30) / 0.10).clamp(0.0, 1.0);
                (0.14 + t * 0.16).clamp(0.14, 0.30)
            }
        }
        "hover" => (logical_opacity * 0.56).clamp(0.0, 0.56),
        "input_mirror" => (logical_opacity * 0.72).clamp(0.0, 0.72),
        "listening" => (logical_opacity * 0.55).clamp(0.0, 0.56),
        "success" => (logical_opacity * 0.58).clamp(0.0, 0.60),
        "conflict" => (logical_opacity * 0.58).clamp(0.0, 0.60),
        _ => 0.0,
    }
}

pub fn format_callout_tooltip(
    platform: DiagramPlatform,
    solver: &InputConflictSolver,
    key: Option<&str>,
) -> String {
    let Some(k) = key else {
        return "Hover any action row or diagram button to inspect bindings".to_string();
    };
    let label = lutt_assets::diagram(platform)
        .hotspots
        .iter()
        .find(|h| h.ue_key == k)
        .map(|h| h.display_label)
        .unwrap_or(k);
    let (_, actions) = find_actions_for_key(solver, platform, k);
    if actions.is_empty() {
        format!("[{label}]  Unbound  (click to assign)")
    } else {
        format!("[{label}]  {}", actions.join("  |  "))
    }
}

/// Canonical UE 5.4 KB+M `FKey` names accepted during raw input capture (excludes analog MouseX/Y/2D).
pub const KBM_CAPTURE_KEYS: &[&str] = &[
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M",
    "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
    "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine",
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    "SpaceBar", "Enter", "Escape", "Tab", "BackSpace", "Delete", "Insert",
    "Home", "End", "PageUp", "PageDown", "CapsLock",
    "LeftShift", "RightShift", "LeftControl", "RightControl", "LeftAlt", "RightAlt",
    "Up", "Down", "Left", "Right",
    "Tilde", "Minus", "Equals", "LeftBracket", "RightBracket", "Backslash",
    "Semicolon", "Apostrophe", "Comma", "Period", "Slash",
    "NumLock", "Divide", "Multiply", "Subtract", "Add", "Decimal",
    "NumPadZero", "NumPadOne", "NumPadTwo", "NumPadThree", "NumPadFour",
    "NumPadFive", "NumPadSix", "NumPadSeven", "NumPadEight", "NumPadNine",
    "LeftMouseButton", "RightMouseButton", "MiddleMouseButton",
    "ThumbMouseButton", "ThumbMouseButton2", "MouseScrollUp", "MouseScrollDown",
];

/// Canonical UE 5.4 digital/trigger Gamepad `FKey` names accepted during raw input capture.
pub const GAMEPAD_CAPTURE_KEYS: &[&str] = &[
    "Gamepad_FaceButton_Bottom",
    "Gamepad_FaceButton_Right",
    "Gamepad_FaceButton_Left",
    "Gamepad_FaceButton_Top",
    "Gamepad_DPad_Up",
    "Gamepad_DPad_Down",
    "Gamepad_DPad_Left",
    "Gamepad_DPad_Right",
    "Gamepad_LeftShoulder",
    "Gamepad_RightShoulder",
    "Gamepad_LeftTrigger",
    "Gamepad_RightTrigger",
    "Gamepad_LeftThumbstick",
    "Gamepad_RightThumbstick",
    "Gamepad_Special_Left",
    "Gamepad_Special_Right",
    "Gamepad_LeftTriggerAxis",
    "Gamepad_RightTriggerAxis",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureStepOutcome {
    StillListening,
    CancelledByHold,
    CapturedKey(String),
}

/// Pure capture-mode step handling device filtering + 0.6s Escape/Menu hold-to-cancel vs quick-tap bind.
pub fn advance_capture_step(
    device: DeviceSlot,
    pressed_keys: &[String],
    prev_pressed_keys: &[String],
    cancel_hold_secs: &mut f32,
    cancel_was_down: &mut bool,
    dt: f32,
) -> CaptureStepOutcome {
    let cancel_key = match device {
        DeviceSlot::Kbm => "Escape",
        DeviceSlot::Gamepad => "Gamepad_Special_Right",
    };
    let allowed = match device {
        DeviceSlot::Kbm => KBM_CAPTURE_KEYS,
        DeviceSlot::Gamepad => GAMEPAD_CAPTURE_KEYS,
    };

    let cancel_down = pressed_keys.iter().any(|k| k == cancel_key);
    if cancel_down {
        *cancel_was_down = true;
        *cancel_hold_secs += dt.max(0.0);
        if *cancel_hold_secs >= CANCEL_CAPTURE_HOLD_SECS {
            *cancel_hold_secs = 0.0;
            *cancel_was_down = false;
            return CaptureStepOutcome::CancelledByHold;
        }
        return CaptureStepOutcome::StillListening;
    } else if *cancel_was_down {
        // Released before 0.6s threshold -> quick tap binds Escape / Menu!
        let held = *cancel_hold_secs;
        *cancel_hold_secs = 0.0;
        *cancel_was_down = false;
        if held < CANCEL_CAPTURE_HOLD_SECS {
            return CaptureStepOutcome::CapturedKey(cancel_key.to_string());
        }
    }

    for k in pressed_keys {
        if k == cancel_key {
            continue;
        }
        if !allowed.iter().any(|a| a == k) {
            continue;
        }
        if !prev_pressed_keys.iter().any(|p| p == k) {
            return CaptureStepOutcome::CapturedKey(k.clone());
        }
    }
    CaptureStepOutcome::StillListening
}

/// Pure Save-Pollution Guard decision helper (`user_0.sav` protection).
pub fn should_suppress_user_option_save(
    func_name: &str,
    obj_is_mod_widget: bool,
    mod_row_interaction_active: bool,
    setting_key_hint: Option<&str>,
) -> bool {
    let is_save_fn = func_name == "UpdateUserOptionWithNewValue"
        || func_name == "ApplyAndSaveResult"
        || func_name.ends_with("UpdateUserOptionWithNewValue");
    if !is_save_fn {
        return false;
    }
    if obj_is_mod_widget || mod_row_interaction_active {
        return true;
    }
    if let Some(hint) = setting_key_hint {
        if hint.starts_with(MOD_OPTION_ROW_PREFIX) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Safe UE 5.4.4 Dynamic Reflection & ProcessEvent UMG Bridge
// ---------------------------------------------------------------------------

mod ue_bridge {
    use core::ffi::c_void;
    use core::mem::size_of;
    use core::sync::atomic::{AtomicU32, Ordering};
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    use lutt_ue5::{
        find_function_on_class, fname_from_str, global_name_pool,
        import_buffer_as_rooted_texture2d, invoke_process_event, is_readable_range,
        resolve_property_offset, slate_visibility, static_construct_object, static_find_object,
        static_find_object_fast_safe, static_load_object, write_bool_property, EFindName,
        EngineGlobals, FKey, FLinearColor, FMemory, FName, FSlateColor, FSlateFontInfo, FText,
        FUObjectArray, FVector2D, FWeakObjectPtr, TArray, UClass, UFunction, UObject, UeFString,
    };

    static OBJECT_WEAK_CACHE: OnceLock<Mutex<HashMap<String, FWeakObjectPtr>>> = OnceLock::new();

    pub fn clear_object_cache() {
        if let Some(m) = OBJECT_WEAK_CACHE.get() {
            if let Ok(mut map) = m.lock() {
                map.clear();
            }
        }
    }

    #[inline]
    fn is_finite_color(c: FLinearColor) -> bool {
        c.r.is_finite() && c.g.is_finite() && c.b.is_finite() && c.a.is_finite()
    }

    /// GC-safe cached UObject resolver:
    /// 1. O(1) `FWeakObjectPtr` cache hit (zero UObject hash lock).
    /// 2. Two-step `StaticFindObjectFastSafe` (`Package` -> `Object`) avoiding GC assertions.
    /// 3. Cold-load fallback to `StaticFindObject` / `StaticLoadObject`, immediately cached.
    pub unsafe fn find_object_cached_safe(
        g: &EngineGlobals,
        path: &str,
        allow_load: bool,
    ) -> *mut UObject {
        let cache = OBJECT_WEAK_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(map) = cache.lock() {
            if let Some(&weak) = map.get(path) {
                if let Some(ptr) = resolve_weak(g, weak) {
                    return ptr;
                }
            }
        }

        let mut obj = core::ptr::null_mut();
        if let Some((pkg_path, obj_name)) = path.split_once('.') {
            if !obj_name.contains('.') && !obj_name.contains(':') {
                if let (Ok(pkg_fn), Ok(obj_fn)) = (
                    fname_from_str(g, pkg_path, EFindName::Find),
                    fname_from_str(g, obj_name, EFindName::Find),
                ) {
                    if !pkg_fn.is_none() && !obj_fn.is_none() {
                        let pkg = static_find_object_fast_safe(
                            g,
                            core::ptr::null_mut(),
                            core::ptr::null_mut(),
                            pkg_fn,
                            false,
                        );
                        if !pkg.is_null() {
                            obj = static_find_object_fast_safe(
                                g,
                                core::ptr::null_mut(),
                                pkg,
                                obj_fn,
                                false,
                            );
                        }
                    }
                }
            }
        }

        if obj.is_null() {
            obj = static_find_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path, false);
        }
        if obj.is_null() && allow_load {
            obj = static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path);
        }

        if !obj.is_null() {
            let weak = make_weak(g, obj);
            if !weak.is_explicitly_null() {
                if let Ok(mut map) = cache.lock() {
                    if map.len() >= 256 {
                        map.clear();
                    }
                    map.insert(path.to_string(), weak);
                }
            }
        }
        obj
    }

    /// Zero-allocation hot-path cache of watched `FName::comparison_index` IDs for `ProcessEvent`.
    pub struct FNameIdCache {
        pub update_user_option: AtomicU32,
        pub apply_and_save: AtomicU32,
        pub handle_btn_clicked: AtomicU32,
        pub bp_on_clicked: AtomicU32,
        pub bp_on_hovered: AtomicU32,
        pub bp_on_unhovered: AtomicU32,
        pub on_clicked: AtomicU32,
        pub on_hovered: AtomicU32,
        pub selection_changed: AtomicU32,
        pub prompt_answered: AtomicU32,
        pub remove_from_stack: AtomicU32,
        pub on_preview_key_down: AtomicU32,
    }

    pub static FNAME_IDS: FNameIdCache = FNameIdCache {
        update_user_option: AtomicU32::new(0),
        apply_and_save: AtomicU32::new(0),
        handle_btn_clicked: AtomicU32::new(0),
        bp_on_clicked: AtomicU32::new(0),
        bp_on_hovered: AtomicU32::new(0),
        bp_on_unhovered: AtomicU32::new(0),
        on_clicked: AtomicU32::new(0),
        on_hovered: AtomicU32::new(0),
        selection_changed: AtomicU32::new(0),
        prompt_answered: AtomicU32::new(0),
        remove_from_stack: AtomicU32::new(0),
        on_preview_key_down: AtomicU32::new(0),
    };

    pub unsafe fn refresh_fname_cache(g: &EngineGlobals) {
        let try_cache = |slot: &AtomicU32, name: &str| {
            if slot.load(Ordering::Relaxed) == 0 {
                if let Ok(fnm) = fname_from_str(g, name, EFindName::Find) {
                    if fnm.comparison_index != 0 {
                        slot.store(fnm.comparison_index, Ordering::Release);
                    }
                }
            }
        };
        try_cache(&FNAME_IDS.update_user_option, "UpdateUserOptionWithNewValue");
        try_cache(&FNAME_IDS.apply_and_save, "ApplyAndSaveResult");
        try_cache(&FNAME_IDS.handle_btn_clicked, "HandleButtonClicked");
        try_cache(&FNAME_IDS.bp_on_clicked, "BP_OnClicked");
        try_cache(&FNAME_IDS.bp_on_hovered, "BP_OnHovered");
        try_cache(&FNAME_IDS.bp_on_unhovered, "BP_OnUnhovered");
        try_cache(&FNAME_IDS.on_clicked, "OnClicked");
        try_cache(&FNAME_IDS.on_hovered, "OnHovered");
        try_cache(&FNAME_IDS.selection_changed, "SelectionChanged");
        try_cache(&FNAME_IDS.prompt_answered, "PromptAnsweredDispatcher");
        try_cache(&FNAME_IDS.remove_from_stack, "RemoveSelfWidgetFromStack");
        try_cache(&FNAME_IDS.on_preview_key_down, "OnPreviewKeyDown");
    }

    /// 16-byte aligned dynamic `UFunction` parameter block packed strictly via runtime `FProperty` offsets.
    #[repr(C, align(16))]
    pub struct DynParams {
        buf: [u8; 512],
    }

    impl DynParams {
        pub fn new() -> Self {
            Self { buf: [0u8; 512] }
        }

        pub unsafe fn write_prop<T: Copy>(
            &mut self,
            g: &EngineGlobals,
            func: *mut UFunction,
            prop_name: &str,
            value: T,
        ) -> bool {
            let Some(pool) = global_name_pool(g) else { return false };
            let Some(info) = resolve_property_offset(&(*func).base, pool, prop_name) else {
                return false;
            };
            if info.element_size > 0 {
                let cap = (info.element_size as usize).saturating_mul(info.array_dim.max(1) as usize);
                if size_of::<T>() > cap {
                    return false;
                }
            }
            if info.offset + size_of::<T>() > self.buf.len() {
                return false;
            }
            core::ptr::write_unaligned(self.buf.as_mut_ptr().add(info.offset) as *mut T, value);
            true
        }

        pub unsafe fn write_bool(
            &mut self,
            g: &EngineGlobals,
            func: *mut UFunction,
            prop_name: &str,
            value: bool,
        ) -> bool {
            let Some(pool) = global_name_pool(g) else { return false };
            let Some(info) = resolve_property_offset(&(*func).base, pool, prop_name) else {
                return false;
            };
            if info.offset + 4 > self.buf.len() {
                return false;
            }
            write_bool_property(self.buf.as_mut_ptr(), &info, value)
        }

        pub unsafe fn read_prop<T: Copy>(
            &self,
            g: &EngineGlobals,
            func: *mut UFunction,
            prop_name: &str,
        ) -> Option<T> {
            let pool = global_name_pool(g)?;
            let info = resolve_property_offset(&(*func).base, pool, prop_name)?;
            if info.element_size > 0 {
                let cap = (info.element_size as usize).saturating_mul(info.array_dim.max(1) as usize);
                if size_of::<T>() > cap {
                    return None;
                }
            }
            if info.offset + size_of::<T>() > self.buf.len() {
                return None;
            }
            Some(core::ptr::read_unaligned(self.buf.as_ptr().add(info.offset) as *const T))
        }

        pub unsafe fn call(
            &mut self,
            g: &EngineGlobals,
            target: *mut UObject,
            func: *mut UFunction,
        ) -> Result<(), String> {
            if target.is_null() || func.is_null() {
                return Err("null ProcessEvent target or func".to_string());
            }
            let psize = (*func).parms_size as usize;
            if psize > self.buf.len() {
                return Err(format!("ParmsSize {psize:#x} exceeds DynParams buffer"));
            }
            invoke_process_event(
                g,
                target as *mut c_void,
                func as *mut c_void,
                self.buf.as_mut_ptr() as *mut c_void,
            )
        }
    }

    pub unsafe fn guobject_array(g: &EngineGlobals) -> Option<&'static FUObjectArray> {
        if g.guobject_array == 0 || !is_readable_range(g.guobject_array, size_of::<FUObjectArray>()) {
            return None;
        }
        Some(&*(g.guobject_array as *const FUObjectArray))
    }

    pub unsafe fn resolve_weak(g: &EngineGlobals, weak: FWeakObjectPtr) -> Option<*mut UObject> {
        let arr = guobject_array(g)?;
        arr.resolve_weak(weak)
    }

    pub unsafe fn make_weak(g: &EngineGlobals, obj: *mut UObject) -> FWeakObjectPtr {
        if obj.is_null() {
            return FWeakObjectPtr::INVALID;
        }
        let Some(arr) = guobject_array(g) else { return FWeakObjectPtr::INVALID };
        (*obj).to_weak(arr)
    }

    pub unsafe fn get_live_gworld(g: &EngineGlobals) -> Option<*mut UObject> {
        let slot = if g.gworld != 0 { g.gworld } else { g.gworld_alt };
        if slot == 0 || !is_readable_range(slot, size_of::<usize>()) {
            return None;
        }
        let ptr = *(slot as *const *mut UObject);
        if ptr.is_null() || !is_readable_range(ptr as usize, size_of::<UObject>()) {
            return None;
        }
        Some(ptr)
    }

    pub unsafe fn find_fn_on_obj(
        g: &EngineGlobals,
        obj: *mut UObject,
        name: &str,
    ) -> Option<*mut UFunction> {
        if obj.is_null() || (*obj).class_private.is_null() {
            return None;
        }
        let pool = global_name_pool(g)?;
        find_function_on_class((*obj).class_private, pool, name)
    }

    unsafe fn is_object_property_field(
        field: *const lutt_ue5::FField,
        pool: &lutt_ue5::FNamePool,
    ) -> bool {
        if field.is_null() || (*field).class_private.is_null() {
            return false;
        }
        matches!(
            pool.resolve_name((*(*field).class_private).name).as_deref(),
            Some("ObjectProperty" | "ObjectPtrProperty")
        )
    }

    #[allow(dead_code)]
    pub unsafe fn write_first_obj_param(
        g: &EngineGlobals,
        func: *mut UFunction,
        params: &mut DynParams,
        preferred_names: &[&str],
        val: *mut UObject,
    ) -> bool {
        let Some(pool) = global_name_pool(g) else { return false };
        // First pass: preferred names that are true ObjectProperty/ObjectPtrProperty (never ClassProperty).
        let mut field = (*func).base.child_properties;
        while !field.is_null() {
            if is_object_property_field(field, pool) {
                if let Some(nm) = pool.resolve_name((*field).name_private) {
                    if preferred_names.iter().any(|&p| p == nm) {
                        let prop = field as *const lutt_ue5::FProperty;
                        let off = (*prop).offset_internal.max(0) as usize;
                        if off + size_of::<*mut UObject>() <= params.buf.len() {
                            core::ptr::write_unaligned(
                                params.buf.as_mut_ptr().add(off) as *mut *mut UObject,
                                val,
                            );
                            return true;
                        }
                    }
                }
            }
            field = (*field).next;
        }
        // Fallback: first ObjectProperty/ObjectPtrProperty parameter on `func`.
        let mut field = (*func).base.child_properties;
        while !field.is_null() {
            if is_object_property_field(field, pool) {
                let prop = field as *const lutt_ue5::FProperty;
                let off = (*prop).offset_internal.max(0) as usize;
                if off + size_of::<*mut UObject>() <= params.buf.len() {
                    core::ptr::write_unaligned(
                        params.buf.as_mut_ptr().add(off) as *mut *mut UObject,
                        val,
                    );
                    return true;
                }
            }
            field = (*field).next;
        }
        false
    }

    #[allow(dead_code)]
    pub unsafe fn has_obj_param(
        g: &EngineGlobals,
        func: *mut UFunction,
        preferred_names: &[&str],
    ) -> bool {
        let Some(pool) = global_name_pool(g) else { return false };
        let mut field = (*func).base.child_properties;
        while !field.is_null() {
            if is_object_property_field(field, pool) {
                if let Some(nm) = pool.resolve_name((*field).name_private) {
                    if preferred_names.iter().any(|&p| p == nm) {
                        return true;
                    }
                }
                return true;
            }
            field = (*field).next;
        }
        false
    }

    pub unsafe fn write_ftext_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
        text: &str,
    ) -> bool {
        if obj.is_null() || (*obj).class_private.is_null() {
            return false;
        }
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name) else {
            return false;
        };
        if (info.element_size as usize) != size_of::<FText>() {
            return false;
        }
        let Some(ftext) = make_ftext(g, text) else { return false };
        if !ftext.is_valid() {
            return false;
        }
        let addr = (obj as usize).saturating_add(info.offset);
        if !is_readable_range(addr, size_of::<FText>()) {
            return false;
        }
        core::ptr::write_unaligned(addr as *mut FText, ftext);
        true
    }

    pub unsafe fn write_linear_color_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
        col: FLinearColor,
    ) -> bool {
        if obj.is_null() || (*obj).class_private.is_null() {
            return false;
        }
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name) else {
            return false;
        };
        if (info.element_size as usize) < size_of::<FLinearColor>() {
            return false;
        }
        let addr = (obj as usize).saturating_add(info.offset);
        if !is_readable_range(addr, size_of::<FLinearColor>()) {
            return false;
        }
        core::ptr::write_unaligned(addr as *mut FLinearColor, col);
        true
    }

    pub unsafe fn ensure_widget_tree(g: &EngineGlobals, user_widget: *mut UObject) -> Option<*mut UObject> {
        if let Some(wt) = read_obj_prop(g, user_widget, "WidgetTree") {
            return Some(wt);
        }
        let wt_cls = find_or_load_class(g, "/Script/UMG.WidgetTree");
        if wt_cls.is_null() {
            return None;
        }
        let wt = static_construct_object(g, wt_cls, user_widget, FName::NONE).ok()?;
        let _ = write_obj_prop(g, user_widget, "WidgetTree", wt);
        Some(wt)
    }

    pub unsafe fn read_obj_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
    ) -> Option<*mut UObject> {
        if obj.is_null() || (*obj).class_private.is_null() {
            return None;
        }
        let pool = global_name_pool(g)?;
        let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)?;
        let ptr_addr = (obj as usize).checked_add(info.offset)?;
        if !is_readable_range(ptr_addr, size_of::<usize>()) {
            return None;
        }
        let val = *(ptr_addr as *const *mut UObject);
        if val.is_null() { None } else { Some(val) }
    }

    pub unsafe fn write_obj_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
        value: *mut UObject,
    ) -> bool {
        if obj.is_null() || (*obj).class_private.is_null() {
            return false;
        }
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name) else {
            return false;
        };
        let ptr_addr = (obj as usize).saturating_add(info.offset);
        if !is_readable_range(ptr_addr, size_of::<usize>()) {
            return false;
        }
        *(ptr_addr as *mut *mut UObject) = value;
        true
    }

    pub unsafe fn find_live_objects_by_class(
        g: &EngineGlobals,
        class_name_exact_or_suffix: &str,
    ) -> Vec<*mut UObject> {
        let exact = crate::ui::registry::ue_ui::find_live_objects_by_class(
            g,
            class_name_exact_or_suffix,
        );
        if !exact.is_empty() {
            return exact;
        }
        // Only exact class names (ending in `_C` or without `.`) are expected; avoid 42k String
        // allocs when the exact FName isn't even loaded in FNamePool.
        if !class_name_exact_or_suffix.starts_with('_') {
            return exact;
        }
        let mut found = Vec::new();
        let (Some(arr), Some(pool)) = (guobject_array(g), global_name_pool(g)) else {
            return found;
        };
        let n = arr.num_elements();
        for idx in 0..n {
            let Some(obj) = arr.get_object(idx) else { continue };
            if (*obj).is_being_destroyed()
                || !crate::ui::registry::is_live_non_template_object_flags((*obj).object_flags)
            {
                continue;
            }
            let cls = (*obj).class_private;
            if cls.is_null() {
                continue;
            }
            if let Some(cname) = pool.resolve_name((*cls).base.base.base.name_private) {
                if cname == class_name_exact_or_suffix || cname.ends_with(class_name_exact_or_suffix) {
                    found.push(obj);
                }
            }
        }
        found
    }

    pub unsafe fn get_primary_player_controller(
        g: &EngineGlobals,
        world: *mut UObject,
    ) -> Option<*mut UObject> {
        let cdo = find_object_cached_safe(g, "/Script/Engine.Default__GameplayStatics", false);
        if !cdo.is_null() {
            if let Some(func) = find_fn_on_obj(g, cdo, "GetPlayerController") {
                let mut p = DynParams::new();
                p.write_prop(g, func, "WorldContextObject", world);
                p.write_prop(g, func, "PlayerIndex", 0i32);
                if p.call(g, cdo, func).is_ok() {
                    if let Some(pc) = p.read_prop::<*mut UObject>(g, func, "ReturnValue") {
                        if !pc.is_null() {
                            return Some(pc);
                        }
                    }
                }
            }
        }
        find_live_objects_by_class(g, "PlayerController_HolidayDefault_C")
            .into_iter()
            .next()
    }

    pub unsafe fn find_or_load_class(g: &EngineGlobals, path: &str) -> *mut UClass {
        find_object_cached_safe(g, path, true) as *mut UClass
    }

    pub unsafe fn create_user_widget(
        g: &EngineGlobals,
        world: *mut UObject,
        widget_class: *mut UClass,
        pc: *mut UObject,
    ) -> Option<*mut UObject> {
        if widget_class.is_null() {
            return None;
        }
        let cdo = find_object_cached_safe(g, "/Script/UMG.Default__WidgetBlueprintLibrary", false);
        if cdo.is_null() {
            return None;
        }
        let func = find_fn_on_obj(g, cdo, "Create")?;
        let mut p = DynParams::new();
        p.write_prop(g, func, "WorldContextObject", world);
        p.write_prop(g, func, "WidgetType", widget_class);
        p.write_prop(g, func, "OwningPlayer", pc);
        p.call(g, cdo, func).ok()?;
        let out = p.read_prop::<*mut UObject>(g, func, "ReturnValue")?;
        if out.is_null() { None } else { Some(out) }
    }

    pub unsafe fn construct_widget_in_tree(
        g: &EngineGlobals,
        widget_tree: *mut UObject,
        class_path: &str,
    ) -> Option<*mut UObject> {
        let cls = find_or_load_class(g, class_path);
        if cls.is_null() || widget_tree.is_null() {
            return None;
        }
        static_construct_object(g, cls, widget_tree, FName::NONE).ok()
    }

    pub unsafe fn make_ftext(g: &EngineGlobals, text: &str) -> Option<FText> {
        let mem = FMemory::from_globals(g);
        if !mem.is_valid() {
            return None;
        }
        let cdo = find_object_cached_safe(g, "/Script/Engine.Default__KismetTextLibrary", false);
        if cdo.is_null() {
            return None;
        }
        let func = find_fn_on_obj(g, cdo, "Conv_StringToText")?;
        let ue_s = UeFString::from_str(mem, text).ok()?;
        let mut p = DynParams::new();
        let wrote = p.write_prop(g, func, "InString", *ue_s.as_raw())
            || p.write_prop(g, func, "inString", *ue_s.as_raw());
        if !wrote {
            return None;
        }
        p.call(g, cdo, func).ok()?;
        let ret = p.read_prop::<FText>(g, func, "ReturnValue")?;
        ret.is_valid().then_some(ret)
    }

    pub unsafe fn set_text_block(g: &EngineGlobals, widget: *mut UObject, text: &str) -> bool {
        let Some(ftext) = make_ftext(g, text) else { return false };
        let Some(func) = find_fn_on_obj(g, widget, "SetText") else { return false };
        let mut p = DynParams::new();
        if !p.write_prop(g, func, "InText", ftext) {
            return false;
        }
        p.call(g, widget, func).is_ok()
    }

    pub unsafe fn set_text_color(g: &EngineGlobals, widget: *mut UObject, col: FLinearColor) {
        if widget.is_null()
            || !is_readable_range(widget as usize, size_of::<UObject>())
            || !is_finite_color(col)
            || crate::sync::is_local_loading_screen()
        {
            return;
        }
        let slate_col = FSlateColor::specified(col);
        if let Some(func) = find_fn_on_obj(g, widget, "SetColorAndOpacity") {
            let mut p = DynParams::new();
            if p.write_prop(g, func, "InColorAndOpacity", slate_col) {
                let _ = p.call(g, widget, func);
                return;
            }
        }
        if !widget.is_null() && !(*widget).class_private.is_null() {
            if let Some(pool) = global_name_pool(g) {
                if let Some(info) =
                    resolve_property_offset(&(*(*widget).class_private).base, pool, "ColorAndOpacity")
                {
                    let addr = (widget as usize).saturating_add(info.offset);
                    if is_readable_range(addr, size_of::<FSlateColor>()) {
                        core::ptr::write_unaligned(addr as *mut FSlateColor, slate_col);
                    }
                }
            }
        }
    }

    pub unsafe fn set_text_justification(g: &EngineGlobals, widget: *mut UObject, justify: u8) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetJustification") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InJustification", justify);
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn set_text_autowrap(g: &EngineGlobals, widget: *mut UObject, wrap: bool) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetAutoWrapText") {
            let mut p = DynParams::new();
            p.write_bool(g, func, "InAutoTextWrap", wrap);
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn resolve_lutt_font(g: &EngineGlobals, bold: bool) -> *const c_void {
        let primary = if bold { super::PATH_FONT_PALLY_BOLD } else { super::PATH_FONT_PALLY_MEDIUM };
        let secondary = if bold { super::PATH_FONT_PALLY_MEDIUM } else { super::PATH_FONT_PALLY_BOLD };
        for path in [primary, secondary] {
            let f = find_object_cached_safe(g, path, true);
            if !f.is_null() {
                return f as *const c_void;
            }
        }
        core::ptr::null()
    }

    pub unsafe fn set_text_font(g: &EngineGlobals, widget: *mut UObject, size: f32, bold: bool) {
        let font_obj = resolve_lutt_font(g, bold);
        if !font_obj.is_null() {
            if let Some(func) = find_fn_on_obj(g, widget, "SetFont") {
                let info = FSlateFontInfo::with_font_and_size(font_obj, size);
                let mut p = DynParams::new();
                if p.write_prop(g, func, "InFontInfo", info) && p.call(g, widget, func).is_ok() {
                    return;
                }
            }
        }
        // Fallback if Pally font wasn't loaded: patch Font.Size (+0x48) directly before RebuildWidget.
        if !widget.is_null() && !(*widget).class_private.is_null() {
            if let Some(pool) = global_name_pool(g) {
                if let Some(prop) = resolve_property_offset(&(*(*widget).class_private).base, pool, "Font") {
                    let size_addr = (widget as usize).saturating_add(prop.offset + 0x48);
                    if is_readable_range(size_addr, size_of::<f32>()) {
                        core::ptr::write_unaligned(size_addr as *mut f32, size);
                    }
                }
            }
        }
    }

    pub unsafe fn style_text_block(
        g: &EngineGlobals,
        widget: *mut UObject,
        text: &str,
        col: FLinearColor,
        font_size: f32,
        bold: bool,
        justify: u8,
        autowrap: bool,
    ) {
        set_text_font(g, widget, font_size, bold);
        set_text_color(g, widget, col);
        set_text_justification(g, widget, justify);
        set_text_autowrap(g, widget, autowrap);
        let _ = set_text_block(g, widget, text);
    }

    pub unsafe fn set_widget_visibility(g: &EngineGlobals, widget: *mut UObject, vis: u8) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetVisibility") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InVisibility", vis);
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn set_widget_render_opacity(g: &EngineGlobals, widget: *mut UObject, opacity: f32) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetRenderOpacity") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InOpacity", opacity);
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn set_button_transparent(g: &EngineGlobals, btn: *mut UObject) {
        let clear = FLinearColor { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
        if let Some(func) = find_fn_on_obj(g, btn, "SetBackgroundColor") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InBackgroundColor", clear);
            let _ = p.call(g, btn, func);
        }
        if let Some(func) = find_fn_on_obj(g, btn, "SetColorAndOpacity") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InColorAndOpacity", clear);
            let _ = p.call(g, btn, func);
        }
        set_widget_render_opacity(g, btn, 0.0);
        set_widget_visibility(g, btn, slate_visibility::VISIBLE);
    }

    unsafe fn walk_widget_tree_text_blocks(g: &EngineGlobals, widget: *mut UObject) -> Vec<*mut UObject> {
        let mut out = Vec::new();
        let Some(wt) = read_obj_prop(g, widget, "WidgetTree") else {
            return out;
        };
        if (*wt).class_private.is_null() {
            return out;
        }
        let Some(pool) = global_name_pool(g) else { return out };
        let Some(info) = resolve_property_offset(&(*(*wt).class_private).base, pool, "AllWidgets") else {
            return out;
        };
        let arr_addr = (wt as usize).saturating_add(info.offset);
        if !is_readable_range(arr_addr, size_of::<TArray<*mut UObject>>()) {
            return out;
        }
        let arr = &*(arr_addr as *const TArray<*mut UObject>);
        if arr.data.is_null() || arr.num <= 0 || arr.num > 128 {
            return out;
        }
        for &child in arr.as_slice() {
            if child.is_null() || (*child).class_private.is_null() {
                continue;
            }
            if let Some(cname) = pool.resolve_name((*(*child).class_private).base.base.base.name_private) {
                if cname.contains("TextBlock") {
                    out.push(child);
                }
            }
        }
        out
    }

    /// Suppress `UI_LUTT_Button_Generic_C`'s built-in `ButtonText`/`TextWidget` when rendering
    /// our dedicated crisp hit-test-invisible overlay `UTextBlock` (prevents double-text ghosting).
    pub unsafe fn suppress_generic_button_internal_text(g: &EngineGlobals, btn: *mut UObject) {
        for prop_nm in ["ButtonText", "Button Text"] {
            let _ = write_ftext_prop(g, btn, prop_nm, "");
        }
        if let Some(txt_widget) = read_obj_prop(g, btn, "TextWidget") {
            let _ = set_text_block(g, txt_widget, "");
            set_widget_visibility(g, txt_widget, slate_visibility::COLLAPSED);
        }
        for tb in walk_widget_tree_text_blocks(g, btn) {
            let _ = set_text_block(g, tb, "");
            set_widget_visibility(g, tb, slate_visibility::COLLAPSED);
        }
    }

    pub unsafe fn set_button_label(
        g: &EngineGlobals,
        btn: *mut UObject,
        text: &str,
        text_color: Option<FLinearColor>,
    ) -> bool {
        let mut any = false;
        // 1. Write `ButtonText` FText property (drives `UI_LUTT_Button_Generic_C`'s PropertyBinding!).
        for prop_nm in ["ButtonText", "Button Text"] {
            if write_ftext_prop(g, btn, prop_nm, text) {
                any = true;
            }
        }
        // 2. Directly update `TextWidget` child + high-contrast color if requested.
        if let Some(txt_widget) = read_obj_prop(g, btn, "TextWidget") {
            if set_text_block(g, txt_widget, text) {
                any = true;
            }
            if let Some(c) = text_color {
                set_text_color(g, txt_widget, c);
            }
        }
        // 3. Walk `WidgetTree::AllWidgets` to catch any child UTextBlock/UCommonTextBlock.
        for tb in walk_widget_tree_text_blocks(g, btn) {
            if set_text_block(g, tb, text) {
                any = true;
            }
            if let Some(c) = text_color {
                set_text_color(g, tb, c);
            }
        }
        // 4. Invoke SetButtonText / SetText if exposed on the widget class.
        if !any {
            if let Some(ftext) = make_ftext(g, text) {
                for fn_name in ["SetButtonText", "SetText"] {
                    if let Some(func) = find_fn_on_obj(g, btn, fn_name) {
                        let mut p = DynParams::new();
                        p.write_prop(g, func, "InText", ftext);
                        p.write_prop(g, func, "ButtonText", ftext);
                        p.write_prop(g, func, "Text", ftext);
                        if p.call(g, btn, func).is_ok() {
                            any = true;
                            break;
                        }
                    }
                }
            }
        }
        any
    }

    pub unsafe fn set_button_colors(
        g: &EngineGlobals,
        btn: *mut UObject,
        base: FLinearColor,
        shadow: FLinearColor,
    ) {
        // Write properties directly so PreConstruct uses our colors too.
        let _ = write_linear_color_prop(g, btn, "Color_Base", base);
        let _ = write_linear_color_prop(g, btn, "Color_Shadow", shadow);
        if let Some(func) = find_fn_on_obj(g, btn, "SetButtonColors") {
            let mut p = DynParams::new();
            let b_ok = p.write_prop(g, func, "Color_Base", base)
                || p.write_prop(g, func, "BaseColor", base)
                || p.write_prop(g, func, "Base", base);
            let s_ok = p.write_prop(g, func, "Color_Shadow", shadow)
                || p.write_prop(g, func, "ShadowColor", shadow)
                || p.write_prop(g, func, "Shadow", shadow);
            if b_ok || s_ok {
                let _ = p.call(g, btn, func);
            }
        }
    }

    pub unsafe fn set_image_texture(g: &EngineGlobals, img: *mut UObject, tex: *mut UObject) {
        if let Some(func) = find_fn_on_obj(g, img, "SetBrushFromTexture") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "Texture", tex);
            p.write_bool(g, func, "bMatchSize", false);
            let _ = p.call(g, img, func);
        }
    }

    pub unsafe fn set_image_material(g: &EngineGlobals, img: *mut UObject, mat_path: &str) -> bool {
        let mat = find_object_cached_safe(g, mat_path, true);
        if mat.is_null() {
            return false;
        }
        if let Some(func) = find_fn_on_obj(g, img, "SetBrushFromMaterial") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "Material", mat);
            return p.call(g, img, func).is_ok();
        }
        false
    }

    pub unsafe fn set_image_color(g: &EngineGlobals, img: *mut UObject, col: FLinearColor) {
        if img.is_null()
            || !is_readable_range(img as usize, size_of::<UObject>())
            || !is_finite_color(col)
            || crate::sync::is_local_loading_screen()
        {
            return;
        }
        if let Some(func) = find_fn_on_obj(g, img, "SetColorAndOpacity") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InColorAndOpacity", col);
            let _ = p.call(g, img, func);
        }
    }

    pub unsafe fn set_border_color(g: &EngineGlobals, border: *mut UObject, col: FLinearColor) {
        if border.is_null()
            || !is_readable_range(border as usize, size_of::<UObject>())
            || !is_finite_color(col)
            || crate::sync::is_local_loading_screen()
        {
            return;
        }
        if let Some(func) = find_fn_on_obj(g, border, "SetBrushColor") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InBrushColor", col);
            let _ = p.call(g, border, func);
        }
    }

    pub unsafe fn set_border_material(g: &EngineGlobals, border: *mut UObject, mat_path: &str) {
        let mat = find_object_cached_safe(g, mat_path, true);
        if !mat.is_null() {
            if let Some(func) = find_fn_on_obj(g, border, "SetBrushFromMaterial") {
                let mut p = DynParams::new();
                p.write_prop(g, func, "Material", mat);
                let _ = p.call(g, border, func);
            }
        }
    }

    pub unsafe fn set_render_scale(g: &EngineGlobals, widget: *mut UObject, scale: f64) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetRenderScale") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "Scale", FVector2D { x: scale, y: scale });
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn add_child_to_panel(
        g: &EngineGlobals,
        panel: *mut UObject,
        child: *mut UObject,
    ) -> Option<*mut UObject> {
        let func = find_fn_on_obj(g, panel, "AddChild")?;
        let mut p = DynParams::new();
        p.write_prop(g, func, "Content", child);
        p.call(g, panel, func).ok()?;
        p.read_prop::<*mut UObject>(g, func, "ReturnValue")
    }

    pub unsafe fn add_child_to_canvas(
        g: &EngineGlobals,
        canvas: *mut UObject,
        child: *mut UObject,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    ) -> Option<*mut UObject> {
        let func = find_fn_on_obj(g, canvas, "AddChildToCanvas")?;
        let mut p = DynParams::new();
        p.write_prop(g, func, "Content", child);
        p.call(g, canvas, func).ok()?;
        let slot = p.read_prop::<*mut UObject>(g, func, "ReturnValue")?;
        if !slot.is_null() {
            if let Some(fpos) = find_fn_on_obj(g, slot, "SetPosition") {
                let mut sp = DynParams::new();
                sp.write_prop(g, fpos, "InPosition", FVector2D { x, y });
                let _ = sp.call(g, slot, fpos);
            }
            if let Some(fsz) = find_fn_on_obj(g, slot, "SetSize") {
                let mut sp = DynParams::new();
                sp.write_prop(g, fsz, "InSize", FVector2D { x: w, y: h });
                let _ = sp.call(g, slot, fsz);
            }
        }
        Some(slot)
    }

    pub unsafe fn ensure_rooted_texture(
        g: &EngineGlobals,
        world: *mut UObject,
        cache: &mut HashMap<String, FWeakObjectPtr>,
        key: &str,
        png_bytes: &[u8],
    ) -> Option<*mut UObject> {
        if let Some(&weak) = cache.get(key) {
            if let Some(ptr) = resolve_weak(g, weak) {
                return Some(ptr);
            }
        }
        let tex = import_buffer_as_rooted_texture2d(g, world as *mut c_void, png_bytes).ok()?;
        if let Some((w, h)) = crate::ui::registry::ue_ui::query_texture2d_size(g, tex) {
            crate::ui::registry::record_vram_texture_size(key, w, h);
        }
        let weak = make_weak(g, tex);
        cache.insert(key.to_string(), weak);
        Some(tex)
    }

    pub unsafe fn play_wwise_sfx(g: &EngineGlobals, world: *mut UObject, event_path: &str) {
        let cdo = find_object_cached_safe(g, "/Script/AkAudio.Default__AkGameplayStatics", false);
        if cdo.is_null() {
            return;
        }
        let event = find_object_cached_safe(g, event_path, false);
        if event.is_null() {
            return;
        }
        if let Some(func) = find_fn_on_obj(g, cdo, "PostEvent") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "AkEvent", event);
            p.write_prop(g, func, "Actor", world);
            let _ = p.call(g, cdo, func);
        }
    }

    pub unsafe fn is_input_key_down(g: &EngineGlobals, pc: *mut UObject, key_name: &str) -> bool {
        let Ok(fname) = fname_from_str(g, key_name, EFindName::Find) else {
            return false;
        };
        if fname.is_none() {
            return false;
        }
        let Some(func) = find_fn_on_obj(g, pc, "IsInputKeyDown") else {
            return false;
        };
        let mut p = DynParams::new();
        p.write_prop(g, func, "Key", FKey { key_name: fname, ..FKey::default() });
        if p.call(g, pc, func).is_err() {
            return false;
        }
        p.read_prop::<u8>(g, func, "ReturnValue").unwrap_or(0) != 0
    }
}

// ---------------------------------------------------------------------------
// Live UE 5.4.4 UMG Injection, Modal Construction & Visual Update Loop
// ---------------------------------------------------------------------------

fn linear_color(rgba: [f32; 4], alpha_override: Option<f32>) -> FLinearColor {
    FLinearColor {
        r: rgba[0],
        g: rgba[1],
        b: rgba[2],
        a: alpha_override.unwrap_or(rgba[3]),
    }
}

fn darken_linear(c: FLinearColor, factor: f32) -> FLinearColor {
    FLinearColor {
        r: (c.r * factor).clamp(0.0, 1.0),
        g: (c.g * factor).clamp(0.0, 1.0),
        b: (c.b * factor).clamp(0.0, 1.0),
        a: c.a,
    }
}

fn short_category_tab_label(cat: ActionCategory) -> &'static str {
    match cat {
        ActionCategory::Movement => "Movement",
        ActionCategory::Decorating => "Decorating",
        ActionCategory::CameraView => "Camera",
        ActionCategory::WorldTools => "World",
        ActionCategory::MenusUi => "Menus",
    }
}

/// Concise, legible keycap/button label for left-column action binding pills.
pub fn format_key_badge(ue_key: &str, diagram: DiagramPlatform) -> String {
    match ue_key {
        "SpaceBar" => "Space".to_string(),
        "LeftShift" => "L-Shift".to_string(),
        "RightShift" => "R-Shift".to_string(),
        "LeftControl" => "L-Ctrl".to_string(),
        "RightControl" => "R-Ctrl".to_string(),
        "LeftAlt" => "L-Alt".to_string(),
        "RightAlt" => "R-Alt".to_string(),
        "LeftMouseButton" => "LMB".to_string(),
        "RightMouseButton" => "RMB".to_string(),
        "MiddleMouseButton" => "MMB".to_string(),
        "ThumbMouseButton" => "Mouse 4".to_string(),
        "ThumbMouseButton2" => "Mouse 5".to_string(),
        "MouseScrollUp" => "Wheel Up".to_string(),
        "MouseScrollDown" => "Wheel Down".to_string(),
        "BackSpace" => "Backspace".to_string(),
        "Escape" => "Esc".to_string(),
        "CapsLock" => "Caps Lock".to_string(),
        "PageUp" => "PgUp".to_string(),
        "PageDown" => "PgDn".to_string(),
        "Zero" => "0".to_string(),
        "One" => "1".to_string(),
        "Two" => "2".to_string(),
        "Three" => "3".to_string(),
        "Four" => "4".to_string(),
        "Five" => "5".to_string(),
        "Six" => "6".to_string(),
        "Seven" => "7".to_string(),
        "Eight" => "8".to_string(),
        "Nine" => "9".to_string(),
        "Tilde" => "~".to_string(),
        "Hyphen" => "-".to_string(),
        "Equals" => "=".to_string(),
        "LeftBracket" => "[".to_string(),
        "RightBracket" => "]".to_string(),
        "Backslash" | "BackSlash" => "\\".to_string(),
        "Semicolon" => ";".to_string(),
        "Apostrophe" => "'".to_string(),
        "Comma" => ",".to_string(),
        "Period" => ".".to_string(),
        "Slash" => "/".to_string(),
        "NumLock" => "Num Lock".to_string(),
        "Divide" => "Num /".to_string(),
        "Multiply" => "Num *".to_string(),
        "Subtract" => "Num -".to_string(),
        "Add" => "Num +".to_string(),
        "Decimal" => "Num .".to_string(),
        "NumPadZero" => "Num 0".to_string(),
        "NumPadOne" => "Num 1".to_string(),
        "NumPadTwo" => "Num 2".to_string(),
        "NumPadThree" => "Num 3".to_string(),
        "NumPadFour" => "Num 4".to_string(),
        "NumPadFive" => "Num 5".to_string(),
        "NumPadSix" => "Num 6".to_string(),
        "NumPadSeven" => "Num 7".to_string(),
        "NumPadEight" => "Num 8".to_string(),
        "NumPadNine" => "Num 9".to_string(),
        "Gamepad_FaceButton_Bottom" => match diagram {
            DiagramPlatform::Ps5DualSense => "Cross".to_string(),
            DiagramPlatform::SwitchPro => "B".to_string(),
            _ => "A".to_string(),
        },
        "Gamepad_FaceButton_Right" => match diagram {
            DiagramPlatform::Ps5DualSense => "Circle".to_string(),
            DiagramPlatform::SwitchPro => "A".to_string(),
            _ => "B".to_string(),
        },
        "Gamepad_FaceButton_Left" => match diagram {
            DiagramPlatform::Ps5DualSense => "Square".to_string(),
            DiagramPlatform::SwitchPro => "Y".to_string(),
            _ => "X".to_string(),
        },
        "Gamepad_FaceButton_Top" => match diagram {
            DiagramPlatform::Ps5DualSense => "Triangle".to_string(),
            DiagramPlatform::SwitchPro => "X".to_string(),
            _ => "Y".to_string(),
        },
        "Gamepad_LeftShoulder" => match diagram {
            DiagramPlatform::Ps5DualSense => "L1".to_string(),
            DiagramPlatform::SwitchPro => "L".to_string(),
            _ => "LB".to_string(),
        },
        "Gamepad_RightShoulder" => match diagram {
            DiagramPlatform::Ps5DualSense => "R1".to_string(),
            DiagramPlatform::SwitchPro => "R".to_string(),
            _ => "RB".to_string(),
        },
        "Gamepad_LeftTrigger" | "Gamepad_LeftTriggerAxis" => match diagram {
            DiagramPlatform::Ps5DualSense => "L2".to_string(),
            DiagramPlatform::SwitchPro => "ZL".to_string(),
            _ => "LT".to_string(),
        },
        "Gamepad_RightTrigger" | "Gamepad_RightTriggerAxis" => match diagram {
            DiagramPlatform::Ps5DualSense => "R2".to_string(),
            DiagramPlatform::SwitchPro => "ZR".to_string(),
            _ => "RT".to_string(),
        },
        "Gamepad_LeftThumbstick" => match diagram {
            DiagramPlatform::Ps5DualSense => "L3".to_string(),
            _ => "LS".to_string(),
        },
        "Gamepad_RightThumbstick" => match diagram {
            DiagramPlatform::Ps5DualSense => "R3".to_string(),
            _ => "RS".to_string(),
        },
        "Gamepad_Special_Left" => match diagram {
            DiagramPlatform::Ps5DualSense => "Create".to_string(),
            DiagramPlatform::SwitchPro => "Minus (-)".to_string(),
            _ => "View".to_string(),
        },
        "Gamepad_Special_Right" => match diagram {
            DiagramPlatform::Ps5DualSense => "Options".to_string(),
            DiagramPlatform::SwitchPro => "Plus (+)".to_string(),
            _ => "Menu".to_string(),
        },
        "Gamepad_DPad_Up" => "D-Up".to_string(),
        "Gamepad_DPad_Down" => "D-Down".to_string(),
        "Gamepad_DPad_Left" => "D-Left".to_string(),
        "Gamepad_DPad_Right" => "D-Right".to_string(),
        "Gamepad_Left2D" | "Gamepad_LeftX" | "Gamepad_LeftY" => "L-Stick".to_string(),
        "Gamepad_Right2D" | "Gamepad_RightX" | "Gamepad_RightY" => "R-Stick".to_string(),
        "Gamepad_LeftStick_Up" => "LS Up".to_string(),
        "Gamepad_LeftStick_Down" => "LS Down".to_string(),
        "Gamepad_LeftStick_Left" => "LS Left".to_string(),
        "Gamepad_LeftStick_Right" => "LS Right".to_string(),
        "Gamepad_RightStick_Up" => "RS Up".to_string(),
        "Gamepad_RightStick_Down" => "RS Down".to_string(),
        "Gamepad_RightStick_Left" => "RS Left".to_string(),
        "Gamepad_RightStick_Right" => "RS Right".to_string(),
        other => other.to_string(),
    }
}

/// Concise 1-line listening prompt guaranteed to fit inside the status banner pill without wrapping.
pub fn format_listening_banner(target_label: &str) -> String {
    format!("press key/btn ({target_label}) • hold Esc/Menu to cancel")
}

/// Formats the right-column status banner for preview & input-mirror modes using
/// platform-aware friendly key badges (`format_key_badge`) instead of raw UE key names.
pub fn format_preview_status_banner(
    mode: DiagramHighlightMode,
    diagram: DiagramPlatform,
    hover_key: Option<&str>,
    conflict_key: Option<&str>,
    is_input_mirror: bool,
) -> String {
    if is_input_mirror {
        let key_lbl = format_key_badge(hover_key.unwrap_or("SpaceBar"), diagram);
        return format!("live input mirror: {key_lbl}");
    }
    match mode {
        DiagramHighlightMode::Listening => {
            let key_lbl = format_key_badge(hover_key.unwrap_or("SpaceBar"), diagram);
            format_listening_banner(&key_lbl)
        }
        DiagramHighlightMode::Success => {
            let key_lbl = hover_key
                .map(|k| format_key_badge(k, diagram))
                .unwrap_or_else(|| "Key".to_string());
            format!("bound preview -> {key_lbl}")
        }
        DiagramHighlightMode::Conflict => {
            let key_a = hover_key
                .map(|k| format_key_badge(k, diagram))
                .unwrap_or_else(|| "A".to_string());
            let key_b = conflict_key
                .map(|k| format_key_badge(k, diagram))
                .unwrap_or_else(|| "B".to_string());
            format!("conflict: {key_a} <-> {key_b} — Swap or Cancel")
        }
        DiagramHighlightMode::Hover => {
            let key_lbl = hover_key
                .map(|k| format_key_badge(k, diagram))
                .unwrap_or_else(|| "none".to_string());
            format!("inspecting {key_lbl}")
        }
        DiagramHighlightMode::Idle => "hover or click any action or button to remap".to_string(),
    }
}

fn format_invert_label(id: &str, cfg: &ControlsConfig) -> String {
    match id {
        "mouse_y" => format!("Mouse Inv-Y: {}", if cfg.look.mouse_invert_y { "ON" } else { "OFF" }),
        "mouse_x" => format!("Mouse Inv-X: {}", if cfg.look.mouse_invert_x { "ON" } else { "OFF" }),
        "ctrl_y" => format!("Pad Inv-Y: {}", if cfg.look.controller_invert_y { "ON" } else { "OFF" }),
        "ctrl_x" => format!("Pad Inv-X: {}", if cfg.look.controller_invert_x { "ON" } else { "OFF" }),
        _ => id.to_string(),
    }
}

fn is_invert_active(id: &str, cfg: &ControlsConfig) -> bool {
    match id {
        "mouse_y" => cfg.look.mouse_invert_y,
        "mouse_x" => cfg.look.mouse_invert_x,
        "ctrl_y" => cfg.look.controller_invert_y,
        "ctrl_x" => cfg.look.controller_invert_x,
        _ => false,
    }
}

fn format_accessibility_label(id: &str, cfg: &ControlsConfig) -> (String, bool) {
    match id {
        "sprint" => match cfg.accessibility.sprint_mode {
            SprintMode::Hold => ("Sprint: Hold".to_string(), false),
            SprintMode::Toggle => ("Sprint: Toggle".to_string(), true),
            SprintMode::ToggleAutoStop => ("Sprint: Auto".to_string(), true),
        },
        "aim" => match cfg.accessibility.aim_mode {
            HoldToggleMode::Hold => ("Aim: Hold".to_string(), false),
            HoldToggleMode::Toggle => ("Aim: Toggle".to_string(), true),
        },
        "tips" => match cfg.accessibility.tips_mode {
            HoldToggleMode::Hold => ("Tips: Hold".to_string(), false),
            HoldToggleMode::Toggle => ("Tips: Toggle".to_string(), true),
        },
        "skip" => match cfg.accessibility.cutscene_skip_mode {
            CutsceneSkipInputMode::Hold => ("Skip: Hold".to_string(), false),
            CutsceneSkipInputMode::SinglePress => ("Skip: 1-Tap".to_string(), true),
        },
        _ => (id.to_string(), false),
    }
}

unsafe fn refresh_injected_native_buttons(g: &EngineGlobals, st: &mut UiState) {
    st.injected_native_buttons.retain_mut(|entry| {
        let Some(btn) = ue_bridge::resolve_weak(g, entry.btn) else {
            entry.style_cache.reset();
            return false;
        };
        if (*btn).is_being_destroyed() {
            entry.style_cache.reset();
            return false;
        }
        if !entry.owner_widget.is_explicitly_null() {
            let Some(owner) = ue_bridge::resolve_weak(g, entry.owner_widget) else {
                entry.style_cache.reset();
                return false;
            };
            if (*owner).is_being_destroyed() {
                entry.style_cache.reset();
                return false;
            }
            if entry.owner_requires_viewport
                && !crate::ui::registry::ue_ui::is_widget_active_in_viewport(g, owner)
            {
                return true;
            }
        }
        if entry.style_cache.mark_if_dirty(
            btn as usize,
            entry.label,
            entry.base,
            entry.shadow,
            Some(COLOR_TEXT_ESPRESSO),
        ) {
            let _ = ue_bridge::set_button_label(g, btn, entry.label, Some(COLOR_TEXT_ESPRESSO));
            ue_bridge::set_button_colors(g, btn, entry.base, entry.shadow);
        }
        true
    });
}

unsafe fn try_inject_pause_menu(g: &EngineGlobals, st: &mut UiState) {
    if crate::sync::is_local_loading_screen() {
        return;
    }
    refresh_injected_native_buttons(g, st);
    let pauses: Vec<*mut UObject> = ue_bridge::find_live_objects_by_class(g, "Widget_Pause_C")
        .into_iter()
        .filter(|&w| crate::ui::registry::ue_ui::is_widget_active_in_viewport(g, w))
        .collect();
    st.pause_menu_detected = !pauses.is_empty();
    let Some(world) = ue_bridge::get_live_gworld(g) else { return };
    let Some(pc) = ue_bridge::get_primary_player_controller(g, world) else { return };

    for pause_widget in pauses {
        let pause_weak = ue_bridge::make_weak(g, pause_widget);
        if pause_weak.is_explicitly_null()
            || st.registry.injected_pause_widgets.contains(&pause_weak)
            || !crate::ui::pause_config::is_pause_menu_multiplayer_injected(pause_weak)
        {
            continue;
        }
        let ref_btn = ue_bridge::read_obj_prop(g, pause_widget, "button_options")
            .or_else(|| ue_bridge::read_obj_prop(g, pause_widget, "button_save"));
        let Some(ref_btn) = ref_btn else { continue };

        let Some(get_parent) = ue_bridge::find_fn_on_obj(g, ref_btn, "GetParent") else {
            continue;
        };
        let mut gp = ue_bridge::DynParams::new();
        if gp.call(g, ref_btn, get_parent).is_err() {
            continue;
        }
        let Some(parent_panel) = gp.read_prop::<*mut UObject>(g, get_parent, "ReturnValue") else {
            continue;
        };
        if parent_panel.is_null() {
            continue;
        }

        let btn_cls = (*ref_btn).class_private;
        let Some(new_btn) = ue_bridge::create_user_widget(g, world, btn_cls, pc) else {
            continue;
        };
        let base_col = linear_color(COLOR_SUCCESS_MINT, Some(1.0));
        let shadow_col = darken_linear(base_col, 0.55);
        if ue_bridge::add_child_to_panel(g, parent_panel, new_btn).is_some() {
            // Apply label (ButtonText + TextWidget) and colors AFTER AddChild so PreConstruct respects them.
            let _ = ue_bridge::set_button_label(g, new_btn, "controls", Some(COLOR_TEXT_ESPRESSO));
            ue_bridge::set_button_colors(g, new_btn, base_col, shadow_col);
            let btn_weak = ue_bridge::make_weak(g, new_btn);
            st.registry.register(btn_weak, ModWidgetRole::PauseControlsButton);
            st.registry.injected_pause_widgets.push(pause_weak);
            st.injected_native_buttons.push(InjectedNativeButton {
                btn: btn_weak,
                owner_widget: pause_weak,
                owner_requires_viewport: true,
                label: "controls",
                base: base_col,
                shadow: shadow_col,
                style_cache: crate::ui::registry::ButtonStyleCache::recorded(
                    new_btn as usize,
                    "controls",
                    base_col,
                    shadow_col,
                    Some(COLOR_TEXT_ESPRESSO),
                ),
            });
            st.pause_button_injections += 1;
            logger::info(
                "REMAP_UI",
                &format!("pause_controls_button_injected count={}", st.pause_button_injections),
            );
        }
    }
}

/// Immediately runs `Widget_Pause_C` `"controls"` injection on the game thread right after
/// `ui::pause_config` appends `"multiplayer"`, keeping bottom button order 100% deterministic
/// (`multiplayer` followed by `controls`) on both Host and Guest in the same frame.
pub fn try_inject_pause_menu_now(g: &EngineGlobals) {
    if crate::sync::is_local_loading_screen() {
        return;
    }
    if let Ok(mut st) = ui_lock().lock() {
        unsafe {
            try_inject_pause_menu(g, &mut st);
        }
    }
}

unsafe fn try_inject_controls_tab(g: &EngineGlobals, st: &mut UiState) {
    if crate::sync::is_local_loading_screen() {
        return;
    }
    let tabs = ue_bridge::find_live_objects_by_class(g, "UI_TabBody_Controls_C");
    if tabs.is_empty() {
        return;
    }
    let Some(world) = ue_bridge::get_live_gworld(g) else { return };
    let Some(pc) = ue_bridge::get_primary_player_controller(g, world) else { return };

    for tab in tabs {
        let tab_weak = ue_bridge::make_weak(g, tab);
        if tab_weak.is_explicitly_null() || st.registry.injected_controls_tabs.contains(&tab_weak) {
            continue;
        }
        let Some(vbox) = ue_bridge::read_obj_prop(g, tab, "VerticalBox_210") else {
            continue;
        };

        let line_cls = ue_bridge::find_or_load_class(g, PATH_ROW_LINE);
        if !line_cls.is_null() {
            if let Some(divider) = ue_bridge::create_user_widget(g, world, line_cls, pc) {
                let _ = ue_bridge::add_child_to_panel(g, vbox, divider);
            }
        }

        let btn_cls = ue_bridge::find_or_load_class(g, PATH_BUTTON_GENERIC);
        if !btn_cls.is_null() {
            if let Some(open_btn) = ue_bridge::create_user_widget(g, world, btn_cls, pc) {
                let base_col = linear_color(COLOR_SUCCESS_MINT, Some(1.0));
                let shadow_col = darken_linear(base_col, 0.55);
                if ue_bridge::add_child_to_panel(g, vbox, open_btn).is_some() {
                    let _ = ue_bridge::set_button_label(
                        g,
                        open_btn,
                        "customize controls & keybinds...",
                        Some(COLOR_TEXT_ESPRESSO),
                    );
                    ue_bridge::set_button_colors(g, open_btn, base_col, shadow_col);
                    let w = ue_bridge::make_weak(g, open_btn);
                    st.registry.register(w, ModWidgetRole::ControlsTabOpenModalButton);
                    st.registry.injected_controls_tabs.push(tab_weak);
                    st.injected_native_buttons.push(InjectedNativeButton {
                        btn: w,
                        owner_widget: tab_weak,
                        owner_requires_viewport: false,
                        label: "customize controls & keybinds...",
                        base: base_col,
                        shadow: shadow_col,
                        style_cache: crate::ui::registry::ButtonStyleCache::recorded(
                            open_btn as usize,
                            "customize controls & keybinds...",
                            base_col,
                            shadow_col,
                            Some(COLOR_TEXT_ESPRESSO),
                        ),
                    });
                    st.controls_tab_injections += 1;
                    logger::info(
                        "REMAP_UI",
                        &format!("controls_tab_injected count={}", st.controls_tab_injections),
                    );
                }
            }
        }
    }
}

/// Construct a native `UI_LUTT_Button_Generic_C` (fallback `/Script/UMG.Button`) paired with a
/// hit-test-invisible cozy tinted pill (`M_UI_Border_TextBG`) and centered high-contrast
/// `Pally-Bold_Font` `UTextBlock` overlay so every modal button renders crisp legible text and
/// vivid category/active colors even across `PreConstruct` rebuilds.
#[allow(clippy::too_many_arguments)]
unsafe fn add_modal_button(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    widget_tree: *mut UObject,
    canvas: *mut UObject,
    label: &str,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    base_col: FLinearColor,
    text_col: FLinearColor,
    font_size: f32,
) -> Option<ModalButtonVisual> {
    let shadow_col = darken_linear(base_col, 0.58);
    let generic_cls = ue_bridge::find_or_load_class(g, PATH_BUTTON_GENERIC);
    let mut is_generic = false;
    let btn = if !generic_cls.is_null() {
        if let Some(b) = ue_bridge::create_user_widget(g, world, generic_cls, pc) {
            is_generic = true;
            b
        } else {
            ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Button")?
        }
    } else {
        ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Button")?
    };

    // 1. Add clickable native button FIRST so overlays sit visually on top while passing hits through.
    let _ = ue_bridge::add_child_to_canvas(g, canvas, btn, x, y, w, h);
    if is_generic {
        ue_bridge::suppress_generic_button_internal_text(g, btn);
        ue_bridge::set_button_colors(g, btn, base_col, shadow_col);
    } else {
        ue_bridge::set_button_transparent(g, btn);
    }

    // 2. Hit-test-invisible tinted pill backdrop (preserves LUTT hand-drawn edge aesthetic).
    let mut pill_weak = FWeakObjectPtr::INVALID;
    if let Some(pill) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_material(g, pill, PATH_MAT_BORDER_TEXTBG);
        ue_bridge::set_border_color(g, pill, base_col);
        ue_bridge::set_widget_visibility(g, pill, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(
            g,
            canvas,
            pill,
            x + 1.5,
            y + 1.5,
            (w - 3.0).max(8.0),
            (h - 3.0).max(8.0),
        );
        pill_weak = ue_bridge::make_weak(g, pill);
    }

    // 3. Hit-test-invisible centered crisp dark/cream UTextBlock label.
    let mut txt_weak = FWeakObjectPtr::INVALID;
    if let Some(txt) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
        let text_h = ((font_size as f64) * 1.60).min(h - 4.0).max(18.0);
        let text_y = y + ((h - text_h) * 0.5).max(1.0);
        ue_bridge::style_text_block(
            g,
            txt,
            label,
            text_col,
            font_size,
            true,
            text_justify::CENTER,
            false,
        );
        ue_bridge::set_widget_visibility(g, txt, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(
            g,
            canvas,
            txt,
            x + 5.0,
            text_y,
            (w - 10.0).max(10.0),
            text_h,
        );
        txt_weak = ue_bridge::make_weak(g, txt);
    } else if is_generic {
        // Fallback if overlay TextBlock could not be constructed
        let _ = ue_bridge::set_button_label(g, btn, label, Some(text_col));
    }

    Some(ModalButtonVisual {
        btn: ue_bridge::make_weak(g, btn),
        pill_bg: pill_weak,
        label_txt: txt_weak,
        last_label: label.to_string(),
        base_col,
        text_col,
    })
}

pub fn should_show_conflict_buttons(
    capture_state: &CaptureState,
    highlight_mode: DiagramHighlightMode,
) -> bool {
    matches!(capture_state, CaptureState::PendingConflict { .. })
        || highlight_mode == DiagramHighlightMode::Conflict
}

pub fn should_accept_live_hover(
    capture_state: &CaptureState,
    highlight_mode: DiagramHighlightMode,
    window_focused: bool,
) -> bool {
    window_focused
        && *capture_state == CaptureState::Inactive
        && matches!(
            highlight_mode,
            DiagramHighlightMode::Idle | DiagramHighlightMode::Hover
        )
}

pub fn format_swap_banner(slot: &ActionSlot, new_key: &str, diagram: DiagramPlatform) -> String {
    let action_label = ACTION_CATALOG
        .iter()
        .find(|d| d.imc == slot.imc && d.action == slot.action)
        .map(|d| d.display_name)
        .unwrap_or(&slot.action);
    let key_lbl = format_key_badge(new_key, diagram);
    format!("swapped {action_label} -> {key_lbl}")
}

unsafe fn set_modal_button_visible(g: &EngineGlobals, vis: &ModalButtonVisual, visible: bool) {
    let btn_vis = if visible {
        slate_visibility::VISIBLE
    } else {
        slate_visibility::COLLAPSED
    };
    let overlay_vis = if visible {
        slate_visibility::HIT_TEST_INVISIBLE
    } else {
        slate_visibility::COLLAPSED
    };
    if let Some(btn) = ue_bridge::resolve_weak(g, vis.btn) {
        ue_bridge::set_widget_visibility(g, btn, btn_vis);
    }
    if let Some(pill) = ue_bridge::resolve_weak(g, vis.pill_bg) {
        ue_bridge::set_widget_visibility(g, pill, overlay_vis);
    }
    if let Some(txt) = ue_bridge::resolve_weak(g, vis.label_txt) {
        ue_bridge::set_widget_visibility(g, txt, overlay_vis);
    }
}

unsafe fn apply_modal_button_visual(
    g: &EngineGlobals,
    vis: &mut ModalButtonVisual,
    new_label: Option<&str>,
    new_base: FLinearColor,
    new_text: FLinearColor,
    force_refresh: bool,
) {
    let color_changed = force_refresh || vis.base_col != new_base || vis.text_col != new_text;
    let label_changed = match new_label {
        Some(lbl) => force_refresh || vis.last_label != lbl,
        None => false,
    };

    if color_changed {
        vis.base_col = new_base;
        vis.text_col = new_text;
        if let Some(btn) = ue_bridge::resolve_weak(g, vis.btn) {
            ue_bridge::suppress_generic_button_internal_text(g, btn);
            ue_bridge::set_button_colors(g, btn, new_base, darken_linear(new_base, 0.58));
        }
        if let Some(pill) = ue_bridge::resolve_weak(g, vis.pill_bg) {
            ue_bridge::set_border_color(g, pill, new_base);
        }
        if let Some(txt) = ue_bridge::resolve_weak(g, vis.label_txt) {
            ue_bridge::set_text_color(g, txt, new_text);
        }
    }

    if label_changed {
        if let Some(lbl) = new_label {
            if let Some(txt) = ue_bridge::resolve_weak(g, vis.label_txt) {
                let _ = ue_bridge::set_text_block(g, txt, lbl);
            } else if let Some(btn) = ue_bridge::resolve_weak(g, vis.btn) {
                let _ = ue_bridge::set_button_label(g, btn, lbl, Some(new_text));
            }
            vis.last_label = lbl.to_string();
        }
    }
}

unsafe fn ensure_all_diagram_textures_rooted(
    g: &EngineGlobals,
    world: *mut UObject,
    st: &mut UiState,
) -> (Option<*mut UObject>, Option<*mut UObject>) {
    for plat in [
        DiagramPlatform::KbmAnsi,
        DiagramPlatform::XboxSeries,
        DiagramPlatform::Ps5DualSense,
        DiagramPlatform::SwitchPro,
    ] {
        let asset = lutt_assets::diagram(plat);
        let key = format!("diagram:{}", diagram_platform_str(plat));
        let _ = ue_bridge::ensure_rooted_texture(
            g,
            world,
            &mut st.rooted_textures,
            &key,
            asset.png_bytes,
        );
    }
    let round_tex = ue_bridge::ensure_rooted_texture(
        g,
        world,
        &mut st.rooted_textures,
        "glow:round",
        lutt_assets::glow_mask_png(true),
    );
    let rect_tex = ue_bridge::ensure_rooted_texture(
        g,
        world,
        &mut st.rooted_textures,
        "glow:rect",
        lutt_assets::glow_mask_png(false),
    );
    let _ = ue_bridge::ensure_rooted_texture(
        g,
        world,
        &mut st.rooted_textures,
        "ui:menu_night_sky_bg",
        lutt_assets::menu_night_sky_bg_png(),
    );
    (round_tex, rect_tex)
}

unsafe fn rebuild_diagram_hotspots(
    g: &EngineGlobals,
    world: *mut UObject,
    widget_tree: *mut UObject,
    st: &mut UiState,
) {
    let Some(diagram_canvas) = ue_bridge::resolve_weak(g, st.handles.diagram_canvas) else {
        return;
    };
    if let Some(clear_fn) = ue_bridge::find_fn_on_obj(g, diagram_canvas, "ClearChildren") {
        let mut p = ue_bridge::DynParams::new();
        let _ = p.call(g, diagram_canvas, clear_fn);
    }
    st.handles.hotspot_glows.clear();
    st.registry.clear_diagram_hotspots();

    const DIAG_W: f64 = 800.0;
    const DIAG_H: f64 = 400.0;

    // Pre-root all 4 transparent diagram PNGs + both glow masks + night-sky backdrop (rooted_textures >= 7)
    // so platform switches are instant with zero stutter.
    let (round_tex, rect_tex) = ensure_all_diagram_textures_rooted(g, world, st);

    let asset = lutt_assets::diagram(st.active_diagram);
    let diag_key = format!("diagram:{}", diagram_platform_str(st.active_diagram));
    if let Some(base_img) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Image") {
        if let Some(tex) = ue_bridge::ensure_rooted_texture(
            g,
            world,
            &mut st.rooted_textures,
            &diag_key,
            asset.png_bytes,
        ) {
            ue_bridge::set_image_texture(g, base_img, tex);
        }
        ue_bridge::set_widget_visibility(g, base_img, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, diagram_canvas, base_img, 0.0, 0.0, DIAG_W, DIAG_H);
        st.handles.diagram_base_image = ue_bridge::make_weak(g, base_img);
    }

    for spot in asset.hotspots {
        let x = (spot.x_norm as f64) * DIAG_W;
        let y = (spot.y_norm as f64) * DIAG_H;
        let w = ((spot.w_norm as f64) * DIAG_W).max(16.0);
        let h = ((spot.h_norm as f64) * DIAG_H).max(16.0);
        let pad = (w.min(h) * 0.14).clamp(3.0, 8.0);

        if let Some(glow_img) =
            ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Image")
        {
            // Prefer our verified white-RGB smooth RGBA8 glow mask so SetColorAndOpacity
            // cleanly tints every keycap/button halo without washing out unbound keys.
            let halo_tex = if spot.is_round { round_tex } else { rect_tex };
            if let Some(tex) = halo_tex {
                ue_bridge::set_image_texture(g, glow_img, tex);
            } else {
                let _ = ue_bridge::set_image_material(g, glow_img, PATH_MAT_UI_GLOW);
            }
            ue_bridge::set_image_color(g, glow_img, FLinearColor { r: 0.0, g: 0.0, b: 0.0, a: 0.0 });
            ue_bridge::set_widget_visibility(g, glow_img, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = ue_bridge::add_child_to_canvas(
                g,
                diagram_canvas,
                glow_img,
                x - pad,
                y - pad,
                w + pad * 2.0,
                h + pad * 2.0,
            );
            st.handles
                .hotspot_glows
                .push((spot.ue_key.to_string(), ue_bridge::make_weak(g, glow_img)));
        }

        if let Some(hit_btn) =
            ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Button")
        {
            let _ = ue_bridge::add_child_to_canvas(g, diagram_canvas, hit_btn, x, y, w, h);
            // Make hit-target UButton 100% transparent so no gray boxes cover the artwork.
            ue_bridge::set_button_transparent(g, hit_btn);
            st.registry.register(
                ue_bridge::make_weak(g, hit_btn),
                ModWidgetRole::ModalDiagramHotspot(spot.ue_key.to_string()),
            );
        }
    }

    st.handles.rendered_diagram = Some(st.active_diagram);
    st.visuals_dirty = true;
}

unsafe fn rebuild_action_rows(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    widget_tree: *mut UObject,
    st: &mut UiState,
) {
    let Some(rows_canvas) = ue_bridge::resolve_weak(g, st.handles.action_rows_canvas) else {
        return;
    };
    if let Some(clear_fn) = ue_bridge::find_fn_on_obj(g, rows_canvas, "ClearChildren") {
        let mut p = ue_bridge::DynParams::new();
        let _ = p.call(g, rows_canvas, clear_fn);
    }
    st.handles.action_row_buttons.clear();
    st.handles.action_row_bgs.clear();
    st.handles.action_row_name_texts.clear();
    st.registry.clear_action_row_buttons();

    let cfg = crate::input::get_config_snapshot();
    let solver = crate::input::get_solver_snapshot();
    let mut row_num = 0usize;

    for (idx, def) in ACTION_CATALOG.iter().enumerate() {
        if def.category != st.active_category || row_num >= 10 {
            continue;
        }
        let ry = (row_num as f64) * 42.0;
        let row_bg_col = if row_num % 2 == 0 { COLOR_ROW_EVEN } else { COLOR_ROW_ODD };

        // Alternating translucent midnight-glass row card (glows warm golden when linked bulb is hovered!)
        if let Some(row_bg) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
            let init_col = if st.highlighted_rows.contains(&idx) || st.hovered_row == Some(idx) {
                COLOR_ROW_HIGHLIGHT
            } else {
                row_bg_col
            };
            ue_bridge::set_border_color(g, row_bg, init_col);
            ue_bridge::set_widget_visibility(g, row_bg, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = ue_bridge::add_child_to_canvas(g, rows_canvas, row_bg, 0.0, ry, 652.0, 36.0);
            st.handles
                .action_row_bgs
                .push((idx, ue_bridge::make_weak(g, row_bg), row_bg_col));
        }

        // Category fairy-light color indicator on the left edge of the row
        if let Some(dot) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
            ue_bridge::set_border_color(g, dot, linear_color(def.category.linear_rgba(), Some(1.0)));
            ue_bridge::set_widget_visibility(g, dot, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = ue_bridge::add_child_to_canvas(g, rows_canvas, dot, 8.0, ry + 8.0, 8.0, 20.0);
        }

        // Action name + optional Hold/Toggle badge in luminous warm starlight cream (#FFF6E5)
        let badge = format_accessibility_badge(def.badge_kind, &cfg);
        let row_lbl = if badge.is_empty() {
            def.display_name.to_string()
        } else {
            format!("{} {}", def.display_name, badge)
        };
        if let Some(txt) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
            ue_bridge::style_text_block(
                g,
                txt,
                &row_lbl,
                COLOR_TEXT_STARLIGHT,
                13.5,
                true,
                text_justify::LEFT,
                false,
            );
            ue_bridge::set_widget_visibility(g, txt, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = ue_bridge::add_child_to_canvas(g, rows_canvas, txt, 24.0, ry + 7.0, 244.0, 22.0);
            st.handles
                .action_row_name_texts
                .push((idx, ue_bridge::make_weak(g, txt), row_lbl));
        }

        if let Some(sid) = def.kbm_slot {
            let slot = ActionSlot::new(def.imc, def.action, sid, DeviceSlot::Kbm);
            let disp = format_action_slot_badge(
                &solver,
                &slot,
                st.active_diagram,
                cfg.prompts.nintendo_ab_swap,
            );
            if let Some(vis) = add_modal_button(
                g,
                world,
                pc,
                widget_tree,
                rows_canvas,
                &disp,
                274.0,
                ry + 3.0,
                182.0,
                30.0,
                linear_color(def.category.linear_rgba(), Some(0.90)),
                COLOR_TEXT_ESPRESSO,
                13.0,
            ) {
                st.registry.register(
                    vis.btn,
                    ModWidgetRole::ModalActionBindButton {
                        row_index: idx,
                        device: DeviceSlot::Kbm,
                    },
                );
                st.handles.action_row_buttons.push((idx, DeviceSlot::Kbm, vis));
            }
        }

        if let Some(sid) = def.gamepad_slot {
            let slot = ActionSlot::new(def.imc, def.action, sid, DeviceSlot::Gamepad);
            let disp = format_action_slot_badge(
                &solver,
                &slot,
                st.active_diagram,
                cfg.prompts.nintendo_ab_swap,
            );
            if let Some(vis) = add_modal_button(
                g,
                world,
                pc,
                widget_tree,
                rows_canvas,
                &disp,
                464.0,
                ry + 3.0,
                182.0,
                30.0,
                COLOR_GAMEPAD_PILL,
                COLOR_TEXT_STARLIGHT,
                13.0,
            ) {
                st.registry.register(
                    vis.btn,
                    ModWidgetRole::ModalActionBindButton {
                        row_index: idx,
                        device: DeviceSlot::Gamepad,
                    },
                );
                st.handles.action_row_buttons.push((idx, DeviceSlot::Gamepad, vis));
            }
        }

        row_num += 1;
    }

    st.handles.rendered_category = Some(st.active_category);
    st.visuals_dirty = true;
}

unsafe fn build_remapper_modal_tree(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    modal: *mut UObject,
    st: &mut UiState,
) {
    let Some(widget_tree) = ue_bridge::ensure_widget_tree(g, modal) else {
        return;
    };
    let Some(root_canvas) =
        ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.CanvasPanel")
    else {
        return;
    };
    if let Some(existing_root) = ue_bridge::read_obj_prop(g, widget_tree, "RootWidget") {
        if ue_bridge::add_child_to_panel(g, existing_root, root_canvas).is_none() {
            let _ = ue_bridge::write_obj_prop(g, widget_tree, "RootWidget", root_canvas);
        }
    } else {
        let _ = ue_bridge::write_obj_prop(g, widget_tree, "RootWidget", root_canvas);
    }

    // Full-screen deep winter-night scrim (full-stretch across 16:9, 16:10, 21:9, 32:9) +
    // UScaleBox(ScaleToFit) -> USizeBox(1920, 1080) -> design_canvas so the 1780x1000 Starry
    // Night-Sky modal & 152 diagram hotspots stay centered with 0px clipping on every aspect ratio.
    // All inner content is inset cleanly inside the draped Christmas garlands & corner constellations
    // (Header Y=122..160 X=172..1554, Body X=166..1632 Y=178..828, Footer Y=848..890 X=220..1560).
    if let Some(scrim) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_color(g, scrim, COLOR_SCRIM);
        if let Some(slot) =
            ue_bridge::add_child_to_canvas(g, root_canvas, scrim, 0.0, 0.0, 1920.0, 1080.0)
        {
            let _ = crate::ui::registry::ue_ui::set_canvas_slot_full_stretch(g, slot);
        }
    }
    let design_canvas =
        crate::ui::registry::ue_ui::wrap_design_canvas_scale_to_fit(g, widget_tree, root_canvas);
    if let Some(bg_img) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Image") {
        if let Some(tex) = ue_bridge::ensure_rooted_texture(
            g,
            world,
            &mut st.rooted_textures,
            "ui:menu_night_sky_bg",
            lutt_assets::menu_night_sky_bg_png(),
        ) {
            ue_bridge::set_image_texture(g, bg_img, tex);
        }
        ue_bridge::set_widget_visibility(g, bg_img, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, design_canvas, bg_img, 70.0, 40.0, 1780.0, 1000.0);
    }
    let Some(inner) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.CanvasPanel")
    else {
        return;
    };
    let _ = ue_bridge::add_child_to_canvas(g, design_canvas, inner, 70.0, 40.0, 1780.0, 1000.0);
    if let Some(sz) = crate::ui::registry::ue_ui::get_viewport_size(g, pc) {
        let sc = crate::ui::registry::ue_ui::get_viewport_scale(g, world);
        crate::ui::registry::record_viewport_metrics(sz[0], sz[1], sc);
    }
    st.handles.inner_canvas = ue_bridge::make_weak(g, inner);

    let cfg = crate::input::get_config_snapshot();

    // --- Top Header Bar (Y = 122..160, X = 172..1554, strictly below top hanging bulbs & inside corner stars) ---
    if let Some(title) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
        ue_bridge::style_text_block(
            g,
            title,
            "CONTROLS & KEYBINDS",
            COLOR_TEXT_WARM_GOLD,
            19.0,
            true,
            text_justify::LEFT,
            false,
        );
        ue_bridge::set_widget_visibility(g, title, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, title, 172.0, 126.0, 268.0, 34.0);
    }

    // Category tabs (5 translucent midnight-glass tabs across X = 446..996)
    let cats = [
        ActionCategory::Movement,
        ActionCategory::Decorating,
        ActionCategory::CameraView,
        ActionCategory::WorldTools,
        ActionCategory::MenusUi,
    ];
    for (i, cat) in cats.iter().enumerate() {
        let active = *cat == st.active_category;
        let (fill, tcol) = if active {
            (linear_color(cat.linear_rgba(), Some(0.92)), COLOR_TEXT_ESPRESSO)
        } else {
            (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
        };
        if let Some(vis) = add_modal_button(
            g,
            world,
            pc,
            widget_tree,
            inner,
            short_category_tab_label(*cat),
            446.0 + (i as f64) * 112.0,
            122.0,
            104.0,
            38.0,
            fill,
            tcol,
            13.5,
        ) {
            st.registry.register(vis.btn, ModWidgetRole::ModalCategoryTab(*cat));
            st.handles.category_tabs.push((*cat, vis));
        }
    }

    // Platform picker pills + Nintendo A/B toggle + Close button (X = 1014..1554)
    let plats: [(PromptPlatform, &str, f64, f64); 5] = [
        (PromptPlatform::Auto, "Auto", 1014.0, 66.0),
        (PromptPlatform::Kbm, "KB+M", 1086.0, 72.0),
        (PromptPlatform::Xbox, "Xbox", 1164.0, 68.0),
        (PromptPlatform::PlayStation, "PS", 1238.0, 54.0),
        (PromptPlatform::Nintendo, "Switch", 1298.0, 76.0),
    ];
    for (p, lbl, px, pw) in plats {
        let active = cfg.prompts.platform == p;
        let (fill, tcol) = if active {
            (COLOR_PILL_ACTIVE_DARK, COLOR_TEXT_WARM_GOLD)
        } else {
            (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
        };
        if let Some(vis) = add_modal_button(
            g, world, pc, widget_tree, inner, lbl, px, 122.0, pw, 38.0, fill, tcol, 13.0,
        ) {
            st.registry.register(vis.btn, ModWidgetRole::ModalPlatformPill(p));
            st.handles.platform_pills.push((p, vis));
        }
    }
    let ab_on = cfg.prompts.nintendo_ab_swap;
    let ab_lbl = if ab_on { "A/B: ON" } else { "A/B: OFF" };
    let (ab_fill, ab_tcol) = if ab_on {
        (linear_color(COLOR_LISTEN_AMBER, Some(0.92)), COLOR_TEXT_ESPRESSO)
    } else {
        (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
    };
    if let Some(vis) = add_modal_button(
        g,
        world,
        pc,
        widget_tree,
        inner,
        ab_lbl,
        1382.0,
        122.0,
        80.0,
        38.0,
        ab_fill,
        ab_tcol,
        12.0,
    ) {
        st.registry.register(vis.btn, ModWidgetRole::ModalNintendoSwapToggle);
        st.handles.nintendo_ab_btn = Some(vis);
    }
    if let Some(vis) = add_modal_button(
        g,
        world,
        pc,
        widget_tree,
        inner,
        "CLOSE",
        1470.0,
        122.0,
        84.0,
        38.0,
        linear_color(COLOR_CONFLICT_CORAL, Some(0.92)),
        COLOR_TEXT_CREAM,
        13.0,
    ) {
        st.registry.register(vis.btn, ModWidgetRole::ModalCloseButton);
        st.handles.static_modal_buttons.push(vis);
    }

    // Header warm-gold hairline divider
    if let Some(div) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_color(g, div, COLOR_DIVIDER);
        ue_bridge::set_widget_visibility(g, div, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, div, 166.0, 168.0, 1466.0, 1.5);
    }

    // --- Left Column (X = 166..818, w=652): Action Headers + Dynamic Action Rows + Invert/Accessibility ---
    for (lbl, hx, hw, just) in [
        ("ACTION", 184.0, 240.0, text_justify::LEFT),
        ("KEYBOARD / MOUSE", 440.0, 182.0, text_justify::CENTER),
        ("GAMEPAD", 630.0, 182.0, text_justify::CENTER),
    ] {
        if let Some(h_txt) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
            ue_bridge::style_text_block(g, h_txt, lbl, COLOR_TEXT_WARM_GOLD, 12.0, true, just, false);
            ue_bridge::set_widget_visibility(g, h_txt, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = ue_bridge::add_child_to_canvas(g, inner, h_txt, hx, 176.0, hw, 20.0);
        }
    }

    if let Some(rows_canvas) =
        ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.CanvasPanel")
    {
        let _ = ue_bridge::add_child_to_canvas(g, inner, rows_canvas, 166.0, 200.0, 652.0, 424.0);
        st.handles.action_rows_canvas = ue_bridge::make_weak(g, rows_canvas);
        rebuild_action_rows(g, world, pc, widget_tree, st);
    }

    // Left Bottom Card: Translucent Midnight-Glass Look Invert & Accessibility Panel (flat UBorder, 0 stadium clipping)
    if let Some(opt_bg) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_color(g, opt_bg, COLOR_TWILIGHT_CARD);
        ue_bridge::set_widget_visibility(g, opt_bg, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, opt_bg, 166.0, 632.0, 652.0, 196.0);
    }
    if let Some(opt_rim) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_color(g, opt_rim, COLOR_DIVIDER);
        ue_bridge::set_widget_visibility(g, opt_rim, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, opt_rim, 166.0, 632.0, 652.0, 1.5);
    }
    if let Some(hdr) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
        ue_bridge::style_text_block(
            g, hdr, "LOOK INVERT (4-WAY INDEPENDENT)", COLOR_TEXT_WARM_GOLD, 12.0, true, text_justify::LEFT, false,
        );
        ue_bridge::set_widget_visibility(g, hdr, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, hdr, 178.0, 642.0, 380.0, 20.0);
    }
    for (i, id) in ["mouse_y", "mouse_x", "ctrl_y", "ctrl_x"].iter().enumerate() {
        let lbl = format_invert_label(id, &cfg);
        let active = is_invert_active(id, &cfg);
        let (fill, tcol) = if active {
            (linear_color(COLOR_SUCCESS_MINT, Some(0.92)), COLOR_TEXT_ESPRESSO)
        } else {
            (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
        };
        if let Some(vis) = add_modal_button(
            g,
            world,
            pc,
            widget_tree,
            inner,
            &lbl,
            176.0 + (i as f64) * 160.0,
            666.0,
            152.0,
            36.0,
            fill,
            tcol,
            11.5,
        ) {
            st.registry.register(vis.btn, ModWidgetRole::ModalInvertToggle(id));
            st.handles.invert_buttons.push((id, vis));
        }
    }

    if let Some(hdr) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
        ue_bridge::style_text_block(
            g, hdr, "ACCESSIBILITY (HOLD / TOGGLE)", COLOR_TEXT_WARM_GOLD, 12.0, true, text_justify::LEFT, false,
        );
        ue_bridge::set_widget_visibility(g, hdr, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, hdr, 178.0, 712.0, 380.0, 20.0);
    }
    for (i, id) in ["sprint", "aim", "tips", "skip"].iter().enumerate() {
        let (lbl, active) = format_accessibility_label(id, &cfg);
        let (fill, tcol) = if active {
            (linear_color(ActionCategory::Decorating.linear_rgba(), Some(0.92)), COLOR_TEXT_ESPRESSO)
        } else {
            (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
        };
        if let Some(vis) = add_modal_button(
            g,
            world,
            pc,
            widget_tree,
            inner,
            &lbl,
            176.0 + (i as f64) * 160.0,
            736.0,
            152.0,
            36.0,
            fill,
            tcol,
            11.5,
        ) {
            st.registry.register(vis.btn, ModWidgetRole::ModalAccessibilityToggle(id));
            st.handles.accessibility_buttons.push((id, vis));
        }
    }

    if let Some(hint) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
        ue_bridge::style_text_block(
            g,
            hint,
            "Saved to CoopMod/controls.toml  •  Solo user_0.sav stays untouched",
            COLOR_TEXT_SUBTITLE,
            11.5,
            false,
            text_justify::LEFT,
            false,
        );
        ue_bridge::set_widget_visibility(g, hint, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, hint, 178.0, 792.0, 628.0, 22.0);
    }

    // --- Right Column (X = 832..1632, w=800): Seamless Floating Star-Constellation Atlas ---
    // Flat translucent midnight-glass status banner (0 curved stadium clipping, concise 1-line copy)
    if let Some(banner) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_color(g, banner, COLOR_TWILIGHT_CARD);
        ue_bridge::set_widget_visibility(g, banner, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, banner, 832.0, 176.0, 800.0, 48.0);
        st.handles.status_banner_border = ue_bridge::make_weak(g, banner);
    }
    if let Some(btxt) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
        ue_bridge::style_text_block(
            g, btxt, &st.status_banner, COLOR_TEXT_WARM_GOLD, 13.5, true, text_justify::LEFT, false,
        );
        ue_bridge::set_widget_visibility(g, btxt, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, btxt, 848.0, 189.0, 568.0, 26.0);
        st.handles.status_banner_text = ue_bridge::make_weak(g, btxt);
        st.handles.last_banner_text = st.status_banner.clone();
    }
    let show_conflict_btns = should_show_conflict_buttons(&st.capture_state, st.highlight_mode);
    if let Some(vis) = add_modal_button(
        g,
        world,
        pc,
        widget_tree,
        inner,
        "Swap",
        1424.0,
        182.0,
        96.0,
        36.0,
        linear_color(COLOR_SUCCESS_MINT, Some(0.92)),
        COLOR_TEXT_ESPRESSO,
        13.0,
    ) {
        set_modal_button_visible(g, &vis, show_conflict_btns);
        st.registry.register(vis.btn, ModWidgetRole::ModalSwapConfirmYes);
        st.handles.swap_confirm_yes = Some(vis);
    }
    if let Some(vis) = add_modal_button(
        g,
        world,
        pc,
        widget_tree,
        inner,
        "Cancel",
        1528.0,
        182.0,
        96.0,
        36.0,
        linear_color(COLOR_CONFLICT_CORAL, Some(0.92)),
        COLOR_TEXT_CREAM,
        13.0,
    ) {
        set_modal_button_visible(g, &vis, show_conflict_btns);
        st.registry.register(vis.btn, ModWidgetRole::ModalSwapConfirmNo);
        st.handles.swap_confirm_no = Some(vis);
    }

    // Transparent-background glowing controller/KB+M constellation floats directly in the starry night sky!
    // (No opaque mat_bg box and no curved stadium M_UI_Border_TextBG.)
    if let Some(d_canvas) =
        ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.CanvasPanel")
    {
        let _ = ue_bridge::add_child_to_canvas(g, inner, d_canvas, 832.0, 234.0, 800.0, 400.0);
        st.handles.diagram_canvas = ue_bridge::make_weak(g, d_canvas);
        rebuild_diagram_hotspots(g, world, widget_tree, st);
    }

    // Category fairy-light legend strip directly on the starry night sky (Y = 646..668, 0 box clipping)
    for (i, cat) in cats.iter().enumerate() {
        let lx = 838.0 + (i as f64) * 160.0;
        if let Some(dot) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
            ue_bridge::set_border_color(g, dot, linear_color(cat.linear_rgba(), Some(1.0)));
            ue_bridge::set_widget_visibility(g, dot, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = ue_bridge::add_child_to_canvas(g, inner, dot, lx, 650.0, 13.0, 13.0);
        }
        if let Some(ltxt) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
            ue_bridge::style_text_block(
                g,
                ltxt,
                cat.label(),
                COLOR_TEXT_STARLIGHT,
                12.0,
                true,
                text_justify::LEFT,
                false,
            );
            ue_bridge::set_widget_visibility(g, ltxt, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = ue_bridge::add_child_to_canvas(g, inner, ltxt, lx + 19.0, 647.0, 138.0, 20.0);
        }
    }

    // Callout tooltip inspector card in flat translucent midnight-glass (#1A253A @ 82%, Y = 678..828)
    if let Some(card) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_color(g, card, COLOR_CALLOUT_BG);
        ue_bridge::set_widget_visibility(g, card, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, card, 832.0, 678.0, 800.0, 150.0);
    }
    if let Some(card_rim) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_color(g, card_rim, COLOR_DIVIDER);
        ue_bridge::set_widget_visibility(g, card_rim, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, card_rim, 832.0, 678.0, 800.0, 1.5);
    }
    if let Some(chdr) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
        ue_bridge::style_text_block(
            g,
            chdr,
            "ACTIVE KEY / BUTTON INSPECTOR",
            COLOR_TEXT_WARM_GOLD,
            12.0,
            true,
            text_justify::LEFT,
            false,
        );
        ue_bridge::set_widget_visibility(g, chdr, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, chdr, 850.0, 690.0, 480.0, 20.0);
    }
    if let Some(ctxt) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
        ue_bridge::style_text_block(
            g,
            ctxt,
            &st.callout_tooltip,
            COLOR_TEXT_STARLIGHT,
            15.5,
            true,
            text_justify::LEFT,
            true,
        );
        ue_bridge::set_widget_visibility(g, ctxt, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, ctxt, 850.0, 720.0, 764.0, 96.0);
        st.handles.callout_text = ue_bridge::make_weak(g, ctxt);
        st.handles.last_callout_text = st.callout_tooltip.clone();
    }

    // --- Footer Action Bar (Y = 848..890, X = 220..1560, cleanly framed between bottom snowflakes!) ---
    if let Some(div) = ue_bridge::construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
        ue_bridge::set_border_color(g, div, COLOR_DIVIDER);
        ue_bridge::set_widget_visibility(g, div, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_bridge::add_child_to_canvas(g, inner, div, 220.0, 838.0, 1340.0, 1.5);
    }
    if let Some(vis) = add_modal_button(
        g,
        world,
        pc,
        widget_tree,
        inner,
        "Apply & Close",
        220.0,
        848.0,
        210.0,
        42.0,
        linear_color(COLOR_SUCCESS_MINT, Some(0.92)),
        COLOR_TEXT_ESPRESSO,
        14.0,
    ) {
        st.registry.register(vis.btn, ModWidgetRole::ModalCloseButton);
        st.handles.static_modal_buttons.push(vis);
    }
    if let Some(vis) = add_modal_button(
        g,
        world,
        pc,
        widget_tree,
        inner,
        "Unbind Selected",
        446.0,
        848.0,
        210.0,
        42.0,
        linear_color(ActionCategory::MenusUi.linear_rgba(), Some(0.90)),
        COLOR_TEXT_ESPRESSO,
        14.0,
    ) {
        st.registry.register(vis.btn, ModWidgetRole::ModalUnbindSelectedButton);
        st.handles.static_modal_buttons.push(vis);
    }
    if let Some(vis) = add_modal_button(
        g,
        world,
        pc,
        widget_tree,
        inner,
        "Reset Category",
        672.0,
        848.0,
        210.0,
        42.0,
        linear_color(COLOR_LISTEN_AMBER, Some(0.92)),
        COLOR_TEXT_ESPRESSO,
        14.0,
    ) {
        st.registry.register(vis.btn, ModWidgetRole::ModalResetCategoryButton);
        st.handles.static_modal_buttons.push(vis);
    }
    // Crisp v1.0.0 release badge centered cleanly in the open footer bay (X=996..1216, garland-safe)
    crate::ui::registry::ue_ui::add_version_badge(
        g,
        widget_tree,
        inner,
        996.0,
        853.0,
        220.0,
        32.0,
        &format!("LUTT-Coop v{MOD_VERSION}"),
    );
    if let Some(vis) = add_modal_button(
        g,
        world,
        pc,
        widget_tree,
        inner,
        "Reset All Defaults",
        1330.0,
        848.0,
        230.0,
        42.0,
        linear_color(COLOR_CONFLICT_CORAL, Some(0.92)),
        COLOR_TEXT_CREAM,
        14.0,
    ) {
        st.registry.register(vis.btn, ModWidgetRole::ModalResetDefaultsButton);
        st.handles.static_modal_buttons.push(vis);
    }
}

unsafe fn mount_remapper_modal(g: &EngineGlobals, st: &mut UiState) {
    if crate::sync::is_local_loading_screen() {
        st.visuals_dirty = true;
        return;
    }
    if ue_bridge::resolve_weak(g, st.handles.modal_root).is_some() {
        st.modal_open = true;
        return;
    }
    let Some(world) = ue_bridge::get_live_gworld(g) else {
        st.handles.mounted_via = "headless_state_only";
        return;
    };
    let Some(pc) = ue_bridge::get_primary_player_controller(g, world) else {
        st.handles.mounted_via = "headless_state_only";
        return;
    };

    // Reset handle tables before constructing a fresh modal.
    st.registry.clear_modal_entries();
    st.handles = LiveModalHandles::default();
    crate::ui::wake_main_menu_and_sync(g, false);

    // Bypass BP_UI_Manager_C::PushMenuF completely and mount directly via a plain
    // /Script/UMG.UserWidget + AddToViewport(100) + RemoveFromParent(). Calling PushMenuF
    // deactivates/hides W_MainMenu_C on the title screen, leaving the main menu permanently
    // invisible after closing the modal.
    let plain_cls = ue_bridge::find_or_load_class(g, "/Script/UMG.UserWidget");
    let Some(modal) = ue_bridge::create_user_widget(g, world, plain_cls, pc) else {
        st.handles.mounted_via = "create_failed_state_only";
        return;
    };
    build_remapper_modal_tree(g, world, pc, modal, st);
    if let Some(add_fn) = ue_bridge::find_fn_on_obj(g, modal, "AddToViewport") {
        let mut p = ue_bridge::DynParams::new();
        p.write_prop(g, add_fn, "ZOrder", 100i32);
        if p.call(g, modal, add_fn).is_ok() {
            st.handles.mounted_via = "UUserWidget::AddToViewport";
        } else {
            st.handles.mounted_via = "state_only";
        }
    } else {
        st.handles.mounted_via = "state_only";
    }

    st.handles.modal_root = ue_bridge::make_weak(g, modal);
    st.handles.post_mount_refresh_ticks = 3;
    st.modal_open = true;
    st.modal_esc_was_down = true;
    REMAP_MODAL_OPEN_FLAG.store(true, Ordering::Release);
    st.visuals_dirty = true;
    // Immediately apply initial glow/visual state so frame 1 is fully populated.
    update_remapper_modal_visuals(g, st);
    ue_bridge::play_wwise_sfx(g, world, SFX_OPEN);
    logger::info(
        "REMAP_UI",
        &format!(
            "modal_opened mount={} rooted_tex={} hotspots={} reg={}",
            st.handles.mounted_via,
            st.rooted_textures.len(),
            st.handles.hotspot_glows.len(),
            st.registry.entries.len()
        ),
    );
}

unsafe fn dismiss_reset_confirm_prompt(g: Option<&EngineGlobals>, st: &mut UiState) {
    if let Some(g) = g {
        if let Some(root) = ue_bridge::resolve_weak(g, st.handles.prompt_modal) {
            if let Some(rm_parent) = ue_bridge::find_fn_on_obj(g, root, "RemoveFromParent") {
                let mut p = ue_bridge::DynParams::new();
                let _ = p.call(g, root, rm_parent);
            }
        }
    }
    st.registry.clear_reset_confirm_entries();
    st.handles.prompt_modal = FWeakObjectPtr::INVALID;
}

unsafe fn push_reset_confirm_prompt(g: &EngineGlobals, st: &mut UiState) {
    dismiss_reset_confirm_prompt(Some(g), st);
    if crate::sync::is_local_loading_screen() {
        return;
    }
    let Some(world) = ue_bridge::get_live_gworld(g) else { return };
    let Some(pc) = ue_bridge::get_primary_player_controller(g, world) else { return };
    let Some(dlg) = crate::ui::registry::ue_ui::mount_night_sky_confirm_dialog(
        g,
        world,
        pc,
        "reset all controls to default?",
        "all custom keybinds, look invert, and toggles will reset.",
        "yes, reset",
        "cancel",
        true,
    ) else {
        return;
    };
    st.handles.prompt_modal = dlg.root;
    st.modal_esc_was_down = true;
    st.registry.register(dlg.yes_btn, ModWidgetRole::ModalResetConfirmYes);
    st.registry.register(dlg.no_btn, ModWidgetRole::ModalResetConfirmNo);
    ue_bridge::play_wwise_sfx(g, world, SFX_TRASH);
}

unsafe fn unmount_remapper_modal(g: &EngineGlobals, st: &mut UiState) {
    dismiss_reset_confirm_prompt(Some(g), st);
    let mounted_via = st.handles.mounted_via;
    let mut close_method = "none";
    if let Some(modal) = ue_bridge::resolve_weak(g, st.handles.modal_root) {
        // Plain /Script/UMG.UserWidget mounted directly via AddToViewport(100):
        // always remove ONLY via RemoveFromParent() so W_MainMenu_C stays 100% visible & active!
        if let Some(rm_parent) = ue_bridge::find_fn_on_obj(g, modal, "RemoveFromParent") {
            let mut p = ue_bridge::DynParams::new();
            let _ = p.call(g, modal, rm_parent);
            close_method = "RemoveFromParent";
        }
        if let Some(world) = ue_bridge::get_live_gworld(g) {
            ue_bridge::play_wwise_sfx(g, world, SFX_CLOSE);
        }
    }
    st.registry.clear_modal_entries();
    st.handles = LiveModalHandles::default();
    st.modal_open = false;
    REMAP_MODAL_OPEN_FLAG.store(false, Ordering::Release);
    st.capture_state = CaptureState::Inactive;
    CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
    let _ = crate::input::accessibility::flush_pressed_keys_on_modal_close(Some(g));
    crate::ui::wake_main_menu_and_sync(g, true);
    logger::info("REMAP_UI", &format!("modal_closed via={close_method} mounted_via={mounted_via}"));
}

unsafe fn update_remapper_modal_visuals(g: &EngineGlobals, st: &mut UiState) {
    if crate::sync::is_local_loading_screen() {
        return;
    }
    let Some(modal) = ue_bridge::resolve_weak(g, st.handles.modal_root) else {
        return;
    };
    if st.handles.rendered_diagram != Some(st.active_diagram) {
        if let (Some(world), Some(wt)) = (
            ue_bridge::get_live_gworld(g),
            ue_bridge::read_obj_prop(g, modal, "WidgetTree"),
        ) {
            rebuild_diagram_hotspots(g, world, wt, st);
        }
    }
    if st.handles.rendered_category != Some(st.active_category) {
        if let (Some(world), Some(wt)) = (
            ue_bridge::get_live_gworld(g),
            ue_bridge::read_obj_prop(g, modal, "WidgetTree"),
        ) {
            if let Some(pc) = ue_bridge::get_primary_player_controller(g, world) {
                rebuild_action_rows(g, world, pc, wt, st);
            }
        }
    }

    let solver = crate::input::get_solver_snapshot();
    let glows = compute_hotspot_glows_animated(
        st.active_diagram,
        &solver,
        st.highlight_mode,
        st.hover_key.as_deref(),
        &st.hover_keys,
        st.conflict_key.as_deref(),
        st.success_key.as_deref(),
        st.success_secondary_key.as_deref(),
        st.success_flash_remaining,
        &st.input_bursts,
        st.pulse_phase,
    );
    let mut scale_min = f32::INFINITY;
    let mut scale_max = f32::NEG_INFINITY;
    let mut alpha_min = f32::INFINITY;
    let mut alpha_max = f32::NEG_INFINITY;
    let mut distinct_scale_buckets: std::collections::HashSet<i32> = std::collections::HashSet::new();

    for (ue_key, weak_img) in &st.handles.hotspot_glows {
        if let Some(img) = ue_bridge::resolve_weak(g, *weak_img) {
            if let Some(glow) = glows.iter().find(|x| x.ue_key == ue_key.as_str()) {
                // Live 60 FPS twinkling Christmas-light halos on the #141C2B constellation sky.
                let visual_alpha = soft_glow_visual_alpha(glow.state_tag, glow.opacity);
                let visual_scale = glow.scale;
                if visual_alpha > 0.005 {
                    scale_min = scale_min.min(visual_scale);
                    scale_max = scale_max.max(visual_scale);
                    alpha_min = alpha_min.min(visual_alpha);
                    alpha_max = alpha_max.max(visual_alpha);
                    distinct_scale_buckets.insert((visual_scale * 1000.0).round() as i32);
                }
                ue_bridge::set_image_color(g, img, linear_color(glow.color_rgba, Some(visual_alpha)));
                ue_bridge::set_render_scale(g, img, visual_scale as f64);
            }
        }
    }
    st.twinkle_ticks = st.twinkle_ticks.saturating_add(1);
    if scale_min.is_finite() {
        st.live_scale_min = scale_min;
        st.live_scale_max = scale_max;
        st.live_alpha_min = alpha_min;
        st.live_alpha_max = alpha_max;
        st.twinkle_distinct_scales = distinct_scale_buckets.len();
    }

    let force_refresh = st.handles.post_mount_refresh_ticks > 0;
    if st.handles.post_mount_refresh_ticks > 0 {
        st.handles.post_mount_refresh_ticks -= 1;
    }

    if st.visuals_dirty || force_refresh {
        let cfg = crate::input::get_config_snapshot();

        if let Some(banner_border) = ue_bridge::resolve_weak(g, st.handles.status_banner_border) {
            let tint = match st.highlight_mode {
                DiagramHighlightMode::Listening => linear_color(COLOR_LISTEN_AMBER, Some(0.88)),
                DiagramHighlightMode::Success => linear_color(COLOR_SUCCESS_MINT, Some(0.88)),
                DiagramHighlightMode::Conflict => linear_color(COLOR_CONFLICT_CORAL, Some(0.90)),
                _ => COLOR_TWILIGHT_CARD,
            };
            ue_bridge::set_border_color(g, banner_border, tint);
        }
        if let Some(txt) = ue_bridge::resolve_weak(g, st.handles.status_banner_text) {
            let b_text_col = match st.highlight_mode {
                DiagramHighlightMode::Conflict => COLOR_TEXT_CREAM,
                DiagramHighlightMode::Listening | DiagramHighlightMode::Success => COLOR_TEXT_ESPRESSO,
                _ => COLOR_TEXT_WARM_GOLD,
            };
            ue_bridge::set_text_color(g, txt, b_text_col);
            if force_refresh || st.handles.last_banner_text != st.status_banner {
                let _ = ue_bridge::set_text_block(g, txt, &st.status_banner);
                st.handles.last_banner_text = st.status_banner.clone();
            }
        }
        if let Some(txt) = ue_bridge::resolve_weak(g, st.handles.callout_text) {
            ue_bridge::set_text_color(g, txt, COLOR_TEXT_STARLIGHT);
            if force_refresh || st.handles.last_callout_text != st.callout_tooltip {
                let _ = ue_bridge::set_text_block(g, txt, &st.callout_tooltip);
                st.handles.last_callout_text = st.callout_tooltip.clone();
            }
        }

        // Refresh category tabs (pastel glow on active tab, translucent midnight-glass on inactive)
        let active_cat = st.active_category;
        for (cat, vis) in &mut st.handles.category_tabs {
            let (fill, tcol) = if *cat == active_cat {
                (linear_color(cat.linear_rgba(), Some(0.92)), COLOR_TEXT_ESPRESSO)
            } else {
                (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
            };
            apply_modal_button_visual(g, vis, None, fill, tcol, force_refresh);
        }

        // Refresh platform picker pills (luminous sapphire + warm gold on active, midnight-glass + starlight on inactive)
        for (plat, vis) in &mut st.handles.platform_pills {
            let active = cfg.prompts.platform == *plat;
            let (fill, tcol) = if active {
                (COLOR_PILL_ACTIVE_DARK, COLOR_TEXT_WARM_GOLD)
            } else {
                (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
            };
            apply_modal_button_visual(g, vis, None, fill, tcol, force_refresh);
        }

        // Refresh Nintendo A/B toggle pill
        if let Some(vis) = &mut st.handles.nintendo_ab_btn {
            let on = cfg.prompts.nintendo_ab_swap;
            let lbl = if on { "A/B: ON" } else { "A/B: OFF" };
            let (fill, tcol) = if on {
                (linear_color(COLOR_LISTEN_AMBER, Some(0.92)), COLOR_TEXT_ESPRESSO)
            } else {
                (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
            };
            apply_modal_button_visual(g, vis, Some(lbl), fill, tcol, force_refresh);
        }

        // Refresh 4-way Look Invert pills
        for (id, vis) in &mut st.handles.invert_buttons {
            let lbl = format_invert_label(id, &cfg);
            let (fill, tcol) = if is_invert_active(id, &cfg) {
                (linear_color(COLOR_SUCCESS_MINT, Some(0.92)), COLOR_TEXT_ESPRESSO)
            } else {
                (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
            };
            apply_modal_button_visual(g, vis, Some(&lbl), fill, tcol, force_refresh);
        }

        // Refresh Accessibility Hold/Toggle pills
        for (id, vis) in &mut st.handles.accessibility_buttons {
            let (lbl, active) = format_accessibility_label(id, &cfg);
            let (fill, tcol) = if active {
                (linear_color(ActionCategory::Decorating.linear_rgba(), Some(0.92)), COLOR_TEXT_ESPRESSO)
            } else {
                (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
            };
            apply_modal_button_visual(g, vis, Some(&lbl), fill, tcol, force_refresh);
        }

        // Only show Conflict Swap / Cancel buttons while in Conflict mode.
        let show_conflict_btns = should_show_conflict_buttons(&st.capture_state, st.highlight_mode);
        if let Some(vis) = &mut st.handles.swap_confirm_yes {
            if force_refresh {
                let bc = vis.base_col;
                let tc = vis.text_col;
                apply_modal_button_visual(g, vis, None, bc, tc, true);
            }
            set_modal_button_visible(g, vis, show_conflict_btns);
        }
        if let Some(vis) = &mut st.handles.swap_confirm_no {
            if force_refresh {
                let bc = vis.base_col;
                let tc = vis.text_col;
                apply_modal_button_visual(g, vis, None, bc, tc, true);
            }
            set_modal_button_visible(g, vis, show_conflict_btns);
        }

        // Refresh static modal buttons post-mount (Close, Footer)
        if force_refresh {
            for vis in &mut st.handles.static_modal_buttons {
                let bc = vis.base_col;
                let tc = vis.text_col;
                apply_modal_button_visual(g, vis, None, bc, tc, true);
            }
        }

        // Refresh bidirectional row highlight cards (highlights left-list rows linked to hovered/clicked bulb)
        for (row_idx, weak_bg, default_col) in &st.handles.action_row_bgs {
            if let Some(bg) = ue_bridge::resolve_weak(g, *weak_bg) {
                let is_hi = st.highlighted_rows.contains(row_idx)
                    || st.hovered_row == Some(*row_idx)
                    || (st.highlight_mode == DiagramHighlightMode::Listening
                        && st.selected_row == Some(*row_idx));
                ue_bridge::set_border_color(
                    g,
                    bg,
                    if is_hi { COLOR_ROW_HIGHLIGHT } else { *default_col },
                );
            }
        }

        // Refresh action row labels (badges) & keybind pill labels in warm starlight cream
        for (row_idx, weak_txt, cached) in &mut st.handles.action_row_name_texts {
            if let Some(def) = ACTION_CATALOG.get(*row_idx) {
                let badge = format_accessibility_badge(def.badge_kind, &cfg);
                let desired = if badge.is_empty() {
                    def.display_name.to_string()
                } else {
                    format!("{} {}", def.display_name, badge)
                };
                if force_refresh || *cached != desired {
                    if let Some(txt) = ue_bridge::resolve_weak(g, *weak_txt) {
                        let _ = ue_bridge::set_text_block(g, txt, &desired);
                        ue_bridge::set_text_color(g, txt, COLOR_TEXT_STARLIGHT);
                    }
                    *cached = desired;
                }
            }
        }
        let active_diag = st.active_diagram;
        for (row_idx, dev, vis) in &mut st.handles.action_row_buttons {
            if let Some(def) = ACTION_CATALOG.get(*row_idx) {
                let sid = match dev {
                    DeviceSlot::Kbm => def.kbm_slot,
                    DeviceSlot::Gamepad => def.gamepad_slot,
                };
                if let Some(s) = sid {
                    let slot = ActionSlot::new(def.imc, def.action, s, *dev);
                    let disp = format_action_slot_badge(
                        &solver,
                        &slot,
                        active_diag,
                        cfg.prompts.nintendo_ab_swap,
                    );
                    let bc = vis.base_col;
                    let tc = vis.text_col;
                    apply_modal_button_visual(g, vis, Some(&disp), bc, tc, force_refresh);
                }
            }
        }
        st.visuals_dirty = false;
    }
}

/// Apply a captured keybind WITHOUT holding `UI_STATE` across `crate::input::*` mutations
/// (prevents same-thread re-entrant lock when `input::apply_bind` calls `on_controls_changed`).
fn apply_captured_key(slot: ActionSlot, new_key: String, g: Option<&EngineGlobals>) {
    let cfg = crate::input::get_config_snapshot();
    let check = crate::input::check_bind(&slot, Some(&new_key));
    let mut sfx_to_play: Option<&'static str> = None;

    match check {
        BindCheck::AntiSoftlockBlocked => {
            if let Ok(mut st) = ui_lock().lock() {
                st.highlight_mode = DiagramHighlightMode::Conflict;
                st.conflict_key = Some(new_key);
                st.status_banner = "pause / cancel must remain bound".to_string();
                st.capture_state = CaptureState::Inactive;
                st.visuals_dirty = true;
            }
            CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
            sfx_to_play = Some(SFX_TRASH);
        }
        BindCheck::Conflict(conflicts) if !cfg.accessibility.auto_swap_conflicts => {
            let other_name = conflicts
                .first()
                .map(|c| c.action.clone())
                .unwrap_or_else(|| "another action".to_string());
            if let Ok(mut st) = ui_lock().lock() {
                st.highlight_mode = DiagramHighlightMode::Conflict;
                st.conflict_key = Some(new_key.clone());
                let key_lbl = format_key_badge(&new_key, st.active_diagram);
                st.status_banner = format!("'{key_lbl}' bound to {other_name} — Swap or Cancel");
                st.capture_state = CaptureState::PendingConflict {
                    target_slot: slot,
                    new_key,
                    conflicts,
                };
                st.visuals_dirty = true;
            }
            CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
            sfx_to_play = Some(SFX_TRASH);
        }
        _ => {
            let swap = cfg.accessibility.auto_swap_conflicts;
            let old_key = crate::input::get_solver_snapshot()
                .get(&slot)
                .map(str::to_string);
            let res = crate::input::apply_bind(slot.clone(), Some(new_key.clone()), swap);
            let solver = crate::input::get_solver_snapshot();
            if let Ok(mut st) = ui_lock().lock() {
                match res {
                    Ok(applied_res) => {
                        st.highlight_mode = DiagramHighlightMode::Success;
                        st.success_key = Some(new_key.clone());
                        if !applied_res.swapped_with.is_empty() {
                            st.success_secondary_key = old_key;
                            st.swap_dual_sparkle_count =
                                st.swap_dual_sparkle_count.saturating_add(1);
                        } else {
                            st.success_secondary_key = None;
                        }
                        st.hover_key = Some(new_key.clone());
                        st.hover_keys.clear();
                        st.conflict_key = None;
                        st.success_flash_remaining = SUCCESS_FLASH_DURATION_SECS;
                        let key_lbl = format_key_badge(&new_key, st.active_diagram);
                        st.status_banner = format!("bound {} -> {key_lbl}", slot.action);
                        sfx_to_play = Some(SFX_POP);
                    }
                    Err(err) => {
                        st.highlight_mode = DiagramHighlightMode::Conflict;
                        st.status_banner = format!("bind failed: {err}");
                    }
                }
                st.capture_state = CaptureState::Inactive;
                st.callout_tooltip =
                    format_callout_tooltip(st.active_diagram, &solver, st.hover_key.as_deref());
                st.visuals_dirty = true;
            }
            CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
        }
    }

    if let (Some(gl), Some(sfx)) = (g, sfx_to_play) {
        unsafe {
            if let Some(w) = ue_bridge::get_live_gworld(gl) {
                ue_bridge::play_wwise_sfx(gl, w, sfx);
            }
        }
    }
}

unsafe fn poll_live_capture_keys(g: &EngineGlobals, dt: f32) {
    let (target_slot, action_label, mut cancel_hold_secs, mut elapsed_secs, prev_pressed, mut cancel_was_down) = {
        let Ok(st) = ui_lock().lock() else { return };
        let CaptureState::Listening {
            target_slot,
            action_label,
            cancel_hold_secs,
            elapsed_secs,
        } = st.capture_state.clone()
        else {
            return;
        };
        (
            target_slot,
            action_label,
            cancel_hold_secs,
            elapsed_secs,
            st.last_pressed_keys.clone(),
            st.cancel_key_was_down,
        )
    };
    elapsed_secs += dt;
    let Some(world) = ue_bridge::get_live_gworld(g) else { return };
    let Some(pc) = ue_bridge::get_primary_player_controller(g, world) else { return };

    let candidates = match target_slot.device {
        DeviceSlot::Kbm => KBM_CAPTURE_KEYS,
        DeviceSlot::Gamepad => GAMEPAD_CAPTURE_KEYS,
    };
    let mut pressed = Vec::new();
    for &k in candidates {
        if ue_bridge::is_input_key_down(g, pc, k) {
            pressed.push(k.to_string());
        }
    }

    let outcome = advance_capture_step(
        target_slot.device,
        &pressed,
        &prev_pressed,
        &mut cancel_hold_secs,
        &mut cancel_was_down,
        dt,
    );

    if let Ok(mut st) = ui_lock().lock() {
        st.last_pressed_keys = pressed;
        st.cancel_key_was_down = cancel_was_down;
        match &outcome {
            CaptureStepOutcome::StillListening => {
                st.capture_state = CaptureState::Listening {
                    target_slot: target_slot.clone(),
                    action_label,
                    cancel_hold_secs,
                    elapsed_secs,
                };
            }
            CaptureStepOutcome::CancelledByHold => {
                st.capture_state = CaptureState::Inactive;
                st.modal_esc_was_down = true;
                st.highlight_mode = DiagramHighlightMode::Idle;
                st.status_banner = "remap cancelled".to_string();
                st.visuals_dirty = true;
            }
            CaptureStepOutcome::CapturedKey(_) => {}
        }
    }

    match outcome {
        CaptureStepOutcome::StillListening => {}
        CaptureStepOutcome::CancelledByHold => {
            CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
            ue_bridge::play_wwise_sfx(g, world, SFX_CLOSE);
        }
        CaptureStepOutcome::CapturedKey(key) => {
            apply_captured_key(target_slot, key, Some(g));
        }
    }
}

/// Live physical input mirror: when the modal is open and idle, pressing any real key,
/// mouse button, or gamepad button flashes that constellation bulb immediately with a crisp
/// warm-white twinkle burst (1.25x -> 1.0x decay over 0.18s) so players can test inputs live!
unsafe fn poll_live_input_mirror(g: &EngineGlobals, dt: f32) {
    let (active_diag, prev_pressed, sfx_ready) = {
        let Ok(mut st) = ui_lock().lock() else { return };
        if st.mirror_sfx_cooldown > 0.0 {
            st.mirror_sfx_cooldown = (st.mirror_sfx_cooldown - dt).max(0.0);
        }
        (
            st.active_diagram,
            st.mirror_prev_pressed.clone(),
            st.mirror_sfx_cooldown <= 0.0,
        )
    };
    let Some(world) = ue_bridge::get_live_gworld(g) else { return };
    let Some(pc) = ue_bridge::get_primary_player_controller(g, world) else { return };

    let asset = lutt_assets::diagram(active_diag);
    let mut now_pressed = Vec::new();
    let mut newly_pressed = Vec::new();
    for spot in asset.hotspots {
        if ue_bridge::is_input_key_down(g, pc, spot.ue_key) {
            now_pressed.push(spot.ue_key.to_string());
            if !prev_pressed.iter().any(|k| k == spot.ue_key) {
                newly_pressed.push(spot.ue_key.to_string());
            }
        }
    }

    let play_chime = !newly_pressed.is_empty() && sfx_ready;
    let solver = if !newly_pressed.is_empty() {
        Some(crate::input::get_solver_snapshot())
    } else {
        None
    };

    if let Ok(mut st) = ui_lock().lock() {
        st.mirror_prev_pressed = now_pressed;
        for k in &newly_pressed {
            st.input_bursts.insert(k.clone(), INPUT_MIRROR_BURST_SECS);
            st.last_mirrored_key = Some(k.clone());
            st.input_mirror_burst_count = st.input_mirror_burst_count.saturating_add(1);
        }
        if let (Some(last_k), Some(sol)) = (newly_pressed.last(), solver.as_ref()) {
            if matches!(
                st.highlight_mode,
                DiagramHighlightMode::Idle | DiagramHighlightMode::Hover
            ) {
                let matched_rows =
                    find_action_row_indices_for_key(sol, st.active_diagram, last_k);
                if !matched_rows.is_empty() {
                    st.highlighted_rows = matched_rows;
                }
                st.callout_tooltip =
                    format_callout_tooltip(st.active_diagram, sol, Some(last_k));
                st.visuals_dirty = true;
            }
        }
        if play_chime {
            st.mirror_sfx_cooldown = 0.08;
        }
    }

    if play_chime {
        ue_bridge::play_wwise_sfx(g, world, SFX_HOVER);
    }
}

/// Dispatch a UI action strictly WITHOUT holding `UI_STATE` across `crate::input::*` mutations.
fn dispatch_ui_action(action: UiAction, globals: Option<&EngineGlobals>) {
    let play = |sfx: &str| {
        if let Some(g) = globals {
            unsafe {
                if let Some(w) = ue_bridge::get_live_gworld(g) {
                    ue_bridge::play_wwise_sfx(g, w, sfx);
                }
            }
        }
    };

    match action {
        UiAction::OpenModal => {
            if let Ok(mut st) = ui_lock().lock() {
                st.modal_open = true;
                REMAP_MODAL_OPEN_FLAG.store(true, Ordering::Release);
                if let Some(g) = globals {
                    unsafe { mount_remapper_modal(g, &mut st) };
                }
            }
        }
        UiAction::CloseModal => {
            if let Ok(mut st) = ui_lock().lock() {
                if let Some(g) = globals {
                    unsafe { unmount_remapper_modal(g, &mut st) };
                } else {
                    st.modal_open = false;
                    REMAP_MODAL_OPEN_FLAG.store(false, Ordering::Release);
                    st.capture_state = CaptureState::Inactive;
                    CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
                }
            }
        }
        UiAction::SelectCategory(cat) => {
            if let Ok(mut st) = ui_lock().lock() {
                st.active_category = cat;
                st.visuals_dirty = true;
            }
            play(SFX_TAB);
        }
        UiAction::SelectPlatform(plat) => {
            let _ = crate::input::set_prompt_platform(plat);
            let solver = crate::input::get_solver_snapshot();
            if let Ok(mut st) = ui_lock().lock() {
                st.active_diagram = prompt_platform_to_diagram(plat);
                st.callout_tooltip =
                    format_callout_tooltip(st.active_diagram, &solver, st.hover_key.as_deref());
                if st.capture_state == CaptureState::Inactive
                    && st.highlight_mode != DiagramHighlightMode::Idle
                {
                    st.status_banner = format_preview_status_banner(
                        st.highlight_mode,
                        st.active_diagram,
                        st.hover_key.as_deref(),
                        st.conflict_key.as_deref(),
                        false,
                    );
                }
                st.visuals_dirty = true;
            }
            play(SFX_TAB);
        }
        UiAction::ToggleNintendoSwap => {
            let cur = crate::input::get_config_snapshot().prompts.nintendo_ab_swap;
            let _ = crate::input::set_nintendo_ab_swap(!cur);
            if let Ok(mut st) = ui_lock().lock() {
                st.visuals_dirty = true;
            }
            play(SFX_POP);
        }
        UiAction::ToggleInvert(id) => {
            let mut look = crate::input::get_config_snapshot().look;
            match id {
                "mouse_y" => look.mouse_invert_y = !look.mouse_invert_y,
                "mouse_x" => look.mouse_invert_x = !look.mouse_invert_x,
                "ctrl_y" => look.controller_invert_y = !look.controller_invert_y,
                "ctrl_x" => look.controller_invert_x = !look.controller_invert_x,
                "stick_25d" => look.invert_25d_stick_cursor = !look.invert_25d_stick_cursor,
                _ => {}
            }
            let _ = crate::input::set_look_invert(look);
            if let Ok(mut st) = ui_lock().lock() {
                st.visuals_dirty = true;
            }
            play(SFX_POP);
        }
        UiAction::CycleAccessibility(id) => {
            let mut acc = crate::input::get_config_snapshot().accessibility;
            match id {
                "sprint" => {
                    acc.sprint_mode = match acc.sprint_mode {
                        SprintMode::Hold => SprintMode::Toggle,
                        SprintMode::Toggle => SprintMode::ToggleAutoStop,
                        SprintMode::ToggleAutoStop => SprintMode::Hold,
                    };
                }
                "aim" => {
                    acc.aim_mode = match acc.aim_mode {
                        HoldToggleMode::Hold => HoldToggleMode::Toggle,
                        HoldToggleMode::Toggle => HoldToggleMode::Hold,
                    };
                }
                "tips" => {
                    acc.tips_mode = match acc.tips_mode {
                        HoldToggleMode::Hold => HoldToggleMode::Toggle,
                        HoldToggleMode::Toggle => HoldToggleMode::Hold,
                    };
                }
                "skip" => {
                    acc.cutscene_skip_mode = match acc.cutscene_skip_mode {
                        CutsceneSkipInputMode::Hold => CutsceneSkipInputMode::SinglePress,
                        CutsceneSkipInputMode::SinglePress => CutsceneSkipInputMode::Hold,
                    };
                }
                "throw" => acc.throw_adjust_toggle = !acc.throw_adjust_toggle,
                "auto_swap" => acc.auto_swap_conflicts = !acc.auto_swap_conflicts,
                _ => {}
            }
            let _ = crate::input::set_accessibility(acc);
            if let Ok(mut st) = ui_lock().lock() {
                st.visuals_dirty = true;
            }
            play(SFX_POP);
        }
        UiAction::StartCaptureForRow(row_idx, dev) => {
            if let Some(def) = ACTION_CATALOG.get(row_idx) {
                let sid = match dev {
                    DeviceSlot::Kbm => def.kbm_slot,
                    DeviceSlot::Gamepad => def.gamepad_slot,
                };
                if let Some(s) = sid {
                    let slot = ActionSlot::new(def.imc, def.action, s, dev);
                    let cur_key = crate::input::get_solver_snapshot().get(&slot).map(str::to_string);
                    if let Ok(mut st) = ui_lock().lock() {
                        st.selected_row = Some(row_idx);
                        st.hover_key = cur_key;
                        st.conflict_key = None;
                        st.highlight_mode = DiagramHighlightMode::Listening;
                        st.status_banner = format_listening_banner(def.display_name);
                        st.capture_state = CaptureState::Listening {
                            target_slot: slot,
                            action_label: def.display_name.to_string(),
                            cancel_hold_secs: 0.0,
                            elapsed_secs: 0.0,
                        };
                        st.cancel_key_was_down = false;
                        st.last_pressed_keys.clear();
                        st.visuals_dirty = true;
                    }
                    CAPTURE_ACTIVE_FLAG.store(true, Ordering::Release);
                    play(SFX_CLICK);
                }
            }
        }
        UiAction::ClickHotspot(ue_key) => {
            let listening_slot = ui_lock().lock().ok().and_then(|st| match &st.capture_state {
                CaptureState::Listening { target_slot, .. } => Some(target_slot.clone()),
                _ => None,
            });
            if let Some(slot) = listening_slot {
                apply_captured_key(slot, ue_key, globals);
            } else {
                let solver = crate::input::get_solver_snapshot();
                let mut started_remap = false;
                if let Ok(mut st) = ui_lock().lock() {
                    let matched_rows =
                        find_action_row_indices_for_key(&solver, st.active_diagram, &ue_key);
                    st.highlighted_rows = matched_rows.clone();
                    st.hover_key = Some(ue_key.clone());
                    st.hover_keys.clear();
                    st.callout_tooltip =
                        format_callout_tooltip(st.active_diagram, &solver, Some(&ue_key));

                    // Clicking a glowing (bound) bulb selects & highlights its action in the left list
                    // (switching category if needed) and starts remapping immediately!
                    if let Some(&first_row) = matched_rows.first() {
                        if let Some(def) = ACTION_CATALOG.get(first_row) {
                            let dev = if st.active_diagram == DiagramPlatform::KbmAnsi {
                                DeviceSlot::Kbm
                            } else {
                                DeviceSlot::Gamepad
                            };
                            let sid = match dev {
                                DeviceSlot::Kbm => def.kbm_slot,
                                DeviceSlot::Gamepad => def.gamepad_slot,
                            };
                            if let Some(s) = sid {
                                let slot = ActionSlot::new(def.imc, def.action, s, dev);
                                st.active_category = def.category;
                                st.selected_row = Some(first_row);
                                st.hovered_row = Some(first_row);
                                st.conflict_key = None;
                                st.highlight_mode = DiagramHighlightMode::Listening;
                                st.status_banner = format_listening_banner(def.display_name);
                                st.capture_state = CaptureState::Listening {
                                    target_slot: slot,
                                    action_label: def.display_name.to_string(),
                                    cancel_hold_secs: 0.0,
                                    elapsed_secs: 0.0,
                                };
                                st.cancel_key_was_down = false;
                                st.last_pressed_keys.clear();
                                st.diagram_click_remap_starts =
                                    st.diagram_click_remap_starts.saturating_add(1);
                                started_remap = true;
                            }
                        }
                    }
                    if !started_remap {
                        st.highlight_mode = DiagramHighlightMode::Hover;
                        st.input_bursts
                            .insert(ue_key.clone(), INPUT_MIRROR_BURST_SECS);
                    }
                    st.visuals_dirty = true;
                }
                if started_remap {
                    CAPTURE_ACTIVE_FLAG.store(true, Ordering::Release);
                    play(SFX_CLICK);
                } else {
                    play(SFX_HOVER);
                }
            }
        }
        UiAction::ConfirmConflictSwap => {
            let pending = ui_lock().lock().ok().and_then(|st| match &st.capture_state {
                CaptureState::PendingConflict { target_slot, new_key, .. } => {
                    Some((target_slot.clone(), new_key.clone()))
                }
                _ => None,
            });
            if let Some((target_slot, new_key)) = pending {
                let prev_target_key = crate::input::get_solver_snapshot()
                    .get(&target_slot)
                    .map(str::to_string);
                let ok = crate::input::apply_bind(target_slot.clone(), Some(new_key.clone()), true)
                    .is_ok();
                if let Ok(mut st) = ui_lock().lock() {
                    if ok {
                        st.highlight_mode = DiagramHighlightMode::Success;
                        st.success_key = Some(new_key.clone());
                        st.success_secondary_key = prev_target_key;
                        st.hover_key = Some(new_key.clone());
                        st.hover_keys.clear();
                        st.conflict_key = None;
                        st.success_flash_remaining = SUCCESS_FLASH_DURATION_SECS;
                        st.swap_dual_sparkle_count =
                            st.swap_dual_sparkle_count.saturating_add(1);
                        st.status_banner =
                            format_swap_banner(&target_slot, &new_key, st.active_diagram);
                    }
                    st.capture_state = CaptureState::Inactive;
                    st.visuals_dirty = true;
                }
                if ok {
                    play(SFX_POP);
                }
            }
        }
        UiAction::CancelConflictSwap => {
            if let Ok(mut st) = ui_lock().lock() {
                st.capture_state = CaptureState::Inactive;
                st.conflict_key = None;
                st.highlight_mode = DiagramHighlightMode::Idle;
                st.status_banner = "swap cancelled".to_string();
                st.visuals_dirty = true;
            }
            play(SFX_CLICK);
        }
        UiAction::RequestResetDefaults => {
            if let Ok(mut st) = ui_lock().lock() {
                st.capture_state = CaptureState::PendingResetConfirm;
                st.status_banner = "confirm reset all controls to default?".to_string();
                st.visuals_dirty = true;
                if let Some(g) = globals {
                    unsafe { push_reset_confirm_prompt(g, &mut st) };
                }
            }
        }
        UiAction::ConfirmResetDefaults => {
            let _ = crate::input::reset_all_defaults();
            if let Ok(mut st) = ui_lock().lock() {
                unsafe { dismiss_reset_confirm_prompt(globals, &mut st) };
                st.capture_state = CaptureState::Inactive;
                st.conflict_key = None;
                st.highlight_mode = DiagramHighlightMode::Success;
                st.success_flash_remaining = SUCCESS_FLASH_DURATION_SECS;
                st.status_banner = "all controls reset to stock defaults".to_string();
                st.visuals_dirty = true;
            }
            play(SFX_POP);
        }
        UiAction::CancelResetDefaults => {
            if let Ok(mut st) = ui_lock().lock() {
                unsafe { dismiss_reset_confirm_prompt(globals, &mut st) };
                st.capture_state = CaptureState::Inactive;
                st.status_banner = "reset cancelled".to_string();
                st.visuals_dirty = true;
            }
            play(SFX_CLICK);
        }
        UiAction::ResetCurrentCategory => {
            let cat = ui_lock()
                .lock()
                .map(|st| st.active_category)
                .unwrap_or(ActionCategory::Movement);
            let _ = crate::input::reset_category(cat);
            if let Ok(mut st) = ui_lock().lock() {
                st.highlight_mode = DiagramHighlightMode::Success;
                st.success_flash_remaining = SUCCESS_FLASH_DURATION_SECS;
                st.status_banner = format!("reset {} defaults", cat.label());
                st.visuals_dirty = true;
            }
            play(SFX_POP);
        }
        UiAction::UnbindSelected => {
            let target = ui_lock().lock().ok().and_then(|st| {
                let row_idx = st.selected_row?;
                let def = ACTION_CATALOG.get(row_idx)?;
                let dev = if st.active_diagram == DiagramPlatform::KbmAnsi {
                    DeviceSlot::Kbm
                } else {
                    DeviceSlot::Gamepad
                };
                let sid = match dev {
                    DeviceSlot::Kbm => def.kbm_slot,
                    DeviceSlot::Gamepad => def.gamepad_slot,
                }?;
                Some((def.display_name, ActionSlot::new(def.imc, def.action, sid, dev)))
            });
            if let Some((display_name, slot)) = target {
                let applied = matches!(crate::input::apply_bind(slot, None, false), Ok(r) if r.applied);
                if let Ok(mut st) = ui_lock().lock() {
                    if applied {
                        st.status_banner = format!("unbound {display_name}");
                        st.highlight_mode = DiagramHighlightMode::Idle;
                    } else {
                        st.status_banner = "pause / cancel must remain bound".to_string();
                        st.highlight_mode = DiagramHighlightMode::Conflict;
                    }
                    st.visuals_dirty = true;
                }
                play(SFX_TRASH);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public interface used by input/mod.rs and rpc.rs
// ---------------------------------------------------------------------------

pub fn init(globals: &'static EngineGlobals) {
    let _ = UI_GLOBALS.set(globals);
    let cfg = crate::input::get_config_snapshot();
    if let Ok(mut st) = ui_lock().lock() {
        st.initialized = true;
        st.active_diagram = prompt_platform_to_diagram(cfg.prompts.platform);
        st.visuals_dirty = true;
    }
    logger::info("REMAP_UI", "initialized=true");
}

pub fn shutdown() {
    CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
    REMAP_MODAL_OPEN_FLAG.store(false, Ordering::Release);
    MOD_ROW_INTERACTION_ACTIVE.store(false, Ordering::Release);
    UI_LIVE_TICKS.store(0, Ordering::Release);
    if let Ok(mut st) = ui_lock().lock() {
        if let Some(g) = UI_GLOBALS.get().copied() {
            unsafe { unmount_remapper_modal(g, &mut st) };
        }
        st.pending_cmds.clear();
        st.initialized = false;
    }
    ue_bridge::clear_object_cache();
}

pub fn on_game_tick(delta_seconds: f32) {
    let dt = crate::sync::sanitize_dt(delta_seconds, 0.1);
    UI_LIVE_TICKS.fetch_add(1, Ordering::Relaxed);
    MOD_ROW_INTERACTION_ACTIVE.store(false, Ordering::Release);

    let Some(g) = UI_GLOBALS.get().copied() else {
        return;
    };
    unsafe { ue_bridge::refresh_fname_cache(g) };

    let mut click_replies: Vec<std::sync::mpsc::SyncSender<Result<String, String>>> = Vec::new();
    let queued_clicks: Vec<RemapClickReq> = pending_remap_clicks()
        .try_lock()
        .map(|mut q| q.drain(..).collect())
        .unwrap_or_default();
    for (role_query, tx) in queued_clicks {
        let resolved: Option<*mut UObject> = ui_lock().try_lock().ok().and_then(|st| {
            let (weak, _) = st
                .registry
                .entries
                .values()
                .find(|(_, r)| remap_role_matches_query(r, &role_query))?;
            unsafe { ue_bridge::resolve_weak(g, *weak) }
        });
        match resolved {
            Some(btn_ptr) => match unsafe { crate::ui::invoke_hooked_button_click(g, btn_ptr) } {
                Ok(_) => click_replies.push(tx),
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            },
            None => {
                let _ = tx.send(Err(format!(
                    "no live mounted remapper button matched role='{role_query}'"
                )));
            }
        }
    }

    let cmd_gen = UI_CMD_GEN.load(Ordering::Acquire);
    let drained_cmds: Vec<PendingUiCommand> = {
        let Ok(mut st) = ui_lock().lock() else { return };
        st.pulse_phase = (st.pulse_phase + dt) % 628.3185;
        if st.success_flash_remaining > 0.0 {
            st.success_flash_remaining = (st.success_flash_remaining - dt).max(0.0);
            if st.success_flash_remaining == 0.0 {
                st.success_secondary_key = None;
                if st.highlight_mode == DiagramHighlightMode::Success {
                    st.highlight_mode = DiagramHighlightMode::Idle;
                    st.visuals_dirty = true;
                }
            }
        }
        if !st.input_bursts.is_empty() {
            st.input_bursts.retain(|_, rem| {
                *rem = (*rem - dt).max(0.0);
                *rem > 0.0
            });
        }
        st.pending_cmds.drain(..).collect()
    };

    for cmd in drained_cmds {
        match cmd {
            PendingUiCommand::OpenModal => {
                if let Ok(mut st) = ui_lock().lock() {
                    unsafe { mount_remapper_modal(g, &mut st) };
                }
            }
            PendingUiCommand::CloseModal => {
                if let Ok(mut st) = ui_lock().lock() {
                    unsafe { unmount_remapper_modal(g, &mut st) };
                }
            }
            PendingUiCommand::RefreshVisuals => {
                if let Ok(mut st) = ui_lock().lock() {
                    st.visuals_dirty = true;
                }
            }
            PendingUiCommand::Action(act) => dispatch_ui_action(act, Some(g)),
        }
    }

    let (should_scan, modal_open, is_listening) = {
        let Ok(mut st) = ui_lock().lock() else { return };
        st.scan_cooldown_secs -= dt;
        let scan = if st.scan_cooldown_secs <= 0.0 {
            st.scan_cooldown_secs = 0.25;
            true
        } else {
            false
        };
        (
            scan,
            st.modal_open,
            matches!(st.capture_state, CaptureState::Listening { .. }),
        )
    };

    if should_scan && !crate::sync::is_local_loading_screen() {
        unsafe {
            if let Some(world) = crate::ui::registry::ue_ui::get_live_gworld(g) {
                if let Some(pc) = crate::ui::registry::ue_ui::get_primary_player_controller(g, world)
                {
                    if let Some(sz) = crate::ui::registry::ue_ui::get_viewport_size(g, pc) {
                        let sc = crate::ui::registry::ue_ui::get_viewport_scale(g, world);
                        crate::ui::registry::record_viewport_metrics(sz[0], sz[1], sc);
                    }
                }
            }
        }
        if let Ok(mut st) = ui_lock().lock() {
            unsafe {
                try_inject_pause_menu(g, &mut st);
                try_inject_controls_tab(g, &mut st);
            }
        }
    }

    if modal_open && !crate::sync::is_local_loading_screen() {
        let mut esc_action: Option<UiAction> = None;
        if !is_listening {
            if let Ok(mut st) = ui_lock().lock() {
                let esc_down = unsafe {
                    ue_bridge::get_live_gworld(g)
                        .and_then(|w| ue_bridge::get_primary_player_controller(g, w))
                        .is_some_and(|pc| {
                            crate::ui::registry::ue_ui::is_input_key_down(g, pc, "Escape")
                                || crate::ui::registry::ue_ui::is_input_key_down(
                                    g,
                                    pc,
                                    "Gamepad_FaceButton_Right",
                                )
                        })
                };
                if esc_down && !st.modal_esc_was_down {
                    st.modal_esc_was_down = true;
                    esc_action = match st.capture_state {
                        CaptureState::PendingResetConfirm => Some(UiAction::CancelResetDefaults),
                        CaptureState::PendingConflict { .. } => Some(UiAction::CancelConflictSwap),
                        CaptureState::Inactive => Some(UiAction::CloseModal),
                        CaptureState::Listening { .. } => None,
                    };
                } else if !esc_down {
                    st.modal_esc_was_down = false;
                }
            }
        }
        if let Some(act) = esc_action {
            dispatch_ui_action(act, Some(g));
        }
        if is_listening {
            unsafe { poll_live_capture_keys(g, dt) };
        } else {
            unsafe { poll_live_input_mirror(g, dt) };
        }
        if let Ok(mut st) = ui_lock().lock() {
            if st.modal_open {
                unsafe { update_remapper_modal_visuals(g, &mut st) };
            }
        }
    } else if crate::sync::is_local_loading_screen() {
        if let Ok(mut st) = ui_lock().lock() {
            if st.capture_state == CaptureState::PendingResetConfirm {
                unsafe { dismiss_reset_confirm_prompt(Some(g), &mut st) };
                st.capture_state = CaptureState::Inactive;
            }
        }
    }

    UI_APPLIED_GEN.store(cmd_gen, Ordering::Release);
    if !click_replies.is_empty() {
        let snap = snapshot_ui_json();
        for tx in click_replies {
            let _ = tx.send(Ok(snap.clone()));
        }
    }
}

/// `UObject::ProcessEvent` pre-hook for Save-Pollution Guard, Capture-Mode UI suppression,
/// and zero-delegate native UMG button dispatch. Returning `true` suppresses the UE call.
pub fn on_process_event(obj: *mut c_void, func: *mut c_void, parms: *mut c_void) -> bool {
    if obj.is_null() || func.is_null() {
        return false;
    }
    let Some(g) = UI_GLOBALS.get().copied() else {
        return false;
    };

    let func_obj = func as *const UObject;
    let obj_ptr = obj as *mut UObject;
    let fn_id = unsafe { (*func_obj).name_private.comparison_index };
    if fn_id == 0 {
        return false;
    }

    // 1. Capture-Mode UI navigation suppression (Escape/B/Tab/Enter/Arrows must not leak).
    if CAPTURE_ACTIVE_FLAG.load(Ordering::Acquire) {
        let preview_id = ue_bridge::FNAME_IDS.on_preview_key_down.load(Ordering::Relaxed);
        if preview_id != 0 && fn_id == preview_id {
            CAPTURE_NAV_SUPPRESSED.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        if let Some(pool) = unsafe { lutt_ue5::global_name_pool(g) } {
            if let Some(fname) = unsafe { pool.resolve_name((*func_obj).name_private) } {
                if fname.starts_with("InpActEvt_IA_UI_") || fname == "OnPreviewKeyDown" {
                    CAPTURE_NAV_SUPPRESSED.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
            }
        }
    }

    // 2. Save-Pollution Guard: NEVER allow mod-owned rows to call UpdateUserOptionWithNewValue.
    let upd_id = ue_bridge::FNAME_IDS.update_user_option.load(Ordering::Relaxed);
    let save_id = ue_bridge::FNAME_IDS.apply_and_save.load(Ordering::Relaxed);
    if (upd_id != 0 && fn_id == upd_id) || (save_id != 0 && fn_id == save_id) {
        let obj_is_mod = ui_lock()
            .try_lock()
            .ok()
            .map(|st| st.registry.contains_index(unsafe { (*obj_ptr).internal_index }))
            .unwrap_or(false);
        let hint = if !parms.is_null() {
            unsafe {
                let first_fname = *(parms as *const FName);
                lutt_ue5::global_name_pool(g).and_then(|p| p.resolve_name(first_fname))
            }
        } else {
            None
        };
        let fn_str = if fn_id == upd_id {
            "UpdateUserOptionWithNewValue"
        } else {
            "ApplyAndSaveResult"
        };
        if should_suppress_user_option_save(
            fn_str,
            obj_is_mod,
            MOD_ROW_INTERACTION_ACTIVE.load(Ordering::Acquire),
            hint.as_deref(),
        ) {
            SAVE_POLLUTION_SUPPRESSED.fetch_add(1, Ordering::Relaxed);
            return true;
        }
    }

    // 3. Zero-delegate mod widget event dispatch (only touches lock on watched UI callbacks).
    let ids = &ue_bridge::FNAME_IDS;
    let is_click = [
        ids.handle_btn_clicked.load(Ordering::Relaxed),
        ids.bp_on_clicked.load(Ordering::Relaxed),
        ids.on_clicked.load(Ordering::Relaxed),
    ]
    .iter()
    .any(|&id| id != 0 && id == fn_id);
    let is_hover = [
        ids.bp_on_hovered.load(Ordering::Relaxed),
        ids.on_hovered.load(Ordering::Relaxed),
    ]
    .iter()
    .any(|&id| id != 0 && id == fn_id);
    let is_prompt = {
        let id = ids.prompt_answered.load(Ordering::Relaxed);
        id != 0 && id == fn_id
    };
    let is_remove = {
        let id = ids.remove_from_stack.load(Ordering::Relaxed);
        id != 0 && id == fn_id
    };
    let is_sel = {
        let id = ids.selection_changed.load(Ordering::Relaxed);
        id != 0 && id == fn_id
    };

    if !(is_click || is_hover || is_prompt || is_remove || is_sel) {
        return false;
    }

    if let Ok(mut st) = ui_lock().try_lock() {
        if is_remove
            && !st.handles.modal_root.is_explicitly_null()
            && st.handles.modal_root.object_index == unsafe { (*obj_ptr).internal_index }
        {
            st.modal_open = false;
            REMAP_MODAL_OPEN_FLAG.store(false, Ordering::Release);
            st.capture_state = CaptureState::Inactive;
            CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
            return false;
        }

        let Some(role) = (unsafe { st.registry.lookup_live(g, obj_ptr) }).cloned() else {
            return false;
        };

        if matches!(role, ModWidgetRole::ControlsTabOptionRow(_)) {
            MOD_ROW_INTERACTION_ACTIVE.store(true, Ordering::Release);
            return false;
        }

        if is_prompt && matches!(role, ModWidgetRole::ModalPromptGeneric) {
            let confirmed = !parms.is_null() && unsafe { *(parms as *const u8) != 0 };
            if confirmed {
                st.pending_cmds
                    .push_back(PendingUiCommand::Action(UiAction::ConfirmResetDefaults));
            } else {
                st.pending_cmds
                    .push_back(PendingUiCommand::Action(UiAction::CancelResetDefaults));
            }
            return false;
        }

        if is_hover {
            // Only poll hover when the window is focused and capture is idle
            // so unfocused cursor drift or active Listening/Conflict states never clobber the inspector.
            if !should_accept_live_hover(
                &st.capture_state,
                st.highlight_mode,
                crate::win32::is_current_process_foreground(),
            ) {
                return false;
            }
            match role {
                ModWidgetRole::ModalDiagramHotspot(ue_key) => {
                    let solver = crate::input::get_solver_snapshot();
                    let matched_rows =
                        find_action_row_indices_for_key(&solver, st.active_diagram, &ue_key);
                    st.hover_key = Some(ue_key.clone());
                    st.hover_keys.clear();
                    st.highlighted_rows = matched_rows;
                    st.hovered_row = st.highlighted_rows.first().copied();
                    st.selected_row = st.hovered_row;
                    st.diagram_hover_events = st.diagram_hover_events.saturating_add(1);
                    st.highlight_mode = DiagramHighlightMode::Hover;
                    st.status_banner = format_preview_status_banner(
                        DiagramHighlightMode::Hover,
                        st.active_diagram,
                        Some(&ue_key),
                        None,
                        false,
                    );
                    st.callout_tooltip =
                        format_callout_tooltip(st.active_diagram, &solver, Some(&ue_key));
                    st.visuals_dirty = true;
                }
                ModWidgetRole::ModalActionBindButton { row_index, device } => {
                    if let Some(def) = ACTION_CATALOG.get(row_index) {
                        let solver = crate::input::get_solver_snapshot();
                        let sid = match device {
                            DeviceSlot::Kbm => def.kbm_slot,
                            DeviceSlot::Gamepad => def.gamepad_slot,
                        };
                        let nintendo_ab_swap =
                            crate::input::get_config_snapshot().prompts.nintendo_ab_swap;
                        let bound_for_btn = sid.and_then(|s| {
                            let slot = ActionSlot::new(def.imc, def.action, s, device);
                            effective_bound_key(&solver, &slot, nintendo_ab_swap)
                        });
                        let mut active_keys =
                            find_bound_keys_for_row(&solver, st.active_diagram, row_index);
                        if let Some(ref bk) = bound_for_btn {
                            if let Some(canon) =
                                canonical_hotspot_key_for_platform(st.active_diagram, bk)
                            {
                                if !active_keys.iter().any(|k| k == canon) {
                                    active_keys.push(canon.to_string());
                                }
                            }
                        }
                        st.selected_row = Some(row_index);
                        st.hovered_row = Some(row_index);
                        st.highlighted_rows = vec![row_index];
                        st.hover_key = active_keys.first().cloned().or(bound_for_btn);
                        st.hover_keys = active_keys;
                        st.row_hover_events = st.row_hover_events.saturating_add(1);
                        st.highlight_mode = DiagramHighlightMode::Hover;
                        st.status_banner = format_preview_status_banner(
                            DiagramHighlightMode::Hover,
                            st.active_diagram,
                            st.hover_key.as_deref(),
                            None,
                            false,
                        );
                        st.callout_tooltip = format_callout_tooltip(
                            st.active_diagram,
                            &solver,
                            st.hover_key.as_deref(),
                        );
                        st.visuals_dirty = true;
                    }
                }
                _ => {}
            }
            return false;
        }

        if is_click {
            if st.capture_state == CaptureState::PendingResetConfirm
                && !matches!(
                    role,
                    ModWidgetRole::ModalResetConfirmYes
                        | ModWidgetRole::ModalResetConfirmNo
                        | ModWidgetRole::ModalPromptGeneric
                )
            {
                return false;
            }
            let obj_idx = unsafe { (*obj_ptr).internal_index };
            let tick = UI_LIVE_TICKS.load(Ordering::Relaxed);
            let now_ms = crate::sync::catalog::now_unix_ms();
            if !st.click_dedup.should_accept(obj_idx, tick, now_ms) {
                return false;
            }
            let act = match role {
                ModWidgetRole::PauseControlsButton | ModWidgetRole::ControlsTabOpenModalButton => {
                    Some(UiAction::OpenModal)
                }
                ModWidgetRole::ModalCategoryTab(cat) => Some(UiAction::SelectCategory(cat)),
                ModWidgetRole::ModalPlatformPill(p) => Some(UiAction::SelectPlatform(p)),
                ModWidgetRole::ModalNintendoSwapToggle => Some(UiAction::ToggleNintendoSwap),
                ModWidgetRole::ModalInvertToggle(id) => Some(UiAction::ToggleInvert(id)),
                ModWidgetRole::ModalAccessibilityToggle(id) => {
                    Some(UiAction::CycleAccessibility(id))
                }
                ModWidgetRole::ModalActionBindButton { row_index, device } => {
                    Some(UiAction::StartCaptureForRow(row_index, device))
                }
                ModWidgetRole::ModalDiagramHotspot(k) => Some(UiAction::ClickHotspot(k)),
                ModWidgetRole::ModalSwapConfirmYes => Some(UiAction::ConfirmConflictSwap),
                ModWidgetRole::ModalSwapConfirmNo => Some(UiAction::CancelConflictSwap),
                ModWidgetRole::ModalResetConfirmYes => Some(UiAction::ConfirmResetDefaults),
                ModWidgetRole::ModalResetConfirmNo => Some(UiAction::CancelResetDefaults),
                ModWidgetRole::ModalResetCategoryButton => Some(UiAction::ResetCurrentCategory),
                ModWidgetRole::ModalResetDefaultsButton => Some(UiAction::RequestResetDefaults),
                ModWidgetRole::ModalUnbindSelectedButton => Some(UiAction::UnbindSelected),
                ModWidgetRole::ModalCloseButton => Some(UiAction::CloseModal),
                _ => None,
            };
            if let Some(a) = act {
                st.pending_cmds.push_back(PendingUiCommand::Action(a));
            }
        }
    }
    false
}

pub fn on_controls_changed() {
    let cfg = crate::input::get_config_snapshot();
    let solver = crate::input::get_solver_snapshot();
    if let Ok(mut st) = ui_lock().lock() {
        if st.handles.rendered_diagram.is_none() || cfg.prompts.platform != PromptPlatform::Auto {
            st.active_diagram = prompt_platform_to_diagram(cfg.prompts.platform);
        }
        st.callout_tooltip =
            format_callout_tooltip(st.active_diagram, &solver, st.hover_key.as_deref());
        if st.capture_state == CaptureState::Inactive
            && st.highlight_mode != DiagramHighlightMode::Idle
        {
            st.status_banner = format_preview_status_banner(
                st.highlight_mode,
                st.active_diagram,
                st.hover_key.as_deref(),
                st.conflict_key.as_deref(),
                false,
            );
        }
        st.visuals_dirty = true;
        st.pending_cmds.push_back(PendingUiCommand::RefreshVisuals);
    }
}

pub fn click_remap_widget(role: &str) -> Result<String, String> {
    if UI_GLOBALS.get().is_none() {
        return Err("UE globals not initialized".to_string());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    {
        let mut q = pending_remap_clicks()
            .lock()
            .map_err(|_| "remap click queue poisoned".to_string())?;
        q.push_back((role.trim().to_ascii_lowercase(), tx));
    }
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| "timed out waiting for game-thread remapper click".to_string())?
}

pub fn open_remapper_modal() -> Result<String, String> {
    let (reply, target_gen) = {
        let mut st = ui_lock().lock().map_err(|_| "UI lock poisoned".to_string())?;
        st.modal_open = true;
        REMAP_MODAL_OPEN_FLAG.store(true, Ordering::Release);
        st.visuals_dirty = true;
        if st.handles.mounted_via.is_empty() {
            st.handles.mounted_via = "queued";
        }
        st.pending_cmds.push_back(PendingUiCommand::OpenModal);
        let gen = UI_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        (
            format!(
                "open_queued:diagram={}:category={}",
                diagram_platform_str(st.active_diagram),
                st.active_category.label()
            ),
            gen,
        )
    };
    wait_for_ui_cmd_barrier(target_gen);
    Ok(reply)
}

pub fn close_remapper_modal() -> Result<String, String> {
    let target_gen = {
        let mut st = ui_lock().lock().map_err(|_| "UI lock poisoned".to_string())?;
        st.modal_open = false;
        REMAP_MODAL_OPEN_FLAG.store(false, Ordering::Release);
        st.capture_state = CaptureState::Inactive;
        CAPTURE_ACTIVE_FLAG.store(false, Ordering::Release);
        st.pending_cmds.push_back(PendingUiCommand::CloseModal);
        UI_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1
    };
    wait_for_ui_cmd_barrier(target_gen);
    Ok("close_queued".to_string())
}

pub fn set_ui_preview_state(
    diagram: Option<&str>,
    category: Option<&str>,
    hover_key: Option<&str>,
    mode: Option<&str>,
    conflict_key: Option<&str>,
) -> Result<String, String> {
    let solver = crate::input::get_solver_snapshot();
    let (reply, target_gen) = {
        let mut st = ui_lock().lock().map_err(|_| "UI lock poisoned".to_string())?;
        if let Some(d) = diagram {
            st.active_diagram = parse_diagram_platform(d)
                .ok_or_else(|| format!("unknown diagram platform '{d}'"))?;
        }
        if let Some(c) = category {
            st.active_category = parse_action_category(c)
                .ok_or_else(|| format!("unknown action category '{c}'"))?;
        }
        if let Some(h) = hover_key {
            let trimmed = h.trim();
            st.hover_key = if trimmed.is_empty() { None } else { Some(trimmed.to_string()) };
            st.hover_keys.clear();
            if let Some(ref hk) = st.hover_key {
                st.highlighted_rows =
                    find_action_row_indices_for_key(&solver, st.active_diagram, hk);
                st.hovered_row = st.highlighted_rows.first().copied();
                st.selected_row = st.hovered_row;
                st.diagram_hover_events = st.diagram_hover_events.saturating_add(1);
            } else {
                st.highlighted_rows.clear();
                st.hovered_row = None;
                st.selected_row = None;
            }
        }
        if let Some(m) = mode {
            let m_low = m.trim().to_ascii_lowercase();
            if m_low == "input_mirror" || m_low == "mirror" {
                let target_key = st
                    .hover_key
                    .clone()
                    .unwrap_or_else(|| "SpaceBar".to_string());
                st.input_bursts
                    .insert(target_key.clone(), INPUT_MIRROR_BURST_SECS);
                st.last_mirrored_key = Some(target_key.clone());
                st.input_mirror_burst_count = st.input_mirror_burst_count.saturating_add(1);
                st.highlight_mode = DiagramHighlightMode::Idle;
                st.status_banner = format_preview_status_banner(
                    st.highlight_mode,
                    st.active_diagram,
                    Some(&target_key),
                    None,
                    true,
                );
            } else {
                st.highlight_mode =
                    parse_highlight_mode(m).ok_or_else(|| format!("unknown highlight mode '{m}'"))?;
                if st.highlight_mode == DiagramHighlightMode::Success {
                    st.success_key = st.hover_key.clone();
                    st.success_secondary_key = conflict_key
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if st.success_secondary_key.is_some() {
                        st.swap_dual_sparkle_count =
                            st.swap_dual_sparkle_count.saturating_add(1);
                    }
                    st.success_flash_remaining = SUCCESS_FLASH_DURATION_SECS;
                }
                let eff_conflict = conflict_key.or(st.conflict_key.as_deref());
                let banner = format_preview_status_banner(
                    st.highlight_mode,
                    st.active_diagram,
                    st.hover_key.as_deref(),
                    eff_conflict,
                    false,
                );
                st.status_banner = banner;
            }
        }
        if let Some(ck) = conflict_key {
            st.conflict_key = if ck.trim().is_empty() { None } else { Some(ck.trim().to_string()) };
        }

        st.callout_tooltip =
            format_callout_tooltip(st.active_diagram, &solver, st.hover_key.as_deref());
        st.visuals_dirty = true;
        st.pending_cmds.push_back(PendingUiCommand::RefreshVisuals);
        let gen = UI_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        (
            format!(
                "preview_updated:diagram={}:category={}:mode={}",
                diagram_platform_str(st.active_diagram),
                st.active_category.label(),
                st.highlight_mode.as_str()
            ),
            gen,
        )
    };
    wait_for_ui_cmd_barrier(target_gen);
    Ok(reply)
}

pub fn snapshot_ui_json() -> String {
    let solver = crate::input::get_solver_snapshot();
    let Ok(st) = ui_lock().lock() else {
        return "{\"error\":\"ui_lock_poisoned\"}".to_string();
    };
    let asset = lutt_assets::diagram(st.active_diagram);
    let glows = compute_hotspot_glows_animated(
        st.active_diagram,
        &solver,
        st.highlight_mode,
        st.hover_key.as_deref(),
        &st.hover_keys,
        st.conflict_key.as_deref(),
        st.success_key.as_deref(),
        st.success_secondary_key.as_deref(),
        st.success_flash_remaining,
        &st.input_bursts,
        st.pulse_phase,
    );
    let active_glow_count = glows.iter().filter(|g| g.opacity > 0.01).count();
    let mut snap_smin = f32::INFINITY;
    let mut snap_smax = f32::NEG_INFINITY;
    let mut snap_amin = f32::INFINITY;
    let mut snap_amax = f32::NEG_INFINITY;
    let mut snap_buckets: std::collections::HashSet<i32> = std::collections::HashSet::new();
    for g in &glows {
        let va = soft_glow_visual_alpha(g.state_tag, g.opacity);
        if va > 0.005 {
            snap_smin = snap_smin.min(g.scale);
            snap_smax = snap_smax.max(g.scale);
            snap_amin = snap_amin.min(va);
            snap_amax = snap_amax.max(va);
            snap_buckets.insert((g.scale * 1000.0).round() as i32);
        }
    }
    let out_smin = if st.twinkle_ticks > 0 { st.live_scale_min } else if snap_smin.is_finite() { snap_smin } else { 1.0 };
    let out_smax = if st.twinkle_ticks > 0 { st.live_scale_max } else if snap_smax.is_finite() { snap_smax } else { 1.0 };
    let out_amin = if st.twinkle_ticks > 0 { st.live_alpha_min } else if snap_amin.is_finite() { snap_amin } else { 0.0 };
    let out_amax = if st.twinkle_ticks > 0 { st.live_alpha_max } else if snap_amax.is_finite() { snap_amax } else { 0.0 };
    let out_distinct = if st.twinkle_ticks > 0 { st.twinkle_distinct_scales } else { snap_buckets.len() };

    let sample_glows: Vec<String> = glows
        .iter()
        .filter(|g| g.opacity > 0.01)
        .take(12)
        .map(|g| {
            let va = soft_glow_visual_alpha(g.state_tag, g.opacity);
            format!(
                "{{\"ue_key\":{},\"label\":{},\"state\":{},\"rgba\":[{:.3},{:.3},{:.3},{:.3}],\"opacity\":{:.3},\"visual_alpha\":{:.3},\"scale\":{:.3}}}",
                json_str(g.ue_key),
                json_str(g.display_label),
                json_str(g.state_tag),
                g.color_rgba[0],
                g.color_rgba[1],
                g.color_rgba[2],
                g.color_rgba[3],
                g.opacity,
                va,
                g.scale
            )
        })
        .collect();
    let highlighted_rows_json: String = st
        .highlighted_rows
        .iter()
        .map(|r| r.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let active_bursts_json: String = st
        .input_bursts
        .iter()
        .filter(|(_, rem)| **rem > 0.0)
        .map(|(k, _)| json_str(k))
        .collect::<Vec<_>>()
        .join(",");
    let cap_tag = match &st.capture_state {
        CaptureState::Inactive => "inactive",
        CaptureState::Listening { .. } => "listening",
        CaptureState::PendingConflict { .. } => "pending_conflict",
        CaptureState::PendingResetConfirm => "pending_reset_confirm",
    };
    let opt_s = |o: Option<&str>| match o {
        Some(v) => json_str(v),
        None => "null".to_string(),
    };
    let (vp_size, vp_scale, vram_texs) = crate::ui::registry::snapshot_hidpi_telemetry();
    let vp_size_json = match vp_size {
        Some([w, h]) => format!("[{w:.1},{h:.1}]"),
        None => "null".to_string(),
    };
    let vp_scale_json = match vp_scale {
        Some(s) => format!("{s:.4}"),
        None => "null".to_string(),
    };
    let vram_textures_json: String = vram_texs
        .iter()
        .map(|(k, w, h)| format!("{}:[{},{}]", json_str(k), w, h))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        concat!(
            "{{",
            "\"initialized\":{},",
            "\"modal_open\":{},",
            "\"mount_method\":{},",
            "\"active_diagram\":{},",
            "\"active_category\":{},",
            "\"highlight_mode\":{},",
            "\"hover_key\":{},",
            "\"conflict_key\":{},",
            "\"status_banner\":{},",
            "\"callout_tooltip\":{},",
            "\"capture_state\":{},",
            "\"pause_menu_detected\":{},",
            "\"pause_button_injections\":{},",
            "\"controls_tab_injections\":{},",
            "\"registered_mod_widgets\":{},",
            "\"save_pollution_suppressed\":{},",
            "\"capture_nav_suppressed\":{},",
            "\"diagram_width\":{},",
            "\"diagram_height\":{},",
            "\"hotspot_count\":{},",
            "\"active_glow_count\":{},",
            "\"rooted_textures\":{},",
            "\"action_catalog_count\":{},",
            "\"twilight_card_theme\":\"#141C2B\",",
            "\"menu_backdrop_theme\":\"night_sky_constellation\",",
            "\"pulse_phase\":{:.3},",
            "\"twinkle_ticks\":{},",
            "\"live_scale_min\":{:.3},",
            "\"live_scale_max\":{:.3},",
            "\"live_alpha_min\":{:.3},",
            "\"live_alpha_max\":{:.3},",
            "\"twinkle_distinct_scales\":{},",
            "\"highlighted_rows\":[{}],",
            "\"row_hover_events\":{},",
            "\"diagram_hover_events\":{},",
            "\"diagram_click_remap_starts\":{},",
            "\"input_mirror_burst_count\":{},",
            "\"active_input_bursts\":[{}],",
            "\"last_mirrored_key\":{},",
            "\"swap_dual_sparkle_count\":{},",
            "\"viewport_size\":{},",
            "\"viewport_scale\":{},",
            "\"vram_textures\":{{{}}},",
            "\"sample_glows\":[{}]",
            "}}"
        ),
        st.initialized,
        st.modal_open,
        json_str(if st.handles.mounted_via.is_empty() { "unmounted" } else { st.handles.mounted_via }),
        json_str(diagram_platform_str(st.active_diagram)),
        json_str(st.active_category.label()),
        json_str(st.highlight_mode.as_str()),
        opt_s(st.hover_key.as_deref()),
        opt_s(st.conflict_key.as_deref()),
        json_str(&st.status_banner),
        json_str(&st.callout_tooltip),
        json_str(cap_tag),
        st.pause_menu_detected,
        st.pause_button_injections,
        st.controls_tab_injections,
        st.registry.entries.len(),
        SAVE_POLLUTION_SUPPRESSED.load(Ordering::Relaxed),
        CAPTURE_NAV_SUPPRESSED.load(Ordering::Relaxed),
        asset.width,
        asset.height,
        asset.hotspots.len(),
        active_glow_count,
        st.rooted_textures.len(),
        ACTION_CATALOG.len(),
        st.pulse_phase,
        st.twinkle_ticks,
        out_smin,
        out_smax,
        out_amin,
        out_amax,
        out_distinct,
        highlighted_rows_json,
        st.row_hover_events,
        st.diagram_hover_events,
        st.diagram_click_remap_starts,
        st.input_mirror_burst_count,
        active_bursts_json,
        opt_s(st.last_mirrored_key.as_deref()),
        st.swap_dual_sparkle_count,
        vp_size_json,
        vp_scale_json,
        vram_textures_json,
        sample_glows.join(",")
    )
}

// Share the single crate-wide global UI/Input test mutex so debug & release parallel test runs
// across `input/mod.rs`, `input/remap_ui.rs`, `ui/mod.rs`, and `rpc.rs` are 100% deterministic.
#[cfg(test)]
pub(crate) use crate::ui::COOP_UI_TEST_MUTEX as UI_TEST_MUTEX;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotspot_glows_cover_idle_hover_listening_success_and_conflict() {
        let solver = InputConflictSolver::with_stock_defaults();

        // 1. Idle Overview: W (Movement #6EC6FF) & LeftMouseButton (Decorating #FFD166) glow softly
        let idle = compute_hotspot_glows(
            DiagramPlatform::KbmAnsi,
            &solver,
            DiagramHighlightMode::Idle,
            None,
            None,
            None,
            0.0,
            0.0,
        );
        let w_glow = idle.iter().find(|g| g.ue_key == "W").expect("W hotspot missing");
        assert_eq!(w_glow.state_tag, "idle_bound");
        assert_eq!(w_glow.color_rgba, ActionCategory::Movement.linear_rgba());
        assert!((w_glow.opacity - 0.35).abs() < 0.06);

        // 2. Listening (Amber #FFB703)
        let listen = compute_hotspot_glows(
            DiagramPlatform::KbmAnsi,
            &solver,
            DiagramHighlightMode::Listening,
            Some("SpaceBar"),
            None,
            None,
            0.0,
            0.2,
        );
        let sp = listen.iter().find(|g| g.ue_key == "SpaceBar").expect("SpaceBar hotspot");
        assert_eq!(sp.state_tag, "listening");
        assert_eq!(sp.color_rgba, COLOR_LISTEN_AMBER);
        assert!(sp.opacity > 0.70);

        // 3. Success Flash (Mint #7CE8B5)
        let ok = compute_hotspot_glows(
            DiagramPlatform::Ps5DualSense,
            &solver,
            DiagramHighlightMode::Success,
            Some("Gamepad_FaceButton_Bottom"),
            None,
            Some("Gamepad_FaceButton_Bottom"),
            0.8,
            0.1,
        );
        let cross = ok
            .iter()
            .find(|g| g.ue_key == "Gamepad_FaceButton_Bottom")
            .expect("PS Cross hotspot");
        assert_eq!(cross.state_tag, "success");
        assert_eq!(cross.color_rgba, COLOR_SUCCESS_MINT);

        // 4. Conflict pulses BOTH colliding keys in Coral (#FF595E)
        let conf = compute_hotspot_glows(
            DiagramPlatform::XboxSeries,
            &solver,
            DiagramHighlightMode::Conflict,
            Some("Gamepad_FaceButton_Bottom"),
            Some("Gamepad_FaceButton_Right"),
            None,
            0.0,
            0.05,
        );
        let a_btn = conf.iter().find(|g| g.ue_key == "Gamepad_FaceButton_Bottom").unwrap();
        let b_btn = conf.iter().find(|g| g.ue_key == "Gamepad_FaceButton_Right").unwrap();
        assert_eq!(a_btn.state_tag, "conflict");
        assert_eq!(b_btn.state_tag, "conflict");
        assert_eq!(a_btn.color_rgba, COLOR_CONFLICT_CORAL);
        assert_eq!(b_btn.color_rgba, COLOR_CONFLICT_CORAL);
    }

    #[test]
    fn save_pollution_guard_suppresses_mod_rows_only() {
        assert!(should_suppress_user_option_save(
            "UpdateUserOptionWithNewValue",
            true,
            false,
            None
        ));
        assert!(should_suppress_user_option_save(
            "UpdateUserOptionWithNewValue",
            false,
            true,
            None
        ));
        assert!(should_suppress_user_option_save(
            "ApplyAndSaveResult",
            false,
            false,
            Some("LUTT_MOD_MOUSE_INVERT_Y")
        ));
        // Vanilla stock option rows MUST NOT be suppressed!
        assert!(!should_suppress_user_option_save(
            "UpdateUserOptionWithNewValue",
            false,
            false,
            Some("MouseLookSensitivity")
        ));
        assert!(!should_suppress_user_option_save("OtherFunction", true, true, None));
    }

    #[test]
    fn capture_hold_escape_cancels_while_quick_tap_binds_escape() {
        let mut hold = 0.0;
        let mut was_down = false;
        let esc = vec!["Escape".to_string()];
        // Quick tap (< 0.6s) -> binds Escape
        assert_eq!(
            advance_capture_step(DeviceSlot::Kbm, &esc, &[], &mut hold, &mut was_down, 0.15),
            CaptureStepOutcome::StillListening
        );
        assert_eq!(
            advance_capture_step(DeviceSlot::Kbm, &[], &esc, &mut hold, &mut was_down, 0.016),
            CaptureStepOutcome::CapturedKey("Escape".to_string())
        );

        // Long hold (>= 0.6s) -> cancels capture
        assert_eq!(
            advance_capture_step(DeviceSlot::Kbm, &esc, &[], &mut hold, &mut was_down, 0.35),
            CaptureStepOutcome::StillListening
        );
        assert_eq!(
            advance_capture_step(DeviceSlot::Kbm, &esc, &esc, &mut hold, &mut was_down, 0.30),
            CaptureStepOutcome::CancelledByHold
        );

        // Device filter rejects Gamepad button while capturing KBM
        let pad_btn = vec!["Gamepad_FaceButton_Bottom".to_string()];
        assert_eq!(
            advance_capture_step(DeviceSlot::Kbm, &pad_btn, &[], &mut hold, &mut was_down, 0.016),
            CaptureStepOutcome::StillListening
        );
        // Accepts valid KBM key
        let k_f = vec!["F".to_string()];
        assert_eq!(
            advance_capture_step(DeviceSlot::Kbm, &k_f, &[], &mut hold, &mut was_down, 0.016),
            CaptureStepOutcome::CapturedKey("F".to_string())
        );
    }

    #[test]
    fn preview_rpc_and_snapshot_json_roundtrip() {
        let _guard = UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let open = open_remapper_modal().unwrap();
        assert!(open.contains("open_queued"));
        let prev = set_ui_preview_state(
            Some("switch"),
            Some("Decorating"),
            Some("Gamepad_RightTrigger"),
            Some("conflict"),
            Some("Gamepad_FaceButton_Right"),
        )
        .unwrap();
        assert!(prev.contains("switch_pro"));
        let snap = snapshot_ui_json();
        assert!(snap.contains(r#""modal_open":true"#));
        assert!(snap.contains(r#""active_diagram":"switch_pro""#));
        assert!(snap.contains(r#""highlight_mode":"conflict""#));
        let switch_asset = lutt_assets::diagram(DiagramPlatform::SwitchPro);
        let kbm_asset = lutt_assets::diagram(DiagramPlatform::KbmAnsi);
        assert!(kbm_asset.width >= 1024 && kbm_asset.height >= 512);
        assert!(snap.contains(&format!(r#""diagram_width":{}"#, switch_asset.width)));
        assert!(snap.contains(&format!(r#""diagram_height":{}"#, switch_asset.height)));
        assert!(snap.contains(r#""viewport_size":"#));
        assert!(snap.contains(r#""viewport_scale":"#));
        assert!(snap.contains(r#""vram_textures":{"#));
        let close = close_remapper_modal().unwrap();
        assert_eq!(close, "close_queued");
    }

    #[test]
    fn ui_actions_and_controls_changed_never_deadlock() {
        let _guard = UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _ = set_ui_preview_state(Some("kbm_ansi"), Some("CameraView"), Some(""), Some("idle"), Some(""));
        dispatch_ui_action(UiAction::SelectCategory(ActionCategory::CameraView), None);
        dispatch_ui_action(UiAction::ClickHotspot("RightMouseButton".to_string()), None);
        on_controls_changed();
        let snap = snapshot_ui_json();
        assert!(snap.contains(r#""active_category":"Camera & View""#), "snap={snap}");
        assert!(snap.contains(r#""hover_key":"RightMouseButton""#), "snap={snap}");
        dispatch_ui_action(UiAction::CancelConflictSwap, None);
        let snap2 = snapshot_ui_json();
        assert!(snap2.contains(r#""highlight_mode":"idle""#), "snap2={snap2}");
    }

    #[test]
    fn key_badges_invert_accessibility_labels_and_high_contrast_espresso() {
        assert_eq!(format_key_badge("SpaceBar", DiagramPlatform::KbmAnsi), "Space");
        assert_eq!(format_key_badge("LeftMouseButton", DiagramPlatform::KbmAnsi), "LMB");
        assert_eq!(format_key_badge("Gamepad_FaceButton_Bottom", DiagramPlatform::XboxSeries), "A");
        assert_eq!(format_key_badge("Gamepad_FaceButton_Bottom", DiagramPlatform::Ps5DualSense), "Cross");
        assert_eq!(format_key_badge("Gamepad_FaceButton_Bottom", DiagramPlatform::SwitchPro), "B");
        assert_eq!(format_key_badge("Gamepad_RightTrigger", DiagramPlatform::Ps5DualSense), "R2");
        assert_eq!(format_key_badge("Gamepad_RightTrigger", DiagramPlatform::SwitchPro), "ZR");

        let mut cfg = ControlsConfig::default();
        assert_eq!(format_invert_label("mouse_y", &cfg), "Mouse Inv-Y: OFF");
        cfg.look.mouse_invert_y = true;
        assert_eq!(format_invert_label("mouse_y", &cfg), "Mouse Inv-Y: ON");
        assert_eq!(format_accessibility_label("sprint", &cfg), ("Sprint: Hold".to_string(), false));
        cfg.accessibility.sprint_mode = SprintMode::Toggle;
        assert_eq!(format_accessibility_label("sprint", &cfg), ("Sprint: Toggle".to_string(), true));

        // Linear dark espresso (#3B2B23) must have very low luminance for crisp contrast on cream/sky.
        let lum = 0.2126 * COLOR_TEXT_ESPRESSO.r
            + 0.7152 * COLOR_TEXT_ESPRESSO.g
            + 0.0722 * COLOR_TEXT_ESPRESSO.b;
        assert!(lum < 0.05, "expected linear espresso luminance < 0.05, got {lum}");

        // Cozy midnight-glass #1A253A / #23324D cards & pills must have deep dark luminance,
        // while warm-gold (#FFD67A) & starlight-cream (#FFF6E5) ink pop with >10:1 contrast!
        let tw_lum = 0.2126 * COLOR_TWILIGHT_CARD.r
            + 0.7152 * COLOR_TWILIGHT_CARD.g
            + 0.0722 * COLOR_TWILIGHT_CARD.b;
        let pill_lum = 0.2126 * COLOR_PILL_INACTIVE.r
            + 0.7152 * COLOR_PILL_INACTIVE.g
            + 0.0722 * COLOR_PILL_INACTIVE.b;
        let gold_lum = 0.2126 * COLOR_TEXT_WARM_GOLD.r
            + 0.7152 * COLOR_TEXT_WARM_GOLD.g
            + 0.0722 * COLOR_TEXT_WARM_GOLD.b;
        let star_lum = 0.2126 * COLOR_TEXT_STARLIGHT.r
            + 0.7152 * COLOR_TEXT_STARLIGHT.g
            + 0.0722 * COLOR_TEXT_STARLIGHT.b;
        assert!(tw_lum < 0.03, "expected #1A253A midnight-glass luminance < 0.03, got {tw_lum}");
        assert!(pill_lum < 0.05, "expected #23324D pill luminance < 0.05, got {pill_lum}");
        assert!((gold_lum + 0.05) / (tw_lum + 0.05) > 10.0, "warm-gold on #1A253A contrast too low");
        assert!((star_lum + 0.05) / (pill_lum + 0.05) > 10.0, "starlight on #23324D contrast too low");

        // Soft fairy-light visual glow alphas stay easy on the eyes with zero harsh glare.
        let idle_lo = soft_glow_visual_alpha("idle_bound", 0.30);
        let idle_hi = soft_glow_visual_alpha("idle_bound", 0.40);
        let hover_a = soft_glow_visual_alpha("hover", 0.98);
        let listen_a = soft_glow_visual_alpha("listening", 1.0);
        let success_a = soft_glow_visual_alpha("success", 0.95);
        let conflict_a = soft_glow_visual_alpha("conflict", 1.0);
        let mirror_a = soft_glow_visual_alpha("input_mirror", 1.0);
        assert!((idle_lo - 0.14).abs() < 1e-4, "idle_lo={idle_lo}");
        assert!((idle_hi - 0.30).abs() < 1e-4, "idle_hi={idle_hi}");
        assert!(hover_a > 0.45 && hover_a <= 0.56, "hover_a={hover_a}");
        assert!(listen_a > 0.45 && listen_a <= 0.56, "listen_a={listen_a}");
        assert!(success_a > 0.45 && success_a <= 0.60, "success_a={success_a}");
        assert!(conflict_a > 0.45 && conflict_a <= 0.60, "conflict_a={conflict_a}");
        assert!(mirror_a > 0.60 && mirror_a <= 0.72, "mirror_a={mirror_a}");
        assert_eq!(soft_glow_visual_alpha("unbound", 1.0), 0.0);
    }

    #[test]
    fn constellation_60fps_twinkle_input_mirror_and_bidirectional_interactivity() {
        let _guard = UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let solver = InputConflictSolver::with_stock_defaults();
        let empty = HashMap::new();

        // 1. Staggered ambient fairy-light twinkle: distinct per-bulb scales in 0.97..=1.05 & alphas in 0.14..=0.30
        let idle = compute_hotspot_glows_animated(
            DiagramPlatform::KbmAnsi,
            &solver,
            DiagramHighlightMode::Idle,
            None,
            &[],
            None,
            None,
            None,
            0.0,
            &empty,
            1.25,
        );
        let bound_idle: Vec<_> = idle.iter().filter(|g| g.state_tag == "idle_bound").collect();
        assert!(bound_idle.len() >= 10, "expected >=10 bound idle bulbs");
        let mut scale_buckets = std::collections::HashSet::new();
        for g in &bound_idle {
            assert!((0.97..=1.051).contains(&g.scale), "idle scale out of bounds: {}", g.scale);
            let va = soft_glow_visual_alpha(g.state_tag, g.opacity);
            assert!((0.14..=0.301).contains(&va), "idle alpha out of bounds: {va}");
            scale_buckets.insert((g.scale * 1000.0).round() as i32);
        }
        assert!(scale_buckets.len() >= 5, "bulbs must twinkle out-of-phase, got {} buckets", scale_buckets.len());

        // 2. Live physical input mirror: 1.25x -> 1.0x warm-white burst over 0.18s
        let mut bursts = HashMap::new();
        bursts.insert("W".to_string(), INPUT_MIRROR_BURST_SECS);
        let peak = compute_hotspot_glows_animated(
            DiagramPlatform::KbmAnsi,
            &solver,
            DiagramHighlightMode::Idle,
            None,
            &[],
            None,
            None,
            None,
            0.0,
            &bursts,
            0.0,
        );
        let w_peak = peak.iter().find(|g| g.ue_key == "W").unwrap();
        assert_eq!(w_peak.state_tag, "input_mirror");
        assert_eq!(w_peak.color_rgba, COLOR_INPUT_BURST_WHITE);
        assert!((w_peak.scale - 1.25).abs() < 1e-3, "peak scale={}", w_peak.scale);

        bursts.insert("W".to_string(), INPUT_MIRROR_BURST_SECS * 0.5);
        let mid = compute_hotspot_glows_animated(
            DiagramPlatform::KbmAnsi,
            &solver,
            DiagramHighlightMode::Idle,
            None,
            &[],
            None,
            None,
            None,
            0.0,
            &bursts,
            0.0,
        );
        let w_mid = mid.iter().find(|g| g.ue_key == "W").unwrap();
        assert!(w_mid.scale < w_peak.scale && w_mid.scale > 1.05);

        // 3. Listening breathing pulse spans 0.96..=1.16; Success dual-swap blooms BOTH keys at 1.35x -> 1.0x
        let mut lmin = 2.0f32;
        let mut lmax = 0.0f32;
        for step in 0..40 {
            let phase = step as f32 * 0.05;
            let lg = compute_hotspot_glows(
                DiagramPlatform::KbmAnsi,
                &solver,
                DiagramHighlightMode::Listening,
                Some("SpaceBar"),
                None,
                None,
                0.0,
                phase,
            );
            let sp = lg.iter().find(|g| g.ue_key == "SpaceBar").unwrap();
            lmin = lmin.min(sp.scale);
            lmax = lmax.max(sp.scale);
        }
        assert!(lmin <= 0.97 && lmax >= 1.15, "listening breath range [{lmin}..{lmax}]");

        let dual = compute_hotspot_glows_animated(
            DiagramPlatform::XboxSeries,
            &solver,
            DiagramHighlightMode::Success,
            Some("Gamepad_FaceButton_Bottom"),
            &[],
            None,
            Some("Gamepad_FaceButton_Bottom"),
            Some("Gamepad_FaceButton_Right"),
            SUCCESS_FLASH_DURATION_SECS,
            &empty,
            0.0,
        );
        let a_s = dual.iter().find(|g| g.ue_key == "Gamepad_FaceButton_Bottom").unwrap();
        let b_s = dual.iter().find(|g| g.ue_key == "Gamepad_FaceButton_Right").unwrap();
        assert_eq!(a_s.state_tag, "success");
        assert_eq!(b_s.state_tag, "success");
        assert!((a_s.scale - 1.35).abs() < 1e-3 && (b_s.scale - 1.35).abs() < 1e-3);

        // 4. Bidirectional lookup & JSON animation telemetry fields
        let w_rows = find_action_row_indices_for_key(&solver, DiagramPlatform::KbmAnsi, "W");
        assert!(!w_rows.is_empty(), "W must map back to Move Forward row");
        let _ = set_ui_preview_state(Some("kbm_ansi"), None, Some("W"), Some("input_mirror"), None);
        let snap = snapshot_ui_json();
        assert!(snap.contains(r##""twilight_card_theme":"#141C2B""##), "snap={snap}");
        assert!(snap.contains(r#""menu_backdrop_theme":"night_sky_constellation""#), "snap={snap}");
        assert!(snap.contains(r#""input_mirror_burst_count":"#), "snap={snap}");
        assert!(snap.contains(r#""twinkle_distinct_scales":"#), "snap={snap}");
        assert!(snap.contains(r#""highlighted_rows":["#), "snap={snap}");
        let _ = set_ui_preview_state(Some("kbm_ansi"), None, Some(""), Some("idle"), Some(""));
    }

    #[test]
    fn status_banner_uses_friendly_key_badges_and_fits_single_line() {
        let _guard = UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());

        // 1. Platform-specific badge formatting in Listening / Hover / Success / Conflict / Mirror banners
        let xbox_listen = format_preview_status_banner(
            DiagramHighlightMode::Listening,
            DiagramPlatform::XboxSeries,
            Some("Gamepad_FaceButton_Bottom"),
            None,
            false,
        );
        assert!(xbox_listen.contains("(A)"), "xbox_listen={xbox_listen}");
        assert!(!xbox_listen.contains("Gamepad_"), "raw UE key leaked: {xbox_listen}");
        assert!(xbox_listen.chars().count() <= 54, "xbox_listen too long ({} chars): {xbox_listen}", xbox_listen.chars().count());

        let ps5_hover = format_preview_status_banner(
            DiagramHighlightMode::Hover,
            DiagramPlatform::Ps5DualSense,
            Some("Gamepad_RightShoulder"),
            None,
            false,
        );
        assert_eq!(ps5_hover, "inspecting R1");

        let switch_conflict = format_preview_status_banner(
            DiagramHighlightMode::Conflict,
            DiagramPlatform::SwitchPro,
            Some("Gamepad_RightTrigger"),
            Some("Gamepad_FaceButton_Right"),
            false,
        );
        assert_eq!(switch_conflict, "conflict: ZR <-> A — Swap or Cancel");
        assert!(!switch_conflict.contains("Gamepad_"));

        let kbm_mirror = format_preview_status_banner(
            DiagramHighlightMode::Idle,
            DiagramPlatform::KbmAnsi,
            Some("NumPadFive"),
            None,
            true,
        );
        assert_eq!(kbm_mirror, "live input mirror: Num 5");

        let ps5_success = format_preview_status_banner(
            DiagramHighlightMode::Success,
            DiagramPlatform::Ps5DualSense,
            Some("Gamepad_FaceButton_Bottom"),
            None,
            false,
        );
        assert_eq!(ps5_success, "bound preview -> Cross");

        // 2. Exhaustive single-line length & zero-raw-UE-name check across ALL 4 platforms & ALL hotspots
        for plat in [
            DiagramPlatform::KbmAnsi,
            DiagramPlatform::XboxSeries,
            DiagramPlatform::Ps5DualSense,
            DiagramPlatform::SwitchPro,
        ] {
            let asset = lutt_assets::diagram(plat);
            for spot in asset.hotspots {
                for (mode, mirror) in [
                    (DiagramHighlightMode::Listening, false),
                    (DiagramHighlightMode::Hover, false),
                    (DiagramHighlightMode::Success, false),
                    (DiagramHighlightMode::Conflict, false),
                    (DiagramHighlightMode::Idle, true),
                ] {
                    let banner = format_preview_status_banner(
                        mode,
                        plat,
                        Some(spot.ue_key),
                        Some("Gamepad_FaceButton_Right"),
                        mirror,
                    );
                    assert!(
                        !banner.contains("Gamepad_") && !banner.contains("SpaceBar") && !banner.contains("NumPad"),
                        "raw UE key leaked in {:?}/{:?} for {}: {banner}",
                        plat,
                        mode,
                        spot.ue_key
                    );
                    assert!(
                        banner.chars().count() <= 58,
                        "banner exceeds 1-line 58-char budget ({} chars) in {:?}/{:?}: {banner}",
                        banner.chars().count(),
                        plat,
                        mode
                    );
                }
            }
        }

        // 3. Every ACTION_CATALOG listening banner stays concise 1-line (<= 60 chars)
        for def in ACTION_CATALOG {
            let banner = format_listening_banner(def.display_name);
            assert!(
                banner.chars().count() <= 60,
                "action listening banner too long ({} chars): {banner}",
                banner.chars().count()
            );
        }

        // 4. Live RPC preview roundtrip produces formatted badge in JSON status_banner
        let _ = set_ui_preview_state(
            Some("xbox"),
            Some("Movement"),
            Some("Gamepad_FaceButton_Bottom"),
            Some("listening"),
            None,
        )
        .unwrap();
        let snap = snapshot_ui_json();
        assert!(snap.contains("(A)"), "expected formatted A in snap={snap}");
        assert!(!snap.contains(r#""status_banner":"press any key"#), "old verbose banner leaked");
        assert!(
            !snap.split(r#""status_banner":"#).nth(1).unwrap_or("").split('"').nth(1).unwrap_or("").contains("Gamepad_"),
            "raw Gamepad_ key leaked in status_banner: {snap}"
        );
        let _ = set_ui_preview_state(Some("kbm_ansi"), None, Some(""), Some("idle"), Some(""));
    }

    #[test]
    fn nintendo_ab_swap_updates_inspector_action_lookup() {
        let solver = InputConflictSolver::with_stock_defaults();
        let (_, normal_bottom) = find_actions_for_key_with_swap(
            &solver,
            DiagramPlatform::SwitchPro,
            "Gamepad_FaceButton_Bottom",
            false,
        );
        let (_, normal_right) = find_actions_for_key_with_swap(
            &solver,
            DiagramPlatform::SwitchPro,
            "Gamepad_FaceButton_Right",
            false,
        );
        assert!(
            normal_bottom.iter().any(|s| s.contains("Confirm")),
            "expected Confirm on Bottom normally: {normal_bottom:?}"
        );
        assert!(
            normal_right.iter().any(|s| s.contains("Cancel") || s.contains("Back")),
            "expected Cancel/Back on Right normally: {normal_right:?}"
        );

        let (_, swapped_bottom) = find_actions_for_key_with_swap(
            &solver,
            DiagramPlatform::SwitchPro,
            "Gamepad_FaceButton_Bottom",
            true,
        );
        let (_, swapped_right) = find_actions_for_key_with_swap(
            &solver,
            DiagramPlatform::SwitchPro,
            "Gamepad_FaceButton_Right",
            true,
        );
        assert!(
            swapped_right.iter().any(|s| s.contains("Confirm")),
            "expected Confirm on Right when swapped: {swapped_right:?}"
        );
        assert!(
            swapped_bottom.iter().any(|s| s.contains("Cancel") || s.contains("Back")),
            "expected Cancel/Back on Bottom when swapped: {swapped_bottom:?}"
        );
    }

    #[test]
    fn nintendo_ab_swap_updates_action_table_badges() {
        let solver = InputConflictSolver::with_stock_defaults();
        let confirm = ActionSlot::new(
            ImcContext::UserInterface,
            "IA_UI_Confirm",
            "gamepad",
            DeviceSlot::Gamepad,
        );
        let cancel = ActionSlot::new(
            ImcContext::UserInterface,
            "IA_UI_Cancel",
            "gamepad",
            DeviceSlot::Gamepad,
        );

        assert_eq!(
            format_action_slot_badge(&solver, &confirm, DiagramPlatform::SwitchPro, false),
            "B"
        );
        assert_eq!(
            format_action_slot_badge(&solver, &cancel, DiagramPlatform::SwitchPro, false),
            "A"
        );
        assert_eq!(
            format_action_slot_badge(&solver, &confirm, DiagramPlatform::SwitchPro, true),
            "A"
        );
        assert_eq!(
            format_action_slot_badge(&solver, &cancel, DiagramPlatform::SwitchPro, true),
            "B"
        );
    }

    #[test]
    fn platform_switch_refreshes_status_banner_and_callout_tooltip() {
        let _guard = UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let prev_plat = crate::input::get_config_snapshot().prompts.platform;

        let _ = set_ui_preview_state(
            Some("xbox"),
            Some("Movement"),
            Some("Gamepad_FaceButton_Bottom"),
            Some("listening"),
            None,
        )
        .unwrap();
        let snap_xb = snapshot_ui_json();
        assert!(
            snap_xb.contains(r#""active_diagram":"xbox_series""#),
            "expected xbox_series: {snap_xb}"
        );
        assert!(
            snap_xb.contains("press key/btn (A)"),
            "expected Xbox (A) banner before switch: {snap_xb}"
        );
        assert!(
            snap_xb.contains("[A]"),
            "expected Xbox [A] callout before switch: {snap_xb}"
        );

        // 1. Controls-changed path (e.g. RPC set_prompt_platform("playstation") -> on_controls_changed)
        crate::input::set_prompt_platform(PromptPlatform::PlayStation).unwrap();
        on_controls_changed();
        let snap_ps = snapshot_ui_json();
        assert!(
            snap_ps.contains(r#""active_diagram":"ps5_dualsense""#),
            "expected ps5_dualsense after on_controls_changed: {snap_ps}"
        );
        assert!(
            snap_ps.contains("press key/btn (Cross)"),
            "expected PlayStation (Cross) banner after on_controls_changed: {snap_ps}"
        );
        assert!(
            !snap_ps.contains("press key/btn (A)"),
            "stale Xbox (A) banner leaked after on_controls_changed: {snap_ps}"
        );
        assert!(
            snap_ps.contains("[Cross]"),
            "expected PlayStation [Cross] callout after on_controls_changed: {snap_ps}"
        );

        // 2. Platform-pill click path: SelectPlatform(Xbox) -> SelectPlatform(PlayStation)
        dispatch_ui_action(UiAction::SelectPlatform(PromptPlatform::Xbox), None);
        let snap_xb2 = snapshot_ui_json();
        assert!(
            snap_xb2.contains("press key/btn (A)") && snap_xb2.contains("[A]"),
            "expected SelectPlatform(Xbox) to refresh banner+callout to (A)/[A]: {snap_xb2}"
        );

        dispatch_ui_action(UiAction::SelectPlatform(PromptPlatform::PlayStation), None);
        let snap_ps2 = snapshot_ui_json();
        assert!(
            snap_ps2.contains("press key/btn (Cross)")
                && !snap_ps2.contains("press key/btn (A)")
                && snap_ps2.contains("[Cross]"),
            "expected SelectPlatform(PlayStation) to refresh banner+callout to (Cross)/[Cross]: {snap_ps2}"
        );

        let _ = crate::input::set_prompt_platform(prev_plat);
        let _ = set_ui_preview_state(Some("kbm_ansi"), None, Some(""), Some("idle"), Some(""));
    }

    #[test]
    fn bug_live_03_05_06_08_hover_gate_conflict_buttons_friendly_swap_and_scrim() {
        let jump_slot = ActionSlot::new(ImcContext::HolidayDefault, "IA_Jump_H", "kbm", DeviceSlot::Kbm);
        let listening = CaptureState::Listening {
            target_slot: jump_slot.clone(),
            action_label: "Jump".to_string(),
            cancel_hold_secs: 0.0,
            elapsed_secs: 0.0,
        };
        let conflict = CaptureState::PendingConflict {
            target_slot: jump_slot.clone(),
            new_key: "W".to_string(),
            conflicts: vec![],
        };

        // Hover is ignored while unfocused, listening, resolving a conflict, or showing success.
        assert!(!should_accept_live_hover(&CaptureState::Inactive, DiagramHighlightMode::Hover, false));
        assert!(!should_accept_live_hover(&listening, DiagramHighlightMode::Listening, true));
        assert!(!should_accept_live_hover(&CaptureState::Inactive, DiagramHighlightMode::Listening, true));
        assert!(!should_accept_live_hover(&CaptureState::Inactive, DiagramHighlightMode::Conflict, true));
        assert!(!should_accept_live_hover(&CaptureState::Inactive, DiagramHighlightMode::Success, true));
        assert!(should_accept_live_hover(&CaptureState::Inactive, DiagramHighlightMode::Idle, true));
        assert!(should_accept_live_hover(&CaptureState::Inactive, DiagramHighlightMode::Hover, true));

        // Swap and Cancel buttons are visible only in Conflict mode / PendingConflict.
        assert!(!should_show_conflict_buttons(&CaptureState::Inactive, DiagramHighlightMode::Idle));
        assert!(!should_show_conflict_buttons(&CaptureState::Inactive, DiagramHighlightMode::Hover));
        assert!(!should_show_conflict_buttons(&listening, DiagramHighlightMode::Listening));
        assert!(!should_show_conflict_buttons(&CaptureState::Inactive, DiagramHighlightMode::Success));
        assert!(should_show_conflict_buttons(&conflict, DiagramHighlightMode::Conflict));
        assert!(should_show_conflict_buttons(&CaptureState::Inactive, DiagramHighlightMode::Conflict));

        // Swap banner displays the friendly action label rather than a raw `IA_*` name.
        let swap_msg = format_swap_banner(&jump_slot, "W", DiagramPlatform::KbmAnsi);
        assert_eq!(swap_msg, "swapped Jump -> W");
        assert!(!swap_msg.contains("IA_"));

        // Full-opacity outer scrim masks stock W_MainMenu corner badges.
        assert!((COLOR_SCRIM.a - 1.0).abs() < 1e-6, "COLOR_SCRIM.a={}", COLOR_SCRIM.a);

        // v1.0.0 polish: all 120 diagram hotspot UE keys render friendly non-raw badges.
        for plat in [
            DiagramPlatform::KbmAnsi,
            DiagramPlatform::XboxSeries,
            DiagramPlatform::Ps5DualSense,
            DiagramPlatform::SwitchPro,
        ] {
            for spot in lutt_assets::diagram(plat).hotspots {
                let badge = format_key_badge(spot.ue_key, plat);
                assert!(
                    !badge.contains("Gamepad_")
                        && !badge.contains("Bracket")
                        && !badge.contains("Semicolon")
                        && !badge.contains("Apostrophe")
                        && !badge.contains("BackSpace")
                        && !badge.contains("NumPad")
                        && !badge.contains("SpaceBar"),
                    "raw UE key leaked for {:?} {}: {badge}",
                    plat,
                    spot.ue_key
                );
            }
        }
        assert_eq!(format_key_badge("One", DiagramPlatform::KbmAnsi), "1");
        assert_eq!(format_key_badge("LeftBracket", DiagramPlatform::KbmAnsi), "[");
        assert_eq!(format_key_badge("BackSpace", DiagramPlatform::KbmAnsi), "Backspace");
        assert_eq!(format_key_badge("Gamepad_Left2D", DiagramPlatform::XboxSeries), "L-Stick");
    }
}
