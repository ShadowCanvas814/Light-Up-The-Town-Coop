//! Build script for `LUTT-Coop-Setup.exe`:
//! 1. Embeds the Win32 `asInvoker` + CommonControls v6 manifest.
//! 2. Embeds release `winhttp.dll` into `OUT_DIR/embedded_winhttp.dll` with PE
//!    validation and compile-time SHA-256/size/realness metadata.

#[path = "src/sha256.rs"]
mod sha256;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const MIN_REAL_DLL_SIZE: usize = 65_536;
const PLACEHOLDER_BYTES: &[u8] = b"LUTT_COOP_PLACEHOLDER_DLL_NOT_FOR_INSTALL";

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    embed_win32_manifest(&manifest_dir);
    embed_winhttp_dll(&manifest_dir, &out_dir);
}

fn embed_win32_manifest(manifest_dir: &Path) {
    let manifest_path = manifest_dir.join("res").join("LUTT-Coop-Setup.manifest");
    assert!(
        manifest_path.is_file(),
        "Win32 manifest missing at {}",
        manifest_path.display()
    );
    let abs_manifest = fs::canonicalize(&manifest_path).unwrap_or(manifest_path);
    // Strip verbatim \\?\ prefix if canonicalize added it so link.exe parses cleanly.
    let manifest_str = abs_manifest.to_string_lossy();
    let clean_manifest = manifest_str.strip_prefix(r"\\?\").unwrap_or(&manifest_str);

    println!("cargo:rerun-if-changed={clean_manifest}");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=LUTT-Coop-Setup=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=LUTT-Coop-Setup=/MANIFESTUAC:NO");
        println!("cargo:rustc-link-arg-bin=LUTT-Coop-Setup=/MANIFESTINPUT:{clean_manifest}");
    }
}

fn embed_winhttp_dll(manifest_dir: &Path, out_dir: &Path) {
    println!("cargo:rerun-if-env-changed=LUTT_EMBED_DLL_PATH");
    println!("cargo:rerun-if-env-changed=LUTT_REQUIRE_REAL_DLL");

    let require_real = env::var("LUTT_REQUIRE_REAL_DLL").ok().as_deref() == Some("1");
    let src_path = match env::var("LUTT_EMBED_DLL_PATH") {
        Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
        _ => manifest_dir
            .parent()
            .and_then(Path::parent)
            .expect("workspace root")
            .join("target")
            .join("release")
            .join("winhttp.dll"),
    };

    if src_path.exists() {
        println!("cargo:rerun-if-changed={}", src_path.display());
    }

    let out_dll = out_dir.join("embedded_winhttp.dll");

    let (bytes, is_real) = match fs::read(&src_path) {
        Ok(data) if is_valid_pe_dll(&data) => (data, true),
        Ok(data) => {
            if require_real {
                panic!(
                    "LUTT_REQUIRE_REAL_DLL=1 but {} is not a valid PE DLL (size={}, starts_mz={})",
                    src_path.display(),
                    data.len(),
                    data.starts_with(b"MZ")
                );
            }
            println!(
                "cargo:warning=Embedded DLL at {} failed PE validation (size={}); using placeholder",
                src_path.display(),
                data.len()
            );
            (PLACEHOLDER_BYTES.to_vec(), false)
        }
        Err(err) => {
            if require_real {
                panic!(
                    "LUTT_REQUIRE_REAL_DLL=1 but could not read {}: {err}",
                    src_path.display()
                );
            }
            println!(
                "cargo:warning=Real winhttp.dll not found at {} ({err}); using placeholder (refused at runtime)",
                src_path.display()
            );
            (PLACEHOLDER_BYTES.to_vec(), false)
        }
    };

    let digest = sha256::sha256_bytes(&bytes);
    let sha_hex = sha256::to_hex_lower(&digest);

    // Avoid rewriting identical bytes to preserve incremental compilation timestamps.
    let should_write = match fs::read(&out_dll) {
        Ok(existing) => existing != bytes,
        Err(_) => true,
    };
    if should_write {
        fs::write(&out_dll, &bytes).expect("write OUT_DIR/embedded_winhttp.dll");
    }

    println!("cargo:rustc-env=LUTT_EMBED_DLL_SHA256={sha_hex}");
    println!("cargo:rustc-env=LUTT_EMBED_DLL_SIZE={}", bytes.len());
    println!(
        "cargo:rustc-env=LUTT_EMBED_DLL_IS_REAL={}",
        if is_real { "1" } else { "0" }
    );
}

fn is_valid_pe_dll(data: &[u8]) -> bool {
    if data.len() < MIN_REAL_DLL_SIZE || !data.starts_with(b"MZ") {
        return false;
    }
    let pe_off = u32::from_le_bytes([data[0x3c], data[0x3d], data[0x3e], data[0x3f]]) as usize;
    pe_off + 4 <= data.len() && &data[pe_off..pe_off + 4] == b"PE\0\0"
}
