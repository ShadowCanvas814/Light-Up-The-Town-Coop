//! Environment-gated Background Playtest support (`LUTT_BG_PLAYTEST=1`).
//!
//! Strictly inactive during normal gameplay. When `LUTT_BG_PLAYTEST=1`:
//! - Disables Windows EcoQoS / background timer coalescing (`ProcessPowerThrottling`)
//!   and sets `ES_CONTINUOUS | ES_SYSTEM_REQUIRED` so unfocused rendering/ticking stays
//!   alive at full cadence with ZERO foreground/focus stealing.
//! - Honors `LUTT_TEST_SAVE_ROOT` for isolated logs and mod state so real solo saves
//!   in `%LOCALAPPDATA%\LightUpTheTown\Saved\SaveGames\` are never touched.
//! - Exposes `LUTT_TEST_CONTROL_PORT` for the localhost-only JSON-RPC control socket.

use std::env;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::win32::{
    GetCurrentProcess, GetForegroundWindow, SetProcessInformation, SetThreadExecutionState,
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, PROCESS_INFORMATION_CLASS_POWER_THROTTLING,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
};

#[derive(Debug, Clone)]
pub struct BgPlaytestConfig {
    pub enabled: bool,
    pub test_save_root: Option<PathBuf>,
    pub control_port: Option<u16>,
    pub coop_mod_dir: PathBuf,
    pub initial_fg_hwnd: usize,
}

static BG_CONFIG: OnceLock<BgPlaytestConfig> = OnceLock::new();

fn parse_env_bool(key: &str) -> bool {
    match env::var(key) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

fn parse_env_nonempty_path(key: &str) -> Option<PathBuf> {
    env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn parse_env_port(key: &str) -> Option<u16> {
    env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
}

/// Resolve `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod` (or `<LUTT_TEST_SAVE_ROOT>\CoopMod`).
pub fn resolve_coop_mod_dir(test_save_root: Option<&PathBuf>) -> PathBuf {
    if let Some(root) = test_save_root {
        return root.join("CoopMod");
    }
    if let Ok(local_app) = env::var("LOCALAPPDATA") {
        if !local_app.trim().is_empty() {
            return PathBuf::from(local_app)
                .join("LightUpTheTown")
                .join("Saved")
                .join("CoopMod");
        }
    }
    env::temp_dir().join("LightUpTheTown_CoopMod")
}

/// Initialize and cache the background playtest configuration from process environment.
pub fn init_config() -> &'static BgPlaytestConfig {
    BG_CONFIG.get_or_init(|| {
        let enabled = parse_env_bool("LUTT_BG_PLAYTEST");
        let test_save_root = parse_env_nonempty_path("LUTT_TEST_SAVE_ROOT");
        let control_port = if enabled {
            parse_env_port("LUTT_TEST_CONTROL_PORT")
        } else {
            None
        };
        let coop_mod_dir = resolve_coop_mod_dir(test_save_root.as_ref());
        let initial_fg_hwnd = unsafe { GetForegroundWindow() as usize };

        BgPlaytestConfig {
            enabled,
            test_save_root,
            control_port,
            coop_mod_dir,
            initial_fg_hwnd,
        }
    })
}

pub fn config() -> &'static BgPlaytestConfig {
    init_config()
}

/// Apply OS-level unfocused keep-alive hints (NEVER steals window focus or Z-order).
/// Returns `(power_throttling_disabled, exec_state_ok)`.
pub fn apply_unfocused_keepalive() -> (bool, bool) {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    let pt_ok = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            PROCESS_INFORMATION_CLASS_POWER_THROTTLING,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            core::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        ) != 0
    };

    let prev = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
    let exec_ok = prev != 0;
    (pt_ok, exec_ok)
}

/// Read-only snapshot of the current desktop foreground HWND (never mutates focus).
pub fn observe_foreground_hwnd() -> usize {
    unsafe { GetForegroundWindow() as usize }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_coop_mod_dir_prefers_test_save_root() {
        let root = PathBuf::from(r"C:\Temp\lutt_isolated");
        assert_eq!(
            resolve_coop_mod_dir(Some(&root)),
            PathBuf::from(r"C:\Temp\lutt_isolated\CoopMod")
        );
    }

    #[test]
    fn resolve_coop_mod_dir_defaults_to_localappdata() {
        let dir = resolve_coop_mod_dir(None);
        let s = dir.to_string_lossy();
        assert!(
            s.ends_with(r"LightUpTheTown\Saved\CoopMod") || s.contains("LightUpTheTown"),
            "unexpected default coop_mod_dir: {s}"
        );
    }
}
