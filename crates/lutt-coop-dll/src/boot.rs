//! Asynchronous boot thread, AOB scan, readiness handshake, hook installation,
//! and periodic structured heartbeat logging.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use lutt_ue5::{
    fname_from_str, global_name_pool, is_readable_range, AobReport, EFindName, EngineGlobals,
    UObject,
};
use serde::Serialize;

use crate::bg_playtest;
use crate::logger;
use crate::proxy;
use crate::rpc;
use crate::win32::{self, GetCurrentProcessId};

pub const MOD_VERSION: &str = env!("CARGO_PKG_VERSION");

static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static BOOT_START_TIME: OnceLock<Instant> = OnceLock::new();
static RUNTIME_STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
static ENGINE_GLOBALS: OnceLock<EngineGlobals> = OnceLock::new();

static TICK_CALLBACK_HITS: AtomicU64 = AtomicU64::new(0);
static PE_CALLBACK_HITS: AtomicU64 = AtomicU64::new(0);
static TICK_PERF: OnceLock<Mutex<TickPerfTracker>> = OnceLock::new();

pub const TICK_PERF_RING_CAP: usize = 4096;

#[derive(Debug, Clone, Serialize)]
pub struct TickPerfSnapshot {
    pub sample_count: u64,
    pub ring_len: usize,
    pub window_secs: f64,
    pub avg_fps: f64,
    pub wall_fps: f64,
    pub tick_ms_avg: f64,
    pub tick_ms_min: f64,
    pub tick_ms_p50: f64,
    pub tick_ms_p95: f64,
    pub tick_ms_p99: f64,
    pub tick_ms_max: f64,
    pub mod_tick_ms_avg: f64,
    pub mod_tick_ms_p50: f64,
    pub mod_tick_ms_p95: f64,
    pub mod_tick_ms_p99: f64,
    pub mod_tick_ms_max: f64,
    pub hitches_over_16_7ms: u64,
    pub hitches_over_33_3ms: u64,
    pub hitches_over_50ms: u64,
    pub hitches_over_100ms: u64,
    pub working_set_bytes: u64,
    pub working_set_mb: f64,
    pub tick_calls: u64,
    pub cb_ticks: u64,
}

struct TickPerfTracker {
    frame_ring: Vec<f32>,
    mod_ring: Vec<f32>,
    write_idx: usize,
    ring_len: usize,
    sample_count: u64,
    sum_frame_ms: f64,
    min_frame_ms: f64,
    max_frame_ms: f64,
    sum_mod_ms: f64,
    max_mod_ms: f64,
    hitches_over_16_7ms: u64,
    hitches_over_33_3ms: u64,
    hitches_over_50ms: u64,
    hitches_over_100ms: u64,
    window_start: Instant,
    last_tick: Option<Instant>,
}

impl TickPerfTracker {
    fn new() -> Self {
        Self {
            frame_ring: vec![0.0; TICK_PERF_RING_CAP],
            mod_ring: vec![0.0; TICK_PERF_RING_CAP],
            write_idx: 0,
            ring_len: 0,
            sample_count: 0,
            sum_frame_ms: 0.0,
            min_frame_ms: f64::INFINITY,
            max_frame_ms: 0.0,
            sum_mod_ms: 0.0,
            max_mod_ms: 0.0,
            hitches_over_16_7ms: 0,
            hitches_over_33_3ms: 0,
            hitches_over_50ms: 0,
            hitches_over_100ms: 0,
            window_start: Instant::now(),
            last_tick: None,
        }
    }

    fn reset(&mut self) {
        self.write_idx = 0;
        self.ring_len = 0;
        self.sample_count = 0;
        self.sum_frame_ms = 0.0;
        self.min_frame_ms = f64::INFINITY;
        self.max_frame_ms = 0.0;
        self.sum_mod_ms = 0.0;
        self.max_mod_ms = 0.0;
        self.hitches_over_16_7ms = 0;
        self.hitches_over_33_3ms = 0;
        self.hitches_over_50ms = 0;
        self.hitches_over_100ms = 0;
        self.window_start = Instant::now();
        self.last_tick = None;
    }

    fn push_sample(&mut self, frame_ms: f32, mod_ms: f32) {
        if !frame_ms.is_finite() || frame_ms < 0.0 {
            return;
        }
        let mod_clean = if mod_ms.is_finite() && mod_ms >= 0.0 {
            mod_ms
        } else {
            0.0
        };
        self.frame_ring[self.write_idx] = frame_ms;
        self.mod_ring[self.write_idx] = mod_clean;
        self.write_idx = (self.write_idx + 1) % TICK_PERF_RING_CAP;
        if self.ring_len < TICK_PERF_RING_CAP {
            self.ring_len += 1;
        }
        let f64_frame = frame_ms as f64;
        let f64_mod = mod_clean as f64;
        self.sample_count = self.sample_count.saturating_add(1);
        self.sum_frame_ms += f64_frame;
        if f64_frame < self.min_frame_ms {
            self.min_frame_ms = f64_frame;
        }
        if f64_frame > self.max_frame_ms {
            self.max_frame_ms = f64_frame;
        }
        self.sum_mod_ms += f64_mod;
        if f64_mod > self.max_mod_ms {
            self.max_mod_ms = f64_mod;
        }
        if f64_frame > 16.7 {
            self.hitches_over_16_7ms = self.hitches_over_16_7ms.saturating_add(1);
        }
        if f64_frame > 33.3 {
            self.hitches_over_33_3ms = self.hitches_over_33_3ms.saturating_add(1);
        }
        if f64_frame > 50.0 {
            self.hitches_over_50ms = self.hitches_over_50ms.saturating_add(1);
        }
        if f64_frame > 100.0 {
            self.hitches_over_100ms = self.hitches_over_100ms.saturating_add(1);
        }
    }

    fn snapshot(&self, tick_calls: u64, cb_ticks: u64) -> TickPerfSnapshot {
        let mut frames: Vec<f32> = self.frame_ring[..self.ring_len].to_vec();
        let mut mods: Vec<f32> = self.mod_ring[..self.ring_len].to_vec();
        frames.sort_by(|a, b| a.total_cmp(b));
        mods.sort_by(|a, b| a.total_cmp(b));

        let window_secs = self.window_start.elapsed().as_secs_f64().max(0.0);
        let tick_ms_avg = if self.sample_count > 0 {
            self.sum_frame_ms / (self.sample_count as f64)
        } else {
            0.0
        };
        let mod_tick_ms_avg = if self.sample_count > 0 {
            self.sum_mod_ms / (self.sample_count as f64)
        } else {
            0.0
        };
        let avg_fps = if tick_ms_avg > 1e-6 {
            1000.0 / tick_ms_avg
        } else {
            0.0
        };
        let wall_fps = if window_secs > 1e-6 && self.sample_count > 0 {
            (self.sample_count as f64) / window_secs
        } else {
            0.0
        };
        let working_set_bytes = win32::current_working_set_bytes();
        let working_set_mb = (working_set_bytes as f64) / (1024.0 * 1024.0);

        TickPerfSnapshot {
            sample_count: self.sample_count,
            ring_len: self.ring_len,
            window_secs,
            avg_fps,
            wall_fps,
            tick_ms_avg,
            tick_ms_min: if self.min_frame_ms.is_finite() {
                self.min_frame_ms
            } else {
                0.0
            },
            tick_ms_p50: compute_percentile_sorted(&frames, 50.0),
            tick_ms_p95: compute_percentile_sorted(&frames, 95.0),
            tick_ms_p99: compute_percentile_sorted(&frames, 99.0),
            tick_ms_max: self.max_frame_ms,
            mod_tick_ms_avg,
            mod_tick_ms_p50: compute_percentile_sorted(&mods, 50.0),
            mod_tick_ms_p95: compute_percentile_sorted(&mods, 95.0),
            mod_tick_ms_p99: compute_percentile_sorted(&mods, 99.0),
            mod_tick_ms_max: self.max_mod_ms,
            hitches_over_16_7ms: self.hitches_over_16_7ms,
            hitches_over_33_3ms: self.hitches_over_33_3ms,
            hitches_over_50ms: self.hitches_over_50ms,
            hitches_over_100ms: self.hitches_over_100ms,
            working_set_bytes,
            working_set_mb,
            tick_calls,
            cb_ticks,
        }
    }
}

fn tick_perf_lock() -> &'static Mutex<TickPerfTracker> {
    TICK_PERF.get_or_init(|| Mutex::new(TickPerfTracker::new()))
}

/// Computes the nearest-rank percentile (`0.0..=100.0`) from an already-sorted non-decreasing slice.
pub fn compute_percentile_sorted(sorted: &[f32], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let p = if pct.is_finite() {
        pct.clamp(0.0, 100.0) / 100.0
    } else {
        0.0
    };
    let rank = ((sorted.len() as f64) * p).ceil().max(1.0) as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    let val = sorted[idx] as f64;
    if val.is_finite() { val } else { 0.0 }
}

/// Record one explicit `(frame_ms, mod_ms)` telemetry sample (also callable from unit tests).
pub fn record_tick_perf_sample(frame_ms: f32, mod_ms: f32) {
    if let Ok(mut tr) = tick_perf_lock().lock() {
        tr.push_sample(frame_ms, mod_ms);
    }
}

/// Snapshot current game-thread tick telemetry (`p50`/`p95`/`p99`/`max`, hitches, working set).
pub fn snapshot_tick_perf(reset_after: bool) -> TickPerfSnapshot {
    let tick_calls = ENGINE_GLOBALS
        .get()
        .map(|g| lutt_ue5::engine_readiness_snapshot(g).tick_calls)
        .unwrap_or(0);
    let cb_ticks = TICK_CALLBACK_HITS.load(Ordering::Relaxed);
    let mut tr = tick_perf_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let snap = tr.snapshot(tick_calls, cb_ticks);
    if reset_after {
        tr.reset();
    }
    snap
}

/// Reset all game-thread tick telemetry counters & ring buffers for a clean benchmark window.
pub fn reset_tick_perf() {
    if let Ok(mut tr) = tick_perf_lock().lock() {
        tr.reset();
    }
}

#[derive(Debug, Clone, Default)]
pub struct AobEntryView {
    pub name: String,
    pub matched_aob: bool,
    pub expected_rva: usize,
    pub resolved_rva: usize,
    pub va: usize,
    pub exact_rva_match: bool,
}

#[derive(Debug, Clone, Default)]
pub struct StatusView {
    pub pid: u32,
    pub exe: String,
    pub version: String,
    pub uptime_ms: u64,
    pub bg_playtest: bool,
    pub test_save_root: Option<String>,
    pub log_path: Option<String>,
    pub winhttp_prewarmed: usize,
    pub winhttp_total: usize,
    pub boot_stage: String,
    pub boot_error: Option<String>,
    pub steam_loaded: bool,
    pub hooks_installed: bool,
    pub aob_total: usize,
    pub aob_hits: usize,
    pub aob_misses: Vec<String>,
    pub aob_exact_rva_matches: usize,
    pub process_event_vtable_match: Option<bool>,
    pub aob_entries: Vec<AobEntryView>,
    pub engine_ready: bool,
    pub name_pool_init: bool,
    pub num_uobjects: i32,
    pub gworld_ptr: usize,
    pub gengine_ptr: usize,
    pub process_event_calls: u64,
    pub tick_calls: u64,
    pub last_delta_seconds: f32,
    pub fps_est: f32,
    pub tick_ms_p50: f64,
    pub tick_ms_p95: f64,
    pub tick_ms_p99: f64,
    pub tick_ms_max: f64,
    pub callback_panic_count: u64,
}

#[derive(Default)]
struct RuntimeState {
    exe: String,
    log_path: Option<String>,
    winhttp_prewarmed: usize,
    winhttp_total: usize,
    boot_stage: String,
    boot_error: Option<String>,
    steam_loaded: bool,
    hooks_installed: bool,
    aob_total: usize,
    aob_hits: usize,
    aob_misses: Vec<String>,
    aob_exact_rva_matches: usize,
    process_event_vtable_match: Option<bool>,
    aob_entries: Vec<AobEntryView>,
    engine_ready: bool,
    fps_est: f32,
}

fn state_lock() -> &'static Mutex<RuntimeState> {
    RUNTIME_STATE.get_or_init(|| {
        Mutex::new(RuntimeState {
            boot_stage: "init".to_string(),
            winhttp_total: proxy::WINHTTP_EXPORT_COUNT,
            ..RuntimeState::default()
        })
    })
}

fn uptime_ms() -> u64 {
    BOOT_START_TIME
        .get()
        .map(|t| t.elapsed().as_millis() as u64)
        .unwrap_or(0)
}

/// Borrow the global AOB-resolved `EngineGlobals` once scanning completes.
pub fn engine_globals() -> Option<&'static EngineGlobals> {
    ENGINE_GLOBALS.get()
}

/// Build a thread-safe snapshot of mod & engine status (consumed by JSON-RPC & heartbeat).
pub fn snapshot_status() -> StatusView {
    let cfg = bg_playtest::config();
    let pid = unsafe { GetCurrentProcessId() };
    let mut view = StatusView {
        pid,
        version: MOD_VERSION.to_string(),
        uptime_ms: uptime_ms(),
        bg_playtest: cfg.enabled,
        test_save_root: cfg
            .test_save_root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        ..StatusView::default()
    };

    if let Ok(st) = state_lock().lock() {
        view.exe = st.exe.clone();
        view.log_path = st.log_path.clone();
        view.winhttp_prewarmed = st.winhttp_prewarmed;
        view.winhttp_total = st.winhttp_total;
        view.boot_stage = st.boot_stage.clone();
        view.boot_error = st.boot_error.clone();
        view.steam_loaded = st.steam_loaded;
        view.hooks_installed = st.hooks_installed;
        view.aob_total = st.aob_total;
        view.aob_hits = st.aob_hits;
        view.aob_misses = st.aob_misses.clone();
        view.aob_exact_rva_matches = st.aob_exact_rva_matches;
        view.process_event_vtable_match = st.process_event_vtable_match;
        view.aob_entries = st.aob_entries.clone();
        view.engine_ready = st.engine_ready;
        view.fps_est = st.fps_est;
    }

    if let Some(globals) = ENGINE_GLOBALS.get() {
        let snap = lutt_ue5::engine_readiness_snapshot(globals);
        view.name_pool_init = snap.name_pool_init;
        view.num_uobjects = snap.num_uobjects;
        view.gworld_ptr = snap.gworld_ptr;
        view.gengine_ptr = snap.gengine_ptr;
        view.process_event_calls = snap.process_event_calls;
        view.tick_calls = snap.tick_calls;
        view.last_delta_seconds = snap.last_delta_seconds;
        if view.fps_est <= 0.0 && snap.last_delta_seconds > 1e-5 {
            view.fps_est = 1.0 / snap.last_delta_seconds;
        }
    }

    let perf = snapshot_tick_perf(false);
    view.tick_ms_p50 = perf.tick_ms_p50;
    view.tick_ms_p95 = perf.tick_ms_p95;
    view.tick_ms_p99 = perf.tick_ms_p99;
    view.tick_ms_max = perf.tick_ms_max;
    view.callback_panic_count = lutt_ue5::hooks::callback_panic_count()
        .saturating_add(lutt_transport::steam_callbacks::callback_panic_count());

    view
}

/// Win32 thread entry spawned from `DllMain` (runs safely OUTSIDE loader lock).
pub unsafe extern "system" fn bootstrap_thread_entry(_param: *mut c_void) -> u32 {
    let _ = std::panic::catch_unwind(run_bootstrap);
    0
}

fn run_bootstrap() {
    let _ = BOOT_START_TIME.set(Instant::now());
    let cfg = bg_playtest::init_config();
    let log_path = logger::init(&cfg.coop_mod_dir);
    let exe_path = win32::current_exe_path_string();
    let pid = unsafe { GetCurrentProcessId() };

    if let Ok(mut st) = state_lock().lock() {
        st.exe = exe_path.clone();
        st.log_path = Some(log_path.to_string_lossy().into_owned());
        st.boot_stage = "init".to_string();
    }

    logger::info(
        "BOOT_START",
        &format!(
            "version={} pid={} exe=\"{}\" bg_playtest={} test_save_root=\"{}\" control_port={:?}",
            MOD_VERSION,
            pid,
            exe_path,
            cfg.enabled,
            cfg.test_save_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            cfg.control_port
        ),
    );

    // 1. Pre-warm all 70 System32 WinHTTP proxy targets safely outside loader lock.
    let (prewarmed, total) = proxy::prewarm_winhttp_exports();
    if let Ok(mut st) = state_lock().lock() {
        st.winhttp_prewarmed = prewarmed;
        st.winhttp_total = total;
    }
    logger::info("WINHTTP_PROXY", &format!("prewarmed={prewarmed}/{total}"));

    // 2. Activate env-gated BG playtest keep-alive & localhost JSON-RPC (NEVER in normal play).
    if cfg.enabled {
        let (pt_ok, exec_ok) = bg_playtest::apply_unfocused_keepalive();
        logger::info(
            "BG_PLAYTEST",
            &format!(
                "enabled=true power_throttling_disabled={pt_ok} exec_state_ok={exec_ok} initial_fg_hwnd=0x{:x}",
                cfg.initial_fg_hwnd
            ),
        );
        if let Some(port) = cfg.control_port {
            match rpc::spawn_server(port, &SHUTDOWN) {
                Ok(addr) => logger::info("RPC", &format!("listening=true addr={addr}")),
                Err(e) => logger::error("RPC", &format!("listening=false err=\"{e}\"")),
            }
        }
    }

    // 3. Scan all verified UE 5.4.4 AOB signatures in the main module `.text`.
    set_stage("scanning", None);
    let (globals, report) = match lutt_ue5::scan_all_symbols() {
        Ok(res) => res,
        Err(err) => {
            logger::error("AOB_SUMMARY", &format!("scan_failed err=\"{err}\""));
            set_stage("failed", Some(err));
            return;
        }
    };
    let _ = ENGINE_GLOBALS.set(globals);
    record_and_log_aob_report(&report);

    // Fall back to plain WinHTTP passthrough if any required UE 5.4.4 AOB signature missed.
    let crit_misses = critical_aob_misses(&report, &globals);
    if !crit_misses.is_empty() {
        let joined = crit_misses.join(",");
        logger::error(
            "AOB_CRITICAL_MISS",
            &format!("fail_closed=true passthrough=winhttp missing=[{joined}]"),
        );
        set_stage(
            "failed",
            Some(format!(
                "critical AOB symbol miss (WinHTTP passthrough active): {joined}"
            )),
        );
        return;
    }
    refresh_exit_fname_cache(&globals);

    // 4. Wait for engine readiness: Steam (or 5s offline fallback) + FNamePool + GUObjectArray + GWorld.
    set_stage("waiting_engine", None);
    let wait_start = Instant::now();
    let steam_fallback_deadline = Duration::from_secs(5);
    let engine_timeout = Duration::from_secs(90);
    let mut last_progress_log = Instant::now();

    loop {
        if SHUTDOWN.load(Ordering::Relaxed) {
            return;
        }
        let elapsed = wait_start.elapsed();
        let steam_loaded = win32::is_module_loaded("steam_api64.dll");
        let steam_gate_ok = steam_loaded || elapsed >= steam_fallback_deadline;
        let ready = lutt_ue5::is_engine_ready(&globals);

        if let Ok(mut st) = state_lock().lock() {
            st.steam_loaded = steam_loaded;
            st.engine_ready = ready;
        }

        if steam_gate_ok && ready {
            let snap = lutt_ue5::engine_readiness_snapshot(&globals);
            logger::info(
                "ENGINE_READY",
                &format!(
                    "waited_ms={} steam_loaded={} name_pool_init={} num_uobjects={} gworld=0x{:x} gengine=0x{:x}",
                    elapsed.as_millis(),
                    steam_loaded,
                    snap.name_pool_init,
                    snap.num_uobjects,
                    snap.gworld_ptr,
                    snap.gengine_ptr
                ),
            );
            break;
        }

        if elapsed >= engine_timeout {
            let snap = lutt_ue5::engine_readiness_snapshot(&globals);
            let msg = format!(
                "engine readiness timeout after {}ms (steam={} name_pool={} uobjects={} gworld=0x{:x})",
                elapsed.as_millis(),
                steam_loaded,
                snap.name_pool_init,
                snap.num_uobjects,
                snap.gworld_ptr
            );
            logger::error("ENGINE_READY", &msg);
            set_stage("failed", Some(msg));
            return;
        }

        if last_progress_log.elapsed() >= Duration::from_secs(2) {
            let snap = lutt_ue5::engine_readiness_snapshot(&globals);
            logger::info(
                "BOOT_WAIT",
                &format!(
                    "elapsed_ms={} steam_loaded={} name_pool_init={} num_uobjects={} gworld=0x{:x}",
                    elapsed.as_millis(),
                    steam_loaded,
                    snap.name_pool_init,
                    snap.num_uobjects,
                    snap.gworld_ptr
                ),
            );
            last_progress_log = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Initialize save isolation, the input remapper, and the native Co-op UI.
    if let Some(g) = ENGINE_GLOBALS.get() {
        crate::sync::init(g);
        match crate::input::init(g, &cfg.coop_mod_dir) {
            Ok(()) => logger::info(
                "INPUT_INIT",
                &format!("ok=true coop_mod_dir=\"{}\"", cfg.coop_mod_dir.display()),
            ),
            Err(err) => logger::error("INPUT_INIT", &format!("ok=false err=\"{err}\"")),
        }
        match crate::ui::init(g, &cfg.coop_mod_dir) {
            Ok(()) => logger::info(
                "COOP_UI_INIT",
                &format!("ok=true coop_mod_dir=\"{}\"", cfg.coop_mod_dir.display()),
            ),
            Err(err) => logger::error("COOP_UI_INIT", &format!("ok=false err=\"{err}\"")),
        }
    }

    // 5. Register callbacks & install UObject::ProcessEvent + UGameEngine::Tick MinHook detours.
    if !can_install_core_hooks(&report, &globals) {
        let joined = critical_aob_misses(&report, &globals).join(",");
        logger::error(
            "HOOKS_SKIPPED",
            &format!("fail_closed=true reason=\"critical_aob_miss\" missing=[{joined}]"),
        );
        set_stage(
            "failed",
            Some(format!("critical AOB miss before hook install: {joined}")),
        );
        return;
    }
    set_stage("hooking", None);
    lutt_ue5::register_tick_callback(on_engine_tick);
    lutt_ue5::register_process_event_callback(on_process_event);

    match unsafe { lutt_ue5::install_core_hooks(&globals) } {
        Ok(()) => {
            if let Ok(mut st) = state_lock().lock() {
                st.hooks_installed = true;
            }
            logger::info(
                "HOOKS_INSTALLED",
                &format!(
                    "process_event=0x{:x} ugameengine_tick=0x{:x} image_base=0x{:x}",
                    globals.process_event, globals.ugameengine_tick, globals.image_base
                ),
            );
            set_stage("ready", None);
        }
        Err(err) => {
            logger::error("HOOKS_INSTALLED", &format!("ok=false err=\"{err}\""));
            set_stage("failed", Some(err));
            return;
        }
    }

    // 6. Periodic structured heartbeat loop (every 2s for first 10s, then every 5s).
    run_heartbeat_loop(&globals);
}

fn set_stage(stage: &str, err: Option<String>) {
    if let Ok(mut st) = state_lock().lock() {
        st.boot_stage = stage.to_string();
        if err.is_some() {
            st.boot_error = err;
        }
    }
}

fn record_and_log_aob_report(report: &AobReport) {
    let exact_matches = report.entries.iter().filter(|e| e.exact_rva_match).count();
    let misses_joined = if report.misses.is_empty() {
        "none".to_string()
    } else {
        report.misses.join(",")
    };

    if let Ok(mut st) = state_lock().lock() {
        st.aob_total = report.total;
        st.aob_hits = report.hits;
        st.aob_misses = report.misses.iter().map(|s| (*s).to_string()).collect();
        st.aob_exact_rva_matches = exact_matches;
        st.process_event_vtable_match = report.process_event_vtable_match;
        st.aob_entries = report
            .entries
            .iter()
            .map(|e| AobEntryView {
                name: e.name.to_string(),
                matched_aob: e.matched_aob,
                expected_rva: e.expected_rva,
                resolved_rva: e.resolved_rva,
                va: e.va,
                exact_rva_match: e.exact_rva_match,
            })
            .collect();
    }

    logger::info(
        "AOB_SUMMARY",
        &format!(
            "total={} hits={} misses={} exact_rva={} pe_vtable_match={:?} miss_list=[{}]",
            report.total,
            report.hits,
            report.misses.len(),
            exact_matches,
            report.process_event_vtable_match,
            misses_joined
        ),
    );

    for entry in &report.entries {
        if !entry.matched_aob || !entry.exact_rva_match {
            logger::warn(
                "AOB_DETAIL",
                &format!(
                    "name={} matched_aob={} expected_rva=0x{:x} resolved_rva=0x{:x} va=0x{:x} exact_rva={}",
                    entry.name,
                    entry.matched_aob,
                    entry.expected_rva,
                    entry.resolved_rva,
                    entry.va,
                    entry.exact_rva_match
                ),
            );
        }
    }
}

fn run_heartbeat_loop(globals: &EngineGlobals) {
    let start = Instant::now();
    let mut prev_ticks = lutt_ue5::engine_readiness_snapshot(globals).tick_calls;
    let mut prev_time = Instant::now();
    let mut seq = 0u64;

    while !SHUTDOWN.load(Ordering::Relaxed) {
        let interval = if start.elapsed() < Duration::from_secs(10) {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(5)
        };

        let mut slept = Duration::ZERO;
        while slept < interval && !SHUTDOWN.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            slept += Duration::from_millis(100);
        }
        if SHUTDOWN.load(Ordering::Relaxed) {
            break;
        }

        let snap = lutt_ue5::engine_readiness_snapshot(globals);
        let dt_wall = prev_time.elapsed().as_secs_f32().max(0.001);
        let tick_delta = snap.tick_calls.saturating_sub(prev_ticks);
        let fps_est = (tick_delta as f32) / dt_wall;
        prev_ticks = snap.tick_calls;
        prev_time = Instant::now();
        seq += 1;

        if let Ok(mut st) = state_lock().lock() {
            st.fps_est = fps_est;
            st.engine_ready = lutt_ue5::is_engine_ready(globals);
        }

        let fg_now = bg_playtest::observe_foreground_hwnd();
        logger::info(
            "HEARTBEAT",
            &format!(
                "seq={} tick_calls={} pe_calls={} cb_ticks={} cb_pe={} num_uobjects={} gworld=0x{:x} gengine=0x{:x} last_dt={:.5} fps_est={:.1} fg_hwnd=0x{:x}",
                seq,
                snap.tick_calls,
                snap.process_event_calls,
                TICK_CALLBACK_HITS.load(Ordering::Relaxed),
                PE_CALLBACK_HITS.load(Ordering::Relaxed),
                snap.num_uobjects,
                snap.gworld_ptr,
                snap.gengine_ptr,
                snap.last_delta_seconds,
                fps_est,
                fg_now
            ),
        );
    }
}

/// UE5 exit functions watched on the game thread to cleanly tear down sockets/state BEFORE
/// `steam_api64.dll` unloads during process shutdown.
const UE_EXIT_FUNC_NAMES: &[&str] = &[
    "PreExit",
    "RequestExit",
    "ReceiveShutdown",
    "Shutdown",
    "QuitGame",
];
static UE_EXIT_FNAME_IDS: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];

fn refresh_exit_fname_cache(g: &EngineGlobals) {
    for (idx, name) in UE_EXIT_FUNC_NAMES.iter().enumerate() {
        if UE_EXIT_FNAME_IDS[idx].load(Ordering::Relaxed) == 0 {
            if let Ok(fnm) = unsafe { fname_from_str(g, name, EFindName::Find) } {
                if fnm.comparison_index != 0 {
                    UE_EXIT_FNAME_IDS[idx].store(fnm.comparison_index, Ordering::Release);
                }
            }
        }
    }
}

fn is_critical_aob_name(name: &str) -> bool {
    matches!(
        name,
        "UObject::ProcessEvent"
            | "ProcessEvent"
            | "UGameEngine::Tick"
            | "GUObjectArray"
            | "FNamePool"
            | "GNames"
            | "GWorld"
            | "GMalloc"
    ) || name.starts_with("StaticFindObject")
}

/// Returns any required UE 5.4.4 symbol whose AOB scan missed or resolved to zero.
/// A non-empty result keeps the DLL in plain WinHTTP passthrough mode.
pub fn critical_aob_misses(report: &AobReport, globals: &EngineGlobals) -> Vec<&'static str> {
    let mut missing: Vec<&'static str> = Vec::new();
    let mut push_unique = |name: &'static str| {
        if !missing.contains(&name) {
            missing.push(name);
        }
    };

    for &miss in &report.misses {
        if is_critical_aob_name(miss) {
            push_unique(miss);
        }
    }
    for entry in &report.entries {
        if is_critical_aob_name(entry.name) && (!entry.matched_aob || entry.va == 0) {
            push_unique(entry.name);
        }
    }

    if globals.process_event == 0 {
        push_unique("UObject::ProcessEvent");
    }
    if globals.ugameengine_tick == 0 {
        push_unique("UGameEngine::Tick");
    }
    if globals.guobject_array == 0 {
        push_unique("GUObjectArray");
    }
    if globals.fname_pool == 0 {
        push_unique("FNamePool");
    }
    if globals.gworld == 0 {
        push_unique("GWorld");
    }
    if globals.gmalloc == 0 {
        push_unique("GMalloc");
    }
    if globals.static_find_object == 0 {
        push_unique("StaticFindObject");
    }
    if globals.static_find_object_fast == 0 {
        push_unique("StaticFindObjectFast");
    }
    if globals.static_find_object_fast_safe == 0 {
        push_unique("StaticFindObjectFastSafe");
    }
    if globals.static_find_object_fast_internal == 0 {
        push_unique("StaticFindObjectFastInternal");
    }
    missing
}

/// Returns `true` iff every critical UE 5.4.4 symbol matched its AOB signature with non-zero VA.
pub fn can_install_core_hooks(report: &AobReport, globals: &EngineGlobals) -> bool {
    critical_aob_misses(report, globals).is_empty()
}

fn on_engine_tick(engine: *mut c_void, delta_seconds: f32, b_idle_mode: bool) {
    if SHUTDOWN.load(Ordering::Acquire) {
        return;
    }
    let tick_start = Instant::now();
    let frame_ms_opt = tick_perf_lock().try_lock().ok().and_then(|mut tr| {
        let prev = tr.last_tick.replace(tick_start);
        prev.map(|p| (tick_start.saturating_duration_since(p).as_secs_f64() * 1000.0) as f32)
    });

    let safe_dt = crate::sync::sanitize_dt(delta_seconds, 0.25);
    let hits = TICK_CALLBACK_HITS.fetch_add(1, Ordering::Relaxed);
    if hits % 120 == 0 {
        if let Some(g) = ENGINE_GLOBALS.get() {
            refresh_exit_fname_cache(g);
        }
    }
    crate::sync::on_engine_tick();
    crate::input::on_engine_tick(engine, safe_dt, b_idle_mode);
    crate::ui::on_engine_tick(engine, safe_dt, b_idle_mode);

    let mod_ms = (tick_start.elapsed().as_secs_f64() * 1000.0) as f32;
    let frame_ms = frame_ms_opt.unwrap_or_else(|| {
        if delta_seconds.is_finite() && delta_seconds > 0.0 {
            delta_seconds * 1000.0
        } else {
            0.0
        }
    });
    if frame_ms_opt.is_some() {
        if let Ok(mut tr) = tick_perf_lock().try_lock() {
            tr.push_sample(frame_ms, mod_ms);
        }
    }
}

unsafe fn uobject_class_name(g: &EngineGlobals, obj: *mut UObject) -> Option<String> {
    if obj.is_null() || !is_readable_range(obj as usize, core::mem::size_of::<UObject>()) {
        return None;
    }
    let cls = (*obj).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, core::mem::size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    pool.resolve_name((*cls).base.base.base.name_private)
}

fn check_ue_exit_process_event(obj: *mut c_void, func: *mut c_void) -> Option<&'static str> {
    if obj.is_null()
        || func.is_null()
        || !is_readable_range(func as usize, core::mem::size_of::<UObject>())
    {
        return None;
    }
    let fn_id = unsafe { (*(func as *mut UObject)).name_private.comparison_index };
    if fn_id == 0 {
        return None;
    }
    for (idx, slot) in UE_EXIT_FNAME_IDS.iter().enumerate() {
        if slot.load(Ordering::Relaxed) == fn_id {
            let name = UE_EXIT_FUNC_NAMES[idx];
            if matches!(name, "PreExit" | "RequestExit") {
                return Some(name);
            }
            if let Some(g) = ENGINE_GLOBALS.get() {
                if let Some(cls) = unsafe { uobject_class_name(g, obj as *mut UObject) } {
                    let is_engine_or_gi =
                        cls.contains("GameInstance") || cls.contains("GameEngine");
                    if is_engine_or_gi || (name == "QuitGame" && cls.contains("KismetSystemLibrary")) {
                        return Some(name);
                    }
                }
            }
        }
    }
    None
}

fn on_process_event(obj: *mut c_void, func: *mut c_void, parms: *mut c_void) -> bool {
    if SHUTDOWN.load(Ordering::Acquire) {
        return false;
    }
    if let Some(reason) = check_ue_exit_process_event(obj, func) {
        shutdown_on_ue_exit(reason);
        return false;
    }
    PE_CALLBACK_HITS.fetch_add(1, Ordering::Relaxed);
    if crate::input::on_process_event(obj, func, parms) {
        return true;
    }
    if crate::ui::on_process_event(obj, func, parms) {
        return true;
    }
    crate::sync::on_process_event(obj, func, parms)
}

/// Safely tears down transport, UI, input, and gameplay sync on the game thread when UE5
/// triggers `PreExit` / `RequestExit` / `ReceiveShutdown`, before Steamworks unloads.
/// Leaves MinHook trampolines intact because execution is currently inside `ProcessEvent`.
pub fn shutdown_on_ue_exit(reason: &str) {
    if SHUTDOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    logger::info("SHUTDOWN", &format!("ue_exit=true reason={reason}"));
    crate::ui::shutdown();
    crate::input::shutdown();
    crate::sync::shutdown();
}

/// Signal background threads to stop and unhook cleanly on dynamic `FreeLibrary`.
pub fn shutdown_clean() {
    let already_shut = SHUTDOWN.swap(true, Ordering::SeqCst);
    if !already_shut {
        crate::ui::shutdown();
        crate::input::shutdown();
        crate::sync::shutdown();
    }
    let _ = unsafe { lutt_ue5::remove_core_hooks() };
    logger::info("SHUTDOWN", "clean_detach=true");
}

#[cfg(test)]
mod tests {
    use super::*;
    use lutt_ue5::AobEntry;

    fn full_valid_globals() -> EngineGlobals {
        EngineGlobals {
            image_base: 0x14000_0000,
            image_size: 0x1000_0000,
            guobject_array: 0x14001_0000,
            fname_pool: 0x14002_0000,
            b_name_pool_init: 0x14002_1000,
            gworld: 0x14003_0000,
            gengine: 0x14004_0000,
            gmalloc: 0x14005_0000,
            process_event: 0x14006_0000,
            ugameengine_tick: 0x14007_0000,
            static_find_object: 0x14008_0000,
            static_find_object_fast: 0x14008_1000,
            static_find_object_fast_safe: 0x14008_2000,
            static_find_object_fast_internal: 0x14008_3000,
            ..EngineGlobals::default()
        }
    }

    fn clean_report() -> AobReport {
        AobReport {
            total: 10,
            hits: 10,
            misses: Vec::new(),
            entries: vec![AobEntry {
                name: "UObject::ProcessEvent",
                matched_aob: true,
                expected_rva: 0x6_0000,
                resolved_rva: 0x6_0000,
                va: 0x14006_0000,
                exact_rva_match: true,
            }],
            process_event_vtable_match: Some(true),
        }
    }

    #[test]
    fn aud_p0_01_fail_closed_on_critical_aob_miss_or_zero_va() {
        let g = full_valid_globals();
        let rep = clean_report();
        assert!(can_install_core_hooks(&rep, &g));
        assert!(critical_aob_misses(&rep, &g).is_empty());

        let mut non_crit = clean_report();
        non_crit.misses.push("UWorld::GetNetMode");
        assert!(can_install_core_hooks(&non_crit, &g));

        let mut pe_miss = clean_report();
        pe_miss.misses.push("UObject::ProcessEvent");
        assert!(!can_install_core_hooks(&pe_miss, &g));
        assert!(critical_aob_misses(&pe_miss, &g).contains(&"UObject::ProcessEvent"));

        let mut zero_g = full_valid_globals();
        zero_g.static_find_object_fast_safe = 0;
        zero_g.gmalloc = 0;
        let misses = critical_aob_misses(&rep, &zero_g);
        assert!(!can_install_core_hooks(&rep, &zero_g));
        assert!(misses.contains(&"GMalloc"));
        assert!(misses.contains(&"StaticFindObjectFastSafe"));
    }

    #[test]
    fn compute_percentile_handles_nan_pct() {
        let data = [1.0f32, 2.0, 3.0];
        let v = compute_percentile_sorted(&data, f64::NAN);
        assert!(v.is_finite());
        assert_eq!(v, 1.0);
    }

    #[test]
    fn ue_exit_process_event_guard_rejects_null_and_unmapped_ptrs() {
        assert!(check_ue_exit_process_event(core::ptr::null_mut(), core::ptr::null_mut()).is_none());
        let bogus = 0x10usize as *mut c_void;
        assert!(check_ue_exit_process_event(bogus, bogus).is_none());
    }
}
