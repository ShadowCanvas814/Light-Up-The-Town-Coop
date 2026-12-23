//! Accessibility Toggle-vs-Hold state machines & `UObject::ProcessEvent` hooks
//! Toggle/hold accessibility behaviors:
//! - Toggle Sprint (`Hold` | `Toggle` | `ToggleAutoStop` w/ 0.35s idle auto-cancel)
//! - Toggle Aim / Zoom (`IA_ToggleAimMode` `_11` Started / `_12` Completed)
//! - Toggle Tips / Help Overlay (`IA_OpenHelpMenu`)
//! - Single-Press Cutscene Skip (`UI_SkipCutsceneOverlay::SetNewProgressAmount` -> 1.0)
//! - Toggle Throw-Adjust (`IA_ThrowDecoration`)
//! - Tunable Scissor Hold duration (`IA_Cut` / `CutPressedTimer`, 0.15s..=1.0s)
//! - Context-reset safety guards on Pause / Map / Cutscene / PhotoMode / ViewMode switch.

use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use lutt_protocol::config::{
    AccessibilityConfig, CutsceneSkipInputMode, HoldToggleMode, SprintMode,
};
use lutt_ue5::{
    find_function, global_name_pool, invoke_process_event, is_readable_range,
    resolve_property_offset, EngineGlobals, FUObjectArray, FWeakObjectPtr, UFunction, UObject,
};

/// Idle threshold (seconds) before `SprintMode::ToggleAutoStop` automatically cancels sprint.
pub const SPRINT_AUTO_STOP_IDLE_SECS: f32 = 0.35;

/// Telemetry snapshot of accessibility toggles and input interventions.
#[derive(Debug, Clone, Default)]
pub struct AccessibilitySnapshot {
    pub sprint_active: bool,
    pub aim_active: bool,
    pub tips_active: bool,
    pub throw_adjust_active: bool,
    pub suppressed_events: u64,
    pub rewritten_events: u64,
    pub context_resets: u64,
    pub flush_pressed_keys_calls: u64,
}

/// Pure, unit-testable state machine driving both live `ProcessEvent` hooks and offline simulation.
#[derive(Debug, Clone, Default)]
pub struct AccessibilityFsm {
    pub sprint_active: bool,
    pub aim_active: bool,
    pub tips_active: bool,
    pub throw_adjust_active: bool,
    pub move_idle_secs: f32,
    pub suppressed_events: u64,
    pub rewritten_events: u64,
    pub context_resets: u64,
    pub flush_pressed_keys_calls: u64,
}

/// Decision returned by the FSM for a single intercepted `ProcessEvent` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventDisposition {
    /// Forward original `ProcessEvent` unchanged.
    Forward,
    /// Forward original `ProcessEvent` after rewriting its boolean/float action value.
    RewriteBool(bool),
    /// Suppress original `ProcessEvent` completely.
    Suppress,
    /// Suppress original `ProcessEvent` and dispatch the paired Aim Completed (`_12`) handler.
    SuppressAndInvokeAimCompleted,
}

impl AccessibilityFsm {
    pub fn snapshot(&self) -> AccessibilitySnapshot {
        AccessibilitySnapshot {
            sprint_active: self.sprint_active,
            aim_active: self.aim_active,
            tips_active: self.tips_active,
            throw_adjust_active: self.throw_adjust_active,
            suppressed_events: self.suppressed_events,
            rewritten_events: self.rewritten_events,
            context_resets: self.context_resets,
            flush_pressed_keys_calls: self.flush_pressed_keys_calls,
        }
    }

    pub fn handle_sprint(&mut self, mode: SprintMode, pressed: bool) -> EventDisposition {
        match mode {
            SprintMode::Hold => {
                self.sprint_active = pressed;
                if pressed {
                    self.move_idle_secs = 0.0;
                }
                EventDisposition::Forward
            }
            SprintMode::Toggle | SprintMode::ToggleAutoStop => {
                if pressed {
                    self.sprint_active = !self.sprint_active;
                    self.move_idle_secs = 0.0;
                    if !self.sprint_active {
                        self.rewritten_events += 1;
                        EventDisposition::RewriteBool(false)
                    } else {
                        EventDisposition::Forward
                    }
                } else {
                    self.suppressed_events += 1;
                    EventDisposition::Suppress
                }
            }
        }
    }

    pub fn handle_aim(&mut self, mode: HoldToggleMode, is_started: bool) -> EventDisposition {
        match mode {
            HoldToggleMode::Hold => {
                self.aim_active = is_started;
                EventDisposition::Forward
            }
            HoldToggleMode::Toggle => {
                if is_started {
                    self.aim_active = !self.aim_active;
                    if self.aim_active {
                        EventDisposition::Forward
                    } else {
                        self.suppressed_events += 1;
                        self.rewritten_events += 1;
                        EventDisposition::SuppressAndInvokeAimCompleted
                    }
                } else if self.aim_active {
                    self.suppressed_events += 1;
                    EventDisposition::Suppress
                } else {
                    EventDisposition::Forward
                }
            }
        }
    }

    pub fn handle_tips(&mut self, mode: HoldToggleMode, pressed: bool) -> EventDisposition {
        match mode {
            HoldToggleMode::Hold => {
                self.tips_active = pressed;
                EventDisposition::Forward
            }
            HoldToggleMode::Toggle => {
                if pressed {
                    self.tips_active = !self.tips_active;
                    if !self.tips_active {
                        self.rewritten_events += 1;
                        EventDisposition::RewriteBool(false)
                    } else {
                        EventDisposition::Forward
                    }
                } else {
                    self.suppressed_events += 1;
                    EventDisposition::Suppress
                }
            }
        }
    }

    pub fn handle_throw_adjust(&mut self, toggle_enabled: bool, pressed: bool) -> EventDisposition {
        if !toggle_enabled {
            self.throw_adjust_active = pressed;
            return EventDisposition::Forward;
        }
        if pressed {
            self.throw_adjust_active = !self.throw_adjust_active;
            if !self.throw_adjust_active {
                self.rewritten_events += 1;
                EventDisposition::RewriteBool(false)
            } else {
                EventDisposition::Forward
            }
        } else if self.throw_adjust_active {
            self.suppressed_events += 1;
            EventDisposition::Suppress
        } else {
            EventDisposition::Forward
        }
    }

    /// Returns `true` if `SinglePress` mode should force cutscene skip progress to `1.0`.
    pub fn handle_cutscene_skip_progress(
        &mut self,
        mode: CutsceneSkipInputMode,
        progress: f32,
    ) -> bool {
        if mode == CutsceneSkipInputMode::SinglePress && progress > 0.0 && progress < 1.0 {
            self.rewritten_events += 1;
            true
        } else {
            false
        }
    }

    /// Advance idle movement timer; returns `true` when `ToggleAutoStop` auto-cancels sprint.
    pub fn advance_idle(&mut self, mode: SprintMode, delta_secs: f32, is_moving: bool) -> bool {
        let delta_secs = crate::sync::sanitize_dt(delta_secs, 10.0);
        if is_moving {
            self.move_idle_secs = 0.0;
            return false;
        }
        if mode == SprintMode::ToggleAutoStop && self.sprint_active && delta_secs > 0.0 {
            self.move_idle_secs += delta_secs;
            if self.move_idle_secs > SPRINT_AUTO_STOP_IDLE_SECS {
                self.sprint_active = false;
                self.move_idle_secs = 0.0;
                self.context_resets += 1;
                return true;
            }
        }
        false
    }

    /// Reset active hold-toggles on Pause / Map / Cutscene / PhotoMode / ViewSwitch.
    /// Returns `(had_sprint, had_aim)` so the live hook can emit `StopRun` / Aim Completed if needed.
    pub fn reset_on_context_change(&mut self) -> (bool, bool) {
        let had_sprint = self.sprint_active;
        let had_aim = self.aim_active;
        let any_active =
            self.sprint_active || self.aim_active || self.tips_active || self.throw_adjust_active;
        self.sprint_active = false;
        self.aim_active = false;
        self.tips_active = false;
        self.throw_adjust_active = false;
        self.move_idle_secs = 0.0;
        if any_active {
            self.context_resets += 1;
        }
        (had_sprint, had_aim)
    }

    /// Resets any latched toggle state and records a `FlushPressedKeys` trigger when closing
    /// Pause, Co-op, or Controls Remapper modals (works around UE-203642 stuck keys).
    pub fn handle_modal_close(&mut self) -> (bool, bool) {
        let res = self.reset_on_context_change();
        self.flush_pressed_keys_calls = self.flush_pressed_keys_calls.saturating_add(1);
        res
    }

    /// Returns true if any toggled gameplay action is currently latched active.
    pub fn has_any_active_toggle(&self) -> bool {
        self.sprint_active || self.aim_active || self.tips_active || self.throw_adjust_active
    }

    /// Clear modal-cancelable states (`tips`, `throw_adjust`) on `IA_UI_Cancel`.
    pub fn handle_cancel(&mut self) {
        if self.tips_active || self.throw_adjust_active {
            self.tips_active = false;
            self.throw_adjust_active = false;
            self.context_resets += 1;
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum ActionParamKind {
    /// UE 5.4 `FInputActionValue` (`FVector` x at `offset` as `f64`, >= 24 bytes).
    InputActionValueF64(usize),
    /// Single `bool` / `u8` at `offset`.
    BoolByte(usize),
    /// Single `f32` at `offset`.
    Float32(usize),
}

struct RuntimeAccessibility {
    fsm: AccessibilityFsm,
    cfg: AccessibilityConfig,
    globals: Option<&'static EngineGlobals>,
    character_weak: FWeakObjectPtr,
    aim_completed_func: FWeakObjectPtr,
    saw_move_this_tick: bool,
    param_cache: HashMap<usize, Option<ActionParamKind>>,
}

impl Default for RuntimeAccessibility {
    fn default() -> Self {
        Self {
            fsm: AccessibilityFsm::default(),
            cfg: AccessibilityConfig::default(),
            globals: None,
            character_weak: FWeakObjectPtr::INVALID,
            aim_completed_func: FWeakObjectPtr::INVALID,
            saw_move_this_tick: false,
            param_cache: HashMap::new(),
        }
    }
}

static ACCESSIBILITY: OnceLock<Mutex<RuntimeAccessibility>> = OnceLock::new();

fn lock_state() -> &'static Mutex<RuntimeAccessibility> {
    ACCESSIBILITY.get_or_init(|| Mutex::new(RuntimeAccessibility::default()))
}

pub fn init(globals: &'static EngineGlobals, cfg: &AccessibilityConfig) {
    if let Ok(mut st) = lock_state().lock() {
        st.globals = Some(globals);
        st.cfg = cfg.clone();
        st.fsm = AccessibilityFsm::default();
        st.character_weak = FWeakObjectPtr::INVALID;
        st.aim_completed_func = FWeakObjectPtr::INVALID;
        st.param_cache.clear();
    }
}

pub fn shutdown() {
    if let Ok(mut st) = lock_state().lock() {
        st.globals = None;
        st.character_weak = FWeakObjectPtr::INVALID;
        st.aim_completed_func = FWeakObjectPtr::INVALID;
        st.param_cache.clear();
    }
}

pub fn update_config(cfg: &AccessibilityConfig) {
    if let Ok(mut st) = lock_state().lock() {
        let prev_sprint = st.cfg.sprint_mode;
        let prev_aim = st.cfg.aim_mode;
        let prev_tips = st.cfg.tips_mode;
        st.cfg = cfg.clone();
        if prev_sprint != cfg.sprint_mode && cfg.sprint_mode == SprintMode::Hold {
            st.fsm.sprint_active = false;
        }
        if prev_aim != cfg.aim_mode && cfg.aim_mode == HoldToggleMode::Hold {
            st.fsm.aim_active = false;
        }
        if prev_tips != cfg.tips_mode && cfg.tips_mode == HoldToggleMode::Hold {
            st.fsm.tips_active = false;
        }
    }
}

pub fn snapshot() -> AccessibilitySnapshot {
    lock_state()
        .lock()
        .map(|st| st.fsm.snapshot())
        .unwrap_or_default()
}

/// Offline & RPC simulation hook to verify all accessibility state machines deterministically.
pub fn simulate_event(
    cfg: &AccessibilityConfig,
    kind: &str,
    pressed: bool,
    idle_secs: f32,
) -> AccessibilitySnapshot {
    let Ok(mut st) = lock_state().lock() else {
        return AccessibilitySnapshot::default();
    };
    st.cfg = cfg.clone();
    let k = kind.trim().to_ascii_lowercase();
    match k.as_str() {
        "sprint" | "run" | "ia_run" => {
            let _ = st.fsm.handle_sprint(cfg.sprint_mode, pressed);
        }
        "aim" | "zoom" | "ia_toggleaimmode" => {
            let _ = st.fsm.handle_aim(cfg.aim_mode, pressed);
        }
        "tips" | "help" | "ia_openhelpmenu" => {
            let _ = st.fsm.handle_tips(cfg.tips_mode, pressed);
        }
        "cutscene_skip" | "skip" | "ui_skipcutsceneoverlay" => {
            if pressed {
                let _ = st.fsm.handle_cutscene_skip_progress(cfg.cutscene_skip_mode, 0.05);
            }
        }
        "throw_adjust" | "throw" | "ia_throwdecoration" => {
            let _ = st.fsm.handle_throw_adjust(cfg.throw_adjust_toggle, pressed);
        }
        "scissor" | "cut" | "ia_cut" => {
            if pressed && (cfg.scissor_hold_seconds - 0.50).abs() > 1e-4 {
                st.fsm.rewritten_events += 1;
            }
        }
        "cancel" | "ia_ui_cancel" => {
            st.fsm.handle_cancel();
        }
        "pause" | "map" | "photo_mode" | "cutscene" | "view_switch" | "context_reset" => {
            let _ = st.fsm.reset_on_context_change();
        }
        "unpause" | "close_pause" | "modal_close" => {
            let _ = st.fsm.handle_modal_close();
        }
        "tick" | "idle" => {}
        _ => {}
    }
    if idle_secs.is_finite() && idle_secs > 0.0 {
        let _ = st.fsm.advance_idle(cfg.sprint_mode, idle_secs, false);
    }
    st.fsm.snapshot()
}

/// Returns true if any toggled gameplay action is currently latched active.
pub fn has_active_toggle_input() -> bool {
    lock_state()
        .lock()
        .map(|st| st.fsm.has_any_active_toggle())
        .unwrap_or(false)
}

/// Invokes `APlayerController::FlushPressedKeys` and resets latched toggles whenever Pause,
/// Co-op, or Remapper modals close so Enhanced Input actions
/// never get stuck in `Pressed:Held` after clicking CommonUI unpause.
pub fn flush_pressed_keys_on_modal_close(g: Option<&EngineGlobals>) -> bool {
    let (had_sprint, char_weak, fallback_g) = {
        let Ok(mut st) = lock_state().lock() else {
            return false;
        };
        let (s, _) = st.fsm.handle_modal_close();
        (s, st.character_weak, st.globals)
    };
    let live_g = g.or(fallback_g);
    if had_sprint {
        if let Some(g_ref) = live_g {
            unsafe { invoke_character_noarg_func(g_ref, char_weak, "StopRun") };
        }
    }
    if let Some(g_ref) = live_g {
        unsafe { crate::ui::registry::ue_ui::flush_player_pressed_keys(g_ref) }
    } else {
        true
    }
}

/// Resets latched toggle Sprint / Aim / Tips / ThrowAdjust states on UI modal open or zone travel
/// stopping active character sprint when live `EngineGlobals` are attached.
pub fn reset_on_context_change(g: Option<&EngineGlobals>) -> (bool, bool) {
    let (had_sprint, had_aim, char_weak, fallback_g) = {
        let Ok(mut st) = lock_state().lock() else {
            return (false, false);
        };
        let (s, a) = st.fsm.reset_on_context_change();
        (s, a, st.character_weak, st.globals)
    };
    if had_sprint {
        if let Some(g_ref) = g.or(fallback_g) {
            unsafe { invoke_character_noarg_func(g_ref, char_weak, "StopRun") };
        }
    }
    (had_sprint, had_aim)
}

/// Called once per game tick to drive `SprintMode::ToggleAutoStop`.
pub fn on_game_tick(delta_seconds: f32) {
    let (globals, stop_char_weak) = {
        let Ok(mut st) = lock_state().lock() else {
            return;
        };
        let moved = st.saw_move_this_tick;
        st.saw_move_this_tick = false;
        let mode = st.cfg.sprint_mode;
        let dt = crate::sync::sanitize_dt(delta_seconds, 0.25);
        let auto_stopped = st.fsm.advance_idle(mode, dt, moved);
        if auto_stopped {
            (st.globals, Some(st.character_weak))
        } else {
            (None, None)
        }
    };

    if let (Some(g), Some(char_weak)) = (globals, stop_char_weak) {
        unsafe {
            invoke_character_noarg_func(g, char_weak, "StopRun");
        }
    }
}

/// `UObject::ProcessEvent` pre-hook for accessibility state machines.
/// Returns `true` to suppress the original `ProcessEvent` call.
pub fn on_process_event(obj: *mut c_void, func: *mut c_void, parms: *mut c_void) -> bool {
    if obj.is_null() || func.is_null() {
        return false;
    }
    let globals = match lock_state().lock() {
        Ok(st) => st.globals,
        Err(_) => return false,
    };
    let Some(g) = globals else {
        return false;
    };

    let Some(pool) = (unsafe { global_name_pool(g) }) else {
        return false;
    };
    let ufunc = func as *const UFunction;
    if !is_readable_range(ufunc as usize, core::mem::size_of::<UFunction>()) {
        return false;
    }
    let Some(func_name) = (unsafe { pool.resolve_name((*ufunc).base.base.base.name_private) }) else {
        return false;
    };

    // Fast path: ignore high-frequency engine/render functions unrelated to input/accessibility.
    let interesting = func_name.starts_with("InpActEvt_IA_")
        || func_name == "SetNewProgressAmount"
        || func_name == "ToggleHelpMenu"
        || func_name == "K2_SetTimer"
        || func_name == "K2_SetTimerDelegate"
        || func_name == "OpenPauseMenu"
        || func_name == "ClosePauseMenu"
        || func_name == "ResumeGame"
        || func_name == "UnpauseGame"
        || func_name == "OnResumeClicked"
        || func_name == "SetGamePaused"
        || func_name == "OpenMap"
        || func_name == "EnterPhotoMode"
        || func_name == "ExitPhotoMode"
        || func_name == "PlayCutscene"
        || func_name == "StartCutscene"
        || func_name == "SwitchViewMode"
        || func_name == "ReceiveEndPlay";
    if !interesting {
        return false;
    }

    // Track movement activity for SprintMode::ToggleAutoStop.
    if func_name.starts_with("InpActEvt_IA_Move_H") {
        if let Some(pressed) = unsafe { read_action_value_nonzero(ufunc, parms, pool) } {
            if pressed {
                if let Ok(mut st) = lock_state().lock() {
                    st.saw_move_this_tick = true;
                    st.fsm.move_idle_secs = 0.0;
                }
            }
        }
        return false;
    }

    // Flush held Enhanced Input keys when closing pause or modal menus:
    // Flush Enhanced Input pressed keys whenever Pause closes or `SetGamePaused(false)` fires.
    let is_unpause_event = matches!(
        func_name.as_str(),
        "ClosePauseMenu" | "ResumeGame" | "UnpauseGame" | "OnResumeClicked"
    ) || (func_name == "SetGamePaused"
        && !parms.is_null()
        && unsafe {
            resolve_property_offset(&(*ufunc).base, pool, "bPaused")
                .and_then(|info| lutt_ue5::read_bool_property(parms as *const u8, &info))
        }
        .is_some_and(|paused| !paused));
    if is_unpause_event {
        let _ = flush_pressed_keys_on_modal_close(Some(g));
        return false;
    }

    // Context reset triggers: Pause, Map, PhotoMode, Cutscene, ViewSwitch, EndPlay.
    if func_name.starts_with("InpActEvt_IA_Pause")
        || func_name.starts_with("InpActEvt_IA_OpenMap")
        || func_name.starts_with("InpActEvt_IA_TogglePhotoMode")
        || func_name.starts_with("InpActEvt_IA_SwitchView")
        || func_name == "OpenPauseMenu"
        || func_name == "ClosePauseMenu"
        || func_name == "ResumeGame"
        || func_name == "UnpauseGame"
        || func_name == "OnResumeClicked"
        || func_name == "SetGamePaused"
        || func_name == "OpenMap"
        || func_name == "EnterPhotoMode"
        || func_name == "ExitPhotoMode"
        || func_name == "PlayCutscene"
        || func_name == "StartCutscene"
        || func_name == "SwitchViewMode"
    {
        let (had_sprint, char_weak) = {
            let Ok(mut st) = lock_state().lock() else {
                return false;
            };
            let (s, _) = st.fsm.reset_on_context_change();
            (s, st.character_weak)
        };
        if had_sprint {
            unsafe { invoke_character_noarg_func(g, char_weak, "StopRun") };
        }
        return false;
    }

    if func_name == "ReceiveEndPlay" {
        let matches_char = {
            let Ok(mut st) = lock_state().lock() else {
                return false;
            };
            let arr = unsafe { &*(g.guobject_array as *const FUObjectArray) };
            let is_char = unsafe { arr.resolve_weak(st.character_weak) }
                .map(|p| p as *mut c_void == obj)
                .unwrap_or(false);
            if is_char {
                st.fsm.reset_on_context_change();
                st.character_weak = FWeakObjectPtr::INVALID;
            }
            is_char
        };
        let _ = matches_char;
        return false;
    }

    // IA_UI_Cancel clears open toggle Tips / ThrowAdjust cleanly.
    if func_name.starts_with("InpActEvt_IA_UI_Cancel") {
        if let Ok(mut st) = lock_state().lock() {
            st.fsm.handle_cancel();
        }
        return false;
    }

    // 1. Toggle Sprint (`InpActEvt_IA_Run_*`)
    if func_name.starts_with("InpActEvt_IA_Run") {
        let pressed = unsafe { read_action_value_nonzero(ufunc, parms, pool) }.unwrap_or(true);
        let disp = {
            let Ok(mut st) = lock_state().lock() else {
                return false;
            };
            unsafe { cache_character_weak(g, &mut st, obj) };
            let mode = st.cfg.sprint_mode;
            st.fsm.handle_sprint(mode, pressed)
        };
        return apply_bool_disposition(ufunc, parms, pool, disp);
    }

    // 2. Toggle Aim (`InpActEvt_IA_ToggleAimMode_*`: `_11` Started vs `_12` Completed)
    if func_name.starts_with("InpActEvt_IA_ToggleAimMode") {
        let is_completed = func_name.ends_with("_12")
            || func_name.contains("Completed")
            || !unsafe { read_action_value_nonzero(ufunc, parms, pool) }.unwrap_or(true);
        let (disp, completed_fn_weak) = {
            let Ok(mut st) = lock_state().lock() else {
                return false;
            };
            unsafe { cache_character_weak(g, &mut st, obj) };
            if is_completed && g.guobject_array != 0 {
                let arr = unsafe { &*(g.guobject_array as *const FUObjectArray) };
                st.aim_completed_func = unsafe { (*(func as *const UObject)).to_weak(arr) };
            }
            let mode = st.cfg.aim_mode;
            let d = st.fsm.handle_aim(mode, !is_completed);
            (d, st.aim_completed_func)
        };
        match disp {
            EventDisposition::Forward => return false,
            EventDisposition::Suppress => return true,
            EventDisposition::SuppressAndInvokeAimCompleted => {
                if g.guobject_array != 0 {
                    let arr = unsafe { &*(g.guobject_array as *const FUObjectArray) };
                    if let Some(comp_fn) = unsafe { arr.resolve_weak(completed_fn_weak) } {
                        let _ = unsafe { invoke_process_event(g, obj, comp_fn as *mut c_void, parms) };
                    }
                }
                return true;
            }
            EventDisposition::RewriteBool(v) => {
                unsafe { write_action_value_bool(ufunc, parms, pool, v) };
                return false;
            }
        }
    }

    // 3. Toggle Tips (`InpActEvt_IA_OpenHelpMenu_*`)
    if func_name.starts_with("InpActEvt_IA_OpenHelpMenu") {
        let pressed = unsafe { read_action_value_nonzero(ufunc, parms, pool) }.unwrap_or(true);
        let disp = {
            let Ok(mut st) = lock_state().lock() else {
                return false;
            };
            let mode = st.cfg.tips_mode;
            st.fsm.handle_tips(mode, pressed)
        };
        return apply_bool_disposition(ufunc, parms, pool, disp);
    }

    // 4. Toggle Throw-Adjust (`InpActEvt_IA_ThrowDecoration_*`)
    if func_name.starts_with("InpActEvt_IA_ThrowDecoration") {
        let pressed = unsafe { read_action_value_nonzero(ufunc, parms, pool) }.unwrap_or(true);
        let disp = {
            let Ok(mut st) = lock_state().lock() else {
                return false;
            };
            let enabled = st.cfg.throw_adjust_toggle;
            st.fsm.handle_throw_adjust(enabled, pressed)
        };
        return apply_bool_disposition(ufunc, parms, pool, disp);
    }

    // 5. Single-Press Cutscene Skip (`UI_SkipCutsceneOverlay::SetNewProgressAmount`)
    if func_name == "SetNewProgressAmount" && !parms.is_null() {
        let parms_size = unsafe { (*ufunc).parms_size as usize };
        if parms_size >= 4 && is_readable_range(parms as usize, 4) {
            let cur = unsafe { *(parms as *const f32) };
            let force_full = {
                let Ok(mut st) = lock_state().lock() else {
                    return false;
                };
                let mode = st.cfg.cutscene_skip_mode;
                st.fsm.handle_cutscene_skip_progress(mode, cur)
            };
            if force_full {
                unsafe { *(parms as *mut f32) = 1.0f32 };
            }
        }
        return false;
    }

    // 6. Scissor Hold tuning (`K2_SetTimer` / `K2_SetTimerDelegate` for `CutPressedTimerFinishedEvent`)
    if (func_name == "K2_SetTimer" || func_name == "K2_SetTimerDelegate") && !parms.is_null() {
        unsafe { maybe_tune_scissor_timer(ufunc, parms, pool) };
    }

    false
}

unsafe fn cache_character_weak(g: &EngineGlobals, st: &mut RuntimeAccessibility, obj: *mut c_void) {
    if g.guobject_array == 0 || obj.is_null() {
        return;
    }
    let arr = &*(g.guobject_array as *const FUObjectArray);
    st.character_weak = (*(obj as *const UObject)).to_weak(arr);
}

unsafe fn invoke_character_noarg_func(
    g: &EngineGlobals,
    char_weak: FWeakObjectPtr,
    func_name: &str,
) {
    if g.guobject_array == 0 || char_weak.is_explicitly_null() {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let arr = &*(g.guobject_array as *const FUObjectArray);
    let Some(char_obj) = arr.resolve_weak(char_weak) else {
        return;
    };
    if (*char_obj).class_private.is_null() {
        return;
    }
    let Some(ufunc) = find_function(&(*(*char_obj).class_private).base, pool, func_name) else {
        return;
    };
    if (*ufunc).parms_size == 0 {
        let _ = invoke_process_event(g, char_obj as *mut c_void, ufunc as *mut c_void, core::ptr::null_mut());
    }
}

fn apply_bool_disposition(
    ufunc: *const UFunction,
    parms: *mut c_void,
    pool: &lutt_ue5::FNamePool,
    disp: EventDisposition,
) -> bool {
    match disp {
        EventDisposition::Forward => false,
        EventDisposition::Suppress | EventDisposition::SuppressAndInvokeAimCompleted => true,
        EventDisposition::RewriteBool(v) => {
            unsafe { write_action_value_bool(ufunc, parms, pool, v) };
            false
        }
    }
}

unsafe fn resolve_action_param(
    ufunc: *const UFunction,
    pool: &lutt_ue5::FNamePool,
) -> Option<ActionParamKind> {
    let key = ufunc as usize;
    if let Ok(st) = lock_state().lock() {
        if let Some(&cached) = st.param_cache.get(&key) {
            return cached;
        }
    }
    let info = resolve_property_offset(&(*ufunc).base, pool, "ActionValue")
        .or_else(|| resolve_property_offset(&(*ufunc).base, pool, "Value"));
    let kind = info.and_then(|pi| {
        if pi.element_size >= 24 {
            Some(ActionParamKind::InputActionValueF64(pi.offset))
        } else if pi.element_size == 1 {
            Some(ActionParamKind::BoolByte(pi.offset))
        } else if pi.element_size == 4 {
            Some(ActionParamKind::Float32(pi.offset))
        } else {
            None
        }
    });
    if let Ok(mut st) = lock_state().lock() {
        st.param_cache.insert(key, kind);
    }
    kind
}

unsafe fn read_action_value_nonzero(
    ufunc: *const UFunction,
    parms: *mut c_void,
    pool: &lutt_ue5::FNamePool,
) -> Option<bool> {
    if parms.is_null() {
        return None;
    }
    let parms_size = (*ufunc).parms_size as usize;
    let kind = resolve_action_param(ufunc, pool)?;
    match kind {
        ActionParamKind::InputActionValueF64(off) if off + 8 <= parms_size => {
            let p = (parms as *const u8).add(off) as *const f64;
            if is_readable_range(p as usize, 8) {
                Some((*p).abs() > 0.01)
            } else {
                None
            }
        }
        ActionParamKind::BoolByte(off) if off + 1 <= parms_size => {
            let p = (parms as *const u8).add(off);
            if is_readable_range(p as usize, 1) {
                Some(*p != 0)
            } else {
                None
            }
        }
        ActionParamKind::Float32(off) if off + 4 <= parms_size => {
            let p = (parms as *const u8).add(off) as *const f32;
            if is_readable_range(p as usize, 4) {
                Some((*p).abs() > 0.01)
            } else {
                None
            }
        }
        _ => None,
    }
}

unsafe fn write_action_value_bool(
    ufunc: *const UFunction,
    parms: *mut c_void,
    pool: &lutt_ue5::FNamePool,
    val: bool,
) {
    if parms.is_null() {
        return;
    }
    let parms_size = (*ufunc).parms_size as usize;
    let Some(kind) = resolve_action_param(ufunc, pool) else {
        return;
    };
    match kind {
        ActionParamKind::InputActionValueF64(off) if off + 8 <= parms_size => {
            let p = (parms as *mut u8).add(off) as *mut f64;
            if is_readable_range(p as usize, 8) {
                *p = if val { 1.0 } else { 0.0 };
            }
        }
        ActionParamKind::BoolByte(off) if off + 1 <= parms_size => {
            let p = (parms as *mut u8).add(off);
            if is_readable_range(p as usize, 1) {
                *p = u8::from(val);
            }
        }
        ActionParamKind::Float32(off) if off + 4 <= parms_size => {
            let p = (parms as *mut u8).add(off) as *mut f32;
            if is_readable_range(p as usize, 4) {
                *p = if val { 1.0 } else { 0.0 };
            }
        }
        _ => {}
    }
}

unsafe fn maybe_tune_scissor_timer(
    ufunc: *const UFunction,
    parms: *mut c_void,
    pool: &lutt_ue5::FNamePool,
) {
    let target_sec = match lock_state().lock() {
        Ok(st) => {
            if st.cfg.scissor_hold_seconds.is_finite() {
                st.cfg.scissor_hold_seconds.clamp(0.15, 1.0)
            } else {
                0.50
            }
        }
        Err(_) => return,
    };
    if (target_sec - 0.50).abs() < 1e-4 {
        return;
    }
    let parms_size = (*ufunc).parms_size as usize;
    // Check `FunctionName` (FString) or `Delegate` (FScriptDelegate: Object + FName FunctionName at +8).
    let mut is_scissor_timer = false;
    if let Some(fn_prop) = resolve_property_offset(&(*ufunc).base, pool, "FunctionName") {
        if fn_prop.offset + core::mem::size_of::<lutt_ue5::FString>() <= parms_size {
            let fstr = &*((parms as *const u8).add(fn_prop.offset) as *const lutt_ue5::FString);
            if fstr.to_rust_string().contains("CutPressedTimer") {
                is_scissor_timer = true;
            }
        }
    } else if let Some(del_prop) = resolve_property_offset(&(*ufunc).base, pool, "Delegate") {
        // FScriptDelegate: FWeakObjectPtr Object (+0x00, 8B) + FName FunctionName (+0x08, 8B)
        if del_prop.offset + 16 <= parms_size {
            let fname = *((parms as *const u8).add(del_prop.offset + 8) as *const lutt_ue5::FName);
            if let Some(name) = pool.resolve_name(fname) {
                if name.contains("CutPressedTimer") {
                    is_scissor_timer = true;
                }
            }
        }
    }
    if !is_scissor_timer {
        return;
    }
    if let Some(time_prop) = resolve_property_offset(&(*ufunc).base, pool, "Time") {
        if time_prop.element_size == 4 && time_prop.offset + 4 <= parms_size {
            *((parms as *mut u8).add(time_prop.offset) as *mut f32) = target_sec;
            if let Ok(mut st) = lock_state().lock() {
                st.fsm.rewritten_events += 1;
            }
        } else if time_prop.element_size == 8 && time_prop.offset + 8 <= parms_size {
            *((parms as *mut u8).add(time_prop.offset) as *mut f64) = target_sec as f64;
            if let Ok(mut st) = lock_state().lock() {
                st.fsm.rewritten_events += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_sprint_and_auto_stop_idle_fsm() {
        let mut fsm = AccessibilityFsm::default();
        // Tap 1 down -> sprint ON, forwarded
        assert_eq!(fsm.handle_sprint(SprintMode::ToggleAutoStop, true), EventDisposition::Forward);
        assert!(fsm.sprint_active);
        // Key up -> suppressed so sprint stays ON
        assert_eq!(fsm.handle_sprint(SprintMode::ToggleAutoStop, false), EventDisposition::Suppress);
        assert!(fsm.sprint_active);
        assert_eq!(fsm.suppressed_events, 1);

        // Idle below threshold does not cancel
        assert!(!fsm.advance_idle(SprintMode::ToggleAutoStop, 0.20, false));
        assert!(fsm.sprint_active);
        // Movement resets idle timer
        assert!(!fsm.advance_idle(SprintMode::ToggleAutoStop, 0.20, true));
        assert!(fsm.sprint_active);
        // Idle past 0.35s auto-cancels sprint cleanly
        assert!(fsm.advance_idle(SprintMode::ToggleAutoStop, 0.40, false));
        assert!(!fsm.sprint_active);
        assert_eq!(fsm.context_resets, 1);
    }

    #[test]
    fn toggle_aim_tips_throw_and_single_press_skip() {
        let mut fsm = AccessibilityFsm::default();
        // Aim Toggle: Started -> ON, Completed suppressed, second Started -> SuppressAndInvokeAimCompleted
        assert_eq!(fsm.handle_aim(HoldToggleMode::Toggle, true), EventDisposition::Forward);
        assert!(fsm.aim_active);
        assert_eq!(fsm.handle_aim(HoldToggleMode::Toggle, false), EventDisposition::Suppress);
        assert!(fsm.aim_active);
        assert_eq!(
            fsm.handle_aim(HoldToggleMode::Toggle, true),
            EventDisposition::SuppressAndInvokeAimCompleted
        );
        assert!(!fsm.aim_active);

        // Tips Toggle + Context Reset clears stuck states
        assert_eq!(fsm.handle_tips(HoldToggleMode::Toggle, true), EventDisposition::Forward);
        assert!(fsm.tips_active);
        assert_eq!(fsm.handle_tips(HoldToggleMode::Toggle, false), EventDisposition::Suppress);
        assert_eq!(fsm.handle_throw_adjust(true, true), EventDisposition::Forward);
        assert!(fsm.throw_adjust_active);

        let (had_sprint, had_aim) = fsm.reset_on_context_change();
        assert!(!had_sprint && !had_aim);
        assert!(!fsm.tips_active && !fsm.throw_adjust_active);
        assert_eq!(fsm.context_resets, 1);

        // Single-Press Cutscene Skip forces partial progress to 1.0
        assert!(fsm.handle_cutscene_skip_progress(CutsceneSkipInputMode::SinglePress, 0.05));
        assert!(!fsm.handle_cutscene_skip_progress(CutsceneSkipInputMode::Hold, 0.05));
    }

    #[test]
    fn t8_ue_203642_pause_click_unpause_flushes_pressed_keys_and_clears_toggles() {
        let mut fsm = AccessibilityFsm::default();

        // Simulate holding/latching Sprint + Aim + Tips + ThrowAdjust before Pause -> click Unpause.
        assert_eq!(fsm.handle_sprint(SprintMode::Toggle, true), EventDisposition::Forward);
        assert_eq!(fsm.handle_aim(HoldToggleMode::Toggle, true), EventDisposition::Forward);
        assert_eq!(fsm.handle_tips(HoldToggleMode::Toggle, true), EventDisposition::Forward);
        assert_eq!(fsm.handle_throw_adjust(true, true), EventDisposition::Forward);
        assert!(fsm.has_any_active_toggle());

        // Closing Pause / Co-op / Remapper triggers `handle_modal_close`, clearing every toggle
        // and recording a `FlushPressedKeys` dispatch (`UE-203642`).
        let (had_sprint, had_aim) = fsm.handle_modal_close();
        assert!(had_sprint && had_aim);
        assert!(!fsm.has_any_active_toggle());
        assert_eq!(fsm.flush_pressed_keys_calls, 1);

        // Even with Hold mode (`Pressed:Held` native Enhanced Input stuck key), unpause MUST still
        // emit `FlushPressedKeys` so native actions don't stick.
        assert_eq!(fsm.handle_sprint(SprintMode::Hold, true), EventDisposition::Forward);
        let (had_hold_sprint, _) = fsm.handle_modal_close();
        assert!(had_hold_sprint);
        assert!(!fsm.sprint_active);
        assert_eq!(fsm.flush_pressed_keys_calls, 2);

        // NaN / Inf / negative dt must never poison `move_idle_secs`.
        assert_eq!(fsm.handle_sprint(SprintMode::ToggleAutoStop, true), EventDisposition::Forward);
        for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.5, 0.0] {
            assert!(!fsm.advance_idle(SprintMode::ToggleAutoStop, bad_dt, false));
            assert!(fsm.move_idle_secs.is_finite());
        }
        assert!(fsm.advance_idle(SprintMode::ToggleAutoStop, 0.40, false));
        assert!(!fsm.sprint_active);
    }

    #[test]
    fn t8_offline_flush_pressed_keys_on_modal_close_records_flush() {
        let before = snapshot().flush_pressed_keys_calls;
        let cfg = AccessibilityConfig {
            sprint_mode: SprintMode::Toggle,
            aim_mode: HoldToggleMode::Toggle,
            ..AccessibilityConfig::default()
        };
        let _ = simulate_event(&cfg, "sprint", true, 0.0);
        let _ = simulate_event(&cfg, "aim", true, 0.0);
        assert!(has_active_toggle_input());
        assert!(flush_pressed_keys_on_modal_close(None));
        let after = snapshot();
        assert!(!after.sprint_active);
        assert!(!after.aim_active);
        assert!(after.flush_pressed_keys_calls > before);
    }
}
