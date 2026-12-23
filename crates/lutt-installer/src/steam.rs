//! Steam installation discovery via Windows Registry, `libraryfolders.vdf`,
//! and `appmanifest_3419910.acf`, plus forgiving manual path resolution.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::vdf::{parse_vdf, VdfValue};
use crate::win32::{self, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

pub const STEAM_APP_ID: &str = "3419910";
pub const STEAM_MANIFEST_FILE: &str = "appmanifest_3419910.acf";
pub const DEFAULT_INSTALL_DIR: &str = "Light Up The Town";
pub const GAME_EXE_REL: &str = r"LightUpTheTown\Binaries\Win64\LightUpTheTown-Win64-Shipping.exe";
pub const PROXY_DLL_REL: &str = r"LightUpTheTown\Binaries\Win64\winhttp.dll";
pub const EXPECTED_STOCK_EXE_SHA256: &str =
    "961dc5b66f0c727fc080dc4c24acbe4e25ea232e184aa45d4fd08f9e70a1029c";
pub const STEAM_LAUNCH_URI: &str = "steam://rungameid/3419910";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoverySource {
    SteamManifest,
    SteamCommonFallback,
    ExplicitPath,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamDiscovery {
    pub game_dir: PathBuf,
    pub exe_path: PathBuf,
    pub library_path: Option<PathBuf>,
    pub build_id: Option<String>,
    pub source: DiscoverySource,
}

/// Normalize slashes and strip redundant trailing separators.
pub fn normalize_win_path(raw: &str) -> PathBuf {
    let replaced = raw.trim().replace('/', "\\");
    let trimmed = if replaced.len() > 3 {
        replaced.trim_end_matches('\\')
    } else {
        replaced.as_str()
    };
    PathBuf::from(trimmed)
}

fn push_unique_path(list: &mut Vec<PathBuf>, seen: &mut HashSet<String>, path: PathBuf) {
    let key = path.to_string_lossy().to_ascii_lowercase();
    if !key.is_empty() && seen.insert(key) {
        list.push(path);
    }
}

/// Query standard Windows Registry locations for Steam installation roots.
pub fn read_steam_registry_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    if let Some(p) = win32::reg_query_string(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath") {
        push_unique_path(&mut roots, &mut seen, normalize_win_path(&p));
    }
    if let Some(p) = win32::reg_query_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\WOW6432Node\Valve\Steam",
        "InstallPath",
    ) {
        push_unique_path(&mut roots, &mut seen, normalize_win_path(&p));
    }
    if let Some(p) = win32::reg_query_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath") {
        push_unique_path(&mut roots, &mut seen, normalize_win_path(&p));
    }
    roots
}

/// Parse all library paths from a Steam `libraryfolders.vdf` file (modern and legacy formats).
pub fn parse_library_folders(vdf_text: &str) -> Vec<PathBuf> {
    let Ok(root) = parse_vdf(vdf_text) else {
        return Vec::new();
    };
    let Some(table) = root.get_ci("libraryfolders").and_then(VdfValue::as_map) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (key, val) in table {
        // Library entries are keyed by numeric strings ("0", "1", ...).
        if !key.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        match val {
            VdfValue::Str(path) => push_unique_path(&mut out, &mut seen, normalize_win_path(path)),
            VdfValue::Map(_) => {
                if let Some(path) = val.get_ci("path").and_then(VdfValue::as_str) {
                    push_unique_path(&mut out, &mut seen, normalize_win_path(path));
                }
            }
        }
    }
    out
}

/// Parse `(installdir, buildid)` from `appmanifest_3419910.acf`.
pub fn parse_app_manifest(acf_text: &str) -> Option<(String, Option<String>)> {
    let root = parse_vdf(acf_text).ok()?;
    let app = root.get_ci("AppState")?;
    if let Some(appid) = app.get_ci("appid").and_then(VdfValue::as_str) {
        if appid.trim() != STEAM_APP_ID {
            return None;
        }
    }
    let installdir = app.get_ci("installdir").and_then(VdfValue::as_str)?.trim().to_string();
    if installdir.is_empty() {
        return None;
    }
    let build_id = app
        .get_ci("buildid")
        .or_else(|| app.get_ci("TargetBuildID"))
        .and_then(VdfValue::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some((installdir, build_id))
}

/// Collect all candidate Steam library folders given one or more Steam root paths.
pub fn collect_steam_libraries(steam_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut libs = Vec::new();
    let mut seen = HashSet::new();
    for root in steam_roots {
        push_unique_path(&mut libs, &mut seen, root.clone());
        let vdf_path = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&vdf_path) {
            for lib in parse_library_folders(&text) {
                push_unique_path(&mut libs, &mut seen, lib);
            }
        }
    }
    libs
}

/// Pure, testable Steam discovery across an explicit list of Steam roots.
pub fn discover_game_in_steam_roots(steam_roots: &[PathBuf]) -> Option<SteamDiscovery> {
    let libs = collect_steam_libraries(steam_roots);

    // Pass 1: authoritative appmanifest_3419910.acf
    for lib in &libs {
        let acf_path = lib.join("steamapps").join(STEAM_MANIFEST_FILE);
        let Ok(acf_text) = fs::read_to_string(&acf_path) else {
            continue;
        };
        let Some((installdir, build_id)) = parse_app_manifest(&acf_text) else {
            continue;
        };
        let game_dir = lib.join("steamapps").join("common").join(&installdir);
        let exe_path = game_dir.join(GAME_EXE_REL);
        if exe_path.is_file() {
            return Some(SteamDiscovery {
                game_dir,
                exe_path,
                library_path: Some(lib.clone()),
                build_id,
                source: DiscoverySource::SteamManifest,
            });
        }
    }

    // Pass 2: fallback common/<DEFAULT_INSTALL_DIR>
    for lib in &libs {
        let game_dir = lib.join("steamapps").join("common").join(DEFAULT_INSTALL_DIR);
        let exe_path = game_dir.join(GAME_EXE_REL);
        if exe_path.is_file() {
            return Some(SteamDiscovery {
                game_dir,
                exe_path,
                library_path: Some(lib.clone()),
                build_id: None,
                source: DiscoverySource::SteamCommonFallback,
            });
        }
    }
    None
}

/// Auto-discover Light Up The Town from Windows Registry Steam paths.
pub fn auto_discover_game() -> (Vec<PathBuf>, Option<SteamDiscovery>) {
    let mut roots = read_steam_registry_roots();
    if roots.is_empty() {
        let fallback = PathBuf::from(r"C:\Program Files (x86)\Steam");
        if fallback.is_dir() {
            roots.push(fallback);
        }
    }
    let found = discover_game_in_steam_roots(&roots);
    (roots, found)
}

/// Accept a game root, subfolder (`LightUpTheTown`, `Binaries\Win64`), or EXE path
/// and resolve it to the canonical `<game_root>` directory containing `GAME_EXE_REL`.
pub fn resolve_game_root(user_path: &Path) -> Option<SteamDiscovery> {
    let start = if user_path.is_file() {
        user_path.parent()?
    } else {
        user_path
    };

    let mut cur = Some(start);
    for _ in 0..=4 {
        let candidate = cur?;
        let exe_path = candidate.join(GAME_EXE_REL);
        if exe_path.is_file() {
            return Some(SteamDiscovery {
                game_dir: candidate.to_path_buf(),
                exe_path,
                library_path: None,
                build_id: None,
                source: DiscoverySource::ExplicitPath,
            });
        }
        cur = candidate.parent();
    }
    None
}
