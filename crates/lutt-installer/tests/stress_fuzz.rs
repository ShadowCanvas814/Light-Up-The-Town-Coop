//! Scenario 6 offline stress & idempotency tests for `LUTT-Coop-Setup.exe`.
//!
//! SAFETY: Every test runs EXCLUSIVELY inside an isolated `std::env::temp_dir()` mock
//! directory with explicit `--path`, `--save-dir`, `--backup-dir`, and overridden
//! `LOCALAPPDATA` env var. Live Steam & real solo saves are NEVER touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const BIN_PATH: &str = env!("CARGO_BIN_EXE_LUTT-Coop-Setup");
const GAME_EXE_REL: &str = r"LightUpTheTown\Binaries\Win64\LightUpTheTown-Win64-Shipping.exe";
const PROXY_DLL_REL: &str = r"LightUpTheTown\Binaries\Win64\winhttp.dll";

static SEQ: AtomicU64 = AtomicU64::new(0);

struct MockEnv {
    root: PathBuf,
    game_dir: PathBuf,
    save_dir: PathBuf,
    backup_dir: PathBuf,
    local_appdata: PathBuf,
}

impl MockEnv {
    fn new(tag: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "lutt_setup_stress_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let game_dir = root.join("MockSteam").join("Light Up The Town");
        let save_dir = root.join("MockLocalAppData").join("LightUpTheTown").join("Saved").join("SaveGames");
        let backup_dir = root.join("MockLocalAppData").join("LightUpTheTown").join("Saved").join("CoopMod").join("Backups");
        let local_appdata = root.join("MockLocalAppData");
        let exe_path = game_dir.join(GAME_EXE_REL);
        fs::create_dir_all(exe_path.parent().unwrap()).unwrap();
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(&exe_path, b"MOCK_GAME_EXE_FOR_IDEMPOTENCY_TESTS").unwrap();
        fs::write(save_dir.join("MasterSaveData.sav"), b"SOLO_MASTER_SAVE_EXACT").unwrap();
        fs::write(save_dir.join("user_0.sav"), b"SOLO_USER_0_SAVE_EXACT").unwrap();
        Self { root, game_dir, save_dir, backup_dir, local_appdata }
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(BIN_PATH);
        c.env("LOCALAPPDATA", &self.local_appdata);
        c
    }

    fn dll_path(&self) -> PathBuf {
        self.game_dir.join(PROXY_DLL_REL)
    }

    fn clear_readonly_recursive(dir: &Path) {
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if let Ok(md) = fs::metadata(&p) {
                    let mut perm = md.permissions();
                    if perm.readonly() {
                        perm.set_readonly(false);
                        let _ = fs::set_permissions(&p, perm);
                    }
                    if md.is_dir() {
                        Self::clear_readonly_recursive(&p);
                    }
                }
            }
        }
    }
}

impl Drop for MockEnv {
    fn drop(&mut self) {
        Self::clear_readonly_recursive(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn is_real_embedded_dll(env: &MockEnv) -> bool {
    let out = env
        .cmd()
        .args(["--status", "--path"])
        .arg(&env.game_dir)
        .arg("--json")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains("\"is_real\":true")
}

#[test]
fn setup_exe_5x_repeat_install_upgrade_3x_uninstall_idempotency() {
    let env = MockEnv::new("idempotency");
    if !is_real_embedded_dll(&env) {
        return; // placeholder dev build skips install execution by contract
    }

    // 1. 5x repeat --install --silent --force: byte-identical DLL, 0 stray .tmp, 5 distinct backup zips.
    let mut reference_dll: Option<Vec<u8>> = None;
    for iter in 0..5 {
        let out = env
            .cmd()
            .args(["--install", "--silent", "--force", "--path"])
            .arg(&env.game_dir)
            .arg("--save-dir")
            .arg(&env.save_dir)
            .arg("--backup-dir")
            .arg(&env.backup_dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "repeat install #{iter} failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty(), "silent mode emitted stdout");
        let bytes = fs::read(env.dll_path()).unwrap();
        assert!(bytes.len() >= 65_536 && bytes.starts_with(b"MZ"));
        if let Some(ref prev) = reference_dll {
            assert_eq!(&bytes, prev, "DLL differed on repeat install #{iter}");
        } else {
            reference_dll = Some(bytes);
        }
    }
    let zips: Vec<PathBuf> = fs::read_dir(&env.backup_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("zip"))
        .collect();
    assert_eq!(zips.len(), 5, "each repeat install must create a unique non-clobbering backup zip");
    for z in &zips {
        let data = fs::read(z).unwrap();
        assert!(data.starts_with(b"PK\x03\x04") && data.len() > 22);
        assert!(data.windows(22).any(|w| w == b"SOLO_MASTER_SAVE_EXACT"));
    }

    // 2. Upgrade from corrupted 0-byte and stale winhttp.dll -> update_available -> installed.
    for corrupt in [&b""[..], &b"MZ_STALE_OLDER_VERSION_BYTES"[..]] {
        fs::write(env.dll_path(), corrupt).unwrap();
        let st = env
            .cmd()
            .args(["--status", "--path"])
            .arg(&env.game_dir)
            .arg("--json")
            .output()
            .unwrap();
        let js = String::from_utf8_lossy(&st.stdout);
        assert!(js.contains("\"mod_status\":\"update_available\""), "status={js}");

        let up = env
            .cmd()
            .args(["--install", "--silent", "--force", "--path"])
            .arg(&env.game_dir)
            .arg("--save-dir")
            .arg(&env.save_dir)
            .arg("--backup-dir")
            .arg(&env.backup_dir)
            .output()
            .unwrap();
        assert!(up.status.success());
        assert_eq!(fs::read(env.dll_path()).unwrap(), *reference_dll.as_ref().unwrap());
    }

    // 3. 3x repeat --uninstall --silent must all succeed idempotently & preserve saves/backups.
    for iter in 0..3 {
        let un = env
            .cmd()
            .args(["--uninstall", "--silent", "--path"])
            .arg(&env.game_dir)
            .output()
            .unwrap();
        assert!(un.status.success(), "uninstall #{iter} failed");
        assert!(un.stdout.is_empty());
        assert!(!env.dll_path().exists());
    }

    // 4. Subpath resolution (Win64 dir & direct EXE path) + repeat --disable-legacy non-clobbering.
    let win64_dir = env.game_dir.join(r"LightUpTheTown\Binaries\Win64");
    for round in 0..2 {
        fs::write(win64_dir.join("dwmapi.dll"), format!("OLD_DWM_{round}")).unwrap();
        let target = if round == 0 {
            win64_dir.clone()
        } else {
            env.game_dir.join(GAME_EXE_REL)
        };
        let inst = env
            .cmd()
            .args(["--install", "--silent", "--force", "--disable-legacy", "--path"])
            .arg(&target)
            .arg("--save-dir")
            .arg(&env.save_dir)
            .arg("--backup-dir")
            .arg(&env.backup_dir)
            .output()
            .unwrap();
        assert!(inst.status.success());
        assert!(!win64_dir.join("dwmapi.dll").exists());
    }
    let disabled_count = fs::read_dir(env.game_dir.join("_disabled_mods")).unwrap().count();
    assert_eq!(disabled_count, 2, "repeat --disable-legacy must create distinct timestamped dirs");

    // Verify solo saves remain 100% byte-identical and 0 stray .tmp.* files exist.
    assert_eq!(fs::read(env.save_dir.join("MasterSaveData.sav")).unwrap(), b"SOLO_MASTER_SAVE_EXACT");
    assert_eq!(fs::read(env.save_dir.join("user_0.sav")).unwrap(), b"SOLO_USER_0_SAVE_EXACT");
    for entry in fs::read_dir(&win64_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp."), "stray temp file left: {name}");
    }
}

#[test]
fn setup_exe_cli_edge_cases_and_missing_save_dir() {
    let env = MockEnv::new("cli_edges");
    for bad_args in [
        vec!["--install", "--uninstall"],
        vec!["--status", "--install"],
        vec!["--path"],
        vec!["--path="],
        vec!["--save-dir"],
        vec!["--backup-dir="],
        vec!["--unknown-flag"],
    ] {
        let out = env.cmd().args(&bad_args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "expected rc=2 for {bad_args:?}");
    }

    if !is_real_embedded_dll(&env) {
        return;
    }
    // Nonexistent --save-dir must still install cleanly with 0 backup zips.
    let missing_saves = env.root.join("NoSavesYet");
    let out = env
        .cmd()
        .args(["--install", "--silent", "--force", "--path"])
        .arg(&env.game_dir)
        .arg("--save-dir")
        .arg(&missing_saves)
        .arg("--backup-dir")
        .arg(&env.backup_dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!env.backup_dir.exists());
}

#[test]
fn setup_exe_solo_backup_must_not_sweep_coop_saves_or_guest_cache() {
    let env = MockEnv::new("coop_bleed");
    if !is_real_embedded_dll(&env) {
        return;
    }
    // Seed SaveGames/Coop/<slot> & SaveGames/Coop/_guest_cache/ matching lutt-coop-dll layout.
    let coop_slot = env.save_dir.join("Coop").join("slot_winter");
    let guest_cache = env.save_dir.join("Coop").join("_guest_cache").join("76561198_slot_winter");
    fs::create_dir_all(&coop_slot).unwrap();
    fs::create_dir_all(&guest_cache).unwrap();
    fs::write(coop_slot.join("user_0.sav"), b"COOP_SLOT_SHOULD_NOT_BE_IN_SOLO_ZIP").unwrap();
    fs::write(guest_cache.join("user_0.sav"), b"GUEST_CACHE_SHOULD_NOT_BE_IN_SOLO_ZIP").unwrap();

    let out = env
        .cmd()
        .args(["--install", "--silent", "--force", "--path"])
        .arg(&env.game_dir)
        .arg("--save-dir")
        .arg(&env.save_dir)
        .arg("--backup-dir")
        .arg(&env.backup_dir)
        .output()
        .unwrap();
    assert!(out.status.success());

    let zip_path = fs::read_dir(&env.backup_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let zip_bytes = fs::read(&zip_path).unwrap();
    assert!(
        !zip_bytes.windows(35).any(|w| w == b"COOP_SLOT_SHOULD_NOT_BE_IN_SOLO_ZIP"),
        "solo_backup zip swept SaveGames/Coop/*.sav because safety.rs only skips 'CoopMod', not 'Coop'!"
    );
    assert!(
        !zip_bytes.windows(37).any(|w| w == b"GUEST_CACHE_SHOULD_NOT_BE_IN_SOLO_ZIP"),
        "solo_backup zip swept SaveGames/Coop/_guest_cache/*.sav!"
    );
}

#[test]
fn setup_exe_handles_readonly_winhttp_dll_on_upgrade_and_uninstall() {
    let env = MockEnv::new("readonly_dll");
    if !is_real_embedded_dll(&env) {
        return;
    }
    let inst1 = env
        .cmd()
        .args(["--install", "--silent", "--force", "--path"])
        .arg(&env.game_dir)
        .arg("--save-dir")
        .arg(&env.save_dir)
        .arg("--backup-dir")
        .arg(&env.backup_dir)
        .output()
        .unwrap();
    assert!(inst1.status.success());

    // Mark installed winhttp.dll read-only (common after manual extraction / AV / archive unpack).
    let mut perm = fs::metadata(env.dll_path()).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(env.dll_path(), perm).unwrap();

    let upgrade = env
        .cmd()
        .args(["--install", "--silent", "--force", "--path"])
        .arg(&env.game_dir)
        .arg("--save-dir")
        .arg(&env.save_dir)
        .arg("--backup-dir")
        .arg(&env.backup_dir)
        .output()
        .unwrap();
    assert!(
        upgrade.status.success(),
        "upgrade failed on read-only winhttp.dll: stderr={}",
        String::from_utf8_lossy(&upgrade.stderr)
    );

    let mut perm2 = fs::metadata(env.dll_path()).unwrap().permissions();
    perm2.set_readonly(true);
    fs::set_permissions(env.dll_path(), perm2).unwrap();

    let uninstall = env
        .cmd()
        .args(["--uninstall", "--silent", "--path"])
        .arg(&env.game_dir)
        .output()
        .unwrap();
    assert!(
        uninstall.status.success(),
        "uninstall failed on read-only winhttp.dll: stderr={}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
}
