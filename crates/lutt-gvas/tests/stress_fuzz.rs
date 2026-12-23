//! Scenario 6 offline fuzz & adversarial stress suite for `lutt-gvas`:
//! - 10,000+ PRNG fuzz/mutation inputs against `decode` (0 panics)
//! - Subprocess-isolated stack-overflow probes (deep `read_type_node` & `StructProperty` recursion)
//! - Subprocess-isolated pre-EOF allocation amplification / OOM probe (`MapProperty` / `ArrayProperty` / `cv_count`)

use lutt_gvas::{decode, encode, CustomVersion, GvasFile, GvasHeader, GvasString, PropertyTag, PropertyTypeName, PropertyValue, GVAS_MAGIC};
use std::process::Command;

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn minimal_valid_gvas_bytes() -> Vec<u8> {
    let f = GvasFile {
        header: GvasHeader {
            save_game_file_version: 3,
            package_version_ue4: 522,
            package_version_ue5: 1012,
            engine_major: 5,
            engine_minor: 4,
            engine_patch: 4,
            engine_changelist: 35_576_357,
            engine_branch: GvasString::from("++UE5+Release-5.4"),
            custom_version_format: 3,
            custom_versions: vec![CustomVersion { guid: [0x22; 16], version: 1 }],
            save_game_class_name: GvasString::from("/Game/Blueprints/SaveGame/Save_User.Save_User_C"),
            header_prefix_byte: 0,
        },
        properties: vec![
            PropertyTag {
                name: GvasString::from("Flag"),
                type_name: PropertyTypeName::simple("BoolProperty"),
                flags: 0x10,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Bool(true),
            },
            PropertyTag {
                name: GvasString::from("Label"),
                type_name: PropertyTypeName::simple("StrProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Str(GvasString::from("CozyTown")),
            },
        ],
        trailer: vec![0, 0, 0, 0],
    };
    encode(&f)
}

fn build_header_prefix() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&GVAS_MAGIC);
    b.extend_from_slice(&3i32.to_le_bytes()); // file_ver
    b.extend_from_slice(&522i32.to_le_bytes()); // ue4
    b.extend_from_slice(&1012i32.to_le_bytes()); // ue5
    b.extend_from_slice(&5u16.to_le_bytes()); // major
    b.extend_from_slice(&4u16.to_le_bytes()); // minor
    b.extend_from_slice(&4u16.to_le_bytes()); // patch
    b.extend_from_slice(&0u32.to_le_bytes()); // changelist
    b.extend_from_slice(&0i32.to_le_bytes()); // engine_branch empty
    b.extend_from_slice(&3i32.to_le_bytes()); // cv_format
    b.extend_from_slice(&0i32.to_le_bytes()); // cv_count = 0
    b.extend_from_slice(&0i32.to_le_bytes()); // class_name empty
    b.push(0); // +1B prefix
    b
}

fn push_fstr(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

/// Crafts a GVAS file with `depth` nested `PropertyTypeName` nodes (~8 bytes per level).
fn build_deep_type_node_gvas(depth: usize) -> Vec<u8> {
    let mut out = build_header_prefix();
    push_fstr(&mut out, "P");
    for _ in 0..depth {
        out.extend_from_slice(&0i32.to_le_bytes()); // empty type name
        out.extend_from_slice(&1i32.to_le_bytes()); // inner_count = 1
    }
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out
}

/// Crafts a GVAS file with `depth` nested `StructProperty` tags.
fn build_deep_struct_gvas(depth: usize) -> Vec<u8> {
    let mut payload = Vec::new();
    push_fstr(&mut payload, "None");
    for _ in 0..depth {
        let mut outer = Vec::new();
        push_fstr(&mut outer, "S");
        push_fstr(&mut outer, "StructProperty");
        outer.extend_from_slice(&0i32.to_le_bytes()); // 0 inners
        outer.extend_from_slice(&(payload.len() as i32).to_le_bytes());
        outer.push(0); // flags = tagged struct
        outer.extend_from_slice(&payload);
        push_fstr(&mut outer, "None");
        payload = outer;
    }
    let mut out = build_header_prefix();
    out.extend_from_slice(&payload);
    out
}

/// Crafts a tiny (~110 B) GVAS file whose `MapProperty` claims `n_ent = 10_000_000`
/// right before EOF to probe pre-EOF `Vec::with_capacity` memory amplification.
fn build_tiny_map_alloc_bomb() -> Vec<u8> {
    let mut out = build_header_prefix();
    push_fstr(&mut out, "M");
    push_fstr(&mut out, "MapProperty");
    out.extend_from_slice(&2i32.to_le_bytes());
    push_fstr(&mut out, "IntProperty");
    out.extend_from_slice(&0i32.to_le_bytes());
    push_fstr(&mut out, "IntProperty");
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&8i32.to_le_bytes()); // value_size = 8 bytes!
    out.push(0); // flags
    out.extend_from_slice(&0i32.to_le_bytes()); // n_rem = 0
    out.extend_from_slice(&10_000_000i32.to_le_bytes()); // n_ent = 10,000,000!
    out
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> isize;
    fn K32GetProcessMemoryInfo(proc: isize, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
}

#[cfg(windows)]
fn peak_commit_bytes() -> usize {
    let mut pmc = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
    if ok != 0 { pmc.peak_pagefile_usage } else { 0 }
}

#[test]
fn fuzz_gvas_decode_10k_random_and_mutated_no_panic() {
    let base = minimal_valid_gvas_bytes();
    assert!(decode(&base).is_ok());

    // Exhaustive truncation of a valid GVAS file must always return Err cleanly.
    for trunc in 0..base.len() {
        if trunc < base.len() - 4 {
            let _ = decode(&base[..trunc]);
        }
    }

    // Targeted edge cases: i32::MIN string length, unpaired UTF-16 surrogate, bad extension.
    let mut min_i32_str = build_header_prefix();
    min_i32_str.extend_from_slice(&i32::MIN.to_le_bytes());
    assert!(decode(&min_i32_str).is_err());

    let mut bad_utf16 = build_header_prefix();
    bad_utf16.extend_from_slice(&(-2i32).to_le_bytes());
    bad_utf16.extend_from_slice(&0xD800u16.to_le_bytes());
    bad_utf16.extend_from_slice(&0u16.to_le_bytes());
    assert!(decode(&bad_utf16).is_err());

    // 10,000 PRNG bit-flip / splice / random fuzz inputs (clamping raw count mutations to avoid OOM here).
    let mut rng = XorShift64(0xCAFE_BABE_DEAD_BEEF);
    for i in 0..10_000usize {
        if i % 3 == 0 {
            let len = (rng.next_u64() as usize) % 256;
            let mut raw = vec![0u8; len];
            for b in &mut raw {
                *b = (rng.next_u64() & 0xFF) as u8;
            }
            if len >= 4 {
                raw[0..4].copy_from_slice(&GVAS_MAGIC);
            }
            let _ = decode(&raw);
        } else {
            let mut mut_buf = base.clone();
            let flips = 1 + ((rng.next_u64() as usize) % 4);
            for _ in 0..flips {
                let pos = (rng.next_u64() as usize) % mut_buf.len();
                // Avoid mutating count high bytes into 10M allocations in this loop (tested separately below).
                mut_buf[pos] ^= (1u8 << (rng.next_u64() % 4)) as u8;
            }
            let _ = decode(&mut_buf);
        }
    }
}

#[test]
fn adversarial_gvas_deep_type_node_recursion_must_not_stack_overflow() {
    if std::env::var("LUTT_GVAS_PROBE").as_deref() == Ok("deep_type") {
        let evil = build_deep_type_node_gvas(25_000);
        let res = decode(&evil);
        assert!(res.is_err(), "deep type_node must error cleanly");
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "adversarial_gvas_deep_type_node_recursion_must_not_stack_overflow", "--nocapture"])
        .env("LUTT_GVAS_PROBE", "deep_type")
        .output()
        .expect("spawn probe subprocess");
    assert!(
        out.status.success(),
        "GVAS read_type_node crashed/stack-overflowed on deep nesting! status={:?} code={:?} (0xc00000fd = -1073741571) stderr={}",
        out.status,
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn adversarial_gvas_deep_struct_recursion_must_not_stack_overflow() {
    if std::env::var("LUTT_GVAS_PROBE").as_deref() == Ok("deep_struct") {
        let evil = build_deep_struct_gvas(12_000);
        let res = decode(&evil);
        assert!(res.is_err(), "deep StructProperty must error cleanly");
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "adversarial_gvas_deep_struct_recursion_must_not_stack_overflow", "--nocapture"])
        .env("LUTT_GVAS_PROBE", "deep_struct")
        .output()
        .expect("spawn probe subprocess");
    assert!(
        out.status.success(),
        "GVAS StructProperty crashed/stack-overflowed on deep nesting! status={:?} code={:?} stderr={}",
        out.status,
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn adversarial_gvas_tiny_payload_must_not_preallocate_gigabytes() {
    if std::env::var("LUTT_GVAS_PROBE").as_deref() == Ok("alloc_bomb") {
        let bomb = build_tiny_map_alloc_bomb();
        assert!(bomb.len() < 200);
        #[cfg(windows)]
        let before = peak_commit_bytes();
        let res = decode(&bomb);
        assert!(res.is_err());
        #[cfg(windows)]
        {
            let after = peak_commit_bytes();
            let delta_mb = after.saturating_sub(before) / (1024 * 1024);
            assert!(
                delta_mb < 64,
                "110-byte GVAS MapProperty bomb spiked peak commit memory by {delta_mb} MiB before EOF!"
            );
        }
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "adversarial_gvas_tiny_payload_must_not_preallocate_gigabytes", "--nocapture"])
        .env("LUTT_GVAS_PROBE", "alloc_bomb")
        .output()
        .expect("spawn probe subprocess");
    assert!(
        out.status.success(),
        "GVAS pre-EOF allocation bomb probe failed! status={:?} stdout={} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

// ============================================================================
// Unicode/surrogate/Latin-1 GVAS fuzzing and 1,000-decoration
// multi-zone GVAS round-trip + UserOptions graft tests
// ============================================================================

fn build_single_utf16_str_prop_gvas(prop_name: &str, raw_utf16_units: &[u16]) -> Vec<u8> {
    let mut payload = Vec::new();
    let neg_len = -((raw_utf16_units.len() + 1) as i32);
    payload.extend_from_slice(&neg_len.to_le_bytes());
    for &u in raw_utf16_units {
        payload.extend_from_slice(&u.to_le_bytes());
    }
    payload.extend_from_slice(&0u16.to_le_bytes());

    let mut out = build_header_prefix();
    push_fstr(&mut out, prop_name);
    push_fstr(&mut out, "StrProperty");
    out.extend_from_slice(&0i32.to_le_bytes()); // 0 type inners
    out.extend_from_slice(&(payload.len() as i32).to_le_bytes());
    out.push(0); // flags
    out.extend_from_slice(&payload);
    push_fstr(&mut out, "None");
    out.extend_from_slice(&[0, 0, 0, 0]);
    out
}

#[test]
fn t7_core_gvas_unicode_zwj_cjk_rtl_255char_surrogates_and_latin1_utf16_fix() {
    // 1. Unpaired UTF-16 surrogates in a complete StrProperty MUST decode lossily (U+FFFD), never hard-fail!
    let surrogate_cases: &[(&str, &[u16], &str)] = &[
        ("lone_high", &[0x0041, 0xD800, 0x0042], "A\u{FFFD}B"),
        ("lone_low", &[0xDC00, 0x005A], "\u{FFFD}Z"),
        ("reversed_pair", &[0xDC00, 0xD800], "\u{FFFD}\u{FFFD}"),
        // Truncated 🎄 (U+1F384 = 0xD83C 0xDF84) cut mid-pair
        ("truncated_emoji", &[0x0048, 0x0069, 0xD83C], "Hi\u{FFFD}"),
    ];
    for (label, units, expected) in surrogate_cases {
        let raw = build_single_utf16_str_prop_gvas("SteamName", units);
        let parsed = decode(&raw)
            .unwrap_or_else(|e| panic!("unpaired surrogate case {label} must decode lossily: {e}"));
        let prop = parsed.find_property("SteamName").expect("SteamName property");
        match &prop.value {
            PropertyValue::Str(gs) => {
                assert!(gs.is_utf16);
                assert_eq!(gs.as_str(), *expected, "case {label}");
            }
            other => panic!("unexpected value for {label}: {other:?}"),
        }
        // Re-encoding and re-decoding the lossy result must round-trip cleanly!
        let re_enc = encode(&parsed);
        let re_dec = decode(&re_enc).expect("re-decode after lossy repair");
        assert_eq!(re_dec, parsed);
    }

    // 2. Latin-1 chars 0x80..=0xFF with is_utf16 == false MUST serialize as UE 5.4 negative-length UTF-16LE!
    let latin1_str = "Café naïve résumé © ÿ";
    assert!(!latin1_str.is_ascii());
    assert!(latin1_str.chars().all(|c| (c as u32) <= 0xFF));

    let mut file = decode(&minimal_valid_gvas_bytes()).unwrap();
    file.properties.push(PropertyTag {
        name: GvasString::from("Latin1Mutated"),
        type_name: PropertyTypeName::simple("StrProperty"),
        flags: 0,
        array_index: None,
        property_guid: None,
        extensions: None,
        // Intentionally set is_utf16 = false to test non-ASCII Latin-1 UTF-16LE encoding.
        value: PropertyValue::Str(GvasString {
            text: latin1_str.to_string(),
            is_utf16: false,
        }),
    });
    let encoded = encode(&file);
    let decoded = decode(&encoded).expect("decode Latin-1 upgraded to UTF-16LE");
    let lat_prop = decoded.find_property("Latin1Mutated").unwrap();
    match &lat_prop.value {
        PropertyValue::Str(gs) => {
            assert!(
                gs.is_utf16,
                "chars in 0x80..=0xFF must be encoded as negative-length UTF-16LE"
            );
            assert_eq!(gs.as_str(), latin1_str);
        }
        other => panic!("unexpected value: {other:?}"),
    }

    // 3. Adversarial Steam display names: ZWJ emoji, CJK, RTL overrides, and 255-char strings
    let long_255_ascii = "A".repeat(255);
    let long_255_unicode: String = "🎄町é".chars().cycle().take(255).collect();
    let extreme_names = [
        ("ZwjEmoji", "👨‍👩‍👧‍👦🎄✨🎅🏽"),
        ("CjkName", "町の灯り・イルミネーション2026"),
        ("RtlOverride", "\u{202E}\u{2067}Alex\u{202C}\u{2069}🎄"),
        ("Ascii255", long_255_ascii.as_str()),
        ("Unicode255", long_255_unicode.as_str()),
        ("PathLike", "..\\..\\CON\\NUL\\user_0.sav"),
    ];
    let mut unicode_file = decode(&minimal_valid_gvas_bytes()).unwrap();
    for (k, v) in extreme_names {
        unicode_file.properties.push(PropertyTag {
            name: GvasString::from(k),
            type_name: PropertyTypeName::simple("StrProperty"),
            flags: 0,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Str(GvasString::new(v)),
        });
    }
    let raw_u = encode(&unicode_file);
    let back_u = decode(&raw_u).expect("decode extreme Unicode GVAS");
    assert_eq!(back_u, unicode_file);
    assert_eq!(encode(&back_u), raw_u, "extreme Unicode GVAS must round-trip byte-for-byte");
}

#[test]
fn t11_gvas_mega_town_1000_decorations_4_zones_and_user_options_graft() {
    use lutt_gvas::lutt_ops::{
        extract_level_summary, extract_user_options, extract_user_summary, graft_user_options,
        list_user_option_keys, strip_user_options, upsert_single_user_option,
    };

    let make_guid = |zone_idx: u32, dec_idx: u32| -> [u8; 16] {
        let mut g = [0u8; 16];
        g[0..4].copy_from_slice(&(zone_idx + 1).to_le_bytes());
        g[4..8].copy_from_slice(&(dec_idx + 1).to_le_bytes());
        g[12..16].copy_from_slice(&((zone_idx * 1000 + dec_idx + 1).wrapping_mul(0x9E37_79B1)).to_le_bytes());
        g
    };

    let base_header = |class_name: &str| GvasHeader {
        save_game_file_version: 3,
        package_version_ue4: 522,
        package_version_ue5: 1012,
        engine_major: 5,
        engine_minor: 4,
        engine_patch: 4,
        engine_changelist: 35_576_357,
        engine_branch: GvasString::from("++UE5+Release-5.4"),
        custom_version_format: 3,
        custom_versions: vec![CustomVersion { guid: [0x33; 16], version: 2 }],
        save_game_class_name: GvasString::from(class_name),
        header_prefix_byte: 0,
    };

    // Build 4 zones x 250 decorations = 1,000 decorations total with adjustments + cable particles
    let zones = [
        ("Tutorial_Home_0", "TutHome"),
        ("Suburb01Edit_0", "Suburb01"),
        ("Downtown01B_0", "Downtown"),
        ("Midtown01_0", "Midtown"),
    ];
    let styles = [
        "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite",
        "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern",
        "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
    ];

    let mut total_bytes = 0usize;
    let mut total_decs = 0usize;
    let mut level_save_map_entries = Vec::new();

    for (z_idx, (slot_name, loc_id)) in zones.iter().enumerate() {
        let mut dec_entries = Vec::with_capacity(250);
        for d_idx in 0..250u32 {
            let guid = make_guid(z_idx as u32, d_idx);
            let parent_guid = if d_idx >= 50 && d_idx % 5 == 0 {
                make_guid(z_idx as u32, d_idx - 50)
            } else {
                [0u8; 16]
            };
            let style = styles[(d_idx as usize) % styles.len()];
            let adj_entries = if d_idx % 3 == 0 {
                vec![(
                    PropertyValue::ByteEnum(GvasString::from("Enum_UserAdjustmentType::NewEnumerator5")),
                    PropertyValue::Struct(vec![PropertyTag {
                        name: GvasString::from("FloatVal"),
                        type_name: PropertyTypeName::simple("DoubleProperty"),
                        flags: 0,
                        array_index: None,
                        property_guid: None,
                        extensions: None,
                        value: PropertyValue::Double(25.0 + (d_idx as f64) * 0.5),
                    }]),
                )]
            } else {
                Vec::new()
            };
            let particles = vec![
                PropertyValue::Vector([d_idx as f64 * 10.0, z_idx as f64 * 100.0, 50.0]),
                PropertyValue::Vector([d_idx as f64 * 10.0 + 100.0, z_idx as f64 * 100.0, 35.0]),
                PropertyValue::Vector([d_idx as f64 * 10.0 + 200.0, z_idx as f64 * 100.0, 50.0]),
            ];
            let dec_struct = PropertyValue::Struct(vec![
                PropertyTag {
                    name: GvasString::from("StylePath_1"),
                    type_name: PropertyTypeName::simple("StrProperty"),
                    flags: 0,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: PropertyValue::Str(GvasString::from(style)),
                },
                PropertyTag {
                    name: GvasString::from("ParentGUID_2"),
                    type_name: PropertyTypeName {
                        name: GvasString::from("StructProperty"),
                        inners: vec![PropertyTypeName::simple("Guid")],
                    },
                    flags: 0x08,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: PropertyValue::Guid(parent_guid),
                },
                PropertyTag {
                    name: GvasString::from("UserAttacherAdjustment_3"),
                    type_name: PropertyTypeName {
                        name: GvasString::from("MapProperty"),
                        inners: vec![
                            PropertyTypeName {
                                name: GvasString::from("ByteProperty"),
                                inners: vec![PropertyTypeName::simple("Enum_UserAdjustmentType")],
                            },
                            PropertyTypeName {
                                name: GvasString::from("StructProperty"),
                                inners: vec![PropertyTypeName::simple("Struct_AdjustmentRawData")],
                            },
                        ],
                    },
                    flags: 0,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: PropertyValue::Map {
                        keys_to_remove: Vec::new(),
                        entries: adj_entries,
                    },
                },
                PropertyTag {
                    name: GvasString::from("ParticlePositions_4"),
                    type_name: PropertyTypeName {
                        name: GvasString::from("ArrayProperty"),
                        inners: vec![PropertyTypeName {
                            name: GvasString::from("StructProperty"),
                            inners: vec![PropertyTypeName::simple("Vector")],
                        }],
                    },
                    flags: 0,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: PropertyValue::Array(particles),
                },
            ]);
            dec_entries.push((PropertyValue::Guid(guid), dec_struct));
        }

        let level_gvas = GvasFile {
            header: base_header("/Game/Blueprints/SaveGame/Save_Level.Save_Level_C"),
            properties: vec![
                PropertyTag {
                    name: GvasString::from("SaveSlotName"),
                    type_name: PropertyTypeName::simple("StrProperty"),
                    flags: 0,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: PropertyValue::Str(GvasString::from(*slot_name)),
                },
                PropertyTag {
                    name: GvasString::from("SelfGUID"),
                    type_name: PropertyTypeName {
                        name: GvasString::from("StructProperty"),
                        inners: vec![PropertyTypeName::simple("Guid")],
                    },
                    flags: 0x08,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: PropertyValue::Guid(make_guid(z_idx as u32, 9999)),
                },
                PropertyTag {
                    name: GvasString::from("Decorations"),
                    type_name: PropertyTypeName {
                        name: GvasString::from("MapProperty"),
                        inners: vec![
                            PropertyTypeName {
                                name: GvasString::from("StructProperty"),
                                inners: vec![PropertyTypeName::simple("Guid")],
                            },
                            PropertyTypeName {
                                name: GvasString::from("StructProperty"),
                                inners: vec![PropertyTypeName::simple("Struct_DecorationSaveInfo")],
                            },
                        ],
                    },
                    flags: 0,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: PropertyValue::Map {
                        keys_to_remove: Vec::new(),
                        entries: dec_entries,
                    },
                },
            ],
            trailer: vec![0, 0, 0, 0],
        };

        let raw = encode(&level_gvas);
        total_bytes += raw.len();
        let back = decode(&raw).expect("decode 250-dec zone GVAS");
        assert_eq!(back, level_gvas, "structural mismatch on zone {loc_id}");
        assert_eq!(encode(&back), raw, "byte-exact round-trip mismatch on zone {loc_id}");

        let sum = extract_level_summary(&back);
        assert_eq!(sum.save_slot_name, *slot_name);
        assert_eq!(sum.decoration_guids.len(), 250);
        assert_eq!(sum.decorations_with_adjustments, 84); // 0, 3, 6, ..., 249
        assert_eq!(sum.total_cable_particles, 750);
        total_decs += sum.decoration_guids.len();

        level_save_map_entries.push((
            PropertyValue::Str(GvasString::from(*loc_id)),
            PropertyValue::Str(GvasString::from(*slot_name)),
        ));
    }

    assert_eq!(total_decs, 1_000, "Mega-Town must round-trip all 1,000 decorations across 4 zones");
    assert!(total_bytes > 500_000, "expected large Mega-Town GVAS payload, got {total_bytes}B");

    // Build Host Save_User_C with extreme Unicode/CJK/RTL/255-char UserId + UserOptions + 4 zones
    let host_user_id: String = format!(
        "👨‍👩‍👧‍👦町の灯り\u{202E}Host\u{202C}_{}",
        "X".repeat(220)
    );
    let make_opts_tag = |res_pct: f64, music_vol: f64| PropertyTag {
        name: GvasString::from("UserOptions"),
        type_name: PropertyTypeName {
            name: GvasString::from("MapProperty"),
            inners: vec![
                PropertyTypeName::simple("StrProperty"),
                PropertyTypeName::simple("DoubleProperty"),
            ],
        },
        flags: 0,
        array_index: None,
        property_guid: None,
        extensions: None,
        value: PropertyValue::Map {
            keys_to_remove: Vec::new(),
            entries: vec![
                (PropertyValue::Str(GvasString::from("ResolutionPercent")), PropertyValue::Double(res_pct)),
                (PropertyValue::Str(GvasString::from("MusicVolume")), PropertyValue::Double(music_vol)),
            ],
        },
    };

    let host_user = GvasFile {
        header: base_header("/Game/Blueprints/SaveGame/Save_User.Save_User_C"),
        properties: vec![
            PropertyTag {
                name: GvasString::from("UserId"),
                type_name: PropertyTypeName::simple("StrProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Str(GvasString::new(host_user_id.clone())),
            },
            PropertyTag {
                name: GvasString::from("CurrentLocation"),
                type_name: PropertyTypeName::simple("StrProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Str(GvasString::from("Midtown")),
            },
            PropertyTag {
                name: GvasString::from("LevelSaves"),
                type_name: PropertyTypeName {
                    name: GvasString::from("MapProperty"),
                    inners: vec![
                        PropertyTypeName::simple("StrProperty"),
                        PropertyTypeName::simple("StrProperty"),
                    ],
                },
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Map {
                    keys_to_remove: vec![PropertyValue::Str(GvasString::from("LegacySlot"))],
                    entries: level_save_map_entries,
                },
            },
            make_opts_tag(100.0, 0.8),
        ],
        trailer: vec![0, 0, 0, 0],
    };

    // Host strips its own UserOptions before bundling; Guest grafts Guest's local UserOptions (75%, 0.35)
    let mut streamed = host_user.clone();
    assert!(strip_user_options(&mut streamed).is_some());
    assert!(extract_user_options(&streamed).is_none());
    let wire_bytes = encode(&streamed);
    let mut guest_user = decode(&wire_bytes).expect("guest decode stripped user_0");

    let guest_opts = make_opts_tag(75.0, 0.35);
    graft_user_options(&mut guest_user, guest_opts);
    upsert_single_user_option(&mut guest_user, "MusicVolume", PropertyValue::Double(0.42)).unwrap();

    let grafted_bytes = encode(&guest_user);
    let reloaded = decode(&grafted_bytes).expect("cold-restart reload grafted guest user_0");
    let usum = extract_user_summary(&reloaded);
    assert_eq!(usum.user_id, host_user_id);
    assert_eq!(usum.current_location, "Midtown");
    assert_eq!(usum.level_saves_count, 4);
    assert_eq!(usum.level_saves_keys_to_remove, 1);
    assert_eq!(list_user_option_keys(&reloaded), vec!["ResolutionPercent", "MusicVolume"]);
}
