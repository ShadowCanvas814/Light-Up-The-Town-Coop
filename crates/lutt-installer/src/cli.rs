//! Headless CLI parser and execution (`--status`, `--install`, `--uninstall`,
//! `--version`, `--help`). Never creates windows, message boxes, or steals focus.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::installer::{
    self, InstallRequest, InstallStatus, LiveProcessProbe, ModInstallState, ProcessProbe,
    EMBEDDED_DLL_IS_REAL, EMBEDDED_DLL_SHA256, EMBEDDED_WINHTTP_DLL, MOD_VERSION,
};
use crate::safety;
use crate::steam::{self, EXPECTED_STOCK_EXE_SHA256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Status {
        path: Option<PathBuf>,
        json: bool,
    },
    Install {
        path: Option<PathBuf>,
        silent: bool,
        disable_legacy: bool,
        save_dir: Option<PathBuf>,
        backup_dir: Option<PathBuf>,
        force: bool,
    },
    Uninstall {
        path: Option<PathBuf>,
        silent: bool,
    },
    Version,
    Help,
}

pub fn parse_args<I>(iter: I) -> Result<Command, String>
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<String> = iter
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();

    let mut action: Option<&'static str> = None;
    let mut path: Option<PathBuf> = None;
    let mut save_dir: Option<PathBuf> = None;
    let mut backup_dir: Option<PathBuf> = None;
    let mut json = false;
    let mut silent = false;
    let mut disable_legacy = false;
    let mut force = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline_val) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (arg.as_str(), None),
        };

        let mut take_val = |flag_name: &str| -> Result<String, String> {
            if let Some(v) = inline_val {
                if v.is_empty() {
                    return Err(format!("missing value for {flag_name}"));
                }
                return Ok(v.to_string());
            }
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag_name}"))
        };

        let mut set_action = |next: &'static str| -> Result<(), String> {
            if let Some(prev) = action {
                if prev != next {
                    return Err(format!("conflicting commands: --{prev} and --{next}"));
                }
            }
            action = Some(next);
            Ok(())
        };

        match flag {
            "--help" | "-h" => return Ok(Command::Help),
            "--version" | "-V" => return Ok(Command::Version),
            "--status" => set_action("status")?,
            "--install" => set_action("install")?,
            "--uninstall" => set_action("uninstall")?,
            "--json" => json = true,
            "--silent" => silent = true,
            "--disable-legacy" => disable_legacy = true,
            "--force" => force = true,
            "--path" => path = Some(PathBuf::from(take_val("--path")?)),
            "--save-dir" => save_dir = Some(PathBuf::from(take_val("--save-dir")?)),
            "--backup-dir" => backup_dir = Some(PathBuf::from(take_val("--backup-dir")?)),
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    match action {
        Some("status") => Ok(Command::Status { path, json }),
        Some("install") => Ok(Command::Install {
            path,
            silent,
            disable_legacy,
            save_dir,
            backup_dir,
            force,
        }),
        Some("uninstall") => Ok(Command::Uninstall { path, silent }),
        _ => Err("expected one of --status, --install, --uninstall, --version, or --help".into()),
    }
}

pub fn help_text() -> String {
    format!(
        "LUTT-Coop-Setup v{MOD_VERSION} — Light Up The Town Co-op Mod Installer\n\
         \n\
         USAGE:\n\
           LUTT-Coop-Setup.exe                           Launch cozy Win32 GUI\n\
           LUTT-Coop-Setup.exe --status [OPTIONS]\n\
           LUTT-Coop-Setup.exe --install [OPTIONS]\n\
           LUTT-Coop-Setup.exe --uninstall [OPTIONS]\n\
           LUTT-Coop-Setup.exe --version | --help\n\
         \n\
         OPTIONS:\n\
           --path <DIR>         Override Steam auto-discovery with game directory\n\
           --json               Output machine-readable JSON (with --status)\n\
           --silent             Suppress informational stdout messages\n\
           --disable-legacy     Safely move legacy UE4SS mod / loader files to _disabled_mods/\n\
           --save-dir <DIR>     Override solo save directory for automatic .zip backup\n\
           --backup-dir <DIR>   Override solo save backup output directory\n\
           --force              Allow installing onto an untested game EXE version\n\
         \n\
         EXIT CODES:\n\
           0 = Success | 1 = Error | 2 = Bad args | 3 = Game running | 4 = Untested EXE\n"
    )
}

pub fn run_cli<I>(args: I) -> i32
where
    I: IntoIterator<Item = OsString>,
{
    let cmd = match parse_args(args) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("error: {msg}\nRun with --help for usage.");
            return 2;
        }
    };
    let probe = LiveProcessProbe;
    execute_command(cmd, &probe)
}

pub fn execute_command(cmd: Command, probe: &dyn ProcessProbe) -> i32 {
    match cmd {
        Command::Help => {
            print!("{}", help_text());
            0
        }
        Command::Version => {
            println!(
                "LUTT-Coop-Setup {MOD_VERSION} (embedded winhttp.dll: real={}, size={}, sha256={})",
                EMBEDDED_DLL_IS_REAL,
                EMBEDDED_WINHTTP_DLL.len(),
                EMBEDDED_DLL_SHA256
            );
            0
        }
        Command::Status { path, json } => {
            let save_dir = safety::default_save_dir();
            let backup_dir = safety::default_backup_dir();
            match installer::inspect_status(path.as_deref(), save_dir, backup_dir, probe) {
                Ok(status) => {
                    if json {
                        println!("{}", format_status_json(&status));
                    } else {
                        print!("{}", format_status_human(&status));
                    }
                    0
                }
                Err(err) => {
                    if json {
                        println!(
                            "{{\"error\":{},\"exit_code\":{}}}",
                            json_str(&err.to_string()),
                            err.exit_code()
                        );
                    } else {
                        eprintln!("error: {err}");
                    }
                    err.exit_code()
                }
            }
        }
        Command::Install {
            path,
            silent,
            disable_legacy,
            save_dir,
            backup_dir,
            force,
        } => {
            let game_dir = match resolve_target_game_dir(path) {
                Ok(dir) => dir,
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return 1;
                }
            };
            let req = InstallRequest {
                game_dir,
                save_dir: save_dir.unwrap_or_else(safety::default_save_dir),
                backup_dir: backup_dir.unwrap_or_else(safety::default_backup_dir),
                disable_legacy,
                force_unknown_exe: force,
            };
            match installer::install_mod(&req, probe) {
                Ok(res) => {
                    if !silent {
                        println!("Installed LUTT-Coop v{MOD_VERSION} -> {}", res.dll_path.display());
                        println!("  winhttp.dll SHA-256 : {} ({} bytes)", res.dll_sha256, res.dll_size);
                        if !res.exe_verified {
                            println!(
                                "  warning             : Untested game EXE ({}) installed with --force",
                                res.exe_sha256
                            );
                        }
                        if let Some(b) = res.save_backup {
                            println!(
                                "  solo save backup    : {} ({} file(s), {} bytes)",
                                b.zip_path.display(),
                                b.file_count,
                                b.total_bytes
                            );
                        }
                        if let Some(l) = res.legacy_moved {
                            println!(
                                "  legacy mods moved   : {} item(s) -> {}",
                                l.moved_rel_paths.len(),
                                l.archive_dir.display()
                            );
                        }
                    }
                    0
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    err.exit_code()
                }
            }
        }
        Command::Uninstall { path, silent } => {
            let game_dir = match resolve_target_game_dir(path) {
                Ok(dir) => dir,
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return 1;
                }
            };
            match installer::uninstall_mod(&game_dir, probe) {
                Ok(res) => {
                    if !silent {
                        if res.removed {
                            println!("Uninstalled LUTT-Coop (removed {})", res.dll_path.display());
                            println!("  Solo saves and co-op saves were left intact.");
                        } else {
                            println!("LUTT-Coop was not installed at {}", res.dll_path.display());
                        }
                    }
                    0
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    err.exit_code()
                }
            }
        }
    }
}

fn resolve_target_game_dir(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    let (_, disc) = steam::auto_discover_game();
    disc.map(|d| d.game_dir).ok_or_else(|| {
        "Could not auto-discover Light Up The Town via Steam. Pass --path \"<game_dir>\".".into()
    })
}

pub fn format_status_human(s: &InstallStatus) -> String {
    let mut out = String::new();
    out.push_str(&format!("LUTT-Coop-Setup v{MOD_VERSION}\n"));
    match &s.discovery {
        Some(d) => out.push_str(&format!("  Game Path    : {}\n", d.game_dir.display())),
        None => out.push_str("  Game Path    : Not found\n"),
    }
    let mod_status_str = match &s.mod_state {
        ModInstallState::GameNotFound => "Game Not Found".to_string(),
        ModInstallState::NotInstalled => format!("Not Installed (Bundled: v{MOD_VERSION})"),
        ModInstallState::InstalledCurrent { .. } => format!("Installed (v{MOD_VERSION} Up to Date)"),
        ModInstallState::UpdateAvailable { .. } => {
            format!("Update Available (differs from bundled v{MOD_VERSION})")
        }
    };
    out.push_str(&format!("  Mod Status   : {mod_status_str}\n"));
    if let Some(h) = &s.game_exe_sha256 {
        let tag = if s.game_exe_verified { "Verified Stock" } else { "UNTESTED PATCH" };
        out.push_str(&format!("  Game EXE     : {tag} ({h})\n"));
    }
    out.push_str(&format!("  Game Running : {}\n", if s.game_running { "Yes" } else { "No" }));
    out.push_str(&format!("  Steam Running: {}\n", if s.steam_running { "Yes" } else { "No" }));
    out.push_str(&format!(
        "  Bundled DLL  : real={}, {} bytes, sha256={}\n",
        s.bundled_is_real, s.bundled_size, s.bundled_sha256
    ));
    if s.legacy_mods.is_empty() {
        out.push_str("  Legacy Mods  : None detected\n");
    } else {
        out.push_str(&format!("  Legacy Mods  : {} detected\n", s.legacy_mods.len()));
        for item in &s.legacy_mods {
            out.push_str(&format!("    - {}\n", item.rel_path.display()));
        }
    }
    out
}

pub fn format_status_json(s: &InstallStatus) -> String {
    let installed_sha = match &s.mod_state {
        ModInstallState::InstalledCurrent { sha256 } => json_opt_str(Some(sha256.as_str())),
        ModInstallState::UpdateAvailable { installed_sha256 } => {
            json_opt_str(Some(installed_sha256.as_str()))
        }
        _ => "null".to_string(),
    };
    let game_path = s.discovery.as_ref().map(|d| d.game_dir.to_string_lossy().into_owned());
    let exe_path = s.discovery.as_ref().map(|d| d.exe_path.to_string_lossy().into_owned());
    let roots_json: Vec<String> = s
        .steam_roots
        .iter()
        .map(|p| json_str(&p.to_string_lossy()))
        .collect();
    let legacy_json: Vec<String> = s
        .legacy_mods
        .iter()
        .map(|m| json_str(&m.rel_path.to_string_lossy()))
        .collect();

    format!(
        "{{\
        \"installer_version\":{},\
        \"bundled_dll\":{{\"is_real\":{},\"size\":{},\"sha256\":{}}},\
        \"steam_running\":{},\
        \"game_running\":{},\
        \"steam_roots\":[{}],\
        \"game_path\":{},\
        \"game_exe_path\":{},\
        \"game_exe_sha256\":{},\
        \"game_exe_verified\":{},\
        \"expected_game_exe_sha256\":{},\
        \"mod_status\":{},\
        \"installed_dll_sha256\":{},\
        \"legacy_mods_detected\":[{}],\
        \"save_dir\":{},\
        \"backup_dir\":{}\
        }}",
        json_str(MOD_VERSION),
        s.bundled_is_real,
        s.bundled_size,
        json_str(&s.bundled_sha256),
        s.steam_running,
        s.game_running,
        roots_json.join(","),
        json_opt_str(game_path.as_deref()),
        json_opt_str(exe_path.as_deref()),
        json_opt_str(s.game_exe_sha256.as_deref()),
        s.game_exe_verified,
        json_str(EXPECTED_STOCK_EXE_SHA256),
        json_str(s.mod_state.as_json_str()),
        installed_sha,
        legacy_json.join(","),
        json_str(&s.save_dir.to_string_lossy()),
        json_str(&s.backup_dir.to_string_lossy()),
    )
}

fn json_opt_str(opt: Option<&str>) -> String {
    match opt {
        Some(s) => json_str(s),
        None => "null".to_string(),
    }
}

pub fn json_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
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
