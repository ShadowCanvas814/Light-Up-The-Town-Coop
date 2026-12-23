//! Input core and controls remapper orchestrator.
//!
//! Coordinates isolated `controls.toml` persistence, direct 4-IMC Enhanced Input
//! mutations, 4-way independent Look Invert, Accessibility toggle state machines,
//! HID VID:PID + 4-layer Global Prompt Glyph Sync, and `remap_ui` callbacks.

pub mod accessibility;
pub mod config;
pub mod glyph_sync;
pub mod imc_mutator;
pub mod remap_ui;

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use lutt_assets::ActionCategory;
use lutt_protocol::config::{
    AccessibilityConfig, ControlsConfig, CutsceneSkipInputMode, HoldToggleMode, LookConfig,
    PromptPlatform, SprintMode,
};
use lutt_protocol::input_conflict::{ActionSlot, BindCheck, InputConflictSolver};
use lutt_ue5::{is_engine_ready, EngineGlobals};

use crate::logger;

pub use accessibility::AccessibilitySnapshot;
pub use glyph_sync::GlyphSyncSnapshot;
pub use imc_mutator::ImcLiveSnapshot;

/// Result of attempting a keybind mutation (including conflict / swap diagnostics).
#[derive(Debug, Clone)]
pub struct BindApplyResult {
    pub check: BindCheck,
    pub applied: bool,
    pub swapped_with: Vec<ActionSlot>,
    pub status: InputStatusSnapshot,
}

/// Unified thread-safe snapshot of controls config, live IMC state, accessibility,
/// glyph sync telemetry, and native remapper UI state.
#[derive(Debug, Clone)]
pub struct InputStatusSnapshot {
    pub config: ControlsConfig,
    pub controls_toml_path: String,
    pub imc: ImcLiveSnapshot,
    pub accessibility: AccessibilitySnapshot,
    pub glyph: GlyphSyncSnapshot,
    pub ui_json: String,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
}

struct InputCoreState {
    globals: Option<&'static EngineGlobals>,
    controls_path: Option<PathBuf>,
    config: ControlsConfig,
    solver: InputConflictSolver,
    last_hid_brand: glyph_sync::DetectedHidBrand,
}

impl Default for InputCoreState {
    fn default() -> Self {
        let cfg = ControlsConfig::default();
        let solver = config::solver_from_config(&cfg);
        Self {
            globals: None,
            controls_path: None,
            config: cfg,
            solver,
            last_hid_brand: glyph_sync::DetectedHidBrand::None,
        }
    }
}

static CORE_STATE: OnceLock<Mutex<InputCoreState>> = OnceLock::new();
static PENDING_SYNC_GEN: AtomicU64 = AtomicU64::new(0);
static APPLIED_SYNC_GEN: AtomicU64 = AtomicU64::new(0);
static GAME_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static GAME_TICKS: AtomicU64 = AtomicU64::new(0);
static IN_SYNC: AtomicBool = AtomicBool::new(false);

fn lock_core() -> &'static Mutex<InputCoreState> {
    CORE_STATE.get_or_init(|| Mutex::new(InputCoreState::default()))
}

/// Return the stored `EngineGlobals` reference once `input::init` has run.
pub fn globals() -> Option<&'static EngineGlobals> {
    lock_core().lock().ok().and_then(|st| st.globals)
}

/// Initialize the input subsystem from the bootstrap thread (thread-safe;
/// defers live UE object mutations to the first game-thread `on_engine_tick`).
pub fn init(globals: &'static EngineGlobals, coop_mod_dir: &Path) -> Result<(), String> {
    let toml_path = config::controls_toml_path(coop_mod_dir);
    let cfg = config::load_or_create_controls(&toml_path);
    let solver = config::solver_from_config(&cfg);
    let hid = glyph_sync::detect_connected_hid_brand();

    {
        let mut st = lock_core()
            .lock()
            .map_err(|_| "input core state lock poisoned".to_string())?;
        st.globals = Some(globals);
        st.controls_path = Some(toml_path.clone());
        st.config = cfg.clone();
        st.solver = solver.clone();
        st.last_hid_brand = hid;
    }

    imc_mutator::init(globals);
    imc_mutator::update_offline_snapshot(&cfg, &solver);
    accessibility::init(globals, &cfg.accessibility);
    glyph_sync::init(globals);
    glyph_sync::update_offline_snapshot(&cfg, &solver);
    remap_ui::init(globals);

    PENDING_SYNC_GEN.fetch_add(1, Ordering::AcqRel);
    logger::info(
        "INPUT_INIT",
        &format!(
            "controls_toml=\"{}\" platform={:?} overrides={} hid={}",
            toml_path.display(),
            cfg.prompts.platform,
            cfg.bindings.values().map(|m| m.len()).sum::<usize>(),
            hid.as_str()
        ),
    );
    Ok(())
}

/// Cleanly detach visual detours and release cached weak UE references on DLL unload.
pub fn shutdown() {
    remap_ui::shutdown();
    glyph_sync::shutdown();
    accessibility::shutdown();
    imc_mutator::shutdown();
    if let Ok(mut st) = lock_core().lock() {
        st.globals = None;
    }
    GAME_THREAD_ID.store(0, Ordering::Release);
    GAME_TICKS.store(0, Ordering::Release);
}

/// Per-frame UE game-thread tick callback wired from `boot.rs` (`UGameEngine::Tick`).
pub fn on_engine_tick(_engine: *mut c_void, delta_seconds: f32, _b_idle_mode: bool) {
    let tid = unsafe { GetCurrentThreadId() };
    GAME_THREAD_ID.store(tid, Ordering::Relaxed);
    let tick = GAME_TICKS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    imc_mutator::note_game_tick(tick);

    let Some(g) = globals() else {
        return;
    };
    if !is_engine_ready(g) {
        return;
    }

    let layer_reapply = imc_mutator::take_layer_reapply_request();
    let pending = PENDING_SYNC_GEN.load(Ordering::Acquire);
    let applied = APPLIED_SYNC_GEN.load(Ordering::Acquire);

    // Periodically check HID brand hot-plug (~every 120 ticks) when platform == Auto.
    let mut hid_changed = false;
    if tick % 120 == 0 {
        let is_auto = lock_core()
            .lock()
            .map(|st| st.config.prompts.platform == PromptPlatform::Auto)
            .unwrap_or(false);
        if is_auto {
            let detected = glyph_sync::detect_connected_hid_brand();
            if let Ok(mut st) = lock_core().lock() {
                if st.last_hid_brand != detected {
                    st.last_hid_brand = detected;
                    hid_changed = true;
                }
            }
        }
    }

    if pending > applied || layer_reapply || hid_changed {
        run_game_thread_sync(g, layer_reapply || hid_changed);
        if pending > applied {
            APPLIED_SYNC_GEN.store(pending, Ordering::Release);
        }
    }

    unsafe {
        let _ = imc_mutator::tick_deferred_rebuild(g);
    }

    let dt = crate::sync::sanitize_dt(delta_seconds, 0.25);
    accessibility::on_game_tick(dt);
    remap_ui::on_game_tick(dt);
}

/// `UObject::ProcessEvent` pre-hook wired from `boot.rs`.
/// Returns `true` to suppress the original `ProcessEvent` call.
pub fn on_process_event(obj: *mut c_void, func: *mut c_void, parms: *mut c_void) -> bool {
    // 1. Native Remap UI & Save-Pollution Guard (`UpdateUserOptionWithNewValue` suppression).
    if remap_ui::on_process_event(obj, func, parms) {
        return true;
    }
    // 2. Accessibility state machines (Sprint / Aim / Tips / ThrowAdjust / CutsceneSkip / Scissor).
    if accessibility::on_process_event(obj, func, parms) {
        return true;
    }
    // 3. IMC Layer Manager & Drag-Aim invert guard.
    imc_mutator::on_process_event(obj, func, parms);
    // 4. Forced-platform DataTable icon override.
    glyph_sync::on_process_event(obj, func, parms);
    false
}

fn run_game_thread_sync(g: &'static EngineGlobals, is_layer_reapply: bool) {
    if IN_SYNC.swap(true, Ordering::AcqRel) {
        return;
    }
    let (cfg, solver) = match lock_core().lock() {
        Ok(st) => (st.config.clone(), st.solver.clone()),
        Err(_) => {
            IN_SYNC.store(false, Ordering::Release);
            return;
        }
    };
    unsafe {
        let _ = imc_mutator::sync_all_imcs(g, &cfg, &solver, is_layer_reapply);
        let _ = glyph_sync::sync_all_glyphs(g, &cfg, &solver);
    }
    remap_ui::on_controls_changed();
    IN_SYNC.store(false, Ordering::Release);
}

fn persist_and_schedule_sync(
    cfg: &ControlsConfig,
    solver: &InputConflictSolver,
    path_opt: Option<&PathBuf>,
) -> Result<InputStatusSnapshot, String> {
    if let Some(path) = path_opt {
        config::save_controls_atomic(path, cfg)?;
    }
    imc_mutator::update_offline_snapshot(cfg, solver);
    glyph_sync::update_offline_snapshot(cfg, solver);
    accessibility::update_config(&cfg.accessibility);

    let target_gen = PENDING_SYNC_GEN.fetch_add(1, Ordering::AcqRel) + 1;

    // If the live UE game loop is active, either execute inline (game thread)
    // or wait briefly for the next tick (RPC thread) so callers observe fresh live state.
    if GAME_TICKS.load(Ordering::Acquire) > 0 {
        if let Some(g) = globals() {
            if is_engine_ready(g) {
                let cur_tid = unsafe { GetCurrentThreadId() };
                if cur_tid == GAME_THREAD_ID.load(Ordering::Relaxed) {
                    run_game_thread_sync(g, false);
                    APPLIED_SYNC_GEN.store(target_gen, Ordering::Release);
                } else {
                    let deadline = Instant::now() + Duration::from_millis(250);
                    while APPLIED_SYNC_GEN.load(Ordering::Acquire) < target_gen
                        && Instant::now() < deadline
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        }
    }

    Ok(snapshot_input_status())
}

pub fn get_config_snapshot() -> ControlsConfig {
    lock_core()
        .lock()
        .map(|st| st.config.clone())
        .unwrap_or_default()
}

pub fn get_solver_snapshot() -> InputConflictSolver {
    lock_core()
        .lock()
        .map(|st| st.solver.clone())
        .unwrap_or_default()
}

pub fn set_prompt_platform(platform: PromptPlatform) -> Result<InputStatusSnapshot, String> {
    let (cfg, solver, path) = {
        let mut st = lock_core()
            .lock()
            .map_err(|_| "input core lock poisoned".to_string())?;
        st.config.prompts.platform = platform;
        (st.config.clone(), st.solver.clone(), st.controls_path.clone())
    };
    persist_and_schedule_sync(&cfg, &solver, path.as_ref())
}

pub fn set_nintendo_ab_swap(enabled: bool) -> Result<InputStatusSnapshot, String> {
    let (cfg, solver, path) = {
        let mut st = lock_core()
            .lock()
            .map_err(|_| "input core lock poisoned".to_string())?;
        st.config.prompts.nintendo_ab_swap = enabled;
        (st.config.clone(), st.solver.clone(), st.controls_path.clone())
    };
    persist_and_schedule_sync(&cfg, &solver, path.as_ref())
}

pub fn set_look_invert(look: LookConfig) -> Result<InputStatusSnapshot, String> {
    let (cfg, solver, path) = {
        let mut st = lock_core()
            .lock()
            .map_err(|_| "input core lock poisoned".to_string())?;
        st.config.look = look;
        (st.config.clone(), st.solver.clone(), st.controls_path.clone())
    };
    persist_and_schedule_sync(&cfg, &solver, path.as_ref())
}

pub fn set_accessibility(acc: AccessibilityConfig) -> Result<InputStatusSnapshot, String> {
    let (cfg, solver, path) = {
        let mut st = lock_core()
            .lock()
            .map_err(|_| "input core lock poisoned".to_string())?;
        st.config.accessibility = acc;
        st.config.sanitize();
        (st.config.clone(), st.solver.clone(), st.controls_path.clone())
    };
    persist_and_schedule_sync(&cfg, &solver, path.as_ref())
}

pub fn check_bind(slot: &ActionSlot, new_key: Option<&str>) -> BindCheck {
    lock_core()
        .lock()
        .map(|st| st.solver.check_bind(slot, new_key))
        .unwrap_or(BindCheck::Clean)
}

pub fn apply_bind(
    slot: ActionSlot,
    new_key: Option<String>,
    swap_on_conflict: bool,
) -> Result<BindApplyResult, String> {
    let (check, applied, swapped_with, cfg, solver, path) = {
        let mut st = lock_core()
            .lock()
            .map_err(|_| "input core lock poisoned".to_string())?;
        let effective_swap = swap_on_conflict || st.config.accessibility.auto_swap_conflicts;
        let check = st.solver.check_bind(&slot, new_key.as_deref());
        match st.solver.apply_bind(&slot, new_key.as_deref(), effective_swap) {
            Ok(swapped) => {
                let solver_clone = st.solver.clone();
                config::sync_config_bindings_from_solver(&mut st.config, &solver_clone);
                (
                    check,
                    true,
                    swapped,
                    st.config.clone(),
                    solver_clone,
                    st.controls_path.clone(),
                )
            }
            Err(_) => (
                check,
                false,
                Vec::new(),
                st.config.clone(),
                st.solver.clone(),
                st.controls_path.clone(),
            ),
        }
    };

    let status = if applied {
        persist_and_schedule_sync(&cfg, &solver, path.as_ref())?
    } else {
        snapshot_input_status()
    };

    Ok(BindApplyResult {
        check,
        applied,
        swapped_with,
        status,
    })
}

pub fn reset_category(category: ActionCategory) -> Result<InputStatusSnapshot, String> {
    let (cfg, solver, path) = {
        let mut st = lock_core()
            .lock()
            .map_err(|_| "input core lock poisoned".to_string())?;
        let new_solver = config::reset_category_in_config(&mut st.config, category);
        st.solver = new_solver;
        (st.config.clone(), st.solver.clone(), st.controls_path.clone())
    };
    persist_and_schedule_sync(&cfg, &solver, path.as_ref())
}

pub fn reset_all_defaults() -> Result<InputStatusSnapshot, String> {
    let (cfg, solver, path) = {
        let mut st = lock_core()
            .lock()
            .map_err(|_| "input core lock poisoned".to_string())?;
        st.config = ControlsConfig::default();
        st.solver = InputConflictSolver::with_stock_defaults();
        (st.config.clone(), st.solver.clone(), st.controls_path.clone())
    };
    persist_and_schedule_sync(&cfg, &solver, path.as_ref())
}

pub fn trigger_full_sync() -> Result<InputStatusSnapshot, String> {
    let (cfg, solver, path) = {
        let st = lock_core()
            .lock()
            .map_err(|_| "input core lock poisoned".to_string())?;
        (st.config.clone(), st.solver.clone(), st.controls_path.clone())
    };
    persist_and_schedule_sync(&cfg, &solver, path.as_ref())
}

pub fn simulate_accessibility_event(
    kind: &str,
    pressed: bool,
    idle_secs: f32,
) -> AccessibilitySnapshot {
    let acc_cfg = get_config_snapshot().accessibility;
    accessibility::simulate_event(&acc_cfg, kind, pressed, idle_secs)
}

pub fn snapshot_input_status() -> InputStatusSnapshot {
    let (cfg, path_str) = lock_core()
        .lock()
        .map(|st| {
            let p = st
                .controls_path
                .as_ref()
                .map(|pb| pb.to_string_lossy().into_owned())
                .unwrap_or_default();
            (st.config.clone(), p)
        })
        .unwrap_or_else(|_| (ControlsConfig::default(), String::new()));

    InputStatusSnapshot {
        config: cfg,
        controls_toml_path: path_str,
        imc: imc_mutator::snapshot(),
        accessibility: accessibility::snapshot(),
        glyph: glyph_sync::snapshot(),
        ui_json: remap_ui::snapshot_ui_json(),
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn sprint_mode_str(m: SprintMode) -> &'static str {
    match m {
        SprintMode::Hold => "Hold",
        SprintMode::Toggle => "Toggle",
        SprintMode::ToggleAutoStop => "ToggleAutoStop",
    }
}

fn hold_toggle_str(m: HoldToggleMode) -> &'static str {
    match m {
        HoldToggleMode::Hold => "Hold",
        HoldToggleMode::Toggle => "Toggle",
    }
}

fn cutscene_skip_str(m: CutsceneSkipInputMode) -> &'static str {
    match m {
        CutsceneSkipInputMode::Hold => "Hold",
        CutsceneSkipInputMode::SinglePress => "SinglePress",
    }
}

/// Serialize the complete `InputStatusSnapshot` to compact JSON (zero serde_json dependency).
pub fn serialize_input_status_json() -> String {
    let s = snapshot_input_status();

    let mut bindings_parts = Vec::with_capacity(s.config.bindings.len());
    for (imc_name, slots) in &s.config.bindings {
        let inner: Vec<String> = slots
            .iter()
            .map(|(k, v)| format!("{}:{}", json_escape(k), json_escape(v)))
            .collect();
        bindings_parts.push(format!("{}:{{{}}}", json_escape(imc_name), inner.join(",")));
    }

    let ui_raw = s.ui_json.trim();
    let ui_embedded = if (ui_raw.starts_with('{') && ui_raw.ends_with('}'))
        || (ui_raw.starts_with('[') && ui_raw.ends_with(']'))
    {
        ui_raw
    } else {
        "{}"
    };

    let scissor = if s.config.accessibility.scissor_hold_seconds.is_finite() {
        format!("{:.3}", s.config.accessibility.scissor_hold_seconds)
    } else {
        "0.500".to_string()
    };

    format!(
        concat!(
            "{{",
            "\"controls_toml_path\":{},",
            "\"config\":{{",
            "\"schema_version\":{},",
            "\"prompts\":{{\"platform\":{},\"nintendo_ab_swap\":{}}},",
            "\"look\":{{\"mouse_invert_y\":{},\"mouse_invert_x\":{},\"controller_invert_y\":{},\"controller_invert_x\":{},\"invert_25d_stick_cursor\":{}}},",
            "\"accessibility\":{{\"sprint_mode\":{},\"aim_mode\":{},\"tips_mode\":{},\"cutscene_skip_mode\":{},\"scissor_hold_seconds\":{},\"throw_adjust_toggle\":{},\"auto_swap_conflicts\":{}}},",
            "\"bindings\":{{{}}}",
            "}},",
            "\"imc\":{{",
            "\"imcs_found\":{},\"mappings_patched\":{},\"rebuild_count\":{},\"layer_reapply_count\":{},",
            "\"mouse_negate_bx\":{},\"mouse_negate_by\":{},\"gamepad_negate_bx\":{},\"gamepad_negate_by\":{},",
            "\"jump_kbm\":{},\"move_up_kbm\":{},\"undo_gamepad\":{}",
            "}},",
            "\"accessibility\":{{",
            "\"sprint_active\":{},\"aim_active\":{},\"tips_active\":{},\"throw_adjust_active\":{},",
            "\"suppressed_events\":{},\"rewritten_events\":{},\"context_resets\":{},\"flush_pressed_keys_calls\":{}",
            "}},",
            "\"glyph\":{{",
            "\"configured_platform\":{},\"effective_platform\":{},\"detected_hid_brand\":{},",
            "\"textures_rooted\":{},\"kb_keys_added\":{},\"gp_keys_added\":{},\"datatable_rows_patched\":{},",
            "\"wasd_cluster_keys\":[{},{},{},{}],\"broadcast_count\":{},",
            "\"visual_hooks_installed\":{},\"static_widgets_patched\":{}",
            "}},",
            "\"ui\":{}",
            "}}"
        ),
        json_escape(&s.controls_toml_path),
        s.config.schema_version,
        json_escape(glyph_sync::prompt_platform_label(s.config.prompts.platform)),
        s.config.prompts.nintendo_ab_swap,
        s.config.look.mouse_invert_y,
        s.config.look.mouse_invert_x,
        s.config.look.controller_invert_y,
        s.config.look.controller_invert_x,
        s.config.look.invert_25d_stick_cursor,
        json_escape(sprint_mode_str(s.config.accessibility.sprint_mode)),
        json_escape(hold_toggle_str(s.config.accessibility.aim_mode)),
        json_escape(hold_toggle_str(s.config.accessibility.tips_mode)),
        json_escape(cutscene_skip_str(s.config.accessibility.cutscene_skip_mode)),
        scissor,
        s.config.accessibility.throw_adjust_toggle,
        s.config.accessibility.auto_swap_conflicts,
        bindings_parts.join(","),
        s.imc.imcs_found,
        s.imc.mappings_patched,
        s.imc.rebuild_count,
        s.imc.layer_reapply_count,
        s.imc.mouse_negate_bx,
        s.imc.mouse_negate_by,
        s.imc.gamepad_negate_bx,
        s.imc.gamepad_negate_by,
        json_escape(&s.imc.jump_kbm),
        json_escape(&s.imc.move_up_kbm),
        json_escape(&s.imc.undo_gamepad),
        s.accessibility.sprint_active,
        s.accessibility.aim_active,
        s.accessibility.tips_active,
        s.accessibility.throw_adjust_active,
        s.accessibility.suppressed_events,
        s.accessibility.rewritten_events,
        s.accessibility.context_resets,
        s.accessibility.flush_pressed_keys_calls,
        json_escape(&s.glyph.configured_platform),
        json_escape(&s.glyph.effective_platform),
        json_escape(&s.glyph.detected_hid_brand),
        s.glyph.textures_rooted,
        s.glyph.kb_keys_added,
        s.glyph.gp_keys_added,
        s.glyph.datatable_rows_patched,
        json_escape(&s.glyph.wasd_cluster_keys[0]),
        json_escape(&s.glyph.wasd_cluster_keys[1]),
        json_escape(&s.glyph.wasd_cluster_keys[2]),
        json_escape(&s.glyph.wasd_cluster_keys[3]),
        s.glyph.broadcast_count,
        s.glyph.visual_hooks_installed,
        s.glyph.static_widgets_patched,
        ui_embedded,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lutt_protocol::input_conflict::{DeviceSlot, ImcContext};

    #[test]
    fn offline_mutations_conflict_swap_and_json_snapshot() {
        let _guard = crate::ui::COOP_UI_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = reset_all_defaults().unwrap();
        let look = LookConfig {
            mouse_invert_y: true,
            mouse_invert_x: false,
            controller_invert_y: true,
            controller_invert_x: true,
            invert_25d_stick_cursor: false,
        };
        let st = set_look_invert(look).unwrap();
        assert!(st.imc.mouse_negate_by);
        assert!(!st.imc.mouse_negate_bx);
        assert!(st.imc.gamepad_negate_bx);
        // Vanilla Gamepad_Right2D already negates Y, so controller_invert_y=true maps to bY=false.
        assert!(!st.imc.gamepad_negate_by);

        // Bind conflict detection + swap on IA_Jump_H vs IA_Cut
        let jump = ActionSlot::new(ImcContext::HolidayDefault, "IA_Jump_H", "kbm", DeviceSlot::Kbm);
        let res_block = apply_bind(jump.clone(), Some("X".to_string()), false).unwrap();
        assert!(!res_block.applied);
        assert!(matches!(res_block.check, BindCheck::Conflict(_)));

        let res_swap = apply_bind(jump.clone(), Some("X".to_string()), true).unwrap();
        assert!(res_swap.applied);
        assert_eq!(res_swap.swapped_with.len(), 1);
        assert_eq!(res_swap.status.imc.jump_kbm, "X");

        // Accessibility simulation
        let mut acc = AccessibilityConfig::default();
        acc.sprint_mode = SprintMode::ToggleAutoStop;
        let _ = set_accessibility(acc).unwrap();
        let a1 = simulate_accessibility_event("sprint", true, 0.0);
        assert!(a1.sprint_active);
        let a2 = simulate_accessibility_event("sprint", false, 0.0);
        assert!(a2.sprint_active);
        let a3 = simulate_accessibility_event("tick", false, 0.50);
        assert!(!a3.sprint_active);

        let _ = simulate_accessibility_event("modal_close", false, 0.0);
        let json = serialize_input_status_json();
        assert!(json.starts_with('{') && json.ends_with('}'));
        assert!(json.contains("\"gamepad_negate_by\":false"));
        assert!(json.contains("\"jump_kbm\":\"X\""));
        assert!(
            json.contains("\"flush_pressed_keys_calls\":")
                && !json.contains("\"flush_pressed_keys_calls\":0"),
            "flush_pressed_keys_calls must be serialized & incremented on modal_close: {json}"
        );

        let _ = reset_all_defaults().unwrap();
    }
}
