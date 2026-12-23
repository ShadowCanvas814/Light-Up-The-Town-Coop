//! AOB scanner, wildcard parsing, RIP-relative resolution, and read-only real Shipping PE tests.

use lutt_ue5::aob::{parse_pattern, scan_pe_bytes, scan_specs_in_text};
use lutt_ue5::aob_table::{AobSpec, ResolveMode, SymbolSlot, VERIFIED_AOBS};
use std::path::Path;

#[test]
fn test_parse_pattern_valid_and_invalid() {
    let p = parse_pattern("48 8B ?? ? 0D 00").expect("valid pattern");
    assert_eq!(p, vec![Some(0x48), Some(0x8B), None, None, Some(0x0D), Some(0x00)]);
    assert!(parse_pattern("").is_err());
    assert!(parse_pattern("ZZ").is_err());
}

#[test]
fn test_synthetic_aob_unique_duplicate_and_rip_extraction() {
    // Layout in synthetic .text starting at RVA 0x1000:
    // +0x10: 48 8B 0D [disp32 = +0x0000_2000]  (rip_off=0, disp_off=3, len=7 -> next=0x1017, target=0x3017)
    // +0x40: 90 90 48 89 5C 24 08              (unique direct match at 0x1042, delta -2 -> 0x1040)
    // +0x80 & +0xA0: CC 41 56 48 83 EC 20      (duplicate -> must be treated as miss + fallback!)
    let mut text = vec![0x90u8; 0x200];
    text[0x10..0x13].copy_from_slice(&[0x48, 0x8B, 0x0D]);
    text[0x13..0x17].copy_from_slice(&(0x2000i32).to_le_bytes());

    text[0x42..0x47].copy_from_slice(&[0x48, 0x89, 0x5C, 0x24, 0x08]);

    let dup = [0xCC, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x20];
    text[0x80..0x87].copy_from_slice(&dup);
    text[0xA0..0xA7].copy_from_slice(&dup);

    let specs = [
        AobSpec {
            slot: SymbolSlot::GEngine,
            name: "SynthGEngine",
            expected_rva: 0x3017,
            mode: ResolveMode::RipRelative { rip_off: 0, disp_off: 3, insn_len: 7 },
            pattern: "48 8B 0D ?? ?? ?? ??",
        },
        AobSpec {
            slot: SymbolSlot::ProcessEvent,
            name: "SynthProcessEvent",
            expected_rva: 0x1040,
            mode: ResolveMode::Direct(-2),
            pattern: "48 89 5C 24 08",
        },
        AobSpec {
            slot: SymbolSlot::GWorld,
            name: "SynthDuplicate",
            expected_rva: 0x9999,
            mode: ResolveMode::Direct(0),
            pattern: "CC 41 56 48 83 EC 20",
        },
        AobSpec {
            slot: SymbolSlot::GMalloc,
            name: "SynthMissing",
            expected_rva: 0x7777,
            mode: ResolveMode::Direct(0),
            pattern: "DE AD BE EF CA FE",
        },
    ];

    let base = 0x1_4000_0000usize;
    let (g, report) = scan_specs_in_text(base, 0x10_0000, 0x1000, &text, &specs).unwrap();
    assert_eq!(report.total, 4);
    assert_eq!(report.hits, 2);
    assert_eq!(report.misses, vec!["SynthDuplicate", "SynthMissing"]);
    assert_eq!(g.gengine, base + 0x3017);
    assert_eq!(g.process_event, base + 0x1040);
    // Misses fail closed: resolved_rva == 0, va == 0, globals slot == 0 (no expected_rva fallback).
    assert_eq!(g.gworld, 0);
    assert_eq!(g.gmalloc, 0);
    assert!(report.entries[0].exact_rva_match);
    assert!(report.entries[1].exact_rva_match);
    assert!(!report.entries[2].matched_aob);
    assert_eq!(report.entries[2].resolved_rva, 0);
    assert_eq!(report.entries[2].va, 0);
    assert!(!report.entries[3].matched_aob);
    assert_eq!(report.entries[3].resolved_rva, 0);
    assert_eq!(report.entries[3].va, 0);
}

#[test]
fn test_all_38_aobs_unique_exact_against_real_shipping_exe() {
    assert_eq!(VERIFIED_AOBS.len(), 38, "expected 38 verified AOB specs (01 + 04)");

    let steam_exe = Path::new(
        r"C:\Program Files (x86)\Steam\steamapps\common\Light Up The Town\LightUpTheTown\Binaries\Win64\LightUpTheTown-Win64-Shipping.exe",
    );
    if !steam_exe.exists() {
        eprintln!("Skipping real PE scan (Steam exe not found at {})", steam_exe.display());
        return;
    }

    let bytes = std::fs::read(steam_exe).expect("read-only open of Shipping EXE");
    let t0 = std::time::Instant::now();
    let (globals, report) = scan_pe_bytes(&bytes).expect("scan_pe_bytes failed");
    let elapsed = t0.elapsed();

    eprintln!(
        "Scanned {} bytes in {:?}: {}/{} hits, misses={:?}, vtable_match={:?}",
        bytes.len(),
        elapsed,
        report.hits,
        report.total,
        report.misses,
        report.process_event_vtable_match
    );

    for entry in &report.entries {
        assert!(
            entry.matched_aob,
            "AOB MISS for {} (expected RVA {:#x})",
            entry.name, entry.expected_rva
        );
        assert!(
            entry.exact_rva_match,
            "RVA MISMATCH for {}: expected {:#x}, resolved {:#x}",
            entry.name, entry.expected_rva, entry.resolved_rva
        );
    }

    assert_eq!(report.hits, 38);
    assert!(report.misses.is_empty());
    assert_eq!(globals.gworld, globals.gworld_alt, "GWorld and GWorld_Alt must match");
    assert_eq!(
        report.process_event_vtable_match,
        Some(true),
        "UObject vtable slot 0x4D (+0x268) must match UObject::ProcessEvent"
    );
}
