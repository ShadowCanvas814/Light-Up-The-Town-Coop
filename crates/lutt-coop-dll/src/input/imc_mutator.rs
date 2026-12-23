//! Direct live `UInputMappingContext::Mappings` mutator across all 4 LUTT IMCs,
//! 4-way independent Look Invert (`UInputModifierNegate` on `IA_Cursor`),
//! `RequestRebuildControlMappings` dispatch, and `InputLayerManagerComponent` / Drag-Aim hooks.
//!
//! Bypasses LUTT's broken `UPlayerMappableKeySettings` (7-way `"ToggleAimMode"` & 2-way `"Cut"`
//! collisions) and fixes vanilla `IA_Undo` / `IA_Move_V` divergence cleanly in memory.

use core::ffi::c_void;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use lutt_protocol::config::{ControlsConfig, LookConfig};
use lutt_protocol::input_conflict::{
    resolve_look_invert_negate, ActionSlot, DeviceSlot, ImcContext, InputConflictSolver,
};
use lutt_ue5::{
    find_function, find_function_on_class, find_object_by_name, fname_from_str, global_name_pool,
    invoke_process_event, is_readable_range, resolve_property_offset, static_construct_object,
    static_find_object, ECommonInputType, EFindName, EngineGlobals, FEnhancedActionKeyMapping,
    FKey, FMemory, FModifyContextOptions, FName, FNamePool, FUObjectArray, FVector, FVector2D,
    FWeakObjectPtr, TArray, TSharedPtr, UClass, UCommonInputSubsystem, UFunction,
    UInputMappingContext, UInputModifierNegate, UObject,
};

use crate::input::config::{effective_ui_confirm_cancel_gamepad, ACTION_CATALOG};
use crate::logger;

/// Minimum ticks to defer `RequestRebuildControlMappings` on mid-world hot-swap / layer reapply
/// so rapid bursts coalesce cleanly without dropping rebuilds.
pub const MIN_REBUILD_DEFER_TICKS: u32 = 2;

/// Safety cap (ticks) for holding off a deferred rebuild while gameplay keys remain held so
/// a lost key-release event can never starve a pending rebind forever.
pub const MAX_HOLD_DEFER_TICKS: u32 = 90;

/// Pure, deterministic deferral policy preventing `UE-367690` (wiping Enhanced Input shared-key
/// `LastValue` when `RequestRebuildControlMappings` fires mid-frame while gameplay keys are held).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RebuildDeferralState {
    pub pending: bool,
    pub min_ticks_remaining: u32,
    pub waited_ticks: u32,
    pub coalesced_requests: u64,
}

impl RebuildDeferralState {
    /// Decides whether `RequestRebuildControlMappings` should execute immediately (`true`) or be
    /// deferred (`false`) until gameplay keys release / cooldown ticks elapse.
    pub fn schedule(
        &mut self,
        in_playable_world: bool,
        is_hotswap_or_reapply: bool,
        keys_held: bool,
    ) -> bool {
        let should_defer = keys_held || (in_playable_world && is_hotswap_or_reapply);
        if !should_defer {
            self.pending = false;
            self.min_ticks_remaining = 0;
            self.waited_ticks = 0;
            return true;
        }
        if self.pending {
            self.coalesced_requests = self.coalesced_requests.saturating_add(1);
        }
        self.pending = true;
        self.min_ticks_remaining = self.min_ticks_remaining.max(MIN_REBUILD_DEFER_TICKS);
        false
    }

    /// Advances one game tick; returns `true` on the exact tick the deferred rebuild should fire.
    pub fn tick(&mut self, keys_held: bool) -> bool {
        if !self.pending {
            return false;
        }
        self.waited_ticks = self.waited_ticks.saturating_add(1);
        if self.min_ticks_remaining > 0 {
            self.min_ticks_remaining -= 1;
            return false;
        }
        if keys_held && self.waited_ticks < MAX_HOLD_DEFER_TICKS {
            return false;
        }
        self.pending = false;
        self.waited_ticks = 0;
        true
    }

    pub fn clear(&mut self) {
        self.pending = false;
        self.min_ticks_remaining = 0;
        self.waited_ticks = 0;
    }
}

/// Live telemetry snapshot of the 4-IMC mutator.
#[derive(Debug, Clone, Default)]
pub struct ImcLiveSnapshot {
    pub imcs_found: usize,
    pub mappings_patched: usize,
    pub rebuild_count: u64,
    pub deferred_rebuild_count: u64,
    pub layer_reapply_count: u64,
    pub mouse_negate_bx: bool,
    pub mouse_negate_by: bool,
    pub gamepad_negate_bx: bool,
    pub gamepad_negate_by: bool,
    pub jump_kbm: String,
    pub move_up_kbm: String,
    pub undo_gamepad: String,
}

const IMC_SPECS: &[(ImcContext, &str, &str)] = &[
    (
        ImcContext::HolidayDefault,
        "/Game/Input/IMC_HolidayDefault.IMC_HolidayDefault",
        "IMC_HolidayDefault",
    ),
    (
        ImcContext::PhotoMode,
        "/Game/Input/IMC_PhotoMode.IMC_PhotoMode",
        "IMC_PhotoMode",
    ),
    (
        ImcContext::UserInterface,
        "/Game/Input/UserInterface/IMC_UserInterface.IMC_UserInterface",
        "IMC_UserInterface",
    ),
    (
        ImcContext::DecorationUserAdjustment,
        "/Game/Blueprints/DecorationAttachment/Input/IMC_DecorationUserAdjustment.IMC_DecorationUserAdjustment",
        "IMC_DecorationUserAdjustment",
    ),
];

/// Immutable stock index map captured once per loaded `UInputMappingContext` UObject.
#[derive(Debug, Default)]
struct CachedImcLayout {
    weak: FWeakObjectPtr,
    /// `(ActionName, SlotId)` -> index in `UInputMappingContext::mappings`.
    slot_indices: HashMap<(String, String), usize>,
    /// Auxiliary `IA_Move_V` Up/Down indices mirrored from `IA_Move_H` (`kbm_up` / `kbm_down`).
    move_v_up_idx: Option<usize>,
    move_v_down_idx: Option<usize>,
    /// `IA_Cursor` `Mouse2D` & `Gamepad_Right2D` indices (present in `HolidayDefault` & `PhotoMode`).
    cursor_mouse_idx: Option<usize>,
    cursor_gamepad_idx: Option<usize>,
    /// First mapping index observed for each `ActionName` (used as template when adding a previously-unbound slot).
    action_template_idx: HashMap<String, usize>,
}

struct ImcMutatorState {
    globals: Option<&'static EngineGlobals>,
    layouts: HashMap<ImcContext, CachedImcLayout>,
    snapshot: ImcLiveSnapshot,
    look_cfg: LookConfig,
    negate_class_weak: FWeakObjectPtr,
    rebuild_deferral: RebuildDeferralState,
}

impl Default for ImcMutatorState {
    fn default() -> Self {
        let def_plan = resolve_look_invert_negate(&LookConfig::default());
        Self {
            globals: None,
            layouts: HashMap::new(),
            snapshot: ImcLiveSnapshot {
                mouse_negate_bx: def_plan.mouse_b_x,
                mouse_negate_by: def_plan.mouse_b_y,
                gamepad_negate_bx: def_plan.gamepad_b_x,
                gamepad_negate_by: def_plan.gamepad_b_y,
                jump_kbm: "SpaceBar".to_string(),
                move_up_kbm: "W".to_string(),
                undo_gamepad: "Gamepad_FaceButton_Top".to_string(),
                ..ImcLiveSnapshot::default()
            },
            look_cfg: LookConfig::default(),
            negate_class_weak: FWeakObjectPtr::INVALID,
            rebuild_deferral: RebuildDeferralState::default(),
        }
    }
}

static STATE: OnceLock<Mutex<ImcMutatorState>> = OnceLock::new();
static NEEDS_LAYER_REAPPLY: AtomicBool = AtomicBool::new(false);
static CURRENT_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_GET_IA_CURSOR_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_GAMEPLAY_KEY_TICK: AtomicU64 = AtomicU64::new(0);

fn lock_state() -> &'static Mutex<ImcMutatorState> {
    STATE.get_or_init(|| Mutex::new(ImcMutatorState::default()))
}

pub fn init(globals: &'static EngineGlobals) {
    if let Ok(mut st) = lock_state().lock() {
        st.globals = Some(globals);
        st.layouts.clear();
        st.negate_class_weak = FWeakObjectPtr::INVALID;
        st.rebuild_deferral.clear();
    }
    NEEDS_LAYER_REAPPLY.store(false, Ordering::Release);
    LAST_GAMEPLAY_KEY_TICK.store(0, Ordering::Release);
}

pub fn shutdown() {
    if let Ok(mut st) = lock_state().lock() {
        st.globals = None;
        st.layouts.clear();
        st.negate_class_weak = FWeakObjectPtr::INVALID;
        st.rebuild_deferral.clear();
    }
    NEEDS_LAYER_REAPPLY.store(false, Ordering::Release);
    LAST_GAMEPLAY_KEY_TICK.store(0, Ordering::Release);
}

/// Returns true if a gameplay action key was actively pressed/triggered in the recent tick window
/// or an accessibility gameplay toggle is latched active.
pub fn are_gameplay_keys_held() -> bool {
    if crate::input::accessibility::has_active_toggle_input() {
        return true;
    }
    let last = LAST_GAMEPLAY_KEY_TICK.load(Ordering::Acquire);
    if last == 0 {
        return false;
    }
    let cur = CURRENT_TICK.load(Ordering::Relaxed);
    cur.saturating_sub(last) <= 2
}

/// Returns true if a deferred `RequestRebuildControlMappings` is currently queued (`UE-367690`).
pub fn has_pending_deferred_rebuild() -> bool {
    lock_state()
        .lock()
        .map(|st| st.rebuild_deferral.pending)
        .unwrap_or(false)
}

/// Advances the `UE-367690` deferred rebuild timer on each game tick and dispatches
/// `RequestRebuildControlMappings` once gameplay keys have released and cooldown ticks elapse.
///
/// # Safety
/// Must run on the UE game thread after `lutt_ue5::is_engine_ready(g)`.
pub unsafe fn tick_deferred_rebuild(g: &EngineGlobals) -> u64 {
    if crate::sync::is_local_loading_screen() {
        return 0;
    }
    let keys_held = are_gameplay_keys_held();
    let should_fire = match lock_state().lock() {
        Ok(mut st) => st.rebuild_deferral.tick(keys_held),
        Err(_) => false,
    };
    if !should_fire {
        return 0;
    }
    let Some(pool) = global_name_pool(g) else {
        return 0;
    };
    if g.guobject_array == 0 {
        return 0;
    }
    let arr = &*(g.guobject_array as *const FUObjectArray);
    let calls = dispatch_request_rebuild_control_mappings(g, arr, pool);
    if calls > 0 {
        if let Ok(mut st) = lock_state().lock() {
            st.snapshot.rebuild_count = st.snapshot.rebuild_count.saturating_add(calls);
        }
    }
    calls
}

pub fn note_game_tick(tick_num: u64) {
    CURRENT_TICK.store(tick_num, Ordering::Relaxed);
}

pub fn take_layer_reapply_request() -> bool {
    NEEDS_LAYER_REAPPLY.swap(false, Ordering::AcqRel)
}

pub fn snapshot() -> ImcLiveSnapshot {
    lock_state()
        .lock()
        .map(|st| st.snapshot.clone())
        .unwrap_or_default()
}

/// Update offline-safe snapshot fields immediately (before or without a live UE game tick).
pub fn update_offline_snapshot(cfg: &ControlsConfig, solver: &InputConflictSolver) {
    let plan = resolve_look_invert_negate(&cfg.look);
    let jump_kbm = solver
        .get(&ActionSlot::new(ImcContext::HolidayDefault, "IA_Jump_H", "kbm", DeviceSlot::Kbm))
        .unwrap_or("None")
        .to_string();
    let move_up_kbm = solver
        .get(&ActionSlot::new(ImcContext::HolidayDefault, "IA_Move_H", "kbm_up", DeviceSlot::Kbm))
        .unwrap_or("None")
        .to_string();
    let undo_gamepad = solver
        .get(&ActionSlot::new(ImcContext::HolidayDefault, "IA_Undo", "gamepad", DeviceSlot::Gamepad))
        .unwrap_or("None")
        .to_string();

    if let Ok(mut st) = lock_state().lock() {
        st.look_cfg = cfg.look.clone();
        st.snapshot.mouse_negate_bx = plan.mouse_b_x;
        st.snapshot.mouse_negate_by = plan.mouse_b_y;
        st.snapshot.gamepad_negate_bx = plan.gamepad_b_x;
        st.snapshot.gamepad_negate_by = plan.gamepad_b_y;
        st.snapshot.jump_kbm = jump_kbm;
        st.snapshot.move_up_kbm = move_up_kbm;
        st.snapshot.undo_gamepad = undo_gamepad;
    }
}

/// Classify a stock cooked `(action_name, stock_key_name)` mapping into its canonical slot id.
pub fn classify_stock_slot(imc: ImcContext, action: &str, key_name: &str) -> Option<&'static str> {
    match action {
        "IA_Move_H" => match key_name {
            "W" => Some("kbm_up"),
            "S" => Some("kbm_down"),
            "A" => Some("kbm_left"),
            "D" => Some("kbm_right"),
            _ => None,
        },
        "IA_PM_Ascend" => match key_name {
            "E" => Some("kbm_pos"),
            "Q" => Some("kbm_neg"),
            "Gamepad_RightTriggerAxis" => Some("gamepad_pos"),
            "Gamepad_LeftTriggerAxis" => Some("gamepad_neg"),
            _ => None,
        },
        "IA_PM_Zoom" => match key_name {
            "LeftMouseButton" => Some("kbm_pos"),
            "RightMouseButton" => Some("kbm_neg"),
            "Gamepad_RightShoulder" => Some("gamepad_pos"),
            "Gamepad_LeftShoulder" => Some("gamepad_neg"),
            _ => None,
        },
        "IA_UI_Confirm" => match key_name {
            "Enter" => Some("kbm"),
            "Gamepad_FaceButton_Bottom" => Some("gamepad"),
            _ => None,
        },
        "IA_Move_Imposter" | "IA_Move_V" | "IA_Cursor" | "IA_AdjustDecoration" => None,
        other => {
            if other.starts_with("IA_UI_Nav")
                || other == "IA_UI_Click"
                || other == "IA_UI_MoveSecondary"
                || (imc == ImcContext::DecorationUserAdjustment
                    && other != "IA_UA_AdjustHangingMeshOrientation")
            {
                return None;
            }
            if key_name.starts_with("Gamepad_") {
                Some("gamepad")
            } else if !key_name.is_empty() && key_name != "None" {
                Some("kbm")
            } else {
                None
            }
        }
    }
}

/// Apply all bindings + 4-way Look Invert across all 4 live `UInputMappingContext`s,
/// then invoke `UEnhancedInputLocalPlayerSubsystem::RequestRebuildControlMappings`.
///
/// # Safety
/// Must run on the UE game thread after `lutt_ue5::is_engine_ready(g)`.
pub unsafe fn sync_all_imcs(
    g: &EngineGlobals,
    cfg: &ControlsConfig,
    solver: &InputConflictSolver,
    is_layer_reapply: bool,
) -> ImcLiveSnapshot {
    update_offline_snapshot(cfg, solver);
    let Some(pool) = global_name_pool(g) else {
        return snapshot();
    };
    if g.guobject_array == 0 {
        return snapshot();
    }
    let arr = &*(g.guobject_array as *const FUObjectArray);
    let mem = FMemory::from_globals(g);
    let look_plan = resolve_look_invert_negate(&cfg.look);
    let (ui_confirm_gp, ui_cancel_gp) =
        effective_ui_confirm_cancel_gamepad(solver, cfg.prompts.nintendo_ab_swap);

    let mut imcs_found = 0usize;
    let mut mappings_patched = 0usize;
    let mut live_mouse_bx = look_plan.mouse_b_x;
    let mut live_mouse_by = look_plan.mouse_b_y;
    let mut live_gp_bx = look_plan.gamepad_b_x;
    let mut live_gp_by = look_plan.gamepad_b_y;
    let mut live_jump_kbm: Option<String> = None;
    let mut live_move_up_kbm: Option<String> = None;
    let mut live_undo_gp: Option<String> = None;

    for &(imc_kind, full_path, short_name) in IMC_SPECS {
        let Some(imc_ptr) = find_imc_uobject(g, arr, pool, full_path, short_name) else {
            continue;
        };
        imcs_found += 1;

        let imc_weak = (*imc_ptr).base.to_weak(arr);
        let mut layout = {
            let Ok(mut st) = lock_state().lock() else {
                continue;
            };
            let needs_capture = st
                .layouts
                .get(&imc_kind)
                .map(|c| c.weak != imc_weak)
                .unwrap_or(true);
            if needs_capture {
                let captured = capture_imc_layout(imc_kind, imc_ptr, imc_weak, pool);
                st.layouts.insert(imc_kind, captured);
            }
            st.layouts.remove(&imc_kind).unwrap_or_default()
        };

        // 1. Patch all action slots belonging to this IMC.
        for entry in ACTION_CATALOG {
            let applies_here = entry.imc == imc_kind
                || (imc_kind == ImcContext::PhotoMode
                    && entry.imc == ImcContext::HolidayDefault
                    && lutt_protocol::input_conflict::AUTO_LINKED_GAMEPLAY_PHOTO_ACTIONS
                        .contains(&entry.action));
            if !applies_here {
                continue;
            }
            let slot = ActionSlot::new(imc_kind, entry.action, entry.slot_id, entry.device);
            let desired: Option<String> = if imc_kind == ImcContext::UserInterface
                && entry.device == DeviceSlot::Gamepad
                && entry.action == "IA_UI_Confirm"
            {
                ui_confirm_gp.clone()
            } else if imc_kind == ImcContext::UserInterface
                && entry.device == DeviceSlot::Gamepad
                && entry.action == "IA_UI_Cancel"
            {
                ui_cancel_gp.clone()
            } else {
                solver.get(&slot).map(str::to_string)
            };

            let key_pair = (entry.action.to_string(), entry.slot_id.to_string());
            let mut idx_opt = layout.slot_indices.get(&key_pair).copied();
            if idx_opt.is_none() && desired.is_some() && mem.is_valid() {
                if let Some(new_idx) =
                    append_mapping_from_template(imc_ptr, &layout, entry.action, &mem)
                {
                    layout.slot_indices.insert(key_pair.clone(), new_idx);
                    idx_opt = Some(new_idx);
                }
            }
            if let Some(idx) = idx_opt {
                if patch_mapping_key(g, imc_ptr, idx, desired.as_deref()) {
                    mappings_patched += 1;
                }
            }
        }

        // 2. Keep legacy auxiliary IA_Move_V (W/S) synchronized with IA_Move_H Up/Down.
        if let Some(up_idx) = layout.move_v_up_idx {
            let up = solver.get(&ActionSlot::new(imc_kind, "IA_Move_H", "kbm_up", DeviceSlot::Kbm));
            if patch_mapping_key(g, imc_ptr, up_idx, up) {
                mappings_patched += 1;
            }
        }
        if let Some(down_idx) = layout.move_v_down_idx {
            let down =
                solver.get(&ActionSlot::new(imc_kind, "IA_Move_H", "kbm_down", DeviceSlot::Kbm));
            if patch_mapping_key(g, imc_ptr, down_idx, down) {
                mappings_patched += 1;
            }
        }

        // 3. Apply 4-way independent Look Invert modifiers to IA_Cursor (Mouse2D & Gamepad_Right2D).
        if let Some(gp_idx) = layout.cursor_gamepad_idx {
            if let Some((bx, by, neg_cls)) = apply_negate_to_mapping(
                g,
                arr,
                pool,
                &mem,
                imc_ptr,
                gp_idx,
                look_plan.gamepad_b_x,
                look_plan.gamepad_b_y,
                true,
            ) {
                if imc_kind == ImcContext::HolidayDefault {
                    live_gp_bx = bx;
                    live_gp_by = by;
                }
                if !neg_cls.is_null() {
                    if let Ok(mut st) = lock_state().lock() {
                        st.negate_class_weak = (*(neg_cls as *const UObject)).to_weak(arr);
                    }
                }
            }
        }
        if let Some(ms_idx) = layout.cursor_mouse_idx {
            if let Some((bx, by, _)) = apply_negate_to_mapping(
                g,
                arr,
                pool,
                &mem,
                imc_ptr,
                ms_idx,
                look_plan.mouse_b_x,
                look_plan.mouse_b_y,
                look_plan.mouse_needs_negate_modifier,
            ) {
                if imc_kind == ImcContext::HolidayDefault {
                    live_mouse_bx = bx;
                    live_mouse_by = by;
                }
            }
        }

        // 4. Read back live ground-truth keys from HolidayDefault for telemetry verification.
        if imc_kind == ImcContext::HolidayDefault {
            let slice = (*imc_ptr).mappings.as_slice();
            if let Some(&i) = layout.slot_indices.get(&("IA_Jump_H".into(), "kbm".into())) {
                if let Some(m) = slice.get(i) {
                    live_jump_kbm = pool.resolve_name(m.key.key_name);
                }
            }
            if let Some(&i) = layout.slot_indices.get(&("IA_Move_H".into(), "kbm_up".into())) {
                if let Some(m) = slice.get(i) {
                    live_move_up_kbm = pool.resolve_name(m.key.key_name);
                }
            }
            if let Some(&i) = layout.slot_indices.get(&("IA_Undo".into(), "gamepad".into())) {
                if let Some(m) = slice.get(i) {
                    live_undo_gp = pool.resolve_name(m.key.key_name);
                }
            }
        }

        if let Ok(mut st) = lock_state().lock() {
            st.layouts.insert(imc_kind, layout);
        }
    }

    let mut deferred_now = false;
    let rebuilt = if imcs_found > 0 {
        let in_world = crate::sync::is_in_playable_world();
        let keys_held = are_gameplay_keys_held();
        let run_now = lock_state()
            .lock()
            .map(|mut st| st.rebuild_deferral.schedule(in_world, is_layer_reapply, keys_held))
            .unwrap_or(true);
        if run_now {
            dispatch_request_rebuild_control_mappings(g, arr, pool)
        } else {
            deferred_now = true;
            0
        }
    } else {
        0
    };

    if let Ok(mut st) = lock_state().lock() {
        st.snapshot.imcs_found = imcs_found;
        st.snapshot.mappings_patched = mappings_patched;
        if rebuilt > 0 {
            st.snapshot.rebuild_count = st.snapshot.rebuild_count.saturating_add(rebuilt);
        }
        if deferred_now {
            st.snapshot.deferred_rebuild_count =
                st.snapshot.deferred_rebuild_count.saturating_add(1);
        }
        if is_layer_reapply {
            st.snapshot.layer_reapply_count = st.snapshot.layer_reapply_count.saturating_add(1);
        }
        st.snapshot.mouse_negate_bx = live_mouse_bx;
        st.snapshot.mouse_negate_by = live_mouse_by;
        st.snapshot.gamepad_negate_bx = live_gp_bx;
        st.snapshot.gamepad_negate_by = live_gp_by;
        if let Some(v) = live_jump_kbm {
            st.snapshot.jump_kbm = v;
        }
        if let Some(v) = live_move_up_kbm {
            st.snapshot.move_up_kbm = v;
        }
        if let Some(v) = live_undo_gp {
            st.snapshot.undo_gamepad = v;
        }
        return st.snapshot.clone();
    }
    snapshot()
}

unsafe fn find_imc_uobject(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
    full_path: &str,
    short_name: &str,
) -> Option<*mut UInputMappingContext> {
    let mut ptr = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        full_path,
        false,
    );
    if ptr.is_null() {
        if let Some(obj) = find_object_by_name(arr, pool, short_name) {
            ptr = obj;
        }
    }
    if ptr.is_null() || !is_readable_range(ptr as usize, size_of::<UInputMappingContext>()) {
        return None;
    }
    let name = pool.resolve_name((*ptr).name_private).unwrap_or_default();
    if name.starts_with("Default__") {
        return None;
    }
    Some(ptr as *mut UInputMappingContext)
}

unsafe fn capture_imc_layout(
    imc_kind: ImcContext,
    imc_ptr: *mut UInputMappingContext,
    weak: FWeakObjectPtr,
    pool: &FNamePool,
) -> CachedImcLayout {
    let mut layout = CachedImcLayout {
        weak,
        ..CachedImcLayout::default()
    };
    let mappings = (*imc_ptr).mappings.as_slice();
    for (idx, m) in mappings.iter().enumerate() {
        if m.action.is_null() || !is_readable_range(m.action as usize, size_of::<UObject>()) {
            continue;
        }
        let Some(action_name) = pool.resolve_name((*m.action).name_private) else {
            continue;
        };
        let key_name = pool.resolve_name(m.key.key_name).unwrap_or_default();
        layout
            .action_template_idx
            .entry(action_name.clone())
            .or_insert(idx);

        if action_name == "IA_Cursor" {
            if key_name == "Mouse2D" {
                layout.cursor_mouse_idx = Some(idx);
            } else if key_name == "Gamepad_Right2D" {
                layout.cursor_gamepad_idx = Some(idx);
            }
            continue;
        }
        if action_name == "IA_Move_V" {
            if key_name == "W" {
                layout.move_v_up_idx = Some(idx);
            } else if key_name == "S" {
                layout.move_v_down_idx = Some(idx);
            }
            continue;
        }
        if let Some(slot_id) = classify_stock_slot(imc_kind, &action_name, &key_name) {
            layout
                .slot_indices
                .entry((action_name, slot_id.to_string()))
                .or_insert(idx);
        }
    }
    layout
}

unsafe fn append_mapping_from_template(
    imc_ptr: *mut UInputMappingContext,
    layout: &CachedImcLayout,
    action_name: &str,
    mem: &FMemory,
) -> Option<usize> {
    let &tmpl_idx = layout.action_template_idx.get(action_name)?;
    let (action_ptr, triggers_clone) = {
        let slice = (*imc_ptr).mappings.as_slice();
        let tmpl = slice.get(tmpl_idx)?;
        let mut trig_arr = TArray::<*mut UObject>::default();
        let tlen = tmpl.triggers.len();
        if tlen > 0 {
            let bytes = tlen * size_of::<*mut UObject>();
            let buf = mem.malloc(bytes, core::mem::align_of::<*mut UObject>() as u32)
                as *mut *mut UObject;
            if !buf.is_null() {
                core::ptr::copy_nonoverlapping(tmpl.triggers.data, buf, tlen);
                trig_arr = TArray {
                    data: buf,
                    num: tlen as i32,
                    max: tlen as i32,
                };
            }
        }
        (tmpl.action, trig_arr)
    };
    let triggers_data_ptr = triggers_clone.data;
    let entry = FEnhancedActionKeyMapping {
        triggers: triggers_clone,
        modifiers: TArray::default(),
        action: action_ptr,
        key: FKey::default(),
        b_should_be_ignored: 0,
        setting_behavior: 0,
        _pad_42: [0; 6],
        player_mappable_key_settings: core::ptr::null_mut(),
    };
    let new_idx = (*imc_ptr).mappings.len();
    if mem.tarray_push(&mut (*imc_ptr).mappings, entry).is_ok() {
        Some(new_idx)
    } else {
        if !triggers_data_ptr.is_null() {
            mem.free(triggers_data_ptr as *mut c_void);
        }
        None
    }
}

unsafe fn patch_mapping_key(
    g: &EngineGlobals,
    imc_ptr: *mut UInputMappingContext,
    idx: usize,
    desired_key: Option<&str>,
) -> bool {
    let slice = (*imc_ptr).mappings.as_mut_slice();
    let Some(m) = slice.get_mut(idx) else {
        return false;
    };
    match desired_key {
        Some(k) if !k.is_empty() && !k.eq_ignore_ascii_case("None") => {
            let Ok(fname) = fname_from_str(g, k, EFindName::Add) else {
                return false;
            };
            if m.key.key_name != fname || m.is_ignored() {
                m.key.key_name = fname;
                // Clear cached TSharedPtr<FKeyDetails> so UE lazily re-resolves EKeys details.
                m.key.key_details = TSharedPtr::default();
                m.b_should_be_ignored &= !1;
            }
            true
        }
        _ => {
            m.key.key_name = FName::NONE;
            m.key.key_details = TSharedPtr::default();
            m.b_should_be_ignored |= 1;
            true
        }
    }
}

unsafe fn apply_negate_to_mapping(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
    mem: &FMemory,
    imc_ptr: *mut UInputMappingContext,
    idx: usize,
    b_x: bool,
    b_y: bool,
    create_if_missing: bool,
) -> Option<(bool, bool, *const UClass)> {
    let slice = (*imc_ptr).mappings.as_mut_slice();
    let m = slice.get_mut(idx)?;

    // Locate any existing UInputModifierNegate on this mapping.
    for &mod_obj in m.modifiers.as_slice() {
        if mod_obj.is_null() || !is_readable_range(mod_obj as usize, size_of::<UInputModifierNegate>()) {
            continue;
        }
        let cls = (*mod_obj).class_private;
        if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
            continue;
        }
        if pool.resolve_name((*cls).base.base.base.name_private).as_deref()
            == Some("InputModifierNegate")
        {
            let neg = mod_obj as *mut UInputModifierNegate;
            (*neg).b_x = u8::from(b_x);
            (*neg).b_y = u8::from(b_y);
            (*neg).b_z = 0;
            return Some(((*neg).b_x != 0, (*neg).b_y != 0, cls as *const UClass));
        }
    }

    if !create_if_missing {
        return Some((false, false, core::ptr::null()));
    }

    // Construct a single GC-rooted UInputModifierNegate (Outer = IMC) and attach to Mouse2D.
    let mut neg_class: *const UClass = core::ptr::null();
    if let Ok(st) = lock_state().lock() {
        if let Some(obj) = arr.resolve_weak(st.negate_class_weak) {
            neg_class = obj as *const UClass;
        }
    }
    if neg_class.is_null() {
        let found = static_find_object(
            g,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            "/Script/EnhancedInput.InputModifierNegate",
            false,
        );
        if !found.is_null() {
            neg_class = found as *const UClass;
        }
    }
    if neg_class.is_null() || !mem.is_valid() {
        return Some((b_x, b_y, core::ptr::null()));
    }

    match static_construct_object(g, neg_class, imc_ptr as *mut UObject, FName::NONE) {
        Ok(new_obj) => {
            arr.add_to_root(new_obj);
            let neg = new_obj as *mut UInputModifierNegate;
            (*neg).b_x = u8::from(b_x);
            (*neg).b_y = u8::from(b_y);
            (*neg).b_z = 0;
            if let Err(e) = mem.tarray_push(&mut m.modifiers, new_obj) {
                logger::warn("IMC_MUTATOR", &format!("failed to push UInputModifierNegate: {e}"));
                return None;
            }
            Some(((*neg).b_x != 0, (*neg).b_y != 0, neg_class))
        }
        Err(e) => {
            logger::warn("IMC_MUTATOR", &format!("failed to construct UInputModifierNegate: {e}"));
            None
        }
    }
}

unsafe fn resolve_request_rebuild_ufunction(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
    subsystem_cls: *const UClass,
) -> Option<*mut UFunction> {
    // 1. Direct UFunction lookup on the EnhancedInput UInterface (fastest, exact).
    let direct = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        "/Script/EnhancedInput.EnhancedInputSubsystemInterface:RequestRebuildControlMappings",
        false,
    ) as *mut UFunction;
    if !direct.is_null() && is_readable_range(direct as usize, size_of::<UFunction>()) {
        return Some(direct);
    }

    // 2. Look up the UInterface UClass itself and walk its Children.
    let iface_cls = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        "/Script/EnhancedInput.EnhancedInputSubsystemInterface",
        false,
    ) as *const UClass;
    if !iface_cls.is_null() && is_readable_range(iface_cls as usize, size_of::<UClass>()) {
        if let Some(f) = find_function(&(*iface_cls).base, pool, "RequestRebuildControlMappings") {
            return Some(f);
        }
    }

    // 3. Walk UClass::super_struct + UClass::interfaces on EnhancedInputLocalPlayerSubsystem.
    if !subsystem_cls.is_null() && is_readable_range(subsystem_cls as usize, size_of::<UClass>()) {
        if let Some(f) =
            find_function_on_class(subsystem_cls, pool, "RequestRebuildControlMappings")
        {
            return Some(f);
        }
    }

    // 4. Last-resort GUObjectArray scan for the interface UFunction.
    let total = arr.num_elements();
    let mut fallback: Option<*mut UFunction> = None;
    for idx in 0..total {
        let Some(obj) = arr.get_object(idx) else {
            continue;
        };
        if pool.resolve_name((*obj).name_private).as_deref()
            != Some("RequestRebuildControlMappings")
        {
            continue;
        }
        if !is_readable_range(obj as usize, size_of::<UFunction>()) {
            continue;
        }
        let outer_ok = !(*obj).outer_private.is_null()
            && is_readable_range((*obj).outer_private as usize, size_of::<UObject>())
            && pool
                .resolve_name((*(*obj).outer_private).name_private)
                .as_deref()
                == Some("EnhancedInputSubsystemInterface");
        if outer_ok {
            return Some(obj as *mut UFunction);
        }
        if fallback.is_none() {
            fallback = Some(obj as *mut UFunction);
        }
    }
    fallback
}

unsafe fn dispatch_request_rebuild_control_mappings(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
) -> u64 {
    const RF_CLASS_DEFAULT_OBJECT: u32 = 0x0000_0010;
    const RF_ARCHETYPE_OBJECT: u32 = 0x0000_0020;

    let mut calls = 0u64;
    let mut cached_ufunc: Option<*mut UFunction> = None;
    let mut warned_missing = false;
    let total = arr.num_elements();

    for idx in 0..total {
        let Some(obj) = arr.get_object(idx) else {
            continue;
        };
        if ((*obj).object_flags & (RF_CLASS_DEFAULT_OBJECT | RF_ARCHETYPE_OBJECT)) != 0 {
            continue;
        }
        let cls = (*obj).class_private;
        if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
            continue;
        }
        if pool.resolve_name((*cls).base.base.base.name_private).as_deref()
            != Some("EnhancedInputLocalPlayerSubsystem")
        {
            continue;
        }
        let obj_name = pool.resolve_name((*obj).name_private).unwrap_or_default();
        if obj_name.starts_with("Default__") {
            continue;
        }
        let ufunc = match cached_ufunc {
            Some(f) => f,
            None => match resolve_request_rebuild_ufunction(g, arr, pool, cls) {
                Some(f) => {
                    cached_ufunc = Some(f);
                    f
                }
                None => {
                    if !warned_missing {
                        logger::warn(
                            "IMC_MUTATOR",
                            "RequestRebuildControlMappings UFunction not found on EnhancedInputSubsystemInterface",
                        );
                        warned_missing = true;
                    }
                    continue;
                }
            },
        };
        let parms_size = (*ufunc).parms_size as usize;
        if parms_size > 64 {
            continue;
        }
        let mut parms = [0u8; 64];
        let opt_off = resolve_property_offset(&(*ufunc).base, pool, "Options")
            .map(|p| p.offset)
            .unwrap_or(0);
        let rebuild_off = resolve_property_offset(&(*ufunc).base, pool, "RebuildType")
            .map(|p| p.offset)
            .unwrap_or(1);
        if opt_off < parms.len() {
            parms[opt_off] = FModifyContextOptions::new(true, true, false).bits;
        }
        if rebuild_off < parms.len() {
            // EInputMappingRebuildType::RebuildWithFlush = 2
            parms[rebuild_off] = 2u8;
        }
        if invoke_process_event(
            g,
            obj as *mut c_void,
            ufunc as *mut c_void,
            parms.as_mut_ptr() as *mut c_void,
        )
        .is_ok()
        {
            calls += 1;
        }
    }
    calls
}

/// `ProcessEvent` observer for `InputLayerManagerComponent` layer switches & Drag-Aim invert guard.
pub fn on_process_event(_obj: *mut c_void, func: *mut c_void, parms: *mut c_void) {
    if func.is_null() {
        return;
    }
    let (globals, look_cfg) = match lock_state().lock() {
        Ok(st) => (st.globals, st.look_cfg.clone()),
        Err(_) => return,
    };
    let Some(g) = globals else {
        return;
    };
    let Some(pool) = (unsafe { global_name_pool(g) }) else {
        return;
    };
    let ufunc = func as *const UFunction;
    if !is_readable_range(ufunc as usize, size_of::<UFunction>()) {
        return;
    }
    let Some(name) = (unsafe { pool.resolve_name((*ufunc).base.base.base.name_private) }) else {
        return;
    };

    // Track active gameplay Enhanced Input events to defer mid-hold `RequestRebuildControlMappings`
    // Exclude UI/Pause actions so closing modals isn't treated as a held gameplay input.
    if name.starts_with("InpActEvt_IA_")
        && !name.starts_with("InpActEvt_IA_UI_")
        && !name.starts_with("InpActEvt_IA_Pause")
    {
        if !name.contains("Completed") && !name.contains("Canceled") {
            LAST_GAMEPLAY_KEY_TICK.store(
                CURRENT_TICK.load(Ordering::Relaxed).max(1),
                Ordering::Release,
            );
        }
        return;
    }

    match name.as_str() {
        "ApplyInputLayer" | "ApplyInputConfig" | "AddMappingContext" => {
            NEEDS_LAYER_REAPPLY.store(true, Ordering::Release);
        }
        "GetIA_Cursor" => {
            LAST_GET_IA_CURSOR_TICK.store(CURRENT_TICK.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        "ApplyAimAddToFinalTransformRotation"
            if (look_cfg.mouse_invert_x || look_cfg.mouse_invert_y) && !parms.is_null() =>
        {
            // Drag-Aim completeness guard:
            // Only apply if GetIA_Cursor was NOT used this tick AND active hardware input is KB+M.
            if LAST_GET_IA_CURSOR_TICK.load(Ordering::Relaxed) == CURRENT_TICK.load(Ordering::Relaxed)
            {
                return;
            }
            unsafe {
                if !is_live_input_type_kbm(g, pool) {
                    return;
                }
                let parms_size = (*ufunc).parms_size as usize;
                let Some(in_vec) = resolve_property_offset(&(*ufunc).base, pool, "InVec") else {
                    return;
                };
                if in_vec.element_size == size_of::<FVector>() as i32
                    && in_vec.offset + size_of::<FVector>() <= parms_size
                {
                    let v = &mut *((parms as *mut u8).add(in_vec.offset) as *mut FVector);
                    if look_cfg.mouse_invert_x {
                        v.x = -v.x;
                    }
                    if look_cfg.mouse_invert_y {
                        v.y = -v.y;
                    }
                } else if in_vec.element_size == size_of::<FVector2D>() as i32
                    && in_vec.offset + size_of::<FVector2D>() <= parms_size
                {
                    let v = &mut *((parms as *mut u8).add(in_vec.offset) as *mut FVector2D);
                    if look_cfg.mouse_invert_x {
                        v.x = -v.x;
                    }
                    if look_cfg.mouse_invert_y {
                        v.y = -v.y;
                    }
                }
            }
        }
        _ => {}
    }
}

unsafe fn is_live_input_type_kbm(g: &EngineGlobals, pool: &FNamePool) -> bool {
    if g.guobject_array == 0 {
        return true;
    }
    let arr = &*(g.guobject_array as *const FUObjectArray);
    let total = arr.num_elements();
    for idx in 0..total {
        let Some(obj) = arr.get_object(idx) else {
            continue;
        };
        let cls = (*obj).class_private;
        if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
            continue;
        }
        if pool.resolve_name((*cls).base.base.base.name_private).as_deref()
            == Some("CommonInputSubsystem")
        {
            let obj_name = pool.resolve_name((*obj).name_private).unwrap_or_default();
            if !obj_name.starts_with("Default__")
                && is_readable_range(obj as usize, size_of::<UCommonInputSubsystem>())
            {
                let sub = &*(obj as *const UCommonInputSubsystem);
                return sub.current_input_type == ECommonInputType::MouseAndKeyboard;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_way_look_invert_negate_truth_table() {
        for mx in [false, true] {
            for my in [false, true] {
                for cx in [false, true] {
                    for cy in [false, true] {
                        let cfg = LookConfig {
                            mouse_invert_x: mx,
                            mouse_invert_y: my,
                            controller_invert_x: cx,
                            controller_invert_y: cy,
                            invert_25d_stick_cursor: false,
                        };
                        let plan = resolve_look_invert_negate(&cfg);
                        assert_eq!(plan.mouse_b_x, mx);
                        assert_eq!(plan.mouse_b_y, my);
                        assert_eq!(plan.gamepad_b_x, cx);
                        // Gamepad_Right2D ships with bY negated in vanilla, so invert flips bY to !controller_invert_y
                        assert_eq!(plan.gamepad_b_y, !cy);
                    }
                }
            }
        }
    }

    #[test]
    fn stock_slot_classification_matches_all_four_imcs() {
        assert_eq!(classify_stock_slot(ImcContext::HolidayDefault, "IA_Move_H", "W"), Some("kbm_up"));
        assert_eq!(classify_stock_slot(ImcContext::HolidayDefault, "IA_Move_H", "S"), Some("kbm_down"));
        assert_eq!(classify_stock_slot(ImcContext::HolidayDefault, "IA_Move_H", "A"), Some("kbm_left"));
        assert_eq!(classify_stock_slot(ImcContext::HolidayDefault, "IA_Move_H", "D"), Some("kbm_right"));
        assert_eq!(classify_stock_slot(ImcContext::HolidayDefault, "IA_Undo", "Gamepad_FaceButton_Top"), Some("gamepad"));
        assert_eq!(classify_stock_slot(ImcContext::PhotoMode, "IA_PM_Ascend", "Gamepad_RightTriggerAxis"), Some("gamepad_pos"));
        assert_eq!(classify_stock_slot(ImcContext::PhotoMode, "IA_PM_Zoom", "RightMouseButton"), Some("kbm_neg"));
        assert_eq!(classify_stock_slot(ImcContext::UserInterface, "IA_UI_Confirm", "Enter"), Some("kbm"));
        assert_eq!(classify_stock_slot(ImcContext::UserInterface, "IA_UI_Confirm", "SpaceBar"), None);
        assert_eq!(classify_stock_slot(ImcContext::HolidayDefault, "IA_Move_Imposter", "Ampersand"), None);
    }

    #[test]
    fn t8_ue_367690_deferred_rebuild_waits_for_held_keys_and_coalesces_hotswaps() {
        let mut defer = RebuildDeferralState::default();

        // 1. Mid-world hot-swap while gameplay key is held MUST defer (returns false).
        assert!(!defer.schedule(true, true, true));
        assert!(defer.pending);

        // 2. While keys stay held for 10 ticks, rebuild NEVER fires.
        for _ in 0..10 {
            assert!(!defer.tick(true), "rebuild must not fire while gameplay keys are held");
        }
        assert!(defer.pending);

        // 3. Burst of 5 extra hot-swaps coalesces without resetting into an infinite loop.
        for _ in 0..5 {
            assert!(!defer.schedule(true, true, true));
        }
        assert_eq!(defer.coalesced_requests, 5);

        // 4. Keys released -> waits remaining `MIN_REBUILD_DEFER_TICKS` (2), then fires ONCE.
        assert!(!defer.tick(false));
        assert!(!defer.tick(false));
        assert!(defer.tick(false), "deferred rebuild should fire cleanly once released");
        assert!(!defer.pending);
        assert!(!defer.tick(false), "no duplicate rebuild loop after flush");

        // 5. Mid-world hot-swap with no held keys still defers by MIN_REBUILD_DEFER_TICKS (2) ticks.
        assert!(!defer.schedule(true, true, false));
        assert!(!defer.tick(false));
        assert!(!defer.tick(false));
        assert!(defer.tick(false));
        assert!(!defer.pending);

        // 6. Main menu explicit rebind with no held keys dispatches immediately.
        assert!(defer.schedule(false, false, false));
        assert!(!defer.pending);

        // 7. Safety cap prevents starvation if a release event is ever dropped.
        assert!(!defer.schedule(true, false, true));
        let mut fired_at = None;
        for t in 1..=(MAX_HOLD_DEFER_TICKS + 5) {
            if defer.tick(true) {
                fired_at = Some(t);
                break;
            }
        }
        assert_eq!(fired_at, Some(MAX_HOLD_DEFER_TICKS));
        assert!(!defer.pending);
    }
}
