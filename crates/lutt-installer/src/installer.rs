//! Core installer orchestration: status inspection, pre-flight guards,
//! atomic `winhttp.dll` installation + post-write SHA-256 verification, and uninstall.

use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::safety::{
    self, LegacyModItem, LegacyMoveReport, SaveBackupReport,
};
use crate::sha256::{sha256_bytes, to_hex_lower};
use crate::steam::{
    self, SteamDiscovery, EXPECTED_STOCK_EXE_SHA256, PROXY_DLL_REL,
};
use crate::win32;

pub const MOD_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const EMBEDDED_WINHTTP_DLL: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_winhttp.dll"));
pub const EMBEDDED_DLL_SHA256: &str = env!("LUTT_EMBED_DLL_SHA256");
pub const EMBEDDED_DLL_IS_REAL: bool =
    matches!(env!("LUTT_EMBED_DLL_IS_REAL").as_bytes(), b"1");

const GAME_SHIPPING_EXE_NAME: &str = "LightUpTheTown-Win64-Shipping.exe";
const GAME_BOOTSTRAP_EXE_NAME: &str = "LightUpTheTown.exe";
const STEAM_EXE_NAME: &str = "steam.exe";

/// Abstraction over process detection so mock tests can simulate a running game cleanly.
pub trait ProcessProbe {
    fn is_game_running(&self) -> bool;
    fn is_steam_running(&self) -> bool;
}

pub struct LiveProcessProbe;

impl ProcessProbe for LiveProcessProbe {
    fn is_game_running(&self) -> bool {
        win32::is_process_running(GAME_SHIPPING_EXE_NAME)
            || win32::is_process_running(GAME_BOOTSTRAP_EXE_NAME)
    }

    fn is_steam_running(&self) -> bool {
        win32::is_process_running(STEAM_EXE_NAME)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModInstallState {
    GameNotFound,
    NotInstalled,
    InstalledCurrent { sha256: String },
    UpdateAvailable { installed_sha256: String },
}

impl ModInstallState {
    pub fn as_json_str(&self) -> &'static str {
        match self {
            Self::GameNotFound => "game_not_found",
            Self::NotInstalled => "not_installed",
            Self::InstalledCurrent { .. } => "installed",
            Self::UpdateAvailable { .. } => "update_available",
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstallStatus {
    pub steam_roots: Vec<PathBuf>,
    pub discovery: Option<SteamDiscovery>,
    pub game_exe_sha256: Option<String>,
    pub game_exe_verified: bool,
    pub mod_state: ModInstallState,
    pub legacy_mods: Vec<LegacyModItem>,
    pub game_running: bool,
    pub steam_running: bool,
    pub save_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub bundled_is_real: bool,
    pub bundled_sha256: String,
    pub bundled_size: usize,
}

#[derive(Debug, Clone)]
pub struct InstallRequest {
    pub game_dir: PathBuf,
    pub save_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub disable_legacy: bool,
    pub force_unknown_exe: bool,
}

#[derive(Debug, Clone)]
pub struct InstallResult {
    pub dll_path: PathBuf,
    pub dll_sha256: String,
    pub dll_size: usize,
    pub exe_verified: bool,
    pub exe_sha256: String,
    pub save_backup: Option<SaveBackupReport>,
    pub legacy_moved: Option<LegacyMoveReport>,
}

#[derive(Debug, Clone)]
pub struct UninstallResult {
    pub dll_path: PathBuf,
    pub removed: bool,
}

#[derive(Debug)]
pub enum InstallerError {
    GameNotFound(String),
    GameRunning,
    PlaceholderDll,
    UntestedGameExe { actual: String, expected: String },
    HashVerificationFailed { expected: String, actual: String },
    Io(String),
}

impl InstallerError {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::GameRunning => 3,
            Self::UntestedGameExe { .. } => 4,
            _ => 1,
        }
    }
}

impl fmt::Display for InstallerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GameNotFound(msg) => write!(f, "Game installation not found: {msg}"),
            Self::GameRunning => write!(
                f,
                "Light Up The Town is currently running. Please close the game before modifying mod files."
            ),
            Self::PlaceholderDll => write!(
                f,
                "This installer binary was built with a placeholder winhttp.dll (LUTT_EMBED_DLL_IS_REAL=0) and refuses to install. Rebuild with a release winhttp.dll."
            ),
            Self::UntestedGameExe { actual, expected } => write!(
                f,
                "Untested LightUpTheTown-Win64-Shipping.exe detected (SHA-256 {actual}, expected stock {expected}). Pass --force to install anyway (AOB scanners are patch-tolerant)."
            ),
            Self::HashVerificationFailed { expected, actual } => write!(
                f,
                "Post-write SHA-256 verification failed for winhttp.dll (expected {expected}, got {actual})"
            ),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

/// Inspect current installation status for either an explicit path or auto-discovered Steam game.
pub fn inspect_status(
    explicit_path: Option<&Path>,
    save_dir: PathBuf,
    backup_dir: PathBuf,
    probe: &dyn ProcessProbe,
) -> Result<InstallStatus, InstallerError> {
    inspect_status_with_payload(
        explicit_path,
        save_dir,
        backup_dir,
        probe,
        EMBEDDED_DLL_IS_REAL,
        EMBEDDED_DLL_SHA256,
        EMBEDDED_WINHTTP_DLL.len(),
    )
}

pub fn inspect_status_with_payload(
    explicit_path: Option<&Path>,
    save_dir: PathBuf,
    backup_dir: PathBuf,
    probe: &dyn ProcessProbe,
    bundled_is_real: bool,
    bundled_sha256: &str,
    bundled_size: usize,
) -> Result<InstallStatus, InstallerError> {
    let (steam_roots, discovery) = if let Some(path) = explicit_path {
        let resolved = steam::resolve_game_root(path).ok_or_else(|| {
            InstallerError::GameNotFound(format!(
                "'{}' does not contain {}",
                path.display(),
                steam::GAME_EXE_REL
            ))
        })?;
        (Vec::new(), Some(resolved))
    } else {
        steam::auto_discover_game()
    };

    let (game_exe_sha256, game_exe_verified, mod_state, legacy_mods) = match &discovery {
        None => (None, false, ModInstallState::GameNotFound, Vec::new()),
        Some(disc) => {
            let exe_hash = safety::sha256_file(&disc.exe_path)
                .map_err(|e| InstallerError::Io(format!("hash game exe: {e}")))?;
            let verified = exe_hash.eq_ignore_ascii_case(EXPECTED_STOCK_EXE_SHA256);

            let dll_path = disc.game_dir.join(PROXY_DLL_REL);
            let mod_state = if dll_path.is_file() {
                let installed_hash = safety::sha256_file(&dll_path)
                    .map_err(|e| InstallerError::Io(format!("hash installed winhttp.dll: {e}")))?;
                if installed_hash.eq_ignore_ascii_case(bundled_sha256) {
                    ModInstallState::InstalledCurrent {
                        sha256: installed_hash,
                    }
                } else {
                    ModInstallState::UpdateAvailable {
                        installed_sha256: installed_hash,
                    }
                }
            } else {
                ModInstallState::NotInstalled
            };

            let legacy = safety::detect_legacy_mods(&disc.game_dir);
            (Some(exe_hash), verified, mod_state, legacy)
        }
    };

    Ok(InstallStatus {
        steam_roots,
        discovery,
        game_exe_sha256,
        game_exe_verified,
        mod_state,
        legacy_mods,
        game_running: probe.is_game_running(),
        steam_running: probe.is_steam_running(),
        save_dir,
        backup_dir,
        bundled_is_real,
        bundled_sha256: bundled_sha256.to_string(),
        bundled_size,
    })
}

/// Perform safe pre-flight checks, solo-save zip backup, optional legacy move,
/// and atomic `winhttp.dll` installation using the embedded release DLL.
pub fn install_mod(
    req: &InstallRequest,
    probe: &dyn ProcessProbe,
) -> Result<InstallResult, InstallerError> {
    install_mod_with_payload(
        req,
        probe,
        EMBEDDED_WINHTTP_DLL,
        EMBEDDED_DLL_SHA256,
        EMBEDDED_DLL_IS_REAL,
    )
}

fn clear_readonly_if_exists(path: &Path) {
    if let Ok(md) = fs::metadata(path) {
        let mut perm = md.permissions();
        if perm.readonly() {
            perm.set_readonly(false);
            let _ = fs::set_permissions(path, perm);
        }
    }
}

pub fn install_mod_with_payload(
    req: &InstallRequest,
    probe: &dyn ProcessProbe,
    payload: &[u8],
    expected_dll_sha256: &str,
    payload_is_real: bool,
) -> Result<InstallResult, InstallerError> {
    if !payload_is_real || payload.len() < 65_536 || !payload.starts_with(b"MZ") {
        return Err(InstallerError::PlaceholderDll);
    }
    let payload_sha = to_hex_lower(&sha256_bytes(payload));
    if !payload_sha.eq_ignore_ascii_case(expected_dll_sha256) {
        return Err(InstallerError::HashVerificationFailed {
            expected: expected_dll_sha256.to_string(),
            actual: payload_sha,
        });
    }
    if probe.is_game_running() {
        return Err(InstallerError::GameRunning);
    }

    let disc = steam::resolve_game_root(&req.game_dir).ok_or_else(|| {
        InstallerError::GameNotFound(format!(
            "'{}' does not contain {}",
            req.game_dir.display(),
            steam::GAME_EXE_REL
        ))
    })?;

    let exe_sha256 = safety::sha256_file(&disc.exe_path)
        .map_err(|e| InstallerError::Io(format!("hash game exe: {e}")))?;
    let exe_verified = exe_sha256.eq_ignore_ascii_case(EXPECTED_STOCK_EXE_SHA256);
    if !exe_verified && !req.force_unknown_exe {
        return Err(InstallerError::UntestedGameExe {
            actual: exe_sha256,
            expected: EXPECTED_STOCK_EXE_SHA256.to_string(),
        });
    }

    let ts = win32::local_timestamp();
    let save_backup = safety::backup_solo_saves(&req.save_dir, &req.backup_dir, &ts)
        .map_err(|e| InstallerError::Io(format!("solo save backup failed: {e}")))?;

    let legacy_moved = if req.disable_legacy {
        safety::disable_legacy_mods(&disc.game_dir, &ts)
            .map_err(|e| InstallerError::Io(format!("disable legacy mods failed: {e}")))?
    } else {
        None
    };

    let dll_path = disc.game_dir.join(PROXY_DLL_REL);
    let dll_dir = dll_path
        .parent()
        .ok_or_else(|| InstallerError::Io("invalid target DLL directory".into()))?;
    let tmp_path = dll_dir.join(format!("winhttp.dll.tmp.{}", std::process::id()));

    clear_readonly_if_exists(&tmp_path);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(payload)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(InstallerError::Io(format!("write temp winhttp.dll: {err}")));
    }

    clear_readonly_if_exists(&dll_path);
    if let Err(err) = win32::atomic_replace_file(&tmp_path, &dll_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(InstallerError::Io(format!(
            "atomic MoveFileExW to {}: {err}",
            dll_path.display()
        )));
    }

    let post_sha256 = safety::sha256_file(&dll_path)
        .map_err(|e| InstallerError::Io(format!("post-write verify winhttp.dll: {e}")))?;
    if !post_sha256.eq_ignore_ascii_case(expected_dll_sha256) {
        return Err(InstallerError::HashVerificationFailed {
            expected: expected_dll_sha256.to_string(),
            actual: post_sha256,
        });
    }

    Ok(InstallResult {
        dll_path,
        dll_sha256: post_sha256,
        dll_size: payload.len(),
        exe_verified,
        exe_sha256,
        save_backup,
        legacy_moved,
    })
}

/// Remove `winhttp.dll` cleanly without touching solo saves, co-op saves, or backups.
pub fn uninstall_mod(
    game_dir: &Path,
    probe: &dyn ProcessProbe,
) -> Result<UninstallResult, InstallerError> {
    if probe.is_game_running() {
        return Err(InstallerError::GameRunning);
    }
    let disc = steam::resolve_game_root(game_dir).ok_or_else(|| {
        InstallerError::GameNotFound(format!(
            "'{}' does not contain {}",
            game_dir.display(),
            steam::GAME_EXE_REL
        ))
    })?;

    let dll_path = disc.game_dir.join(PROXY_DLL_REL);
    let removed = if dll_path.exists() {
        clear_readonly_if_exists(&dll_path);
        fs::remove_file(&dll_path)
            .map_err(|e| InstallerError::Io(format!("remove {}: {e}", dll_path.display())))?;
        true
    } else {
        false
    };

    Ok(UninstallResult { dll_path, removed })
}
