use lutt_gvas::lutt_ops::{
    extract_level_summary, extract_user_options, extract_user_summary, graft_user_options,
    list_user_option_keys, strip_user_options, upsert_single_user_option,
};
use lutt_gvas::{
    decode, encode, CustomVersion, GvasError, GvasFile, GvasHeader, GvasString, PropertyTag,
    PropertyTypeName, PropertyValue,
};
use std::path::PathBuf;

fn local_save_path(file_name: &str) -> PathBuf {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .expect("LOCALAPPDATA env var should be set on Windows");
    PathBuf::from(local_app_data)
        .join("LightUpTheTown")
        .join("Saved")
        .join("SaveGames")
        .join(file_name)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[test]
fn real_saves_readonly_byte_exact_roundtrip() {
    let files = ["MasterSaveData.sav", "user_0.sav", "Tutorial_Home_0.sav"];
    let mut tested = 0usize;

    for name in files {
        let path = local_save_path(name);
        if !path.exists() {
            continue;
        }
        // Strictly READ-ONLY open via std::fs::read
        let orig_bytes = std::fs::read(&path).expect("read solo .sav");
        let pre_hash = fnv1a_64(&orig_bytes);

        let parsed = decode(&orig_bytes)
            .unwrap_or_else(|e| panic!("failed to decode {name}: {e}"));
        assert_eq!(parsed.header.save_game_file_version, 3);
        assert_eq!(parsed.header.engine_major, 5);
        assert_eq!(parsed.header.engine_minor, 4);
        assert_eq!(parsed.header.engine_patch, 4);
        assert_eq!(parsed.header.header_prefix_byte, 0x00);

        let re_encoded = encode(&parsed);
        assert_eq!(
            re_encoded.len(),
            orig_bytes.len(),
            "{name} byte length mismatch"
        );
        assert_eq!(
            re_encoded, orig_bytes,
            "{name} decode->encode must be 100% byte-for-byte identical"
        );

        let re_parsed = decode(&re_encoded)
            .unwrap_or_else(|e| panic!("failed to re-decode {name}: {e}"));
        assert_eq!(re_parsed, parsed, "{name} structural round-trip mismatch");

        // Confirm disk file untouched
        let post_bytes = std::fs::read(&path).expect("re-read solo .sav");
        assert_eq!(fnv1a_64(&post_bytes), pre_hash);
        tested += 1;
    }

    if tested == 0 {
        eprintln!("Skipping real save roundtrip (no local game saves found)");
        return;
    }
}

#[test]
fn real_user_save_num_keys_to_remove_and_user_options_graft() {
    let path = local_save_path("user_0.sav");
    if !path.exists() {
        eprintln!("Skipping real user_0.sav test (not found at {})", path.display());
        return;
    }
    let orig_bytes = std::fs::read(&path).expect("read user_0.sav");
    let solo = decode(&orig_bytes).expect("decode user_0.sav");

    let summary = extract_user_summary(&solo);
    assert_eq!(summary.save_system_version, 1);
    assert_eq!(summary.level_saves_keys_to_remove, 2);
    assert_eq!(summary.level_saves_count, 1);
    assert_eq!(summary.user_options_count, 16);

    let solo_keys = list_user_option_keys(&solo);
    assert!(solo_keys.contains(&"PixelFiltering".to_string()));
    assert!(solo_keys.contains(&"ResolutionPercent".to_string()));
    assert!(solo_keys.contains(&"ShadowQuality".to_string()));

    let solo_opts = extract_user_options(&solo).expect("UserOptions present");

    // Simulate Host stripping UserOptions before streaming to Guest
    let mut streamed = solo.clone();
    let stripped = strip_user_options(&mut streamed);
    assert!(stripped.is_some());
    assert!(extract_user_options(&streamed).is_none());
    let streamed_bytes = encode(&streamed);
    assert!(streamed_bytes.len() < orig_bytes.len());
    let mut guest_coop = decode(&streamed_bytes).expect("decode stripped user_0");
    assert!(extract_user_options(&guest_coop).is_none());

    // Guest grafts own solo UserOptions back in and re-encodes
    graft_user_options(&mut guest_coop, solo_opts.clone());
    let grafted_bytes = encode(&guest_coop);
    let grafted_parsed = decode(&grafted_bytes).expect("decode grafted user_0");
    assert_eq!(extract_user_options(&grafted_parsed), Some(solo_opts));
    assert_eq!(list_user_option_keys(&grafted_parsed), solo_keys);

    // Reverse mirroring a single option key (UpdateUserOptionWithNewValue)
    let mut mirror_target = solo.clone();
    let replacement = PropertyValue::Struct(vec![PropertyTag {
        name: GvasString::from("Float_11_8AC068B9433A4C507EAC55B6A91BC35E"),
        type_name: PropertyTypeName::simple("DoubleProperty"),
        flags: 0,
        array_index: None,
        property_guid: None,
        extensions: None,
        value: PropertyValue::Double(75.0),
    }]);
    upsert_single_user_option(&mut mirror_target, "ResolutionPercent", replacement.clone())
        .expect("upsert ResolutionPercent");
    let mirrored_bytes = encode(&mirror_target);
    let mirrored_parsed = decode(&mirrored_bytes).expect("decode mirrored user_0");
    let opts_tag = extract_user_options(&mirrored_parsed).unwrap();
    if let PropertyValue::Map { entries, .. } = opts_tag.value {
        let (_, val) = entries
            .iter()
            .find(|(k, _)| matches!(k, PropertyValue::Str(s) if s.as_str() == "ResolutionPercent"))
            .expect("ResolutionPercent entry");
        assert_eq!(val, &replacement);
    } else {
        panic!("expected UserOptions MapProperty");
    }
}

#[test]
fn real_tutorial_home_decorations_and_adjustments() {
    let path = local_save_path("Tutorial_Home_0.sav");
    if !path.exists() {
        eprintln!("Skipping real Tutorial_Home_0.sav test (not found at {})", path.display());
        return;
    }
    let orig_bytes = std::fs::read(&path).expect("read Tutorial_Home_0.sav");
    let level = decode(&orig_bytes).expect("decode Tutorial_Home_0.sav");

    let summary = extract_level_summary(&level);
    assert_eq!(summary.save_slot_name, "Tutorial_Home_0");
    assert_eq!(summary.decoration_guids.len(), 9);
    assert!(
        summary.decorations_with_adjustments >= 2,
        "expected >=2 decorations with UserAttacherAdjustment enum map entries"
    );
    assert!(summary.total_cable_particles > 0);
}

#[test]
fn synthetic_set_num_keys_to_remove_utf16_and_error_guards() {
    let file = GvasFile {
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
            custom_versions: vec![CustomVersion {
                guid: [0xAB; 16],
                version: 7,
            }],
            save_game_class_name: GvasString::from("/Game/Test.Test_C"),
            header_prefix_byte: 0,
        },
        properties: vec![
            PropertyTag {
                name: GvasString::from("UnicodeTitle"),
                type_name: PropertyTypeName::simple("StrProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Str(GvasString::new("Cozy Town 🎄✨")),
            },
            PropertyTag {
                name: GvasString::from("FlagSet"),
                type_name: PropertyTypeName {
                    name: GvasString::from("SetProperty"),
                    inners: vec![PropertyTypeName::simple("StrProperty")],
                },
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Set {
                    keys_to_remove: vec![PropertyValue::Str(GvasString::from("removed_flag"))],
                    entries: vec![
                        PropertyValue::Str(GvasString::from("flag_a")),
                        PropertyValue::Str(GvasString::from("flag_b")),
                    ],
                },
            },
        ],
        trailer: vec![0, 0, 0, 0],
    };

    let raw = encode(&file);
    let back = decode(&raw).expect("decode synthetic GVAS");
    assert_eq!(back, file);
    assert_eq!(encode(&back), raw);

    // Invalid magic & truncated buffers return structured errors
    assert!(matches!(decode(b"NOPE0000"), Err(GvasError::InvalidMagic(_))));
    assert!(matches!(decode(&raw[..12]), Err(GvasError::UnexpectedEof { .. })));
}
