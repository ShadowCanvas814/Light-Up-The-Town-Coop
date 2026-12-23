//! MinHook manager for `UObject::ProcessEvent` and `UGameEngine::Tick`
//! with `IN_MOD_CALL` thread-local re-entrancy guard and `std::panic::catch_unwind`.

use crate::aob::EngineGlobals;
use core::cell::Cell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use minhook::MinHook;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

/// Maximum concurrent tick or ProcessEvent callbacks (zero-lock hot-path dispatch).
pub const MAX_CALLBACKS: usize = 32;

pub type TickCallback = fn(*mut c_void, f32, bool);
/// Return `true` to suppress/consume the original `ProcessEvent` call; `false` to forward normally.
pub type ProcessEventCallback = fn(*mut c_void, *mut c_void, *mut c_void) -> bool;

type FnProcessEvent = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
type FnGameEngineTick = unsafe extern "C" fn(*mut c_void, f32, bool);

thread_local! {
    static IN_MOD_CALL: Cell<bool> = const { Cell::new(false) };
    static MOD_CALL_FILTER: Cell<Option<ProcessEventCallback>> = const { Cell::new(None) };
}

struct ModCallFilterGuard {
    prev: Option<ProcessEventCallback>,
}

impl ModCallFilterGuard {
    #[inline]
    fn enter(filter: ProcessEventCallback) -> Self {
        let prev = MOD_CALL_FILTER.with(|c| c.replace(Some(filter)));
        Self { prev }
    }
}

impl Drop for ModCallFilterGuard {
    #[inline]
    fn drop(&mut self) {
        MOD_CALL_FILTER.with(|c| c.set(self.prev));
    }
}

/// RAII guard setting `IN_MOD_CALL = true` on the current thread and restoring the previous state on drop.
pub struct ModCallGuard {
    prev: bool,
}

impl ModCallGuard {
    #[inline]
    pub fn enter() -> Self {
        let prev = IN_MOD_CALL.with(|c| c.replace(true));
        Self { prev }
    }
}

impl Drop for ModCallGuard {
    #[inline]
    fn drop(&mut self) {
        IN_MOD_CALL.with(|c| c.set(self.prev));
    }
}

/// Returns `true` if the current thread is inside a mod-originated UE call.
#[inline]
pub fn is_in_mod_call() -> bool {
    IN_MOD_CALL.with(Cell::get)
}

/// Execute `f` with `IN_MOD_CALL = true` so nested `ProcessEvent` calls never echo into mod callbacks.
#[inline]
pub fn with_mod_call_guard<R>(f: impl FnOnce() -> R) -> R {
    let _guard = ModCallGuard::enter();
    f()
}

struct HookState {
    installed: bool,
    process_event_target: usize,
    tick_target: usize,
}

static HOOK_STATE: Mutex<HookState> = Mutex::new(HookState {
    installed: false,
    process_event_target: 0,
    tick_target: 0,
});

static ORIG_PROCESS_EVENT: AtomicUsize = AtomicUsize::new(0);
static ORIG_TICK: AtomicUsize = AtomicUsize::new(0);

static PROCESS_EVENT_CALLS: AtomicU64 = AtomicU64::new(0);
static TICK_CALLS: AtomicU64 = AtomicU64::new(0);
static LAST_DELTA_BITS: AtomicU32 = AtomicU32::new(0);
static CALLBACK_PANICS: AtomicU64 = AtomicU64::new(0);

static REG_LOCK: Mutex<()> = Mutex::new(());
static TICK_CB_COUNT: AtomicUsize = AtomicUsize::new(0);
static TICK_CBS: [AtomicUsize; MAX_CALLBACKS] = [const { AtomicUsize::new(0) }; MAX_CALLBACKS];
static PE_CB_COUNT: AtomicUsize = AtomicUsize::new(0);
static PE_CBS: [AtomicUsize; MAX_CALLBACKS] = [const { AtomicUsize::new(0) }; MAX_CALLBACKS];

/// Register a callback invoked after each `UGameEngine::Tick` on the UE game thread.
pub fn register_tick_callback(cb: TickCallback) {
    let _guard = REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let addr = cb as usize;
    let count = TICK_CB_COUNT.load(Ordering::Acquire);
    for slot in &TICK_CBS[..count] {
        if slot.load(Ordering::Relaxed) == addr {
            return;
        }
    }
    if count < MAX_CALLBACKS {
        TICK_CBS[count].store(addr, Ordering::Release);
        TICK_CB_COUNT.store(count + 1, Ordering::Release);
    }
}

/// Register a `UObject::ProcessEvent` pre-hook callback. Returning `true` suppresses the original call.
pub fn register_process_event_callback(cb: ProcessEventCallback) {
    let _guard = REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let addr = cb as usize;
    let count = PE_CB_COUNT.load(Ordering::Acquire);
    for slot in &PE_CBS[..count] {
        if slot.load(Ordering::Relaxed) == addr {
            return;
        }
    }
    if count < MAX_CALLBACKS {
        PE_CBS[count].store(addr, Ordering::Release);
        PE_CB_COUNT.store(count + 1, Ordering::Release);
    }
}

/// Clear registered callbacks and reset counters (primarily for unit tests / clean unload).
pub fn clear_callbacks_and_stats() {
    let _guard = REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    TICK_CB_COUNT.store(0, Ordering::Release);
    PE_CB_COUNT.store(0, Ordering::Release);
    for s in &TICK_CBS {
        s.store(0, Ordering::Relaxed);
    }
    for s in &PE_CBS {
        s.store(0, Ordering::Relaxed);
    }
    PROCESS_EVENT_CALLS.store(0, Ordering::Relaxed);
    TICK_CALLS.store(0, Ordering::Relaxed);
    LAST_DELTA_BITS.store(0, Ordering::Relaxed);
    CALLBACK_PANICS.store(0, Ordering::Relaxed);
}

/// Current `(process_event_calls, tick_calls, last_delta_seconds)` telemetry.
pub fn hook_stats() -> (u64, u64, f32) {
    (
        PROCESS_EVENT_CALLS.load(Ordering::Relaxed),
        TICK_CALLS.load(Ordering::Relaxed),
        f32::from_bits(LAST_DELTA_BITS.load(Ordering::Relaxed)),
    )
}

/// Number of panics caught by `catch_unwind` across hook callbacks.
pub fn callback_panic_count() -> u64 {
    CALLBACK_PANICS.load(Ordering::Relaxed)
}

/// Invoke the original `UObject::ProcessEvent` trampoline under `IN_MOD_CALL` so callbacks are bypassed.
///
/// # Safety
/// Must be called on the UE game thread with valid `obj`, `func`, and `params`.
pub unsafe fn call_original_process_event(
    obj: *mut c_void,
    func: *mut c_void,
    params: *mut c_void,
) -> Result<(), String> {
    let orig = ORIG_PROCESS_EVENT.load(Ordering::Acquire);
    if orig == 0 {
        return Err("ProcessEvent trampoline is not installed".to_string());
    }
    let f: FnProcessEvent = core::mem::transmute(orig);
    with_mod_call_guard(|| f(obj, func, params));
    Ok(())
}

/// Invoke `UObject::ProcessEvent` via the installed trampoline (if hooked) or raw `g.process_event`,
/// always guarded by `IN_MOD_CALL`.
///
/// # Safety
/// Must be called on the UE game thread with valid `obj`, `func`, and `params`.
pub unsafe fn invoke_process_event(
    g: &EngineGlobals,
    obj: *mut c_void,
    func: *mut c_void,
    params: *mut c_void,
) -> Result<(), String> {
    let addr = match ORIG_PROCESS_EVENT.load(Ordering::Acquire) {
        0 => g.process_event,
        orig => orig,
    };
    if addr == 0 {
        return Err("ProcessEvent address is 0".to_string());
    }
    let f: FnProcessEvent = core::mem::transmute(addr);
    with_mod_call_guard(|| f(obj, func, params));
    Ok(())
}

/// Invoke `UObject::ProcessEvent` under `IN_MOD_CALL = true` while allowing a lock-free
/// thread-local `filter` callback to inspect and selectively suppress nested UE `ProcessEvent`
/// calls (e.g., suppressing singleton registration inside `FinishDeferredSpawn` without
/// re-entering mutex-holding mod hooks).
///
/// # Safety
/// Must be called on the UE game thread with valid `obj`, `func`, `params`, and a lock-free `filter`.
pub unsafe fn invoke_process_event_with_filter(
    g: &EngineGlobals,
    obj: *mut c_void,
    func: *mut c_void,
    params: *mut c_void,
    filter: ProcessEventCallback,
) -> Result<(), String> {
    let _filter_guard = ModCallFilterGuard::enter(filter);
    invoke_process_event(g, obj, func, params)
}

unsafe extern "C" fn process_event_detour(
    obj: *mut c_void,
    func: *mut c_void,
    params: *mut c_void,
) {
    PROCESS_EVENT_CALLS.fetch_add(1, Ordering::Relaxed);

    let mut suppress = false;
    if !is_in_mod_call() {
        let count = PE_CB_COUNT.load(Ordering::Acquire);
        for slot in &PE_CBS[..count] {
            let addr = slot.load(Ordering::Acquire);
            if addr == 0 {
                continue;
            }
            let cb: ProcessEventCallback = core::mem::transmute(addr);
            match catch_unwind(AssertUnwindSafe(|| cb(obj, func, params))) {
                Ok(true) => suppress = true,
                Ok(false) => {}
                Err(_) => {
                    CALLBACK_PANICS.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    } else if let Some(filter) = MOD_CALL_FILTER.with(Cell::get) {
        match catch_unwind(AssertUnwindSafe(|| filter(obj, func, params))) {
            Ok(true) => suppress = true,
            Ok(false) => {}
            Err(_) => {
                CALLBACK_PANICS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    if !suppress {
        let orig = ORIG_PROCESS_EVENT.load(Ordering::Acquire);
        if orig != 0 {
            let f: FnProcessEvent = core::mem::transmute(orig);
            f(obj, func, params);
        }
    }
}

unsafe extern "C" fn tick_detour(engine: *mut c_void, delta_seconds: f32, idle_mode: bool) {
    TICK_CALLS.fetch_add(1, Ordering::Relaxed);
    LAST_DELTA_BITS.store(delta_seconds.to_bits(), Ordering::Relaxed);

    let orig = ORIG_TICK.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnGameEngineTick = core::mem::transmute(orig);
        f(engine, delta_seconds, idle_mode);
    }

    let count = TICK_CB_COUNT.load(Ordering::Acquire);
    for slot in &TICK_CBS[..count] {
        let addr = slot.load(Ordering::Acquire);
        if addr == 0 {
            continue;
        }
        let cb: TickCallback = core::mem::transmute(addr);
        if catch_unwind(AssertUnwindSafe(|| cb(engine, delta_seconds, idle_mode))).is_err() {
            CALLBACK_PANICS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Install MinHook detours on `UObject::ProcessEvent` and `UGameEngine::Tick`.
///
/// # Safety
/// `g.process_event` and `g.ugameengine_tick` must point to valid x64 functions with matching ABIs.
pub unsafe fn install_core_hooks(g: &EngineGlobals) -> Result<(), String> {
    let mut state = HOOK_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.installed {
        return Ok(());
    }
    if g.process_event == 0 || g.ugameengine_tick == 0 {
        return Err("cannot install core hooks: ProcessEvent or UGameEngine::Tick VA is 0".to_string());
    }
    if g.process_event == g.ugameengine_tick {
        return Err("cannot install core hooks: ProcessEvent and UGameEngine::Tick share the same VA".to_string());
    }

    let pe_orig = MinHook::create_hook(g.process_event as *mut c_void, process_event_detour as *mut c_void)
        .map_err(|e| format!("MinHook::create_hook(ProcessEvent) failed: {e:?}"))?;
    ORIG_PROCESS_EVENT.store(pe_orig as usize, Ordering::Release);

    let tick_orig = match MinHook::create_hook(g.ugameengine_tick as *mut c_void, tick_detour as *mut c_void) {
        Ok(orig) => orig,
        Err(e) => {
            let _ = MinHook::remove_hook(g.process_event as *mut c_void);
            ORIG_PROCESS_EVENT.store(0, Ordering::Release);
            return Err(format!("MinHook::create_hook(UGameEngine::Tick) failed: {e:?}"));
        }
    };
    ORIG_TICK.store(tick_orig as usize, Ordering::Release);

    if let Err(e) = MinHook::queue_enable_hook(g.process_event as *mut c_void)
        .and_then(|_| MinHook::queue_enable_hook(g.ugameengine_tick as *mut c_void))
        .and_then(|_| MinHook::apply_queued())
    {
        let _ = MinHook::remove_hook(g.process_event as *mut c_void);
        let _ = MinHook::remove_hook(g.ugameengine_tick as *mut c_void);
        ORIG_PROCESS_EVENT.store(0, Ordering::Release);
        ORIG_TICK.store(0, Ordering::Release);
        return Err(format!("MinHook enable failed: {e:?}"));
    }

    state.installed = true;
    state.process_event_target = g.process_event;
    state.tick_target = g.ugameengine_tick;
    Ok(())
}

/// Disable and remove the `UObject::ProcessEvent` and `UGameEngine::Tick` MinHook detours.
///
/// # Safety
/// Caller must ensure no thread is executing inside our detours after unload.
pub unsafe fn remove_core_hooks() -> Result<(), String> {
    let mut state = HOOK_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !state.installed {
        return Ok(());
    }
    let pe = state.process_event_target as *mut c_void;
    let tk = state.tick_target as *mut c_void;

    let res = MinHook::queue_disable_hook(pe)
        .and_then(|_| MinHook::queue_disable_hook(tk))
        .and_then(|_| MinHook::apply_queued())
        .and_then(|_| MinHook::remove_hook(pe))
        .and_then(|_| MinHook::remove_hook(tk));

    state.installed = false;
    state.process_event_target = 0;
    state.tick_target = 0;
    ORIG_PROCESS_EVENT.store(0, Ordering::Release);
    ORIG_TICK.store(0, Ordering::Release);

    res.map_err(|e| format!("MinHook remove_core_hooks failed: {e:?}"))
}

/// Generic MinHook detour installer for engine and CommonUI hooks.
///
/// # Safety
/// `target` and `detour` must have identical calling conventions and signatures.
pub unsafe fn install_detour(target: usize, detour: *mut c_void) -> Result<*mut c_void, String> {
    if target == 0 || detour.is_null() {
        return Err("install_detour: null target or detour".to_string());
    }
    let orig = MinHook::create_hook(target as *mut c_void, detour)
        .map_err(|e| format!("MinHook::create_hook({target:#x}) failed: {e:?}"))?;
    if let Err(e) = MinHook::enable_hook(target as *mut c_void) {
        let _ = MinHook::remove_hook(target as *mut c_void);
        return Err(format!("MinHook::enable_hook({target:#x}) failed: {e:?}"));
    }
    Ok(orig)
}

/// Generic MinHook detour removal helper.
///
/// # Safety
/// `target` must have been previously hooked via `install_detour`.
pub unsafe fn remove_detour(target: usize) -> Result<(), String> {
    if target == 0 {
        return Ok(());
    }
    MinHook::disable_hook(target as *mut c_void)
        .and_then(|_| MinHook::remove_hook(target as *mut c_void))
        .map_err(|e| format!("MinHook::remove_detour({target:#x}) failed: {e:?}"))
}
