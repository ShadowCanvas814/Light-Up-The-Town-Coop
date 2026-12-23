//! Core In-DLL Co-op Save Isolation state machine, path validation, solo RO guard,
//! atomic Windows file writes (`MoveFileExW`), and public lifecycle / telemetry API.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::env;
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use lutt_ue5::EngineGlobals;
use serde::Serialize;

use crate::logger;
use crate::win32::{to_wide_null, GetCurrentProcessId, BOOL, DWORD, LPCWSTR};

pub use crate::sync::bootstrap_bundle::{
    pack_bootstrap_bundle, pack_bootstrap_bundle_in, split_bundle_into_net_chunks,
    unpack_bootstrap_bundle, unpack_bootstrap_bundle_in, BootstrapChunkAssembler, GuestCacheInfo,
    DEFAULT_BOOTSTRAP_CHUNK_BYTES,
};
pub use crate::sync::catalog::{
    catalog_path, clone_solo_to_slot, clone_solo_to_slot_in, create_slot, create_slot_in,
    delete_slot, delete_slot_in, list_slots, list_slots_in, load_catalog_in, save_catalog_in,
    touch_slot_played_in, CoopCatalog, CoopSlotMeta, CATALOG_FILE_NAME, CATALOG_SCHEMA_VERSION,
};
pub use crate::sync::gvas_options::{
    build_struct_option_save_value, graft_local_user_options_into_coop, graft_user_options_bytes,
    is_mod_internal_option_key, mirror_user_option_to_solo, strip_user_options_from_bytes,
    OptionSaveValue,
};
pub use crate::sync::ue_hooks::{
    init, install_save_path_guard, invoke_native_coop_flush, is_save_path_guard_installed,
    on_engine_tick, on_process_event, save_path_guard_rva, scan_get_save_game_path_va, shutdown,
    FlushDetails, GET_SAVE_GAME_PATH_AOB, GET_SAVE_GAME_PATH_EXPECTED_RVA,
};

const MOVEFILE_REPLACE_EXISTING: DWORD = 0x1;
const MOVEFILE_WRITE_THROUGH: DWORD = 0x8;

#[link(name = "kernel32")]
extern "system" {
    fn MoveFileExW(
        lpExistingFileName: LPCWSTR,
        lpNewFileName: LPCWSTR,
        dwFlags: DWORD,
    ) -> BOOL;
}

/// Structured errors for save isolation, GVAS grafting, catalog CRUD, and zstd bundles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveIsolationError {
    InvalidSlotName(String),
    InvalidCampaignId(String),
    SoloOrCrossCampaignBlocked(String),
    SlotAlreadyExists(String),
    SlotNotFound(String),
    SlotCurrentlyActive(String),
    SoloSaveNotFound(String),
    Catalog(String),
    Gvas(String),
    Compression(String),
    Bundle(String),
    Io(String),
}

impl fmt::Display for SaveIsolationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSlotName(s) => write!(f, "invalid save slot name: {s}"),
            Self::InvalidCampaignId(s) => write!(f, "invalid campaign_id: {s}"),
            Self::SoloOrCrossCampaignBlocked(s) => write!(f, "blocked cross-campaign/solo access: {s}"),
            Self::SlotAlreadyExists(s) => write!(f, "co-op slot already exists: {s}"),
            Self::SlotNotFound(s) => write!(f, "co-op slot not found: {s}"),
            Self::SlotCurrentlyActive(s) => write!(f, "cannot delete active co-op slot: {s}"),
            Self::SoloSaveNotFound(s) => write!(f, "no solo .sav files found in {s}"),
            Self::Catalog(s) => write!(f, "catalog error: {s}"),
            Self::Gvas(s) => write!(f, "GVAS error: {s}"),
            Self::Compression(s) => write!(f, "zstd error: {s}"),
            Self::Bundle(s) => write!(f, "bootstrap bundle error: {s}"),
            Self::Io(s) => write!(f, "I/O error: {s}"),
        }
    }
}

impl std::error::Error for SaveIsolationError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoopSaveMode {
    Solo,
    Host,
    GuestCache,
}

/// Active co-op target returned by `enter_coop_campaign`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoopSessionTarget {
    pub campaign_id: String,
    pub rel_prefix: String,
    pub campaign_dir: PathBuf,
    pub user_options_grafted: bool,
}

/// Result returned by `leave_coop_campaign`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaveReport {
    pub was_active: bool,
    pub previous_campaign_id: Option<String>,
    pub flushed_game_instance: bool,
    pub flushed_decorations: bool,
}

/// Decision returned by `rewrite_slot_name_if_active` (Layer 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewriteOutcome {
    Rewritten(String),
    AlreadyIsolated(String),
}

/// Decision returned by `evaluate_save_game_path_guard` (Layer 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavePathDecision {
    PassThrough { already_isolated: bool },
    Redirected(String),
    Rejected { reason: String },
}

/// Serializable status snapshot returned by `status_json()`.
#[derive(Debug, Clone, Serialize)]
pub struct SaveIsolationStatus {
    pub coop_save_active: bool,
    pub mode: CoopSaveMode,
    pub active_campaign_id: Option<String>,
    pub active_rel_prefix: Option<String>,
    pub host_steam_id: Option<u64>,
    pub save_games_dir: String,
    pub coop_root_dir: String,
    pub path_guard_hook_installed: bool,
    pub path_guard_rva: Option<String>,
    pub slot_count: usize,
    pub pe_rewrites: u64,
    pub pe_rejects: u64,
    pub path_guard_redirects: u64,
    pub path_guard_pass_isolated: u64,
    pub path_guard_rejects: u64,
    pub option_mirrors: u64,
    pub bundles_packed: u64,
    pub bundles_unpacked: u64,
    pub flushes_completed: u64,
}

#[derive(Default)]
struct IsolationState {
    mode: Option<CoopSaveMode>,
    campaign_id: Option<String>,
    rel_prefix: Option<String>,
    host_steam_id: Option<u64>,
    save_games_override: Option<PathBuf>,
}

static COOP_SAVE_ACTIVE: AtomicBool = AtomicBool::new(false);
static SOLO_WRITE_GUARD_PENDING_MENU: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<Mutex<IsolationState>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

static PE_REWRITES: AtomicU64 = AtomicU64::new(0);
static PE_REJECTS: AtomicU64 = AtomicU64::new(0);
static PATH_GUARD_REDIRECTS: AtomicU64 = AtomicU64::new(0);
static PATH_GUARD_PASS_ISOLATED: AtomicU64 = AtomicU64::new(0);
static PATH_GUARD_REJECTS: AtomicU64 = AtomicU64::new(0);
static OPTION_MIRRORS: AtomicU64 = AtomicU64::new(0);
static BUNDLES_PACKED: AtomicU64 = AtomicU64::new(0);
static BUNDLES_UNPACKED: AtomicU64 = AtomicU64::new(0);
static FLUSHES_COMPLETED: AtomicU64 = AtomicU64::new(0);

fn state_lock() -> &'static Mutex<IsolationState> {
    STATE.get_or_init(|| Mutex::new(IsolationState::default()))
}

pub(crate) fn record_pe_rewrite() { PE_REWRITES.fetch_add(1, Ordering::Relaxed); }
pub(crate) fn record_pe_reject() { PE_REJECTS.fetch_add(1, Ordering::Relaxed); }
pub(crate) fn record_path_guard_redirect() { PATH_GUARD_REDIRECTS.fetch_add(1, Ordering::Relaxed); }
pub(crate) fn record_path_guard_pass_isolated() { PATH_GUARD_PASS_ISOLATED.fetch_add(1, Ordering::Relaxed); }
pub(crate) fn record_path_guard_reject() { PATH_GUARD_REJECTS.fetch_add(1, Ordering::Relaxed); }
pub(crate) fn record_option_mirror() { OPTION_MIRRORS.fetch_add(1, Ordering::Relaxed); }
pub(crate) fn record_bundle_packed() { BUNDLES_PACKED.fetch_add(1, Ordering::Relaxed); }
pub(crate) fn record_bundle_unpacked() { BUNDLES_UNPACKED.fetch_add(1, Ordering::Relaxed); }
pub(crate) fn record_flush_completed() { FLUSHES_COMPLETED.fetch_add(1, Ordering::Relaxed); }

// --- SaveGames directory resolution (LUTT_TEST_SAVE_ROOT / -saveddirsuffix) ---

/// Parse UE `-saveddirsuffix=<S>` (or `-saveddirsuffix <S>`) from process arguments.
pub fn parse_saved_dir_suffix_from_args<I, S>(args: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let owned: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    parse_saved_dir_suffix_slice(&owned)
}

/// Parse `-saveddirsuffix` supporting both `-saveddirsuffix=Foo` and `-saveddirsuffix Foo`.
pub fn parse_saved_dir_suffix_slice(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let s = args[i].trim();
        let lower = s.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("-saveddirsuffix=") {
            let offset = s.len() - rest.len();
            if let Some(clean) = sanitize_saved_dir_suffix(s[offset..].trim().trim_matches('"')) {
                return Some(clean);
            }
        } else if lower == "-saveddirsuffix" {
            if let Some(next) = args.get(i + 1) {
                if let Some(clean) = sanitize_saved_dir_suffix(next.trim().trim_matches('"')) {
                    return Some(clean);
                }
            }
        }
        i += 1;
    }
    None
}

fn sanitize_saved_dir_suffix(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains('\0')
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Pure resolver honoring `LUTT_TEST_SAVE_ROOT` > `-saveddirsuffix=<S>` > default `%LOCALAPPDATA%`.
pub fn resolve_save_games_dir_from(
    test_save_root: Option<&Path>,
    saved_dir_suffix: Option<&str>,
    local_app_data: Option<&Path>,
) -> PathBuf {
    if let Some(root) = test_save_root {
        let already_savegames = root
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("SaveGames"));
        return if already_savegames {
            root.to_path_buf()
        } else {
            root.join("SaveGames")
        };
    }

    let saved_folder = match saved_dir_suffix.and_then(sanitize_saved_dir_suffix) {
        Some(sfx) => format!("Saved{sfx}"),
        None => "Saved".to_string(),
    };

    if let Some(app_data) = local_app_data {
        return app_data
            .join("LightUpTheTown")
            .join(saved_folder)
            .join("SaveGames");
    }
    env::temp_dir().join("LightUpTheTown").join(saved_folder).join("SaveGames")
}

/// Resolve the active `SaveGames` directory for this process (never touches real solo saves during BG playtest).
pub fn resolve_save_games_dir() -> PathBuf {
    if let Ok(st) = state_lock().lock() {
        if let Some(ref ov) = st.save_games_override {
            return ov.clone();
        }
    }
    let test_root = env::var("LUTT_TEST_SAVE_ROOT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let args: Vec<String> = env::args().collect();
    let suffix = parse_saved_dir_suffix_slice(&args);
    let local_app = env::var("LOCALAPPDATA")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    resolve_save_games_dir_from(test_root.as_deref(), suffix.as_deref(), local_app.as_deref())
}

/// Override the resolved `SaveGames` directory (for deterministic tests or custom runtime sandboxes).
pub fn set_save_games_dir_override(dir: Option<PathBuf>) {
    if let Ok(mut st) = state_lock().lock() {
        st.save_games_override = dir;
    }
}

pub fn coop_root_dir(save_games_dir: &Path) -> PathBuf {
    save_games_dir.join("Coop")
}

pub fn coop_campaign_dir(
    save_games_dir: &Path,
    campaign_id: &str,
) -> Result<PathBuf, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    Ok(coop_root_dir(save_games_dir).join(id))
}

pub fn guest_cache_dir_and_prefix(
    save_games_dir: &Path,
    host_steam_id: u64,
    campaign_id: &str,
) -> Result<(PathBuf, String), SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    let folder = format!("{host_steam_id}_{id}");
    let rel_prefix = format!("Coop/_guest_cache/{folder}");
    let dir = coop_root_dir(save_games_dir).join("_guest_cache").join(folder);
    Ok((dir, rel_prefix))
}

// --- Path & Slot Validation (Anti-Traversal + Solo RO Guard) ---

fn is_windows_reserved_device(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Strictly validate a UE save `SlotName`, rejecting `".."`, `":"`, leading `"/"`/`"\\"`,
/// NUL, empty strings, control chars, illegal Windows filename chars, and reserved device names.
pub fn validate_slot_name(raw: &str) -> Result<String, SaveIsolationError> {
    if raw.is_empty() || raw.trim().is_empty() {
        return Err(SaveIsolationError::InvalidSlotName("empty slot name".to_string()));
    }
    if raw.contains('\0') {
        return Err(SaveIsolationError::InvalidSlotName("contains NUL byte".to_string()));
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err(SaveIsolationError::InvalidSlotName("contains control char".to_string()));
    }
    if raw.contains(':') {
        return Err(SaveIsolationError::InvalidSlotName("contains ':'".to_string()));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(SaveIsolationError::InvalidSlotName("leading path separator".to_string()));
    }
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Err(SaveIsolationError::InvalidSlotName("trailing path separator".to_string()));
    }
    if raw.contains("..") {
        return Err(SaveIsolationError::InvalidSlotName("contains '..' traversal".to_string()));
    }

    let mut segments = Vec::new();
    for seg in raw.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(SaveIsolationError::InvalidSlotName(format!(
                "invalid path segment {seg:?}"
            )));
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Err(SaveIsolationError::InvalidSlotName(format!(
                "trailing dot/space in segment {seg:?}"
            )));
        }
        if seg.chars().any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*')) {
            return Err(SaveIsolationError::InvalidSlotName(format!(
                "illegal filename char in {seg:?}"
            )));
        }
        if is_windows_reserved_device(seg) {
            return Err(SaveIsolationError::InvalidSlotName(format!(
                "reserved Windows device name {seg:?}"
            )));
        }
        segments.push(seg);
    }
    Ok(segments.join("/"))
}

/// Strictly validate a co-op `campaign_id` (single safe directory token `[A-Za-z0-9_-]{1,64}`).
pub fn validate_campaign_id(raw: &str) -> Result<String, SaveIsolationError> {
    if raw.is_empty() || raw.len() > 64 {
        return Err(SaveIsolationError::InvalidCampaignId(format!(
            "campaign_id length must be 1..=64 (got {})",
            raw.len()
        )));
    }
    if raw.starts_with('.') || raw.eq_ignore_ascii_case("_guest_cache") || raw.eq_ignore_ascii_case("_blocked") {
        return Err(SaveIsolationError::InvalidCampaignId(format!(
            "reserved campaign_id {raw:?}"
        )));
    }
    if !raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err(SaveIsolationError::InvalidCampaignId(format!(
            "campaign_id contains disallowed chars: {raw:?}"
        )));
    }
    if is_windows_reserved_device(raw) {
        return Err(SaveIsolationError::InvalidCampaignId(format!(
            "reserved device name {raw:?}"
        )));
    }
    Ok(raw.to_string())
}

/// Strictly validate a single `.sav` filename inside a bootstrap bundle (no separators allowed).
pub fn validate_bundle_file_name(raw: &str) -> Result<String, SaveIsolationError> {
    if raw.contains('/') || raw.contains('\\') {
        return Err(SaveIsolationError::InvalidSlotName(format!(
            "bundle file must not contain path separators: {raw:?}"
        )));
    }
    let clean = validate_slot_name(raw)?;
    if !clean.to_ascii_lowercase().ends_with(".sav") || clean.len() <= 4 {
        return Err(SaveIsolationError::InvalidSlotName(format!(
            "bundle file must end with .sav: {raw:?}"
        )));
    }
    Ok(clean)
}

fn starts_with_prefix_ignore_ascii_case(slot: &str, prefix_with_slash: &str) -> bool {
    slot.len() > prefix_with_slash.len()
        && slot
            .as_bytes()
            .get(..prefix_with_slash.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(prefix_with_slash.as_bytes()))
}

/// Layer 1 rewrite policy: when `COOP_SAVE_ACTIVE`, rewrite `"user_0"` -> `"<active_prefix>/user_0"`.
pub fn rewrite_slot_name_if_active(
    raw_slot: &str,
    active_prefix: &str,
) -> Result<RewriteOutcome, SaveIsolationError> {
    let clean = validate_slot_name(raw_slot)?;
    let prefix_slash = format!("{active_prefix}/");
    if starts_with_prefix_ignore_ascii_case(&clean, &prefix_slash) {
        return Ok(RewriteOutcome::AlreadyIsolated(clean));
    }
    if starts_with_prefix_ignore_ascii_case(&clean, "Coop/") {
        return Err(SaveIsolationError::SoloOrCrossCampaignBlocked(format!(
            "slot {clean:?} targets a different co-op campaign than {active_prefix:?}"
        )));
    }
    Ok(RewriteOutcome::Rewritten(format!("{prefix_slash}{clean}")))
}

/// Layer 2 guard policy for `FGenericSaveGameSystem::GetSaveGamePath`:
/// always rejects traversal; when `active_prefix` is `Some(...)`, guarantees solo `SaveGames/*.sav`
/// can never be opened for write by redirecting unprefixed slots and blocking cross-campaign paths.
pub fn evaluate_save_game_path_guard(
    raw_slot: &str,
    active_prefix: Option<&str>,
) -> SavePathDecision {
    let clean = match validate_slot_name(raw_slot) {
        Ok(s) => s,
        Err(e) => return SavePathDecision::Rejected { reason: e.to_string() },
    };
    let Some(prefix) = active_prefix else {
        return SavePathDecision::PassThrough { already_isolated: false };
    };
    match rewrite_slot_name_if_active(&clean, prefix) {
        Ok(RewriteOutcome::AlreadyIsolated(_)) => SavePathDecision::PassThrough {
            already_isolated: true,
        },
        Ok(RewriteOutcome::Rewritten(new_slot)) => SavePathDecision::Redirected(new_slot),
        Err(e) => SavePathDecision::Rejected { reason: e.to_string() },
    }
}

// --- Crash-safe Windows atomic file write (.tmp -> MoveFileExW) ---

/// Atomically write `bytes` to `target_path` via same-directory temp file + `sync_all` + `MoveFileExW`.
pub fn atomic_write_bytes(target_path: &Path, bytes: &[u8]) -> Result<(), SaveIsolationError> {
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| SaveIsolationError::Io(format!("create_dir_all {}: {e}", parent.display())))?;
    }
    let pid = unsafe { GetCurrentProcessId() };
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_path = target_path.with_file_name(format!("{base}.tmp.{pid}.{seq}"));

    {
        let mut f = File::create(&tmp_path)
            .map_err(|e| SaveIsolationError::Io(format!("create {}: {e}", tmp_path.display())))?;
        f.write_all(bytes)
            .map_err(|e| SaveIsolationError::Io(format!("write {}: {e}", tmp_path.display())))?;
        f.flush()
            .map_err(|e| SaveIsolationError::Io(format!("flush {}: {e}", tmp_path.display())))?;
        let _ = f.sync_all();
    }

    let src_w = to_wide_null(&tmp_path.to_string_lossy());
    let dst_w = to_wide_null(&target_path.to_string_lossy());
    let mut last_err = None;
    for attempt in 0..3 {
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            ) != 0
        };
        if ok {
            return Ok(());
        }
        last_err = Some(std::io::Error::last_os_error());
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    let _ = fs::remove_file(&tmp_path);
    Err(SaveIsolationError::Io(format!(
        "MoveFileExW {} -> {} failed: {}",
        tmp_path.display(),
        target_path.display(),
        last_err.map(|e| e.to_string()).unwrap_or_default()
    )))
}

// --- Session Lifecycle & Telemetry ---

pub fn is_coop_save_active() -> bool {
    COOP_SAVE_ACTIVE.load(Ordering::Acquire)
}

pub fn active_campaign_id() -> Option<String> {
    if !is_coop_save_active() {
        return None;
    }
    state_lock().lock().ok().and_then(|st| st.campaign_id.clone())
}

pub fn active_rel_prefix() -> Option<String> {
    if !is_coop_save_active() {
        return None;
    }
    state_lock().lock().ok().and_then(|st| st.rel_prefix.clone())
}

pub fn is_solo_write_guard_active() -> bool {
    SOLO_WRITE_GUARD_PENDING_MENU.load(Ordering::Acquire)
}

/// Clears the post-co-op solo write guard once the player is back on the main menu
/// and the co-op world actors have been unloaded.
pub fn clear_solo_write_guard_if_active() -> bool {
    let was_active = SOLO_WRITE_GUARD_PENDING_MENU.swap(false, Ordering::AcqRel);
    if was_active {
        logger::info("SAVE_ISO_GUARD_CLEARED", "reason=main_menu");
    }
    was_active
}

/// Blocks mutating solo save calls while a player is still standing in a dirty co-op
/// world after leaving or disbanding, so exiting to the main menu cannot overwrite solo saves.
pub fn should_block_solo_write(guard_active: bool, coop_active: bool, fn_name: &str) -> bool {
    guard_active
        && !coop_active
        && matches!(
            fn_name,
            "SaveGameToSlot" | "AsyncSaveGameToSlot" | "DeleteGameInSlot"
        )
}

pub(crate) fn set_active_guest_cache(host_steam_id: u64, campaign_id: &str, rel_prefix: &str) {
    if let Ok(mut st) = state_lock().lock() {
        st.mode = Some(CoopSaveMode::GuestCache);
        st.campaign_id = Some(campaign_id.to_string());
        st.rel_prefix = Some(rel_prefix.to_string());
        st.host_steam_id = Some(host_steam_id);
    }
    SOLO_WRITE_GUARD_PENDING_MENU.store(false, Ordering::Release);
    COOP_SAVE_ACTIVE.store(true, Ordering::Release);
    logger::info(
        "SAVE_ISO_ENTER",
        &format!("mode=guest_cache host_steam_id={host_steam_id} campaign_id={campaign_id} prefix={rel_prefix}"),
    );
}

/// Enter a hosted co-op campaign in `save_games_dir`:
/// validates `campaign_id`, creates dir, grafts local solo `UserOptions`, and activates isolation.
pub fn enter_coop_campaign_in(
    save_games_dir: &Path,
    campaign_id: &str,
) -> Result<CoopSessionTarget, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    let dir = coop_campaign_dir(save_games_dir, &id)?;
    fs::create_dir_all(&dir)
        .map_err(|e| SaveIsolationError::Io(format!("create {}: {e}", dir.display())))?;

    let user_options_grafted = graft_local_user_options_into_coop(save_games_dir, &dir)?;
    let rel_prefix = format!("Coop/{id}");

    if let Ok(mut st) = state_lock().lock() {
        st.mode = Some(CoopSaveMode::Host);
        st.campaign_id = Some(id.clone());
        st.rel_prefix = Some(rel_prefix.clone());
        st.host_steam_id = None;
    }
    SOLO_WRITE_GUARD_PENDING_MENU.store(false, Ordering::Release);
    COOP_SAVE_ACTIVE.store(true, Ordering::Release);
    let _ = touch_slot_played_in(save_games_dir, &id, None);
    logger::info(
        "SAVE_ISO_ENTER",
        &format!("mode=host campaign_id={id} prefix={rel_prefix} user_options_grafted={user_options_grafted}"),
    );

    Ok(CoopSessionTarget {
        campaign_id: id,
        rel_prefix,
        campaign_dir: dir,
        user_options_grafted,
    })
}

/// Enter a hosted co-op campaign using the resolved SaveGames directory.
pub fn enter_coop_campaign(campaign_id: &str) -> Result<CoopSessionTarget, SaveIsolationError> {
    enter_coop_campaign_in(&resolve_save_games_dir(), campaign_id)
}

/// Activates fail-closed guest save isolation into `_guest_cache` BEFORE `GAMEPLAY_IN_SESSION`
/// is enabled (e.g. accepting a Steam invite while in a solo game), ensuring stock solo `.sav`
/// files cannot be touched during the pre-bootstrap window.
pub fn enter_guest_pending_isolation_in(
    save_games_dir: &Path,
    host_steam_id: u64,
) -> Result<String, SaveIsolationError> {
    let (dir, rel_prefix) = guest_cache_dir_and_prefix(save_games_dir, host_steam_id, "pending")?;
    fs::create_dir_all(&dir)
        .map_err(|e| SaveIsolationError::Io(format!("create {}: {e}", dir.display())))?;
    set_active_guest_cache(host_steam_id, "pending", &rel_prefix);
    Ok(rel_prefix)
}

/// Activates fail-closed guest save isolation using the resolved SaveGames directory.
pub fn enter_guest_pending_isolation(host_steam_id: u64) -> Result<String, SaveIsolationError> {
    enter_guest_pending_isolation_in(&resolve_save_games_dir(), host_steam_id)
}

/// Promotes an active `CoopSaveMode::GuestCache` session into a persisted `CoopSaveMode::Host`
/// campaign slot upon Steam Lobby Host Migration.
pub fn promote_guest_cache_to_host_campaign_in(
    save_games_dir: &Path,
    new_host_steam_id: u64,
    globals: Option<&EngineGlobals>,
) -> Result<CoopSessionTarget, SaveIsolationError> {
    if is_coop_save_active() {
        if let Some(g) = globals {
            let _ = invoke_native_coop_flush(g);
        }
    }

    let (prev_mode, prev_cid, prev_rel) = state_lock()
        .lock()
        .ok()
        .map(|st| (st.mode, st.campaign_id.clone(), st.rel_prefix.clone()))
        .unwrap_or((None, None, None));

    if is_coop_save_active() && prev_mode == Some(CoopSaveMode::Host) {
        if let (Some(cid), Some(rel)) = (prev_cid.as_deref(), prev_rel.as_deref()) {
            let dir = coop_campaign_dir(save_games_dir, cid)?;
            return Ok(CoopSessionTarget {
                campaign_id: cid.to_string(),
                rel_prefix: rel.to_string(),
                campaign_dir: dir,
                user_options_grafted: false,
            });
        }
    }

    // Strip repeated `migrated_` prefixes so chained migrations (Host A -> B -> C -> ...)
    // keep stable bounded campaign IDs without exhausting the 64-char limit.
    let base_cid = prev_cid
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "pending")
        .map(|s| {
            let mut stripped = s;
            while let Some(rest) = stripped.strip_prefix("migrated_") {
                stripped = rest;
            }
            stripped
        })
        .filter(|s| !s.is_empty());
    let raw_suffix = match base_cid {
        Some(base) => format!("migrated_{base}"),
        None => format!("migrated_{new_host_steam_id}"),
    };
    let sanitized: String = raw_suffix
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    let promoted_id = validate_campaign_id(if sanitized.is_empty() {
        "migrated_coop"
    } else {
        &sanitized
    })?;

    let dst_dir = coop_campaign_dir(save_games_dir, &promoted_id)?;
    fs::create_dir_all(&dst_dir)
        .map_err(|e| SaveIsolationError::Io(format!("create {}: {e}", dst_dir.display())))?;

    if let Some(rel) = prev_rel.as_deref() {
        let src_dir = save_games_dir.join(rel);
        if src_dir.is_dir() && src_dir != dst_dir {
            let mut copied_lower = std::collections::HashSet::new();
            if let Ok(entries) = fs::read_dir(&src_dir) {
                for entry in entries.flatten() {
                    let src_path = entry.path();
                    if src_path.is_file()
                        && src_path
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("sav"))
                    {
                        if let Some(fname) = src_path.file_name() {
                            if let Ok(bytes) = fs::read(&src_path) {
                                if atomic_write_bytes(&dst_dir.join(fname), &bytes).is_ok() {
                                    copied_lower
                                        .insert(fname.to_string_lossy().to_ascii_lowercase());
                                }
                            }
                        }
                    }
                }
            }
            // Remove stale `.sav` files left behind in `dst_dir` from an earlier campaign/migration.
            if !copied_lower.is_empty() {
                if let Ok(dst_entries) = fs::read_dir(&dst_dir) {
                    for entry in dst_entries.flatten() {
                        let p = entry.path();
                        if p.is_file()
                            && p.extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("sav"))
                        {
                            if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                                if !copied_lower.contains(&fname.to_ascii_lowercase()) {
                                    let _ = fs::remove_file(&p);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let user_options_grafted = graft_local_user_options_into_coop(save_games_dir, &dst_dir)?;
    let rel_prefix = format!("Coop/{promoted_id}");

    if let Ok(mut st) = state_lock().lock() {
        st.mode = Some(CoopSaveMode::Host);
        st.campaign_id = Some(promoted_id.clone());
        st.rel_prefix = Some(rel_prefix.clone());
        st.host_steam_id = None;
    }
    SOLO_WRITE_GUARD_PENDING_MENU.store(false, Ordering::Release);
    COOP_SAVE_ACTIVE.store(true, Ordering::Release);
    let _ = touch_slot_played_in(save_games_dir, &promoted_id, None);
    logger::info(
        "SAVE_ISO_PROMOTE",
        &format!(
            "mode=host promoted_campaign={promoted_id} prefix={rel_prefix} new_host_steam_id={new_host_steam_id}"
        ),
    );

    Ok(CoopSessionTarget {
        campaign_id: promoted_id,
        rel_prefix,
        campaign_dir: dst_dir,
        user_options_grafted,
    })
}

/// Promotes an active guest cache into a host co-op campaign using the resolved SaveGames dir.
pub fn promote_guest_cache_to_host_campaign(
    new_host_steam_id: u64,
    globals: Option<&EngineGlobals>,
) -> Result<CoopSessionTarget, SaveIsolationError> {
    promote_guest_cache_to_host_campaign_in(&resolve_save_games_dir(), new_host_steam_id, globals)
}

/// Manually flush the currently active co-op campaign save (e.g., from Pause Menu "Save Co-op World").
pub fn flush_active_slot(globals: Option<&EngineGlobals>) -> Result<FlushDetails, SaveIsolationError> {
    if !is_coop_save_active() {
        return Ok(FlushDetails::default());
    }
    let Some(g) = globals else {
        return Ok(FlushDetails::default());
    };
    invoke_native_coop_flush(g).map_err(SaveIsolationError::Io)
}

/// Flush the active co-op campaign via native UE save methods (while still isolated!),
/// refresh catalog metadata, and cleanly deactivate co-op save redirection so solo saves resume untouched.
pub fn leave_coop_campaign(globals: Option<&EngineGlobals>) -> Result<LeaveReport, SaveIsolationError> {
    if !is_coop_save_active() {
        return Ok(LeaveReport {
            was_active: false,
            previous_campaign_id: None,
            flushed_game_instance: false,
            flushed_decorations: false,
        });
    }

    let flush = match globals {
        Some(g) => invoke_native_coop_flush(g).unwrap_or_default(),
        None => FlushDetails::default(),
    };

    let (prev_cid, prev_mode) = if let Ok(mut st) = state_lock().lock() {
        let cid = st.campaign_id.take();
        let mode = st.mode.take();
        st.rel_prefix = None;
        st.host_steam_id = None;
        (cid, mode)
    } else {
        (None, None)
    };
    // Hold solo write calls until the player returns to the main menu so returning
    // from an in-world co-op map cannot flush co-op decorations into solo saves.
    if flush.flushed_decorations {
        SOLO_WRITE_GUARD_PENDING_MENU.store(true, Ordering::Release);
    }
    COOP_SAVE_ACTIVE.store(false, Ordering::Release);
    if let Some(g) = globals {
        let _ = crate::sync::ue_hooks::reload_game_instance_saves(g);
    }

    if prev_mode == Some(CoopSaveMode::Host) {
        if let Some(ref cid) = prev_cid {
            let _ = touch_slot_played_in(&resolve_save_games_dir(), cid, None);
        }
    }

    logger::info(
        "SAVE_ISO_LEAVE",
        &format!(
            "previous_campaign={:?} flushed_gi={} flushed_dec={} solo_write_guard={}",
            prev_cid,
            flush.flushed_game_instance,
            flush.flushed_decorations,
            is_solo_write_guard_active()
        ),
    );

    Ok(LeaveReport {
        was_active: true,
        previous_campaign_id: prev_cid,
        flushed_game_instance: flush.flushed_game_instance,
        flushed_decorations: flush.flushed_decorations,
    })
}

/// Returns `true` when co-op save isolation is active and the active campaign directory
/// contains `MasterSaveData.sav` (e.g. a cloned solo slot or unpacked host bootstrap bundle).
pub fn active_coop_has_master_save() -> bool {
    if !is_coop_save_active() {
        return false;
    }
    let rel = state_lock()
        .lock()
        .ok()
        .and_then(|st| st.rel_prefix.clone());
    let Some(rel_prefix) = rel else {
        return false;
    };
    resolve_save_games_dir()
        .join(rel_prefix)
        .join("MasterSaveData.sav")
        .is_file()
}

/// Build a structured status snapshot for JSON-RPC & UI diagnostics.
pub fn status_snapshot() -> SaveIsolationStatus {
    let save_dir = resolve_save_games_dir();
    let coop_dir = coop_root_dir(&save_dir);
    let active = is_coop_save_active();
    let (mode, cid, prefix, host_id) = state_lock()
        .lock()
        .ok()
        .map(|st| {
            if active {
                (
                    st.mode.unwrap_or(CoopSaveMode::Host),
                    st.campaign_id.clone(),
                    st.rel_prefix.clone(),
                    st.host_steam_id,
                )
            } else {
                (CoopSaveMode::Solo, None, None, None)
            }
        })
        .unwrap_or((CoopSaveMode::Solo, None, None, None));

    let slot_count = list_slots_in(&save_dir).map(|v| v.len()).unwrap_or(0);

    SaveIsolationStatus {
        coop_save_active: active,
        mode,
        active_campaign_id: cid,
        active_rel_prefix: prefix,
        host_steam_id: host_id,
        save_games_dir: save_dir.to_string_lossy().into_owned(),
        coop_root_dir: coop_dir.to_string_lossy().into_owned(),
        path_guard_hook_installed: is_save_path_guard_installed(),
        path_guard_rva: save_path_guard_rva().map(|r| format!("0x{r:x}")),
        slot_count,
        pe_rewrites: PE_REWRITES.load(Ordering::Relaxed),
        pe_rejects: PE_REJECTS.load(Ordering::Relaxed),
        path_guard_redirects: PATH_GUARD_REDIRECTS.load(Ordering::Relaxed),
        path_guard_pass_isolated: PATH_GUARD_PASS_ISOLATED.load(Ordering::Relaxed),
        path_guard_rejects: PATH_GUARD_REJECTS.load(Ordering::Relaxed),
        option_mirrors: OPTION_MIRRORS.load(Ordering::Relaxed),
        bundles_packed: BUNDLES_PACKED.load(Ordering::Relaxed),
        bundles_unpacked: BUNDLES_UNPACKED.load(Ordering::Relaxed),
        flushes_completed: FLUSHES_COMPLETED.load(Ordering::Relaxed),
    }
}

/// Compact JSON representation of save-isolation state for JSON-RPC diagnostics.
pub fn status_json() -> String {
    serde_json::to_string(&status_snapshot()).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::should_block_solo_write;

    #[test]
    fn solo_write_guard_blocks_only_mutating_calls_after_leaving_coop() {
        assert!(should_block_solo_write(true, false, "SaveGameToSlot"));
        assert!(should_block_solo_write(true, false, "AsyncSaveGameToSlot"));
        assert!(should_block_solo_write(true, false, "DeleteGameInSlot"));

        assert!(!should_block_solo_write(true, false, "LoadGameFromSlot"));
        assert!(!should_block_solo_write(true, false, "AsyncLoadGameFromSlot"));
        assert!(!should_block_solo_write(true, false, "DoesSaveGameExist"));

        assert!(!should_block_solo_write(false, false, "SaveGameToSlot"));
        assert!(!should_block_solo_write(true, true, "SaveGameToSlot"));
    }
}
