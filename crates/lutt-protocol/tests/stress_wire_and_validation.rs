//! Scenario 6 offline fuzz/stress tests for `lutt-protocol` wire framing,
//! LAN beacons, ChunkAssembler, TOML configs, asset/cutscene whitelists,
//! and InputConflictSolver + 4-way Look Invert truth table.

use lutt_protocol::config::{CoopConfig, ControlsConfig, LookConfig};
use lutt_protocol::input_conflict::{
    resolve_look_invert_negate, ActionSlot, BindCheck, DeviceSlot, ImcContext, InputConflictSolver,
};
use lutt_protocol::wire::{
    decode_message, encode_message_on, frame_flags, split_blob_chunks, Channel, ChunkAssembler,
    FrameHeader, LanBeacon, WireError, CHUNK_PAYLOAD_BYTES, LAN_BEACON_SIZE,
    MAX_WIRE_MESSAGE_BYTES,
};
use lutt_protocol::{
    is_story_cutscene_allowed, is_valid_clothing_asset_path, is_valid_decoration_class_path,
    is_valid_decoration_style_path, Guid, PROTOCOL_VERSION,
};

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

    fn fill_bytes(&mut self, buf: &mut [u8]) {
        for b in buf.iter_mut() {
            *b = (self.next_u64() & 0xFF) as u8;
        }
    }
}

#[test]
fn fuzz_wire_decode_beacon_and_guid_10k_no_panic() {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let mut buf = vec![0u8; 1024];

    for i in 0..10_000usize {
        let len = (rng.next_u64() as usize) % (if i % 17 == 0 { 1024 } else { 96 });
        rng.fill_bytes(&mut buf[..len]);
        // Force valid channel prefix half the time to exercise postcard decoder deeply.
        if len >= 4 && (i & 1) == 0 {
            buf[0] = (i % 3) as u8;
        }
        let _ = FrameHeader::from_bytes(&buf[..len]);
        let _ = decode_message(&buf[..len]);

        if len >= 4 && (i & 3) == 0 {
            buf[0..4].copy_from_slice(b"LUTT");
        }
        let _ = LanBeacon::decode(&buf[..len]);

        let s = String::from_utf8_lossy(&buf[..len.min(64)]);
        let _ = Guid::from_hex(&s);
    }

    // Oversized wire frame must be rejected cleanly.
    let huge = vec![0u8; MAX_WIRE_MESSAGE_BYTES + 1];
    assert!(matches!(
        decode_message(&huge),
        Err(WireError::MessageTooLarge(_))
    ));

    // Multi-byte UTF-8 boundary truncation in LanBeacon (44B host, 40B zone).
    let long_emoji = "🎄".repeat(20); // 80 bytes
    let beacon = LanBeacon {
        protocol_version: PROTOCOL_VERSION,
        game_port: 27777,
        current_players: 8,
        max_players: 8,
        in_progress: true,
        host_name: long_emoji.clone(),
        zone_name: long_emoji,
    };
    let enc = beacon.encode();
    assert_eq!(enc.len(), LAN_BEACON_SIZE);
    let dec = LanBeacon::decode(&enc).expect("valid UTF-8 truncated beacon");
    assert_eq!(dec.host_name.len(), 44); // 11 * 4B emoji
    assert_eq!(dec.zone_name.len(), 40); // 10 * 4B emoji
}

#[test]
fn chunk_assembler_out_of_order_dups_and_bounds() {
    assert!(matches!(
        ChunkAssembler::new(1, 0),
        Err(WireError::InvalidChunk { index: 0, total: 0 })
    ));

    // Edge case: split empty blob & zero step size.
    assert_eq!(split_blob_chunks(&[], 0), vec![Vec::<u8>::new()]);
    let blob: Vec<u8> = (0..(CHUNK_PAYLOAD_BYTES * 3 + 777))
        .map(|i| ((i * 31) & 0xFF) as u8)
        .collect();
    let chunks = split_blob_chunks(&blob, CHUNK_PAYLOAD_BYTES);
    assert_eq!(chunks.len(), 4);

    let mut asm = ChunkAssembler::new(77, 4).unwrap();
    assert!(matches!(
        asm.push(4, vec![1]),
        Err(WireError::InvalidChunk { index: 4, total: 4 })
    ));
    // Reordered + duplicate chunks.
    assert!(!asm.push(3, chunks[3].clone()).unwrap());
    assert!(!asm.push(3, chunks[3].clone()).unwrap());
    assert!(!asm.push(1, chunks[1].clone()).unwrap());
    assert!(!asm.push(0, chunks[0].clone()).unwrap());
    assert!(asm.push(2, chunks[2].clone()).unwrap());
    assert_eq!(asm.finish().unwrap(), blob);

    // Oversized encode_message_on check.
    assert_eq!(MAX_WIRE_MESSAGE_BYTES, 480 * 1024);
    assert!(
        MAX_WIRE_MESSAGE_BYTES < 512 * 1024,
        "MAX_WIRE_MESSAGE_BYTES must leave headroom below the Steam GNS 512 KiB ceiling"
    );
    let big_msg = lutt_protocol::messages::NetMessage::SaveBundleChunk {
        transfer_id: 1,
        campaign_id: "slot1".into(),
        file_name: "big.zst".into(),
        chunk_index: 0,
        total_chunks: 1,
        compressed_bytes: vec![0xAA; MAX_WIRE_MESSAGE_BYTES],
    };
    assert!(matches!(
        encode_message_on(&big_msg, Channel::Reliable, frame_flags::NONE),
        Err(WireError::MessageTooLarge(_))
    ));

    // ChunkAssembler total byte cap: rejects overshoot without mutating state.
    let mut capped = ChunkAssembler::with_max_bytes(99, 4, 1024).unwrap();
    assert!(!capped.push(0, vec![1u8; 512]).unwrap());
    assert_eq!(capped.buffered_bytes(), 512);
    // Duplicate replacement of chunk 0 with same size stays within cap.
    assert!(!capped.push(0, vec![2u8; 512]).unwrap());
    assert_eq!(capped.buffered_bytes(), 512);
    assert!(!capped.push(1, vec![3u8; 512]).unwrap());
    assert_eq!(capped.buffered_bytes(), 1024);
    // Chunk 2 pushes total to 1025 > 1024 -> rejected cleanly!
    assert!(matches!(
        capped.push(2, vec![4u8; 1]),
        Err(WireError::MessageTooLarge(1025))
    ));
    assert_eq!(capped.buffered_bytes(), 1024);
    // Default cap is <= 16 MiB (16 * 1024 * 1024).
    let mut default_asm = ChunkAssembler::new(100, 300).unwrap();
    for i in 0..256u16 {
        assert!(!default_asm.push(i, vec![0u8; CHUNK_PAYLOAD_BYTES]).unwrap());
    }
    assert_eq!(default_asm.buffered_bytes(), 16 * 1024 * 1024);
    assert!(matches!(
        default_asm.push(256, vec![0u8; 1]),
        Err(WireError::MessageTooLarge(_))
    ));
}

#[test]
fn toml_configs_fuzz_and_extreme_sanitization() {
    let bad_toml = [
        "",
        "max_players = 0\nlan_port = 0\nlan_beacon_port = 0\n",
        "max_players = 255\nschema_version = 999\n",
        "[[[[broken",
        "max_players = -1",
    ];
    for (idx, s) in bad_toml.iter().enumerate() {
        let res = CoopConfig::from_toml_str(s);
        if idx < 3 {
            let cfg = res.expect("valid clamping config");
            assert!((2..=8).contains(&cfg.max_players));
            assert_ne!(cfg.lan_port, 0);
            assert_ne!(cfg.lan_beacon_port, 0);
        } else {
            assert!(res.is_err());
        }
    }

    let extreme_controls = [
        "[accessibility]\nscissor_hold_seconds = nan\n",
        "[accessibility]\nscissor_hold_seconds = inf\n",
        "[accessibility]\nscissor_hold_seconds = -inf\n",
        "[accessibility]\nscissor_hold_seconds = -999.0\n",
        "[accessibility]\nscissor_hold_seconds = 999.0\n",
    ];
    for s in extreme_controls {
        let cfg = ControlsConfig::from_toml_str(s).expect("controls clamp");
        assert!(cfg.accessibility.scissor_hold_seconds.is_finite());
        assert!((0.15..=1.0).contains(&cfg.accessibility.scissor_hold_seconds));
    }
}

#[test]
fn input_conflict_solver_all_32_look_inverts_and_antisoftlock_stress() {
    // Exhaustive 2^5 = 32 truth table for 4-way Look Invert + 2.5D stick cursor.
    for mask in 0u8..32 {
        let cfg = LookConfig {
            mouse_invert_x: (mask & 1) != 0,
            mouse_invert_y: (mask & 2) != 0,
            controller_invert_x: (mask & 4) != 0,
            controller_invert_y: (mask & 8) != 0,
            invert_25d_stick_cursor: (mask & 16) != 0,
        };
        let plan = resolve_look_invert_negate(&cfg);
        assert_eq!(plan.mouse_b_x, cfg.mouse_invert_x);
        assert_eq!(plan.mouse_b_y, cfg.mouse_invert_y);
        assert_eq!(
            plan.mouse_needs_negate_modifier,
            cfg.mouse_invert_x || cfg.mouse_invert_y
        );
        assert_eq!(plan.gamepad_b_x, cfg.controller_invert_x);
        assert_eq!(plan.gamepad_b_y, !cfg.controller_invert_y);
        assert_eq!(plan.invert_25d_stick_cursor, cfg.invert_25d_stick_cursor);
    }

    // Anti-softlock across both KBM and Gamepad + auto-linked IMC propagation.
    let mut solver = InputConflictSolver::with_stock_defaults();
    let pause_kbm = ActionSlot::new(ImcContext::HolidayDefault, "IA_Pause", "kbm", DeviceSlot::Kbm);
    let pause_pm = ActionSlot::new(ImcContext::PhotoMode, "IA_Pause", "kbm", DeviceSlot::Kbm);
    let cancel_kbm = ActionSlot::new(ImcContext::UserInterface, "IA_UI_Cancel", "kbm", DeviceSlot::Kbm);

    // Unbinding IA_Pause is allowed while IA_UI_Cancel is still bound, and links to PhotoMode.
    assert!(solver.apply_bind(&pause_kbm, None, false).is_ok());
    assert_eq!(solver.get(&pause_pm), None);
    // Now unbinding IA_UI_Cancel MUST be blocked to prevent softlock!
    assert_eq!(
        solver.apply_bind(&cancel_kbm, None, false),
        Err(BindCheck::AntiSoftlockBlocked)
    );
    // Rebind IA_Pause to F10 and verify swap conflict resolution with IA_Jump_H.
    assert!(solver.apply_bind(&pause_kbm, Some("F10"), false).is_ok());
    assert_eq!(solver.get(&pause_pm), Some("F10"));
    let jump_kbm = ActionSlot::new(ImcContext::HolidayDefault, "IA_Jump_H", "kbm", DeviceSlot::Kbm);
    let swapped = solver.apply_bind(&jump_kbm, Some("F10"), true).unwrap();
    assert_eq!(swapped, vec![pause_kbm.clone()]);
    assert_eq!(solver.get(&pause_kbm), Some("SpaceBar"));
    assert_eq!(solver.get(&pause_pm), Some("SpaceBar"));
}

#[test]
fn asset_whitelists_reject_nul_control_chars_and_bare_prefixes() {
    let bad_clothing = [
        "/Game/Blueprints/Clothing/ClothingItems/Head/CL_Hat.CL_Hat\0Evil",
        "/Game/Blueprints/Clothing/ClothingItems/Head/CL_Hat\nEvil",
        "/Game/Blueprints/Clothing/ClothingItems/Head/CL_",
    ];
    for p in bad_clothing {
        assert!(
            !is_valid_clothing_asset_path(p),
            "clothing validator accepted malformed/injected path: {p:?}"
        );
    }

    let bad_styles = [
        "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart\0evil",
        "/Game/Blueprints/DecorationData/DS_WarmWhite\r\nEvil",
        "/Game/Blueprints/DecorationData/DS_",
    ];
    for p in bad_styles {
        assert!(
            !is_valid_decoration_style_path(p),
            "style validator accepted malformed/injected path: {p:?}"
        );
    }

    let bad_classes = [
        "/Game/Blueprints/Cables/BP_Decoration_Cable\0Evil",
        "/Game/Blueprints/Cables/BP_Dec_",
    ];
    for p in bad_classes {
        assert!(
            !is_valid_decoration_class_path(p),
            "class validator accepted malformed/injected path: {p:?}"
        );
    }
}

#[test]
fn cutscene_whitelist_rejects_path_traversal_and_non_game_paths() {
    let bad_cutscenes = [
        "/Game/../../Engine/LS_Evil.LS_Evil",
        "..\\..\\Evil\\LS_Pwn",
        "/Engine/LS_NotAGameSequence",
        "LS_Suburb01Intro\0Evil",
        "LS_",
        "_Bnk",
    ];
    for s in bad_cutscenes {
        assert!(
            !is_story_cutscene_allowed(s),
            "cutscene validator accepted traversal/malformed sequence: {s:?}"
        );
    }
}
