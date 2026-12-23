//! Dual-defense UE 5.4.4 save-isolation hooks (`ProcessEvent` + `FGenericSaveGameSystem::GetSaveGamePath`),
//! `UpdateUserOptionWithNewValue` live reflection mirror, and game-thread native save flush.

use core::ffi::c_void;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;

use lutt_gvas::PropertyValue;
use lutt_ue5::aob::parse_pattern;
use lutt_ue5::{
    call_original_process_event, find_function_on_class, fname_from_str, global_name_pool,
    install_detour, is_engine_ready, is_readable_range, read_bool_property,
    remove_detour, resolve_property_offset, EFindName, EngineGlobals, FMemory, FName, FNamePool,
    FProperty, FString, FStructProperty, FUObjectArray, UeFString, UFunction, UObject, UStruct,
};

use crate::logger;
use crate::sync::gvas_options::{
    is_mod_internal_option_key, mirror_user_option_to_solo, OptionSaveValue,
};
use crate::sync::save_isolation::{
    active_rel_prefix, evaluate_save_game_path_guard, is_coop_save_active,
    is_solo_write_guard_active, record_flush_completed, record_path_guard_pass_isolated,
    record_path_guard_redirect, record_path_guard_reject, record_pe_reject, record_pe_rewrite,
    resolve_save_games_dir, rewrite_slot_name_if_active, should_block_solo_write,
    validate_slot_name, RewriteOutcome, SavePathDecision,
};
use crate::win32::to_wide_null;

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
}

/// Verified RVA of `FGenericSaveGameSystem::GetSaveGamePath` in `LightUpTheTown-Win64-Shipping.exe`.
pub const GET_SAVE_GAME_PATH_EXPECTED_RVA: usize = 0x03a1_ca80;

/// Verified 1-of-1 unique AOB for `FGenericSaveGameSystem::GetSaveGamePath`
/// (RIP-relative `LEA RDX` at offset +42 points to UTF-16LE `L"%sSaveGames/%s.sav"`).
pub const GET_SAVE_GAME_PATH_AOB: &str =
    "48 89 5C 24 08 57 48 83 EC 20 49 8B F8 48 8B DA E8 ?? ?? ?? ?? \
     83 78 08 00 74 05 4C 8B 00 EB 07 4C 8D 05 ?? ?? ?? ?? 4C 8B CF \
     48 8D 15 ?? ?? ?? ?? 48 8B CB E8 ?? ?? ?? ?? 48 8B C3";

const EXPECTED_SAVE_FMT: &str = "%sSaveGames/%s.sav";
const BLOCKED_SLOT_NAME: &str = "Coop/_blocked/rejected_path";
const UNRESOLVED_OFFSET: usize = usize::MAX;

type FnGetSaveGamePath = unsafe extern "C" fn(
    this: *mut c_void,
    out_path: *mut FString,
    name: *const u16,
    user_index: i32,
) -> *mut FString;

type FnRawProcessEvent = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);

#[derive(Debug, Clone, Copy, Default)]
pub struct FlushDetails {
    pub flushed_game_instance: bool,
    pub flushed_decorations: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveStaticsFn {
    SaveGameToSlot,
    LoadGameFromSlot,
    DoesSaveGameExist,
    DeleteGameInSlot,
    AsyncSaveGameToSlot,
    AsyncLoadGameFromSlot,
}

impl SaveStaticsFn {
    const fn idx(self) -> usize {
        match self {
            Self::SaveGameToSlot => 0,
            Self::LoadGameFromSlot => 1,
            Self::DoesSaveGameExist => 2,
            Self::DeleteGameInSlot => 3,
            Self::AsyncSaveGameToSlot => 4,
            Self::AsyncLoadGameFromSlot => 5,
        }
    }

    const fn fallback_slot_offset(self) -> usize {
        match self {
            Self::SaveGameToSlot | Self::AsyncSaveGameToSlot => 0x08,
            Self::LoadGameFromSlot
            | Self::DoesSaveGameExist
            | Self::DeleteGameInSlot
            | Self::AsyncLoadGameFromSlot => 0x00,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::SaveGameToSlot => "SaveGameToSlot",
            Self::LoadGameFromSlot => "LoadGameFromSlot",
            Self::DoesSaveGameExist => "DoesSaveGameExist",
            Self::DeleteGameInSlot => "DeleteGameInSlot",
            Self::AsyncSaveGameToSlot => "AsyncSaveGameToSlot",
            Self::AsyncLoadGameFromSlot => "AsyncLoadGameFromSlot",
        }
    }
}

struct CachedFnameIds {
    ids_ready: AtomicBool,
    save_game_to_slot: AtomicU32,
    load_game_from_slot: AtomicU32,
    does_save_game_exist: AtomicU32,
    delete_game_in_slot: AtomicU32,
    async_save_game_to_slot: AtomicU32,
    async_load_game_from_slot: AtomicU32,
    update_user_option: AtomicU32,
    gameplay_statics: AtomicU32,
}

impl CachedFnameIds {
    const fn new() -> Self {
        Self {
            ids_ready: AtomicBool::new(false),
            save_game_to_slot: AtomicU32::new(0),
            load_game_from_slot: AtomicU32::new(0),
            does_save_game_exist: AtomicU32::new(0),
            delete_game_in_slot: AtomicU32::new(0),
            async_save_game_to_slot: AtomicU32::new(0),
            async_load_game_from_slot: AtomicU32::new(0),
            update_user_option: AtomicU32::new(0),
            gameplay_statics: AtomicU32::new(0),
        }
    }
}

static SYNC_GLOBALS: OnceLock<&'static EngineGlobals> = OnceLock::new();
static FNAME_IDS: CachedFnameIds = CachedFnameIds::new();
static SLOT_OFFSETS: [AtomicUsize; 6] = [const { AtomicUsize::new(UNRESOLVED_OFFSET) }; 6];
static ORIG_GET_SAVE_GAME_PATH: AtomicUsize = AtomicUsize::new(0);
static HOOKED_GET_SAVE_GAME_PATH_VA: AtomicUsize = AtomicUsize::new(0);
static HOOKED_GET_SAVE_GAME_PATH_RVA: AtomicUsize = AtomicUsize::new(0);
static GAME_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static PENDING_GT_FLUSH: AtomicBool = AtomicBool::new(false);
static LAST_GT_FLUSH_DONE_SEQ: AtomicU32 = AtomicU32::new(0);

/// Store `EngineGlobals`, cache `FName` comparison indices, and install Layer 2 path-guard hook.
pub fn init(globals: &'static EngineGlobals) {
    let _ = SYNC_GLOBALS.set(globals);
    cache_fname_ids(globals);
    match install_save_path_guard(globals) {
        Ok(rva) => logger::info(
            "SAVE_ISO_HOOK",
            &format!("get_save_game_path_hook=true rva=0x{rva:x}"),
        ),
        Err(err) => logger::warn(
            "SAVE_ISO_HOOK",
            &format!("get_save_game_path_hook=false err=\"{err}\""),
        ),
    }
}

/// Remove the native `FGenericSaveGameSystem::GetSaveGamePath` detour on clean DLL detach.
pub fn shutdown() {
    let va = HOOKED_GET_SAVE_GAME_PATH_VA.swap(0, Ordering::AcqRel);
    if va != 0 {
        let _ = unsafe { remove_detour(va) };
    }
    ORIG_GET_SAVE_GAME_PATH.store(0, Ordering::Release);
    HOOKED_GET_SAVE_GAME_PATH_RVA.store(0, Ordering::Release);
    GAME_THREAD_ID.store(0, Ordering::Release);
}

pub fn is_save_path_guard_installed() -> bool {
    HOOKED_GET_SAVE_GAME_PATH_VA.load(Ordering::Acquire) != 0
        && ORIG_GET_SAVE_GAME_PATH.load(Ordering::Acquire) != 0
}

pub fn save_path_guard_rva() -> Option<usize> {
    let rva = HOOKED_GET_SAVE_GAME_PATH_RVA.load(Ordering::Acquire);
    (rva != 0).then_some(rva)
}

/// Optional per-tick hook (records UE game thread ID and drains any deferred flush requests).
pub fn on_engine_tick() {
    let tid = unsafe { GetCurrentThreadId() };
    GAME_THREAD_ID.store(tid, Ordering::Relaxed);
    if PENDING_GT_FLUSH.swap(false, Ordering::AcqRel) {
        if let Some(g) = SYNC_GLOBALS.get().copied() {
            let _ = invoke_native_coop_flush(g);
        }
        LAST_GT_FLUSH_DONE_SEQ.fetch_add(1, Ordering::Release);
    }
}

fn cache_fname_ids(g: &EngineGlobals) {
    let resolve = |slot: &AtomicU32, name: &str| {
        if slot.load(Ordering::Relaxed) != 0 {
            return;
        }
        if let Ok(fnm) = unsafe { fname_from_str(g, name, EFindName::Find) } {
            if fnm.comparison_index != 0 {
                slot.store(fnm.comparison_index, Ordering::Release);
            }
        }
    };
    resolve(&FNAME_IDS.save_game_to_slot, "SaveGameToSlot");
    resolve(&FNAME_IDS.load_game_from_slot, "LoadGameFromSlot");
    resolve(&FNAME_IDS.does_save_game_exist, "DoesSaveGameExist");
    resolve(&FNAME_IDS.delete_game_in_slot, "DeleteGameInSlot");
    resolve(&FNAME_IDS.async_save_game_to_slot, "AsyncSaveGameToSlot");
    resolve(&FNAME_IDS.async_load_game_from_slot, "AsyncLoadGameFromSlot");
    resolve(&FNAME_IDS.update_user_option, "UpdateUserOptionWithNewValue");
    resolve(&FNAME_IDS.gameplay_statics, "GameplayStatics");
    FNAME_IDS.ids_ready.store(true, Ordering::Release);
}

/// RAII guard that swaps a UE `FString` parameter to a temporary `UeFString`,
/// guaranteeing restoration of the caller's original `FString` before freeing our buffer.
struct FStringSwapGuard {
    target: *mut FString,
    saved: FString,
    temp: UeFString,
}

impl FStringSwapGuard {
    unsafe fn swap(target: *mut FString, temp: UeFString) -> Self {
        let saved = core::ptr::read(target);
        core::ptr::write(target, *temp.as_raw());
        Self { target, saved, temp }
    }
}

impl Drop for FStringSwapGuard {
    fn drop(&mut self) {
        unsafe {
            let cur = core::ptr::read(self.target);
            // Restore original caller FString BEFORE `self.temp` drops & calls FMemory::Free.
            core::ptr::write(self.target, self.saved);
            // Defensive check: if UE unexpectedly reallocated the buffer, keep `temp` tracking it
            // so the right buffer is freed once (never double-freed).
            if cur.data.data != self.temp.as_raw().data.data {
                *self.temp.as_raw_mut() = cur;
            }
        }
    }
}

/// Layer 1 `UObject::ProcessEvent` pre-hook:
/// 1. Validates `SlotName` on all 6 `UGameplayStatics::*SaveGame*` calls; when
///    `COOP_SAVE_ACTIVE == true`, safely rewrites `SlotName` -> `"Coop/<CampaignId>/<SlotName>"`
///    via RAII `UeFString`, invokes `call_original_process_event`, restores original `FString`,
///    and returns `true`.
/// 2. Mirrors vanilla `GameInstance_LUTT_C::UpdateUserOptionWithNewValue` calls back to solo
///    `user_0.sav` while `COOP_SAVE_ACTIVE == true` (returning `false` so UE executes normally).
pub fn on_process_event(obj: *mut c_void, func: *mut c_void, parms: *mut c_void) -> bool {
    if obj.is_null() || func.is_null() {
        return false;
    }
    let Some(g) = SYNC_GLOBALS.get().copied() else {
        return false;
    };
    if !FNAME_IDS.ids_ready.load(Ordering::Acquire) {
        cache_fname_ids(g);
    }

    let func_obj = func as *const UObject;
    let fn_id = unsafe { (*func_obj).name_private.comparison_index };
    if fn_id == 0 {
        return false;
    }

    // Fast path: check cached UpdateUserOptionWithNewValue reverse mirror.
    let upd_id = FNAME_IDS.update_user_option.load(Ordering::Relaxed);
    if upd_id != 0 && fn_id == upd_id {
        if is_coop_save_active() && !parms.is_null() {
            unsafe { try_mirror_update_user_option(g, func as *const UStruct, parms) };
        }
        return false;
    }

    // Fast path: match one of the 6 UGameplayStatics save functions.
    let kind = if fn_id == FNAME_IDS.save_game_to_slot.load(Ordering::Relaxed) {
        Some(SaveStaticsFn::SaveGameToSlot)
    } else if fn_id == FNAME_IDS.load_game_from_slot.load(Ordering::Relaxed) {
        Some(SaveStaticsFn::LoadGameFromSlot)
    } else if fn_id == FNAME_IDS.does_save_game_exist.load(Ordering::Relaxed) {
        Some(SaveStaticsFn::DoesSaveGameExist)
    } else if fn_id == FNAME_IDS.delete_game_in_slot.load(Ordering::Relaxed) {
        Some(SaveStaticsFn::DeleteGameInSlot)
    } else if fn_id == FNAME_IDS.async_save_game_to_slot.load(Ordering::Relaxed) {
        Some(SaveStaticsFn::AsyncSaveGameToSlot)
    } else if fn_id == FNAME_IDS.async_load_game_from_slot.load(Ordering::Relaxed) {
        Some(SaveStaticsFn::AsyncLoadGameFromSlot)
    } else {
        None
    };

    let Some(save_fn) = kind else {
        return false;
    };
    if parms.is_null() {
        return false;
    }

    unsafe { handle_gameplay_statics_save_call(g, save_fn, obj, func, parms) }
}

unsafe fn handle_gameplay_statics_save_call(
    g: &EngineGlobals,
    save_fn: SaveStaticsFn,
    obj: *mut c_void,
    func: *mut c_void,
    parms: *mut c_void,
) -> bool {
    // Confirm outer is UGameplayStatics (if cached) to avoid unrelated BP functions.
    let gs_id = FNAME_IDS.gameplay_statics.load(Ordering::Relaxed);
    let func_uobj = func as *const UObject;
    if gs_id != 0 && !(*func_uobj).outer_private.is_null() {
        let outer_id = (*(*func_uobj).outer_private).name_private.comparison_index;
        if outer_id != gs_id {
            if is_solo_write_guard_active() && !is_coop_save_active() {
                let outer_name = global_name_pool(g)
                    .and_then(|pool| pool.resolve_name((*(*func_uobj).outer_private).name_private))
                    .unwrap_or_default();
                logger::info(
                    "SAVE_ISO_SOLO_SKIP_OUTER",
                    &format!("fn={} outer={outer_name:?}", save_fn.name()),
                );
            }
            return false;
        }
    }

    // Resolve and cache SlotName FProperty offset on this UFunction.
    let mut slot_off = SLOT_OFFSETS[save_fn.idx()].load(Ordering::Acquire);
    if slot_off == UNRESOLVED_OFFSET {
        slot_off = global_name_pool(g)
            .and_then(|pool| resolve_property_offset(func as *const UStruct, pool, "SlotName"))
            .map(|info| info.offset)
            .unwrap_or_else(|| save_fn.fallback_slot_offset());
        SLOT_OFFSETS[save_fn.idx()].store(slot_off, Ordering::Release);
    }

    let slot_addr = (parms as usize).saturating_add(slot_off);
    if !is_readable_range(slot_addr, size_of::<FString>()) {
        return false;
    }
    let slot_ptr = slot_addr as *mut FString;
    let raw_slot = (*slot_ptr).to_rust_string();

    // Always validate SlotName against path traversal / illegal characters.
    if let Err(err) = validate_slot_name(&raw_slot) {
        record_pe_reject();
        zero_return_value(func as *const UFunction, parms);
        logger::warn(
            "SAVE_ISO_PE_REJECT",
            &format!("fn={} raw={raw_slot:?} err=\"{err}\"", save_fn.name()),
        );
        return true;
    }

    let Some(prefix) = active_rel_prefix() else {
        if should_block_solo_write(is_solo_write_guard_active(), false, save_fn.name()) {
            zero_return_value(func as *const UFunction, parms);
            logger::info(
                "SAVE_ISO_SOLO_GUARD",
                &format!("blocked fn={} raw={raw_slot:?}", save_fn.name()),
            );
            return true;
        }
        return false;
    };

    match rewrite_slot_name_if_active(&raw_slot, &prefix) {
        Ok(RewriteOutcome::AlreadyIsolated(_)) => false,
        Ok(RewriteOutcome::Rewritten(rewritten)) => {
            let mem = FMemory::from_globals(g);
            if !mem.is_valid() {
                return false;
            }
            let Ok(ue_str) = UeFString::from_str(mem, &rewritten) else {
                record_pe_reject();
                zero_return_value(func as *const UFunction, parms);
                return true;
            };
            let _swap_guard = FStringSwapGuard::swap(slot_ptr, ue_str);
            let res = call_original_process_event(obj, func, parms);
            drop(_swap_guard);
            if let Err(err) = res {
                logger::error("SAVE_ISO_PE", &format!("orig call failed: {err}"));
            } else {
                record_pe_rewrite();
            }
            true
        }
        Err(err) => {
            record_pe_reject();
            zero_return_value(func as *const UFunction, parms);
            logger::warn(
                "SAVE_ISO_PE_REJECT",
                &format!("fn={} raw={raw_slot:?} err=\"{err}\"", save_fn.name()),
            );
            true
        }
    }
}

unsafe fn zero_return_value(func: *const UFunction, parms: *mut c_void) {
    let ret_off = (*func).return_value_offset as usize;
    let parms_sz = (*func).parms_size as usize;
    if ret_off != u16::MAX as usize && ret_off < parms_sz {
        let len = parms_sz - ret_off;
        if is_readable_range((parms as usize).saturating_add(ret_off), len) {
            core::ptr::write_bytes((parms as *mut u8).add(ret_off), 0, len);
        }
    }
}

/// Reflect `UpdateUserOptionWithNewValue` params and mirror vanilla option changes back to solo `user_0.sav`.
unsafe fn try_mirror_update_user_option(
    g: &EngineGlobals,
    func_struct: *const UStruct,
    parms: *mut c_void,
) {
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let mut opt_key: Option<String> = None;
    let mut opt_struct_val: Option<PropertyValue> = None;

    let mut field = (*func_struct).child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let cls_name = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        let off = (*prop).offset_internal.max(0) as usize;
        let p_addr = (parms as usize).saturating_add(off);

        match cls_name.as_deref() {
            Some("StrProperty") if opt_key.is_none() => {
                if is_readable_range(p_addr, size_of::<FString>()) {
                    opt_key = Some((*(p_addr as *const FString)).to_rust_string());
                }
            }
            Some("NameProperty") if opt_key.is_none() => {
                if is_readable_range(p_addr, size_of::<FName>()) {
                    opt_key = pool.resolve_name(*(p_addr as *const FName));
                }
            }
            Some("StructProperty") if opt_struct_val.is_none() => {
                let sp = prop as *const FStructProperty;
                if !(*sp).struct_type.is_null() {
                    opt_struct_val = read_struct_option_save(
                        &(*(*sp).struct_type).base,
                        pool,
                        p_addr as *const u8,
                    );
                }
            }
            _ => {}
        }
        field = (*field).next;
    }

    if let (Some(key), Some(val)) = (opt_key, opt_struct_val) {
        if !is_mod_internal_option_key(&key) {
            let dir = resolve_save_games_dir();
            if let Err(err) = mirror_user_option_to_solo(&dir, &key, val) {
                logger::warn(
                    "SAVE_ISO_MIRROR",
                    &format!("option={key:?} mirror_failed err=\"{err}\""),
                );
            }
        }
    }
}

unsafe fn read_struct_option_save(
    script_struct: *const UStruct,
    pool: &FNamePool,
    base_ptr: *const u8,
) -> Option<PropertyValue> {
    let mut out = OptionSaveValue::default();
    let mut matched_fields = 0usize;

    let mut field = (*script_struct).child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let fname = pool.resolve_name((*field).name_private).unwrap_or_default();
        let off = (*prop).offset_internal.max(0) as usize;
        let f_addr = (base_ptr as usize).saturating_add(off);

        if fname.starts_with("String_10_") && is_readable_range(f_addr, size_of::<FString>()) {
            out.string_val = (*(f_addr as *const FString)).to_rust_string();
            matched_fields += 1;
        } else if fname.starts_with("Float_11_") {
            if (*prop).element_size == 8 && is_readable_range(f_addr, 8) {
                out.float_val = *(f_addr as *const f64);
                matched_fields += 1;
            } else if (*prop).element_size == 4 && is_readable_range(f_addr, 4) {
                out.float_val = *(f_addr as *const f32) as f64;
                matched_fields += 1;
            }
        } else if fname.starts_with("Int_12_") && is_readable_range(f_addr, 4) {
            out.int_val = *(f_addr as *const i32);
            matched_fields += 1;
        } else if fname.starts_with("Bool_9_") {
            if let Some(info) = resolve_property_offset(script_struct, pool, &fname) {
                if let Some(b) = read_bool_property(base_ptr, &info) {
                    out.bool_val = b;
                    matched_fields += 1;
                }
            }
        } else if fname.starts_with("Color_20_") && is_readable_range(f_addr, 4) {
            out.color_bgra = *(f_addr as *const [u8; 4]);
            matched_fields += 1;
        } else if fname.starts_with("Vector_21_") && is_readable_range(f_addr, 24) {
            out.vector_val = *(f_addr as *const [f64; 3]);
            matched_fields += 1;
        } else if fname.starts_with("ChoiceID_19_") && is_readable_range(f_addr, size_of::<FString>())
        {
            out.choice_id = (*(f_addr as *const FString)).to_rust_string();
            matched_fields += 1;
        }
        field = (*field).next;
    }

    (matched_fields >= 2).then(|| out.to_property_value())
}

// --- Layer 2: Native `FGenericSaveGameSystem::GetSaveGamePath` Guard Hook ---

/// Scan loaded module `.text` for `FGenericSaveGameSystem::GetSaveGamePath` (1/1 unique AOB)
/// and confirm its RIP-relative format string points to UTF-16LE `L"%sSaveGames/%s.sav"`.
pub fn scan_get_save_game_path_va(image_base: usize) -> Option<(usize, usize)> {
    if image_base == 0 || !is_readable_range(image_base, 0x400) {
        return None;
    }
    let pat = parse_pattern(GET_SAVE_GAME_PATH_AOB).ok()?;
    let pe_off = unsafe { *(image_base.wrapping_add(0x3C) as *const u32) } as usize;
    let nt = image_base.checked_add(pe_off)?;
    if !is_readable_range(nt, 0x108) {
        return None;
    }
    let num_sec = unsafe { *(nt.wrapping_add(6) as *const u16) } as usize;
    let opt_sz = unsafe { *(nt.wrapping_add(20) as *const u16) } as usize;
    let sec_base = nt.checked_add(24 + opt_sz)?;
    if !is_readable_range(sec_base, num_sec.checked_mul(40)?) {
        return None;
    }

    let mut text_rva = 0usize;
    let mut text_len = 0usize;
    for i in 0..num_sec {
        let sh = sec_base + i * 40;
        let name = unsafe { core::slice::from_raw_parts(sh as *const u8, 8) };
        if &name[..5] == b".text" && name[5] == 0 {
            text_len = unsafe { *((sh + 8) as *const u32) } as usize;
            text_rva = unsafe { *((sh + 12) as *const u32) } as usize;
            break;
        }
    }
    if text_rva == 0 || text_len < pat.len() {
        return None;
    }
    let text_va = image_base.checked_add(text_rva)?;
    if !is_readable_range(text_va, text_len) {
        return None;
    }
    let text = unsafe { core::slice::from_raw_parts(text_va as *const u8, text_len) };

    let mut found_rva = None;
    let mut hits = 0usize;
    let max_i = text.len() - pat.len();
    for i in 0..=max_i {
        if text[i] != 0x48 || text[i + 1] != 0x89 || text[i + 2] != 0x5C {
            continue;
        }
        let mut ok = true;
        for (j, &p) in pat.iter().enumerate() {
            if let Some(b) = p {
                if text[i + j] != b {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let rva = text_rva + i;
            let disp = i32::from_le_bytes(text[i + 45..i + 49].try_into().ok()?);
            let str_va = (image_base + rva + 49).wrapping_add_signed(disp as isize);
            let expected_w: Vec<u16> = EXPECTED_SAVE_FMT.encode_utf16().chain(Some(0)).collect();
            if is_readable_range(str_va, expected_w.len() * 2) {
                let actual =
                    unsafe { core::slice::from_raw_parts(str_va as *const u16, expected_w.len()) };
                if actual == expected_w.as_slice() {
                    found_rva = Some(rva);
                    hits += 1;
                    if hits > 1 {
                        return None;
                    }
                }
            }
        }
    }
    found_rva.map(|rva| (image_base + rva, rva))
}

/// Install MinHook detour on `FGenericSaveGameSystem::GetSaveGamePath`.
pub fn install_save_path_guard(globals: &EngineGlobals) -> Result<usize, String> {
    if is_save_path_guard_installed() {
        return Ok(HOOKED_GET_SAVE_GAME_PATH_RVA.load(Ordering::Acquire));
    }
    let (va, rva) = scan_get_save_game_path_va(globals.image_base)
        .ok_or_else(|| "GetSaveGamePath AOB not uniquely matched".to_string())?;
    let orig = unsafe { install_detour(va, get_save_game_path_detour as *mut c_void)? };
    ORIG_GET_SAVE_GAME_PATH.store(orig as usize, Ordering::Release);
    HOOKED_GET_SAVE_GAME_PATH_VA.store(va, Ordering::Release);
    HOOKED_GET_SAVE_GAME_PATH_RVA.store(rva, Ordering::Release);
    Ok(rva)
}

unsafe fn read_bounded_wide_string(ptr: *const u16, max_units: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut buf = Vec::new();
    for i in 0..max_units {
        let addr = (ptr as usize).saturating_add(i * 2);
        if !is_readable_range(addr, 2) {
            break;
        }
        let ch = *(addr as *const u16);
        if ch == 0 {
            break;
        }
        buf.push(ch);
    }
    String::from_utf16_lossy(&buf)
}

thread_local! {
    static IN_MOD_SAVE_READ: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

unsafe extern "C" fn get_save_game_path_detour(
    this: *mut c_void,
    out_path: *mut FString,
    name: *const u16,
    user_index: i32,
) -> *mut FString {
    let orig_addr = ORIG_GET_SAVE_GAME_PATH.load(Ordering::Acquire);
    if orig_addr == 0 {
        return out_path;
    }
    let orig: FnGetSaveGamePath = core::mem::transmute(orig_addr);

    let solo_guard_hit = is_solo_write_guard_active()
        && !is_coop_save_active()
        && !IN_MOD_SAVE_READ.with(core::cell::Cell::get);
    if solo_guard_hit {
        let raw_name = read_bounded_wide_string(name, 512);
        logger::info(
            "SAVE_ISO_SOLO_PATH_GUARD",
            &format!("redirected raw={raw_name:?}"),
        );
        let wide = to_wide_null(BLOCKED_SLOT_NAME);
        return orig(this, out_path, wide.as_ptr(), user_index);
    }

    let decision = catch_unwind(AssertUnwindSafe(|| {
        let raw_name = read_bounded_wide_string(name, 512);
        let prefix = active_rel_prefix();
        evaluate_save_game_path_guard(&raw_name, prefix.as_deref())
    }));

    match decision {
        Ok(SavePathDecision::PassThrough { already_isolated }) => {
            if already_isolated {
                record_path_guard_pass_isolated();
            }
            orig(this, out_path, name, user_index)
        }
        Ok(SavePathDecision::Redirected(rewritten)) => {
            record_path_guard_redirect();
            let wide = to_wide_null(&rewritten);
            orig(this, out_path, wide.as_ptr(), user_index)
        }
        Ok(SavePathDecision::Rejected { reason }) => {
            record_path_guard_reject();
            logger::warn("SAVE_ISO_PATH_REJECT", &format!("reason=\"{reason}\""));
            let wide = to_wide_null(BLOCKED_SLOT_NAME);
            orig(this, out_path, wide.as_ptr(), user_index)
        }
        Err(_) => {
            record_path_guard_reject();
            let wide = to_wide_null(BLOCKED_SLOT_NAME);
            orig(this, out_path, wide.as_ptr(), user_index)
        }
    }
}

/// Safely flush active co-op world via native `GameInstance_LUTT_C::SaveGame()` and
/// `Gamemode_HolidayDefault_C::SaveAllDecorations()` while `COOP_SAVE_ACTIVE == true`.
///
/// Only calls UE `ProcessEvent` on the game thread (or requests a game-thread flush if
/// called off-thread while `on_engine_tick` is active).
pub fn invoke_native_coop_flush(globals: &EngineGlobals) -> Result<FlushDetails, String> {
    if !is_coop_save_active() {
        return Ok(FlushDetails::default());
    }
    if !is_engine_ready(globals) || globals.process_event == 0 || globals.guobject_array == 0 {
        return Ok(FlushDetails::default());
    }

    let gt_id = GAME_THREAD_ID.load(Ordering::Relaxed);
    let cur_tid = unsafe { GetCurrentThreadId() };
    if gt_id != 0 && cur_tid != gt_id {
        let before = LAST_GT_FLUSH_DONE_SEQ.load(Ordering::Acquire);
        PENDING_GT_FLUSH.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
        while std::time::Instant::now() < deadline {
            if LAST_GT_FLUSH_DONE_SEQ.load(Ordering::Acquire) != before {
                return Ok(FlushDetails {
                    flushed_game_instance: true,
                    flushed_decorations: true,
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        return Ok(FlushDetails::default());
    }

    let mut details = FlushDetails::default();
    unsafe {
        let Some(pool) = global_name_pool(globals) else {
            return Ok(details);
        };
        if !is_readable_range(globals.guobject_array, size_of::<FUObjectArray>()) {
            return Ok(details);
        }
        let array = &*(globals.guobject_array as *const FUObjectArray);
        let pe: FnRawProcessEvent = core::mem::transmute(globals.process_event);

        // Call raw ProcessEvent (IN_MOD_CALL == false) so Layer 1 + Layer 2 BOTH enforce isolation.
        let n = array.num_elements();
        for idx in 0..n {
            let Some(obj) = array.get_object(idx) else {
                continue;
            };
            let cls = (*obj).class_private;
            if cls.is_null() {
                continue;
            }
            // Skip Class Default Objects (`RF_ClassDefaultObject = 0x10`).
            if ((*obj).object_flags & 0x10) != 0 {
                continue;
            }
            let Some(cls_name) = pool.resolve_name((*cls).base.base.base.name_private) else {
                continue;
            };
            if !details.flushed_game_instance && cls_name == "GameInstance_LUTT_C" {
                if let Some(save_fn) = find_function_on_class(cls, pool, "SaveGame") {
                    pe(obj as *mut c_void, save_fn as *mut c_void, core::ptr::null_mut());
                    details.flushed_game_instance = true;
                }
            } else if !details.flushed_decorations && cls_name == "Gamemode_HolidayDefault_C" {
                if let Some(dec_fn) = find_function_on_class(cls, pool, "SaveAllDecorations") {
                    pe(obj as *mut c_void, dec_fn as *mut c_void, core::ptr::null_mut());
                    details.flushed_decorations = true;
                }
            }
            if details.flushed_game_instance && details.flushed_decorations {
                break;
            }
        }
    }
    if details.flushed_game_instance || details.flushed_decorations {
        record_flush_completed();
    }
    Ok(details)
}

/// Reloads `MasterSaveGameData` and `CurrentUserSave` on the live `GameInstance_LUTT_C`
/// from the currently active save directory (either the isolated co-op campaign/guest-cache
/// folder when `COOP_SAVE_ACTIVE == true`, or solo `SaveGames/` when `false`).
/// Only loads slots whose `.sav` files actually exist on disk so fresh 0-file campaigns stay clean.
pub fn reload_game_instance_saves(globals: &EngineGlobals) -> (bool, bool) {
    use crate::ui::registry::ue_ui;

    if !is_engine_ready(globals) || globals.process_event == 0 || globals.guobject_array == 0 {
        return (false, false);
    }
    let gt_id = GAME_THREAD_ID.load(Ordering::Relaxed);
    let cur_tid = unsafe { GetCurrentThreadId() };
    if gt_id != 0 && cur_tid != gt_id {
        return (false, false);
    }

    let coop_active = is_coop_save_active();
    let base_dir = resolve_save_games_dir();
    let active_dir = if coop_active {
        match active_rel_prefix() {
            Some(rel) => base_dir.join(rel),
            None => return (false, false),
        }
    } else {
        base_dir
    };

    let has_master = active_dir.join("MasterSaveData.sav").is_file();
    let has_user = active_dir.join("user_0.sav").is_file();
    if !has_master && !has_user {
        return (false, false);
    }

    let mut reloaded_master = false;
    let mut reloaded_user = false;
    unsafe {
        let Some(gi) = ue_ui::find_live_objects_by_class(globals, "GameInstance_LUTT_C")
            .into_iter()
            .next()
        else {
            return (false, false);
        };
        let gs_cdo =
            ue_ui::find_object_cached_safe(globals, "/Script/Engine.Default__GameplayStatics", false);
        if gs_cdo.is_null() {
            return (false, false);
        }
        let Some(load_fn) = ue_ui::find_fn_on_obj(globals, gs_cdo, "LoadGameFromSlot") else {
            return (false, false);
        };
        let fmem = FMemory::from_globals(globals);

        let load_slot = |slot_name: &str| -> Option<*mut UObject> {
            let ue_slot = UeFString::from_str(fmem, slot_name).ok()?;
            let mut p = ue_ui::DynParams::new();
            let wrote = p.write_prop(globals, load_fn, "SlotName", *ue_slot.as_raw());
            p.write_prop(globals, load_fn, "UserIndex", 0i32);
            IN_MOD_SAVE_READ.with(|c| c.set(true));
            let ok = wrote && p.call(globals, gs_cdo, load_fn).is_ok();
            IN_MOD_SAVE_READ.with(|c| c.set(false));
            if !ok {
                drop(ue_slot);
                return None;
            }
            drop(ue_slot);
            let ret = p.read_prop::<*mut UObject>(globals, load_fn, "ReturnValue")?;
            (!ret.is_null()).then_some(ret)
        };

        if has_master {
            if let Some(save_obj) = load_slot("MasterSaveData") {
                reloaded_master =
                    ue_ui::write_obj_prop(globals, gi, "MasterSaveGameData", save_obj);
            }
        }
        if has_user {
            if let Some(user_obj) = load_slot("user_0") {
                reloaded_user = ue_ui::write_obj_prop(globals, gi, "CurrentUserSave", user_obj);
            }
        }
    }

    logger::info(
        "SAVE_ISO_RELOAD",
        &format!(
            "coop_active={coop_active} master={reloaded_master} user={reloaded_user}"
        ),
    );
    (reloaded_master, reloaded_user)
}
