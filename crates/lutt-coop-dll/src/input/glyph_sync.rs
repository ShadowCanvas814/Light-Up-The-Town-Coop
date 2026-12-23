//! HID VID:PID controller auto-detection + 4-layer Global Prompt Icon & Glyph Sync Engine
//! 4-layer platform prompt glyph sync:
//! - Read-only Win32 RawInput HID VID:PID brand detection (Sony / Nintendo / Xbox)
//! - Visual-only forced-platform MinHook detours (NEVER fakes `CurrentInputType` for gameplay physics!)
//! - Layer 2: `InputActionTable` & `InputActionTable_Decorating` `FCommonInputActionDataBase` sync
//! - Layer 3: `ControllerData_PC_Gamepad` & `ControllerData_PC_Keyboard` brush hydration +
//!   dynamic 4-key `Ampersand` (`WASD`) compositor via `ImportBufferAsTexture2D`
//! - Layer 4: `BroadcastInputMethodChanged` + Path-3 static widget refresh (`HMP_Movement` `IA_Look` fix).

use core::ffi::c_void;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use lutt_assets::{all_glyphs, compose_movement_cluster_png, GlyphPack};
use lutt_protocol::config::{ControlsConfig, PromptPlatform};
use lutt_protocol::input_conflict::{ActionSlot, DeviceSlot, ImcContext, InputConflictSolver};
use lutt_ue5::{
    const_assert, find_function, find_object_by_name, fname_from_str, global_name_pool,
    import_buffer_as_rooted_texture2d, install_detour, invoke_process_event, is_readable_range,
    remove_detour, resolve_property_offset, static_find_object, with_mod_call_guard,
    ECommonInputType, EFindName, EngineGlobals, FCommonInputActionDataBase,
    FCommonInputKeyBrushConfiguration, FKey, FMemory, FName, FNamePool, FSlateBrush, FUObjectArray,
    FVector2f, FWeakObjectPtr, TSharedPtr, UCommonActionWidget, UCommonInputBaseControllerData,
    UCommonInputSubsystem, UFunction, UObject,
};

use crate::input::config::effective_ui_confirm_cancel_gamepad;
use crate::logger;

/// Telemetry snapshot of the 4-layer prompt glyph sync engine.
#[derive(Debug, Clone, Default)]
pub struct GlyphSyncSnapshot {
    pub configured_platform: String,
    pub effective_platform: String,
    pub detected_hid_brand: String,
    pub textures_rooted: usize,
    pub kb_keys_added: usize,
    pub gp_keys_added: usize,
    pub datatable_rows_patched: usize,
    pub wasd_cluster_keys: [String; 4],
    pub broadcast_count: u64,
    pub visual_hooks_installed: bool,
    pub static_widgets_patched: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedHidBrand {
    None,
    Xbox,
    PlayStation,
    Nintendo,
}

impl DetectedHidBrand {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Xbox => "Xbox",
            Self::PlayStation => "PlayStation",
            Self::Nintendo => "Nintendo",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectivePlatform {
    Kbm,
    Xbox,
    PlayStation,
    Nintendo,
}

impl EffectivePlatform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kbm => "KBM",
            Self::Xbox => "Xbox",
            Self::PlayStation => "PlayStation",
            Self::Nintendo => "Nintendo",
        }
    }
}

pub const fn prompt_platform_label(p: PromptPlatform) -> &'static str {
    match p {
        PromptPlatform::Auto => "Auto",
        PromptPlatform::Kbm => "KBM",
        PromptPlatform::Xbox => "Xbox",
        PromptPlatform::PlayStation => "PlayStation",
        PromptPlatform::Nintendo => "Nintendo",
    }
}

/// Resolve effective display platform from user config + live hardware input type + HID brand.
pub fn resolve_effective_platform(
    configured: PromptPlatform,
    live_input_type: ECommonInputType,
    hid_brand: DetectedHidBrand,
) -> EffectivePlatform {
    match configured {
        PromptPlatform::Kbm => EffectivePlatform::Kbm,
        PromptPlatform::Xbox => EffectivePlatform::Xbox,
        PromptPlatform::PlayStation => EffectivePlatform::PlayStation,
        PromptPlatform::Nintendo => EffectivePlatform::Nintendo,
        PromptPlatform::Auto => {
            if live_input_type == ECommonInputType::Gamepad {
                match hid_brand {
                    DetectedHidBrand::PlayStation => EffectivePlatform::PlayStation,
                    DetectedHidBrand::Nintendo => EffectivePlatform::Nintendo,
                    DetectedHidBrand::Xbox | DetectedHidBrand::None => EffectivePlatform::Xbox,
                }
            } else {
                EffectivePlatform::Kbm
            }
        }
    }
}

// --- Read-only Win32 RawInput HID VID:PID detection (zero focus APIs, zero extra DLLs) ---

const RIM_TYPEHID: u32 = 2;
const RIDI_DEVICEINFO: u32 = 0x2000_000b;

#[repr(C)]
#[derive(Clone, Copy)]
struct RawInputDeviceList {
    h_device: *mut c_void,
    dw_type: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RidDeviceInfoHid {
    dw_vendor_id: u32,
    dw_product_id: u32,
    dw_version_number: u32,
    us_usage_page: u16,
    us_usage: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RidDeviceInfo {
    cb_size: u32,
    dw_type: u32,
    hid: RidDeviceInfoHid,
    _union_tail: [u8; 8],
}

const_assert!(size_of::<RawInputDeviceList>() == 16);
const_assert!(size_of::<RidDeviceInfo>() == 32);

#[link(name = "user32")]
extern "system" {
    fn GetRawInputDeviceList(
        p_raw_input_device_list: *mut RawInputDeviceList,
        pui_num_devices: *mut u32,
        cb_size: u32,
    ) -> u32;
    fn GetRawInputDeviceInfoW(
        h_device: *mut c_void,
        ui_command: u32,
        p_data: *mut c_void,
        pcb_size: *mut u32,
    ) -> u32;
}

/// Classify a HID controller VID:PID + Generic Desktop usage into PlayStation / Nintendo / Xbox.
pub fn classify_hid_vid_pid(
    vid: u32,
    pid: u32,
    usage_page: u16,
    usage: u16,
) -> Option<DetectedHidBrand> {
    let is_gamepad_usage = usage_page == 0x01 && (usage == 0x04 || usage == 0x05);
    match vid {
        0x054C => {
            // Sony DualSense / DualSense Edge / DualShock 4 / DS4 wireless adapter
            if matches!(pid, 0x0CE6 | 0x0DF2 | 0x05C4 | 0x09CC | 0x0BA0) || is_gamepad_usage {
                Some(DetectedHidBrand::PlayStation)
            } else {
                None
            }
        }
        0x057E => {
            // Nintendo Switch Pro / Joy-Con L / R / Charging Grip
            if matches!(pid, 0x2009 | 0x2006 | 0x2007 | 0x200E) || is_gamepad_usage {
                Some(DetectedHidBrand::Nintendo)
            } else {
                None
            }
        }
        0x045E if is_gamepad_usage => Some(DetectedHidBrand::Xbox),
        _ if is_gamepad_usage => Some(DetectedHidBrand::Xbox),
        _ => None,
    }
}

/// Enumerate connected HID gamepads via Win32 RawInput (read-only, <0.05ms).
pub fn detect_connected_hid_brand() -> DetectedHidBrand {
    let mut num_devices: u32 = 0;
    let entry_size = size_of::<RawInputDeviceList>() as u32;
    let rc = unsafe { GetRawInputDeviceList(core::ptr::null_mut(), &mut num_devices, entry_size) };
    if rc == u32::MAX || num_devices == 0 || num_devices > 512 {
        return DetectedHidBrand::None;
    }
    let mut list = vec![
        RawInputDeviceList {
            h_device: core::ptr::null_mut(),
            dw_type: 0,
        };
        num_devices as usize
    ];
    let count = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut num_devices, entry_size) };
    if count == u32::MAX {
        return DetectedHidBrand::None;
    }

    let mut found = DetectedHidBrand::None;
    for dev in list.iter().take(count as usize) {
        if dev.dw_type != RIM_TYPEHID || dev.h_device.is_null() {
            continue;
        }
        let mut info = RidDeviceInfo {
            cb_size: size_of::<RidDeviceInfo>() as u32,
            dw_type: 0,
            hid: RidDeviceInfoHid::default(),
            _union_tail: [0; 8],
        };
        let mut sz = size_of::<RidDeviceInfo>() as u32;
        let res = unsafe {
            GetRawInputDeviceInfoW(
                dev.h_device,
                RIDI_DEVICEINFO,
                (&mut info as *mut RidDeviceInfo).cast(),
                &mut sz,
            )
        };
        if res == u32::MAX || info.dw_type != RIM_TYPEHID {
            continue;
        }
        if let Some(brand) = classify_hid_vid_pid(
            info.hid.dw_vendor_id,
            info.hid.dw_product_id,
            info.hid.us_usage_page,
            info.hid.us_usage,
        ) {
            match brand {
                DetectedHidBrand::PlayStation | DetectedHidBrand::Nintendo => return brand,
                DetectedHidBrand::Xbox => found = DetectedHidBrand::Xbox,
                DetectedHidBrand::None => {}
            }
        }
    }
    found
}

// --- Forced-Platform Visual Override Detours (NEVER alters gameplay physics!) ---

const FORCED_NONE: u8 = 0xFF;
static FORCED_VISUAL_INPUT_TYPE: AtomicU8 = AtomicU8::new(FORCED_NONE);
static VISUAL_HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
static STATIC_WIDGETS_PATCHED: AtomicU64 = AtomicU64::new(0);

static TARGET_GET_ICON_EIA: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_ICON_EIA: AtomicUsize = AtomicUsize::new(0);
static TARGET_EXEC_GET_BTN_ICON: AtomicUsize = AtomicUsize::new(0);
static ORIG_EXEC_GET_BTN_ICON: AtomicUsize = AtomicUsize::new(0);
static TARGET_EXEC_GET_EIA_BTN_ICON: AtomicUsize = AtomicUsize::new(0);
static ORIG_EXEC_GET_EIA_BTN_ICON: AtomicUsize = AtomicUsize::new(0);
static DETOUR_PANIC_COUNT: AtomicU64 = AtomicU64::new(0);

/// Returns how many panics were safely caught inside `glyph_sync` `extern "C"` MinHook detours.
pub fn detour_panic_count() -> u64 {
    DETOUR_PANIC_COUNT.load(Ordering::Acquire)
}

/// RAII guard that temporarily overrides `(*subsystem).current_input_type` and guarantees
/// restoration on both normal return and stack unwind.
struct InputTypeRestoreGuard {
    subsystem: *mut UCommonInputSubsystem,
    saved: ECommonInputType,
}

impl InputTypeRestoreGuard {
    /// # Safety
    /// `subsystem` must be a valid, readable and writable `UCommonInputSubsystem` pointer.
    unsafe fn override_to(subsystem: *mut UCommonInputSubsystem, forced: ECommonInputType) -> Self {
        let saved = (*subsystem).current_input_type;
        (*subsystem).current_input_type = forced;
        Self { subsystem, saved }
    }
}

impl Drop for InputTypeRestoreGuard {
    fn drop(&mut self) {
        if !self.subsystem.is_null() {
            unsafe {
                (*self.subsystem).current_input_type = self.saved;
            }
        }
    }
}

type FnGetIconForEnhancedInputAction =
    unsafe extern "C" fn(*mut c_void, *mut UCommonInputSubsystem, *const c_void) -> *mut c_void;
type FnNativeExecThunk = unsafe extern "C" fn(*mut UObject, *mut c_void, *mut c_void);

#[inline]
fn forced_visual_input_type() -> Option<ECommonInputType> {
    match FORCED_VISUAL_INPUT_TYPE.load(Ordering::Acquire) {
        0 => Some(ECommonInputType::MouseAndKeyboard),
        1 => Some(ECommonInputType::Gamepad),
        _ => None,
    }
}

fn update_forced_visual_override(configured: PromptPlatform) {
    let val = match configured {
        PromptPlatform::Auto => FORCED_NONE,
        PromptPlatform::Kbm => ECommonInputType::MouseAndKeyboard as u8,
        PromptPlatform::Xbox | PromptPlatform::PlayStation | PromptPlatform::Nintendo => {
            ECommonInputType::Gamepad as u8
        }
    };
    FORCED_VISUAL_INPUT_TYPE.store(val, Ordering::Release);
}

unsafe fn invoke_get_icon_with_guard(
    orig_fn: FnGetIconForEnhancedInputAction,
    out_brush: *mut c_void,
    subsystem: *mut UCommonInputSubsystem,
    action: *const c_void,
    forced: Option<ECommonInputType>,
) -> *mut c_void {
    if let Some(forced_ty) = forced {
        if !subsystem.is_null()
            && is_readable_range(subsystem as usize, size_of::<UCommonInputSubsystem>())
        {
            let _restore_guard = InputTypeRestoreGuard::override_to(subsystem, forced_ty);
            return orig_fn(out_brush, subsystem, action);
        }
    }
    orig_fn(out_brush, subsystem, action)
}

unsafe extern "C" fn detour_get_icon_for_enhanced_input_action(
    out_brush: *mut c_void,
    subsystem: *mut UCommonInputSubsystem,
    action: *const c_void,
) -> *mut c_void {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let orig_addr = ORIG_GET_ICON_EIA.load(Ordering::Acquire);
        if orig_addr == 0 {
            return out_brush;
        }
        let orig_fn: FnGetIconForEnhancedInputAction = core::mem::transmute(orig_addr);
        invoke_get_icon_with_guard(
            orig_fn,
            out_brush,
            subsystem,
            action,
            forced_visual_input_type(),
        )
    })) {
        Ok(res) => res,
        Err(_) => {
            DETOUR_PANIC_COUNT.fetch_add(1, Ordering::AcqRel);
            out_brush
        }
    }
}

unsafe fn call_exec_with_visual_override(
    orig_addr: usize,
    ctx: *mut UObject,
    stack: *mut c_void,
    result: *mut c_void,
) {
    if orig_addr == 0 {
        return;
    }
    let orig_fn: FnNativeExecThunk = core::mem::transmute(orig_addr);
    if let Some(forced) = forced_visual_input_type() {
        let sub_ptr = resolve_cached_subsystem_ptr();
        if let Some(sub) = sub_ptr {
            let _restore_guard = InputTypeRestoreGuard::override_to(sub, forced);
            orig_fn(ctx, stack, result);
            return;
        }
    }
    orig_fn(ctx, stack, result);
}

unsafe extern "C" fn detour_exec_get_input_action_button_icon(
    ctx: *mut UObject,
    stack: *mut c_void,
    result: *mut c_void,
) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        call_exec_with_visual_override(
            ORIG_EXEC_GET_BTN_ICON.load(Ordering::Acquire),
            ctx,
            stack,
            result,
        );
    }))
    .is_err()
    {
        DETOUR_PANIC_COUNT.fetch_add(1, Ordering::AcqRel);
    }
}

unsafe extern "C" fn detour_exec_get_enhanced_input_action_button_icon(
    ctx: *mut UObject,
    stack: *mut c_void,
    result: *mut c_void,
) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        call_exec_with_visual_override(
            ORIG_EXEC_GET_EIA_BTN_ICON.load(Ordering::Acquire),
            ctx,
            stack,
            result,
        );
    }))
    .is_err()
    {
        DETOUR_PANIC_COUNT.fetch_add(1, Ordering::AcqRel);
    }
}

struct GlyphRuntimeState {
    globals: Option<&'static EngineGlobals>,
    subsystem_weak: FWeakObjectPtr,
    /// Rooted `UTexture2D*` cache keyed by `(pack_tag, ue_key)`.
    pack_textures: HashMap<(u8, String), FWeakObjectPtr>,
    /// Original shipped Xbox `UTexture2D*` saved before swapping to PlayStation / Nintendo.
    stock_gp_textures: HashMap<String, FWeakObjectPtr>,
    /// Original shipped `Ampersand` (`WASD`) texture pointer.
    stock_wasd_texture: FWeakObjectPtr,
    /// Cached dynamically composited 4-key movement cluster textures.
    wasd_textures: HashMap<[String; 4], FWeakObjectPtr>,
    kb_hydrated: bool,
    gp_missing_hydrated: bool,
    snapshot: GlyphSyncSnapshot,
}

impl Default for GlyphRuntimeState {
    fn default() -> Self {
        Self {
            globals: None,
            subsystem_weak: FWeakObjectPtr::INVALID,
            pack_textures: HashMap::new(),
            stock_gp_textures: HashMap::new(),
            stock_wasd_texture: FWeakObjectPtr::INVALID,
            wasd_textures: HashMap::new(),
            kb_hydrated: false,
            gp_missing_hydrated: false,
            snapshot: GlyphSyncSnapshot {
                configured_platform: "Auto".to_string(),
                effective_platform: "KBM".to_string(),
                detected_hid_brand: "None".to_string(),
                wasd_cluster_keys: ["W".into(), "A".into(), "S".into(), "D".into()],
                ..GlyphSyncSnapshot::default()
            },
        }
    }
}

static STATE: OnceLock<Mutex<GlyphRuntimeState>> = OnceLock::new();

fn lock_state() -> &'static Mutex<GlyphRuntimeState> {
    STATE.get_or_init(|| Mutex::new(GlyphRuntimeState::default()))
}

unsafe fn resolve_cached_subsystem_ptr() -> Option<*mut UCommonInputSubsystem> {
    let (g, weak) = {
        let Ok(st) = lock_state().lock() else {
            return None;
        };
        (st.globals?, st.subsystem_weak)
    };
    if g.guobject_array == 0 || weak.is_explicitly_null() {
        return None;
    }
    let arr = &*(g.guobject_array as *const FUObjectArray);
    let obj = arr.resolve_weak(weak)?;
    if is_readable_range(obj as usize, size_of::<UCommonInputSubsystem>()) {
        Some(obj as *mut UCommonInputSubsystem)
    } else {
        None
    }
}

pub fn init(globals: &'static EngineGlobals) {
    if let Ok(mut st) = lock_state().lock() {
        st.globals = Some(globals);
        st.subsystem_weak = FWeakObjectPtr::INVALID;
        st.pack_textures.clear();
        st.stock_gp_textures.clear();
        st.stock_wasd_texture = FWeakObjectPtr::INVALID;
        st.wasd_textures.clear();
        st.kb_hydrated = false;
        st.gp_missing_hydrated = false;
    }
    STATIC_WIDGETS_PATCHED.store(0, Ordering::Release);
}

pub fn shutdown() {
    FORCED_VISUAL_INPUT_TYPE.store(FORCED_NONE, Ordering::Release);
    if VISUAL_HOOKS_INSTALLED.swap(false, Ordering::AcqRel) {
        unsafe {
            let t1 = TARGET_GET_ICON_EIA.swap(0, Ordering::AcqRel);
            let t2 = TARGET_EXEC_GET_BTN_ICON.swap(0, Ordering::AcqRel);
            let t3 = TARGET_EXEC_GET_EIA_BTN_ICON.swap(0, Ordering::AcqRel);
            let _ = remove_detour(t1);
            let _ = remove_detour(t2);
            let _ = remove_detour(t3);
            ORIG_GET_ICON_EIA.store(0, Ordering::Release);
            ORIG_EXEC_GET_BTN_ICON.store(0, Ordering::Release);
            ORIG_EXEC_GET_EIA_BTN_ICON.store(0, Ordering::Release);
        }
    }
    if let Ok(mut st) = lock_state().lock() {
        st.globals = None;
        st.subsystem_weak = FWeakObjectPtr::INVALID;
        st.snapshot.visual_hooks_installed = false;
    }
}

/// Install visual-only CommonUI icon override detours once on the UE game thread.
pub unsafe fn ensure_visual_hooks_installed(g: &EngineGlobals) -> bool {
    if VISUAL_HOOKS_INSTALLED.load(Ordering::Acquire) {
        return true;
    }
    let mut installed_any = false;
    if g.common_ui_get_icon_for_enhanced_input_action != 0 {
        match install_detour(
            g.common_ui_get_icon_for_enhanced_input_action,
            detour_get_icon_for_enhanced_input_action as *mut c_void,
        ) {
            Ok(orig) => {
                TARGET_GET_ICON_EIA
                    .store(g.common_ui_get_icon_for_enhanced_input_action, Ordering::Release);
                ORIG_GET_ICON_EIA.store(orig as usize, Ordering::Release);
                installed_any = true;
            }
            Err(e) => logger::warn("GLYPH_SYNC", &format!("GetIconForEIA hook skipped: {e}")),
        }
    }
    if g.common_ui_exec_get_input_action_button_icon != 0 {
        match install_detour(
            g.common_ui_exec_get_input_action_button_icon,
            detour_exec_get_input_action_button_icon as *mut c_void,
        ) {
            Ok(orig) => {
                TARGET_EXEC_GET_BTN_ICON
                    .store(g.common_ui_exec_get_input_action_button_icon, Ordering::Release);
                ORIG_EXEC_GET_BTN_ICON.store(orig as usize, Ordering::Release);
                installed_any = true;
            }
            Err(e) => logger::warn("GLYPH_SYNC", &format!("execGetBtnIcon hook skipped: {e}")),
        }
    }
    if g.common_ui_exec_get_enhanced_input_action_button_icon != 0 {
        match install_detour(
            g.common_ui_exec_get_enhanced_input_action_button_icon,
            detour_exec_get_enhanced_input_action_button_icon as *mut c_void,
        ) {
            Ok(orig) => {
                TARGET_EXEC_GET_EIA_BTN_ICON.store(
                    g.common_ui_exec_get_enhanced_input_action_button_icon,
                    Ordering::Release,
                );
                ORIG_EXEC_GET_EIA_BTN_ICON.store(orig as usize, Ordering::Release);
                installed_any = true;
            }
            Err(e) => logger::warn("GLYPH_SYNC", &format!("execGetEIABtnIcon hook skipped: {e}")),
        }
    }
    VISUAL_HOOKS_INSTALLED.store(installed_any, Ordering::Release);
    if let Ok(mut st) = lock_state().lock() {
        st.snapshot.visual_hooks_installed = installed_any;
    }
    installed_any
}

pub fn snapshot() -> GlyphSyncSnapshot {
    let mut snap = lock_state()
        .lock()
        .map(|st| st.snapshot.clone())
        .unwrap_or_default();
    snap.visual_hooks_installed = VISUAL_HOOKS_INSTALLED.load(Ordering::Acquire);
    snap.static_widgets_patched = STATIC_WIDGETS_PATCHED.load(Ordering::Relaxed);
    snap
}

/// Update offline-safe fields (platform labels, HID detection, WASD cluster keys).
pub fn update_offline_snapshot(cfg: &ControlsConfig, solver: &InputConflictSolver) {
    update_forced_visual_override(cfg.prompts.platform);
    let hid = detect_connected_hid_brand();
    let eff = resolve_effective_platform(
        cfg.prompts.platform,
        ECommonInputType::MouseAndKeyboard,
        hid,
    );
    let wasd = extract_wasd_keys(solver);
    if let Ok(mut st) = lock_state().lock() {
        st.snapshot.configured_platform = prompt_platform_label(cfg.prompts.platform).to_string();
        st.snapshot.effective_platform = eff.as_str().to_string();
        st.snapshot.detected_hid_brand = hid.as_str().to_string();
        st.snapshot.wasd_cluster_keys = wasd;
        st.snapshot.visual_hooks_installed = VISUAL_HOOKS_INSTALLED.load(Ordering::Acquire);
        st.snapshot.static_widgets_patched = STATIC_WIDGETS_PATCHED.load(Ordering::Relaxed);
    }
}

fn extract_wasd_keys(solver: &InputConflictSolver) -> [String; 4] {
    let get = |slot_id: &str, fallback: &str| {
        solver
            .get(&ActionSlot::new(
                ImcContext::HolidayDefault,
                "IA_Move_H",
                slot_id,
                DeviceSlot::Kbm,
            ))
            .unwrap_or(fallback)
            .to_string()
    };
    [
        get("kbm_up", "W"),
        get("kbm_left", "A"),
        get("kbm_down", "S"),
        get("kbm_right", "D"),
    ]
}

fn pack_tag(pack: GlyphPack) -> u8 {
    match pack {
        GlyphPack::XboxMissing => 0,
        GlyphPack::PlayStation => 1,
        GlyphPack::Nintendo => 2,
        GlyphPack::KeyboardMissing => 3,
    }
}

/// Execute Layers 2–4 of the Global Prompt Icon Sync Engine on the UE game thread.
///
/// # Safety
/// Must run on the UE game thread after `lutt_ue5::is_engine_ready(g)`.
pub unsafe fn sync_all_glyphs(
    g: &EngineGlobals,
    cfg: &ControlsConfig,
    solver: &InputConflictSolver,
) -> GlyphSyncSnapshot {
    update_forced_visual_override(cfg.prompts.platform);
    let _ = ensure_visual_hooks_installed(g);

    let hid = detect_connected_hid_brand();
    let wasd = extract_wasd_keys(solver);

    let Some(pool) = global_name_pool(g) else {
        update_offline_snapshot(cfg, solver);
        return snapshot();
    };
    if g.guobject_array == 0 {
        update_offline_snapshot(cfg, solver);
        return snapshot();
    }
    let arr = &*(g.guobject_array as *const FUObjectArray);
    let mem = FMemory::from_globals(g);

    let sub_opt = find_live_common_input_subsystem(arr, pool);
    let live_input_type = sub_opt
        .map(|s| (*s).current_input_type)
        .unwrap_or(ECommonInputType::MouseAndKeyboard);
    if let Some(sub) = sub_opt {
        if let Ok(mut st) = lock_state().lock() {
            st.subsystem_weak = (*sub).base.to_weak(arr);
        }
    }

    let eff = resolve_effective_platform(cfg.prompts.platform, live_input_type, hid);

    let world_ctx = read_gworld_ptr(g);

    // Layer 2: Synchronize InputActionTable & InputActionTable_Decorating rows.
    let rows_patched = patch_input_action_datatables(g, arr, pool, cfg, solver);

    // Layer 3: Hydrate ControllerData_PC_Gamepad & ControllerData_PC_Keyboard + dynamic WASD.
    let (gp_added, kb_added, rooted_total) = if !world_ctx.is_null() && mem.is_valid() {
        let gp_a = hydrate_and_swap_gamepad_controller_data(g, arr, pool, &mem, world_ctx, eff);
        let kb_a = hydrate_keyboard_controller_data(g, arr, pool, &mem, world_ctx, &wasd);
        let total = lock_state()
            .lock()
            .map(|st| st.pack_textures.len() + st.wasd_textures.len())
            .unwrap_or(0);
        (gp_a, kb_a, total)
    } else {
        (0, 0, 0)
    };

    // Layer 4: BroadcastInputMethodChanged + Path-3 static widget refresh.
    let broadcasted = if let Some(sub) = sub_opt {
        broadcast_input_method_changed(g, sub)
    } else {
        false
    };
    let static_patched = refresh_path3_static_widgets(g, arr, pool);
    if static_patched > 0 {
        STATIC_WIDGETS_PATCHED.fetch_add(static_patched, Ordering::Relaxed);
    }

    if let Ok(mut st) = lock_state().lock() {
        st.snapshot.configured_platform = prompt_platform_label(cfg.prompts.platform).to_string();
        st.snapshot.effective_platform = eff.as_str().to_string();
        st.snapshot.detected_hid_brand = hid.as_str().to_string();
        st.snapshot.textures_rooted = rooted_total;
        if kb_added > 0 {
            st.snapshot.kb_keys_added = st.snapshot.kb_keys_added.saturating_add(kb_added);
        }
        if gp_added > 0 {
            st.snapshot.gp_keys_added = st.snapshot.gp_keys_added.saturating_add(gp_added);
        }
        st.snapshot.datatable_rows_patched = rows_patched;
        st.snapshot.wasd_cluster_keys = wasd;
        if broadcasted {
            st.snapshot.broadcast_count = st.snapshot.broadcast_count.saturating_add(1);
        }
        st.snapshot.visual_hooks_installed = VISUAL_HOOKS_INSTALLED.load(Ordering::Acquire);
        st.snapshot.static_widgets_patched = STATIC_WIDGETS_PATCHED.load(Ordering::Relaxed);
        return st.snapshot.clone();
    }
    snapshot()
}

unsafe fn read_gworld_ptr(g: &EngineGlobals) -> *mut c_void {
    let slot = if g.gworld != 0 { g.gworld } else { g.gworld_alt };
    if slot != 0 && is_readable_range(slot, size_of::<usize>()) {
        *(slot as *const usize) as *mut c_void
    } else {
        core::ptr::null_mut()
    }
}

unsafe fn find_live_common_input_subsystem(
    arr: &FUObjectArray,
    pool: &FNamePool,
) -> Option<*mut UCommonInputSubsystem> {
    if let Some(cached) = resolve_cached_subsystem_ptr() {
        return Some(cached);
    }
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
            let name = pool.resolve_name((*obj).name_private).unwrap_or_default();
            if !name.starts_with("Default__")
                && is_readable_range(obj as usize, size_of::<UCommonInputSubsystem>())
            {
                return Some(obj as *mut UCommonInputSubsystem);
            }
        }
    }
    None
}

// --- Layer 2: UDataTable::RowMap sparse array patching ---

#[repr(C)]
struct RowMapElement {
    key: FName,
    value: *mut u8,
    hash_next_id: i32,
    hash_index: i32,
}

#[repr(C)]
struct TBitArrayRaw {
    inline_data: [u32; 4],
    secondary_data: *mut u32,
    num_bits: i32,
    max_bits: i32,
}

#[repr(C)]
struct RowMapSparseRaw {
    data: *mut RowMapElement,
    num: i32,
    max: i32,
    alloc_flags: TBitArrayRaw,
}

const_assert!(size_of::<RowMapElement>() == 0x18);
const_assert!(size_of::<TBitArrayRaw>() == 0x20);

impl TBitArrayRaw {
    unsafe fn is_set(&self, index: i32) -> bool {
        if index < 0 || index >= self.num_bits {
            return false;
        }
        let word_idx = (index as usize) >> 5;
        let bit_mask = 1u32 << ((index as usize) & 31);
        let word = if self.max_bits <= 128 && self.secondary_data.is_null() {
            if word_idx < 4 {
                self.inline_data[word_idx]
            } else {
                return false;
            }
        } else if !self.secondary_data.is_null()
            && is_readable_range(self.secondary_data as usize + word_idx * 4, 4)
        {
            *self.secondary_data.add(word_idx)
        } else {
            return false;
        };
        (word & bit_mask) != 0
    }
}

unsafe fn patch_input_action_datatables(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
    cfg: &ControlsConfig,
    solver: &InputConflictSolver,
) -> usize {
    let (ui_confirm_gp, ui_cancel_gp) =
        effective_ui_confirm_cancel_gamepad(solver, cfg.prompts.nintendo_ab_swap);

    let get_key = |imc: ImcContext, action: &str, slot: &str, dev: DeviceSlot| -> Option<String> {
        solver
            .get(&ActionSlot::new(imc, action, slot, dev))
            .map(str::to_string)
    };

    let tab_left_kbm = get_key(ImcContext::UserInterface, "IA_UI_TabLeft", "kbm", DeviceSlot::Kbm)
        .or_else(|| get_key(ImcContext::HolidayDefault, "IA_TabBackward", "kbm", DeviceSlot::Kbm));
    let tab_right_kbm =
        get_key(ImcContext::UserInterface, "IA_UI_TabRight", "kbm", DeviceSlot::Kbm)
            .or_else(|| get_key(ImcContext::HolidayDefault, "IA_TabForward", "kbm", DeviceSlot::Kbm));

    let main_rows: [(&str, Option<String>, Option<String>); 5] = [
        (
            "Confirm",
            get_key(ImcContext::UserInterface, "IA_UI_Confirm", "kbm", DeviceSlot::Kbm),
            ui_confirm_gp,
        ),
        (
            "Cancel",
            get_key(ImcContext::UserInterface, "IA_UI_Cancel", "kbm", DeviceSlot::Kbm),
            ui_cancel_gp,
        ),
        (
            "Interact",
            get_key(ImcContext::HolidayDefault, "IA_Interact", "kbm", DeviceSlot::Kbm),
            get_key(ImcContext::HolidayDefault, "IA_Interact", "gamepad", DeviceSlot::Gamepad),
        ),
        (
            "TabLeft",
            tab_left_kbm,
            get_key(ImcContext::HolidayDefault, "IA_TabBackward", "gamepad", DeviceSlot::Gamepad),
        ),
        (
            "TabRight",
            tab_right_kbm,
            get_key(ImcContext::HolidayDefault, "IA_TabForward", "gamepad", DeviceSlot::Gamepad),
        ),
    ];

    let dec_rows: [(&str, Option<String>, Option<String>); 4] = [
        (
            "Throw",
            get_key(ImcContext::HolidayDefault, "IA_ThrowDecoration", "kbm", DeviceSlot::Kbm),
            get_key(ImcContext::HolidayDefault, "IA_ThrowDecoration", "gamepad", DeviceSlot::Gamepad),
        ),
        (
            "Undo",
            get_key(ImcContext::HolidayDefault, "IA_Undo", "kbm", DeviceSlot::Kbm),
            get_key(ImcContext::HolidayDefault, "IA_Undo", "gamepad", DeviceSlot::Gamepad),
        ),
        (
            "Detach",
            get_key(ImcContext::HolidayDefault, "IA_Cut", "kbm", DeviceSlot::Kbm),
            get_key(ImcContext::HolidayDefault, "IA_Cut", "gamepad", DeviceSlot::Gamepad),
        ),
        (
            "LookAround",
            Some("Mouse2D".to_string()),
            Some("Gamepad_Right2D".to_string()),
        ),
    ];

    let mut patched = 0usize;
    patched += patch_single_datatable(
        g,
        arr,
        pool,
        "/Game/UserInterface/CommonUI/Data/InputActionTable.InputActionTable",
        "InputActionTable",
        &main_rows,
    );
    patched += patch_single_datatable(
        g,
        arr,
        pool,
        "/Game/UserInterface/CommonUI/Data/InputActionTable_Decorating.InputActionTable_Decorating",
        "InputActionTable_Decorating",
        &dec_rows,
    );
    patched
}

unsafe fn patch_single_datatable(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
    full_path: &str,
    short_name: &str,
    desired: &[(&str, Option<String>, Option<String>)],
) -> usize {
    let mut dt = crate::ui::registry::ue_ui::find_object_cached_safe(g, full_path, false);
    if dt.is_null() {
        if let Some(obj) = find_object_by_name(arr, pool, short_name) {
            dt = obj;
        }
    }
    if dt.is_null() || !is_readable_range(dt as usize, 0x80) {
        return 0;
    }

    // UE 5.4 UDataTable: RowStruct at +0x28, RowMap (TMap<FName, uint8*>) at +0x30.
    let row_map = &*((dt as *const u8).add(0x30) as *const RowMapSparseRaw);
    if row_map.data.is_null() || row_map.num <= 0 || row_map.num > 1024 {
        return 0;
    }
    let bytes = (row_map.num as usize) * size_of::<RowMapElement>();
    if !is_readable_range(row_map.data as usize, bytes) {
        return 0;
    }

    let mut count = 0usize;
    for i in 0..row_map.num {
        if !row_map.alloc_flags.is_set(i) {
            continue;
        }
        let elem = &*row_map.data.add(i as usize);
        if elem.value.is_null()
            || !is_readable_range(elem.value as usize, size_of::<FCommonInputActionDataBase>())
        {
            continue;
        }
        let Some(row_name) = pool.resolve_name(elem.key) else {
            continue;
        };
        let Some((_, kb_opt, gp_opt)) = desired.iter().find(|(n, _, _)| *n == row_name) else {
            continue;
        };
        let row = &mut *(elem.value as *mut FCommonInputActionDataBase);
        if let Some(ref k) = kb_opt {
            if let Ok(fname) = fname_from_str(g, k, EFindName::Add) {
                row.keyboard_input_type_info.key.key_name = fname;
                row.keyboard_input_type_info.key.key_details = TSharedPtr::default();
            }
        }
        if let Some(ref k) = gp_opt {
            if let Ok(fname) = fname_from_str(g, k, EFindName::Add) {
                row.default_gamepad_input_type_info.key.key_name = fname;
                row.default_gamepad_input_type_info.key.key_details = TSharedPtr::default();
            }
        }
        count += 1;
    }
    count
}

// --- Layer 3: ControllerData brush hydration & dynamic 4-key WASD cluster ---

unsafe fn find_controller_data_cdo(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
    full_path: &str,
    short_cdo: &str,
) -> Option<*mut UCommonInputBaseControllerData> {
    let mut ptr = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        full_path,
        false,
    );
    if ptr.is_null() {
        if let Some(obj) = find_object_by_name(arr, pool, short_cdo) {
            ptr = obj;
        }
    }
    if ptr.is_null()
        || !is_readable_range(ptr as usize, size_of::<UCommonInputBaseControllerData>())
    {
        return None;
    }
    Some(ptr as *mut UCommonInputBaseControllerData)
}

unsafe fn get_or_import_pack_texture(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    world_ctx: *mut c_void,
    pack: GlyphPack,
    ue_key: &str,
    png_bytes: &[u8],
) -> Option<*mut UObject> {
    let cache_key = (pack_tag(pack), ue_key.to_string());
    if let Ok(st) = lock_state().lock() {
        if let Some(&weak) = st.pack_textures.get(&cache_key) {
            if let Some(obj) = arr.resolve_weak(weak) {
                return Some(obj);
            }
        }
    }
    match import_buffer_as_rooted_texture2d(g, world_ctx, png_bytes) {
        Ok(tex) => {
            if let Some((w, h)) = crate::ui::registry::ue_ui::query_texture2d_size(g, tex) {
                crate::ui::registry::record_vram_texture_size(&format!("glyph:{ue_key}"), w, h);
            }
            let weak = (*tex).to_weak(arr);
            if let Ok(mut st) = lock_state().lock() {
                st.pack_textures.insert(cache_key, weak);
            }
            Some(tex)
        }
        Err(e) => {
            logger::warn("GLYPH_SYNC", &format!("ImportBufferAsTexture2D({ue_key}) failed: {e}"));
            None
        }
    }
}

/// Decouples UMG/CommonUI `FSlateBrush::ImageSize` (logical layout units) from the underlying
/// `UTexture2D` pixel resolution so 256x256 single glyphs and 512x512 WASD clusters render crisp
/// at 4K without 2x bloating auto-sized prompt widgets.
#[inline]
pub fn logical_glyph_brush_size(existing: FVector2f, is_cluster: bool) -> FVector2f {
    if existing.x.is_finite()
        && existing.y.is_finite()
        && existing.x >= 16.0
        && existing.y >= 16.0
        && existing.x <= 512.0
        && existing.y <= 512.0
    {
        existing
    } else if is_cluster {
        FVector2f { x: 256.0, y: 256.0 }
    } else {
        FVector2f { x: 128.0, y: 128.0 }
    }
}

unsafe fn upsert_controller_brush(
    g: &EngineGlobals,
    pool: &FNamePool,
    mem: &FMemory,
    cd: *mut UCommonInputBaseControllerData,
    ue_key: &str,
    tex: *mut UObject,
    is_cluster: bool,
) -> bool {
    let Ok(key_fname) = fname_from_str(g, ue_key, EFindName::Add) else {
        return false;
    };
    let is_cluster = is_cluster || ue_key == "Ampersand";
    let slice = (*cd).input_brush_data_map.as_mut_slice();
    for entry in slice.iter_mut() {
        if entry.key.key_name == key_fname
            || pool.resolve_name(entry.key.key_name).as_deref() == Some(ue_key)
        {
            entry.key_brush.resource_object = tex;
            entry.key_brush.image_size =
                logical_glyph_brush_size(entry.key_brush.image_size, is_cluster);
            return false; // updated existing entry (not newly added)
        }
    }

    // Clone an existing valid FSlateBrush template (preserving DrawAs=Image, TintColor, Tiling),
    // while keeping logical ImageSize strictly decoupled from raw PNG texture pixel dimensions.
    let mut brush = slice
        .first()
        .map(|e| e.key_brush)
        .unwrap_or_else(FSlateBrush::default);
    brush.resource_object = tex;
    brush.resource_name = FName::NONE;
    brush.image_size = logical_glyph_brush_size(FVector2f::default(), is_cluster);
    let new_cfg = FCommonInputKeyBrushConfiguration {
        key: FKey {
            key_name: key_fname,
            key_details: TSharedPtr::default(),
        },
        _pad_18: [0; 8],
        key_brush: brush,
    };
    mem.tarray_push(&mut (*cd).input_brush_data_map, new_cfg).is_ok()
}

unsafe fn hydrate_and_swap_gamepad_controller_data(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
    mem: &FMemory,
    world_ctx: *mut c_void,
    eff: EffectivePlatform,
) -> usize {
    let Some(cd) = find_controller_data_cdo(
        g,
        arr,
        pool,
        "/Game/UserInterface/CommonUI/Data/ControllerData_PC_Gamepad.Default__ControllerData_PC_Gamepad_C",
        "Default__ControllerData_PC_Gamepad_C",
    ) else {
        return 0;
    };

    // Snapshot original shipped Xbox textures once before any platform swap.
    {
        let mut st = match lock_state().lock() {
            Ok(s) => s,
            Err(_) => return 0,
        };
        if st.stock_gp_textures.is_empty() {
            for entry in (*cd).input_brush_data_map.as_slice() {
                if !entry.key_brush.resource_object.is_null() {
                    if let Some(kname) = pool.resolve_name(entry.key.key_name) {
                        let weak = (*entry.key_brush.resource_object).to_weak(arr);
                        st.stock_gp_textures.insert(kname, weak);
                    }
                }
            }
        }
    }

    let mut added = 0usize;

    // 1. Always ensure missing universal/Xbox gamepad keys exist (Special_Right, TriggerAxes).
    let need_missing = lock_state()
        .lock()
        .map(|st| !st.gp_missing_hydrated)
        .unwrap_or(false);
    if need_missing {
        for glyph in all_glyphs(GlyphPack::XboxMissing) {
            if let Some(tex) =
                get_or_import_pack_texture(g, arr, world_ctx, glyph.pack, glyph.ue_key, glyph.png_bytes)
            {
                if upsert_controller_brush(g, pool, mem, cd, glyph.ue_key, tex, false) {
                    added += 1;
                }
                if let Ok(mut st) = lock_state().lock() {
                    st.stock_gp_textures
                        .entry(glyph.ue_key.to_string())
                        .or_insert_with(|| (*tex).to_weak(arr));
                }
            }
        }
        if let Ok(mut st) = lock_state().lock() {
            st.gp_missing_hydrated = true;
        }
    }

    // 2. Apply active platform texture pack (PlayStation / Nintendo / restored stock Xbox).
    match eff {
        EffectivePlatform::PlayStation => {
            for glyph in all_glyphs(GlyphPack::PlayStation) {
                if let Some(tex) = get_or_import_pack_texture(
                    g,
                    arr,
                    world_ctx,
                    glyph.pack,
                    glyph.ue_key,
                    glyph.png_bytes,
                ) {
                    if upsert_controller_brush(g, pool, mem, cd, glyph.ue_key, tex, false) {
                        added += 1;
                    }
                }
            }
        }
        EffectivePlatform::Nintendo => {
            for glyph in all_glyphs(GlyphPack::Nintendo) {
                if let Some(tex) = get_or_import_pack_texture(
                    g,
                    arr,
                    world_ctx,
                    glyph.pack,
                    glyph.ue_key,
                    glyph.png_bytes,
                ) {
                    if upsert_controller_brush(g, pool, mem, cd, glyph.ue_key, tex, false) {
                        added += 1;
                    }
                }
            }
        }
        EffectivePlatform::Xbox | EffectivePlatform::Kbm => {
            // Restore stock shipped Xbox textures (including XboxMissing entries).
            let saved: Vec<(String, FWeakObjectPtr)> = lock_state()
                .lock()
                .map(|st| st.stock_gp_textures.iter().map(|(k, &v)| (k.clone(), v)).collect())
                .unwrap_or_default();
            for (ue_key, weak) in saved {
                if let Some(tex) = arr.resolve_weak(weak) {
                    let _ = upsert_controller_brush(g, pool, mem, cd, &ue_key, tex, false);
                }
            }
        }
    }

    added
}

unsafe fn hydrate_keyboard_controller_data(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
    mem: &FMemory,
    world_ctx: *mut c_void,
    wasd: &[String; 4],
) -> usize {
    let Some(cd) = find_controller_data_cdo(
        g,
        arr,
        pool,
        "/Game/UserInterface/CommonUI/Data/ControllerData_PC_Keyboard.Default__ControllerData_PC_Keyboard_C",
        "Default__ControllerData_PC_Keyboard_C",
    ) else {
        return 0;
    };

    // Save stock WASD (`Ampersand`) texture once.
    {
        if let Ok(mut st) = lock_state().lock() {
            if st.stock_wasd_texture.is_explicitly_null() {
                for entry in (*cd).input_brush_data_map.as_slice() {
                    if pool.resolve_name(entry.key.key_name).as_deref() == Some("Ampersand")
                        && !entry.key_brush.resource_object.is_null()
                    {
                        st.stock_wasd_texture = (*entry.key_brush.resource_object).to_weak(arr);
                        break;
                    }
                }
            }
        }
    }

    let mut added = 0usize;
    let need_kb = lock_state().lock().map(|st| !st.kb_hydrated).unwrap_or(false);
    if need_kb {
        for glyph in all_glyphs(GlyphPack::KeyboardMissing) {
            if let Some(tex) =
                get_or_import_pack_texture(g, arr, world_ctx, glyph.pack, glyph.ue_key, glyph.png_bytes)
            {
                if upsert_controller_brush(g, pool, mem, cd, glyph.ue_key, tex, false) {
                    added += 1;
                }
            }
        }
        if let Ok(mut st) = lock_state().lock() {
            st.kb_hydrated = true;
        }
    }

    // Dynamic 4-key movement cluster compositor for `IA_Move_Imposter` (`Ampersand`).
    let is_stock_wasd = wasd[0] == "W" && wasd[1] == "A" && wasd[2] == "S" && wasd[3] == "D";
    if is_stock_wasd {
        let stock_weak = lock_state()
            .lock()
            .map(|st| st.stock_wasd_texture)
            .unwrap_or(FWeakObjectPtr::INVALID);
        if let Some(tex) = arr.resolve_weak(stock_weak) {
            let _ = upsert_controller_brush(g, pool, mem, cd, "Ampersand", tex, true);
        }
    } else {
        let cached_tex = lock_state()
            .lock()
            .ok()
            .and_then(|st| st.wasd_textures.get(wasd).copied())
            .and_then(|w| arr.resolve_weak(w));
        let tex_opt = match cached_tex {
            Some(t) => Some(t),
            None => {
                let png = compose_movement_cluster_png(&wasd[0], &wasd[1], &wasd[2], &wasd[3]);
                match import_buffer_as_rooted_texture2d(g, world_ctx, &png) {
                    Ok(t) => {
                        if let Some((w, h)) = crate::ui::registry::ue_ui::query_texture2d_size(g, t)
                        {
                            crate::ui::registry::record_vram_texture_size("glyph:Ampersand", w, h);
                        }
                        if let Ok(mut st) = lock_state().lock() {
                            st.wasd_textures.insert(wasd.clone(), (*t).to_weak(arr));
                        }
                        Some(t)
                    }
                    Err(e) => {
                        logger::warn("GLYPH_SYNC", &format!("WASD cluster import failed: {e}"));
                        None
                    }
                }
            }
        };
        if let Some(tex) = tex_opt {
            let _ = upsert_controller_brush(g, pool, mem, cd, "Ampersand", tex, true);
        }
    }

    added
}

// --- Layer 4: BroadcastInputMethodChanged + Path-3 static widgets + ProcessEvent hook ---

unsafe fn broadcast_input_method_changed(
    g: &EngineGlobals,
    sub: *mut UCommonInputSubsystem,
) -> bool {
    if g.common_input_broadcast_input_method_changed == 0 || sub.is_null() {
        return false;
    }
    type FnBroadcast = unsafe extern "C" fn(*mut UCommonInputSubsystem);
    let func: FnBroadcast = core::mem::transmute(g.common_input_broadcast_input_method_changed);
    with_mod_call_guard(|| func(sub));
    true
}

/// Fix stale `IA_Look` references on mounted `UCommonActionWidget`s (e.g. `HMP_Movement` -> `IA_Cursor`).
unsafe fn refresh_path3_static_widgets(
    g: &EngineGlobals,
    arr: &FUObjectArray,
    pool: &FNamePool,
) -> u64 {
    let ia_cursor = find_object_by_name(arr, pool, "IA_Cursor");
    let mut patched = 0u64;
    let total = arr.num_elements();

    for idx in 0..total {
        let Some(obj) = arr.get_object(idx) else {
            continue;
        };
        let cls = (*obj).class_private;
        if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
            continue;
        }
        let Some(cls_name) = pool.resolve_name((*cls).base.base.base.name_private) else {
            continue;
        };
        if cls_name == "CommonActionWidget" {
            let obj_name = pool.resolve_name((*obj).name_private).unwrap_or_default();
            if obj_name.starts_with("Default__")
                || !is_readable_range(obj as usize, size_of::<UCommonActionWidget>())
            {
                continue;
            }
            let widget = obj as *mut UCommonActionWidget;
            let eia = (*widget).enhanced_input_action;
            if !eia.is_null() && is_readable_range(eia as usize, size_of::<UObject>()) {
                if pool.resolve_name((*eia).name_private).as_deref() == Some("IA_Look") {
                    if let Some(cursor_ia) = ia_cursor {
                        if let Some(set_fn) =
                            find_function(&(*cls).base, pool, "SetEnhancedInputAction")
                        {
                            if (*set_fn).parms_size as usize == size_of::<*mut UObject>() {
                                let mut arg = cursor_ia;
                                if invoke_process_event(
                                    g,
                                    widget as *mut c_void,
                                    set_fn as *mut c_void,
                                    (&mut arg as *mut *mut UObject).cast(),
                                )
                                .is_ok()
                                {
                                    patched += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    patched
}

/// `ProcessEvent` observer for forced-platform DataTable icon overrides.
pub fn on_process_event(_obj: *mut c_void, func: *mut c_void, parms: *mut c_void) {
    let Some(forced) = forced_visual_input_type() else {
        return;
    };
    if func.is_null() || parms.is_null() {
        return;
    }
    let globals = match lock_state().lock() {
        Ok(st) => st.globals,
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
    let Some(fname) = (unsafe { pool.resolve_name((*ufunc).base.base.base.name_private) }) else {
        return;
    };
    if fname == "GetInputActionButtonIcon" || fname == "GetEnhancedInputActionButtonIcon" {
        unsafe {
            let parms_size = (*ufunc).parms_size as usize;
            if let Some(prop) = resolve_property_offset(&(*ufunc).base, pool, "InputType") {
                if prop.offset < parms_size {
                    *((parms as *mut u8).add(prop.offset)) = forced as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hid_vid_pid_classification_covers_ps_switch_xbox() {
        // Sony DualSense, DualSense Edge, DualShock 4
        assert_eq!(classify_hid_vid_pid(0x054C, 0x0CE6, 1, 5), Some(DetectedHidBrand::PlayStation));
        assert_eq!(classify_hid_vid_pid(0x054C, 0x0DF2, 1, 5), Some(DetectedHidBrand::PlayStation));
        assert_eq!(classify_hid_vid_pid(0x054C, 0x09CC, 1, 5), Some(DetectedHidBrand::PlayStation));
        // Nintendo Switch Pro & Joy-Con
        assert_eq!(classify_hid_vid_pid(0x057E, 0x2009, 1, 5), Some(DetectedHidBrand::Nintendo));
        assert_eq!(classify_hid_vid_pid(0x057E, 0x2006, 1, 5), Some(DetectedHidBrand::Nintendo));
        // Microsoft Xbox & generic HID gamepad
        assert_eq!(classify_hid_vid_pid(0x045E, 0x0B12, 1, 5), Some(DetectedHidBrand::Xbox));
        assert_eq!(classify_hid_vid_pid(0x1234, 0x5678, 1, 5), Some(DetectedHidBrand::Xbox));
        // Non-gamepad keyboard/mouse HID ignored
        assert_eq!(classify_hid_vid_pid(0x046D, 0xC52B, 1, 2), None);
    }

    #[test]
    fn effective_platform_and_forced_visual_override_rules() {
        assert_eq!(
            resolve_effective_platform(
                PromptPlatform::Auto,
                ECommonInputType::MouseAndKeyboard,
                DetectedHidBrand::PlayStation
            ),
            EffectivePlatform::Kbm
        );
        assert_eq!(
            resolve_effective_platform(
                PromptPlatform::Auto,
                ECommonInputType::Gamepad,
                DetectedHidBrand::PlayStation
            ),
            EffectivePlatform::PlayStation
        );
        assert_eq!(
            resolve_effective_platform(
                PromptPlatform::Auto,
                ECommonInputType::Gamepad,
                DetectedHidBrand::Nintendo
            ),
            EffectivePlatform::Nintendo
        );
        assert_eq!(
            resolve_effective_platform(
                PromptPlatform::PlayStation,
                ECommonInputType::MouseAndKeyboard,
                DetectedHidBrand::None
            ),
            EffectivePlatform::PlayStation
        );

        update_forced_visual_override(PromptPlatform::Auto);
        assert_eq!(forced_visual_input_type(), None);
        update_forced_visual_override(PromptPlatform::Kbm);
        assert_eq!(forced_visual_input_type(), Some(ECommonInputType::MouseAndKeyboard));
        update_forced_visual_override(PromptPlatform::Nintendo);
        assert_eq!(forced_visual_input_type(), Some(ECommonInputType::Gamepad));
        update_forced_visual_override(PromptPlatform::Auto);
    }

    #[test]
    fn aud_p0_07_input_type_restore_guard_restores_on_normal_and_panic_unwind() {
        let mut fake_sub: UCommonInputSubsystem = unsafe { core::mem::zeroed() };
        fake_sub.current_input_type = ECommonInputType::MouseAndKeyboard;
        let sub_ptr: *mut UCommonInputSubsystem = &mut fake_sub;

        // 1. Normal scope exit restores original input type.
        {
            let _guard = unsafe {
                InputTypeRestoreGuard::override_to(sub_ptr, ECommonInputType::Gamepad)
            };
            assert_eq!(
                unsafe { (*sub_ptr).current_input_type },
                ECommonInputType::Gamepad
            );
        }
        assert_eq!(fake_sub.current_input_type, ECommonInputType::MouseAndKeyboard);

        // 2. Stack unwind inside guarded block still restores original input type.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = unsafe {
                InputTypeRestoreGuard::override_to(sub_ptr, ECommonInputType::Gamepad)
            };
            assert_eq!(
                unsafe { (*sub_ptr).current_input_type },
                ECommonInputType::Gamepad
            );
            panic!("simulated panic inside UE detour");
        }));
        assert!(res.is_err());
        assert_eq!(
            fake_sub.current_input_type,
            ECommonInputType::MouseAndKeyboard,
            "RAII InputTypeRestoreGuard must restore current_input_type even on unwind"
        );
    }

    #[test]
    fn aud_p0_07_detours_contain_null_and_zero_trampoline_without_unwinding() {
        let mut brush_sentinel = 0x1234_usize;
        let out_ptr = (&mut brush_sentinel as *mut usize) as *mut c_void;
        ORIG_GET_ICON_EIA.store(0, Ordering::Release);
        ORIG_EXEC_GET_BTN_ICON.store(0, Ordering::Release);
        ORIG_EXEC_GET_EIA_BTN_ICON.store(0, Ordering::Release);

        let ret = unsafe {
            detour_get_icon_for_enhanced_input_action(
                out_ptr,
                core::ptr::null_mut(),
                core::ptr::null(),
            )
        };
        assert_eq!(ret, out_ptr);
        unsafe {
            detour_exec_get_input_action_button_icon(
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            );
            detour_exec_get_enhanced_input_action_button_icon(
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            );
        }
        assert_eq!(detour_panic_count(), 0);
    }

    #[test]
    fn logical_glyph_brush_size_decouples_hidpi_textures_from_layout() {
        // New single key/button glyph (256x256 texture) -> logical 128x128 ImageSize (no 2x bloat).
        assert_eq!(
            logical_glyph_brush_size(FVector2f::default(), false),
            FVector2f { x: 128.0, y: 128.0 }
        );
        // New WASD movement cluster (`Ampersand`, 512x512 texture) -> logical 256x256 ImageSize.
        assert_eq!(
            logical_glyph_brush_size(FVector2f::default(), true),
            FVector2f { x: 256.0, y: 256.0 }
        );
        // Existing valid stock brush sizes are preserved verbatim on texture swap.
        assert_eq!(
            logical_glyph_brush_size(FVector2f { x: 64.0, y: 64.0 }, false),
            FVector2f { x: 64.0, y: 64.0 }
        );
        assert_eq!(
            logical_glyph_brush_size(FVector2f { x: 128.0, y: 128.0 }, false),
            FVector2f { x: 128.0, y: 128.0 }
        );
        assert_eq!(
            logical_glyph_brush_size(FVector2f { x: 256.0, y: 256.0 }, true),
            FVector2f { x: 256.0, y: 256.0 }
        );
        // Invalid / NaN / oversized / tiny brush sizes fall back cleanly to logical defaults.
        assert_eq!(
            logical_glyph_brush_size(FVector2f { x: 1024.0, y: 1024.0 }, false),
            FVector2f { x: 128.0, y: 128.0 }
        );
        assert_eq!(
            logical_glyph_brush_size(FVector2f { x: f32::NAN, y: 128.0 }, true),
            FVector2f { x: 256.0, y: 256.0 }
        );
        assert_eq!(
            logical_glyph_brush_size(FVector2f { x: 8.0, y: 8.0 }, false),
            FVector2f { x: 128.0, y: 128.0 }
        );
    }
}
