use lutt_protocol::config::*;
use lutt_protocol::crdt::CoinLedgerCrdt;
use lutt_protocol::cutscene_vote::{CutsceneVoteFsm, VoteDecision};
use lutt_protocol::dec_dag::{prune_undo_conflict, DecDagError, ZoneDecDag};
use lutt_protocol::input_conflict::{
    resolve_look_invert_negate, ActionSlot, BindCheck, DeviceSlot, ImcContext, InputConflictSolver,
};
use lutt_protocol::messages::*;
use lutt_protocol::wire::*;
use lutt_protocol::{
    clamp_cheat_coins, clamp_move_speed_pct, hash_location_id, is_known_location,
    is_story_cutscene_allowed, is_valid_clothing_asset_path, is_valid_decoration_class_path,
    is_valid_decoration_style_path, Guid, ALL_CLOTHING_ITEM_PATHS, ALL_DECORATION_STYLES,
    CAMPAIGN_LOCATIONS, HOST_PEER_ID, MAX_CHEAT_GRANT_COINS, MAX_MOVE_SPEED_PCT,
    MIN_MOVE_SPEED_PCT, PROTOCOL_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};

fn make_guid(v: u8) -> Guid {
    let mut b = [0u8; 16];
    b[0] = v;
    b[15] = v.wrapping_mul(17);
    Guid(b)
}

fn make_dec(guid: Guid, parent: Guid, style: &str) -> DecorationRecord {
    DecorationRecord {
        guid,
        class_path: "/Game/Blueprints/Cables/BP_Decoration_Cable.BP_Decoration_Cable_C".into(),
        start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
        start_translation: [100.0, 200.0, 50.0],
        start_scale: [1.0, 1.0, 1.0],
        end_location: [300.0, 200.0, 50.0],
        length: 200.0,
        parent_guid: parent,
        style_path: style.into(),
        adjustments: BTreeMap::new(),
        particle_positions: vec![[100.0, 200.0, 50.0], [300.0, 200.0, 50.0]],
        rendered_mesh_scale: [1.0, 1.0, 1.0],
        icicle_variant: None,
    }
}

#[test]
fn wire_framing_channels_chunking_and_beacon() {
    assert_eq!(Channel::ReliableNoNagle.steam_send_flags(), 9);
    assert_eq!(Channel::Reliable.steam_send_flags(), 8);
    assert_eq!(Channel::UnreliableNoDelay.steam_send_flags(), 5);

    let msg = NetMessage::PlayerPose(PlayerPose {
        peer_id: 2,
        location_id_hash: hash_location_id("Suburb01"),
        pos: [12.5, -45.0, 102.0],
        yaw_i16: 1234,
        vel: [300, -10, 0],
        flags: pose_flags::IS_SPRINTING | pose_flags::IS_IN_BIKE,
        aim_pitch_i8: -12,
        flight_sparkle: FlightMode::Gold.to_pose_sparkle_u8(),
    });
    let (ch, bytes) = encode_message(&msg).expect("encode");
    assert_eq!(ch, Channel::UnreliableNoDelay);
    let (hdr, decoded) = decode_message(&bytes).expect("decode");
    assert_eq!(hdr.channel, Channel::UnreliableNoDelay);
    assert_eq!(decoded, msg);

    // Corrupt msg_type header -> error
    let mut bad = bytes.clone();
    bad[1] ^= 0xFF;
    assert!(matches!(decode_message(&bad), Err(WireError::MsgTypeMismatch { .. })));

    // 64 KiB chunking + out-of-order reassembly
    let blob: Vec<u8> = (0..(CHUNK_PAYLOAD_BYTES * 2 + 1234))
        .map(|i| (i % 251) as u8)
        .collect();
    let chunks = split_blob_chunks(&blob, CHUNK_PAYLOAD_BYTES);
    assert_eq!(chunks.len(), 3);
    let mut asm = ChunkAssembler::new(42, chunks.len() as u16).unwrap();
    assert!(!asm.push(2, chunks[2].clone()).unwrap());
    assert!(!asm.push(0, chunks[0].clone()).unwrap());
    assert!(asm.push(1, chunks[1].clone()).unwrap());
    assert_eq!(asm.finish().unwrap(), blob);

    // 96-byte LAN beacon
    let beacon = LanBeacon {
        protocol_version: PROTOCOL_VERSION,
        game_port: DEFAULT_LAN_PORT,
        current_players: 2,
        max_players: 4,
        in_progress: true,
        host_name: "BeanHost✨".into(),
        zone_name: "Yellowwood Dr.".into(),
    };
    let raw = beacon.encode();
    assert_eq!(raw.len(), LAN_BEACON_SIZE);
    let dec = LanBeacon::decode(&raw).unwrap();
    assert_eq!(dec, beacon);
    assert!(dec.is_compatible());
}

#[test]
fn asset_whitelists_and_cutscene_filters() {
    // Validates all CI_*, CL_*, and ValentinesLunar decoration/clothing paths
    assert!(is_valid_clothing_asset_path("/Game/Blueprints/Clothing/ClothingItems/Body/CI_Body_Sweater_Flowers1.CI_Body_Sweater_Flowers1"));
    assert!(is_valid_clothing_asset_path("/Game/Blueprints/Clothing/ClothingItems/Head/CL_Head_Beanie.CL_Head_Beanie"));
    assert!(!is_valid_clothing_asset_path("/Game/../Evil/CI_Body_X"));

    assert!(is_valid_decoration_style_path("/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern"));
    assert!(is_valid_decoration_style_path("/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart"));
    assert!(is_valid_decoration_class_path("/Game/Blueprints/Cables/BP_Decoration_Cable.BP_Decoration_Cable_C"));
    assert!(!is_valid_decoration_style_path("/Script/Engine.Actor"));

    assert!(is_known_location("TutHome"));
    assert!(is_known_location("Tower"));
    assert!(is_known_location("MarketPOSTGAME"));

    // Story cutscenes allowed; ambient/inactive/cinema loops blacklisted
    assert!(is_story_cutscene_allowed("LS_01a_ArrivingHome"));
    assert!(is_story_cutscene_allowed("Lutt_OpeningDrive_v04"));
    assert!(!is_story_cutscene_allowed("LS_Inactive_Suburb01"));
    assert!(!is_story_cutscene_allowed("CinemaLoop_Midtown01"));
    assert!(!is_story_cutscene_allowed("Seq_Snoring"));
    assert!(!is_story_cutscene_allowed("LS_MainMenu_Continue"));
    assert!(!is_story_cutscene_allowed("/Game/Blueprints/BPSequences/Sequence_Sledding"));
    assert!(!is_story_cutscene_allowed("Skating01"));
}

#[test]
fn coin_crdt_laws_and_purchase_arbitration() {
    let g1 = make_guid(1);
    let g2 = make_guid(2);
    let g3 = make_guid(3);

    let mut host = CoinLedgerCrdt::new();
    let mut guest = CoinLedgerCrdt::new();
    assert!(host.collect(g1));
    assert!(host.collect(g2));
    assert!(guest.collect(g2));
    assert!(guest.collect(g3));

    // Commutative & idempotent merge
    let mut ab = host.clone();
    ab.merge(&guest);
    let mut ba = guest.clone();
    ba.merge(&host);
    assert_eq!(ab, ba);
    assert_eq!(ab.balance(), 3);
    let snap = ab.clone();
    ab.merge(&snap);
    assert_eq!(ab, snap);

    // Host serializes two simultaneous 2-coin shop purchases (balance = 3 -> 1st ok, 2nd denied)
    let item1 = "/Game/Blueprints/Clothing/ClothingItems/Head/CI_Head_SkiMask1.CI_Head_SkiMask1";
    let item2 = "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_Lollipop_Heart.DS_Prop_Lollipop_Heart";
    let spent = ab.authorize_purchase(item1, PurchaseKind::Clothing, 2, false).unwrap();
    assert_eq!(spent.len(), 2);
    assert_eq!(ab.balance(), 1);
    assert_eq!(
        ab.authorize_purchase(item2, PurchaseKind::Decoration, 2, false),
        Err(PurchaseDenyReason::InsufficientCoins)
    );
    assert_eq!(
        ab.authorize_purchase(item1, PurchaseKind::Clothing, 1, true),
        Err(PurchaseDenyReason::AlreadyOwned)
    );

    // Tombstones strictly dominate when stale peer re-merges unspent coins
    ab.merge(&host);
    assert_eq!(ab.balance(), 1);
    for s in &spent {
        assert!(ab.is_world_coin_hidden(s));
        assert!(!ab.collect(*s));
    }
}

#[test]
fn zone_dec_dag_topology_cycles_locks_and_undo() {
    let mut dag = ZoneDecDag::new("TutHome");
    let g_root = make_guid(1);
    let g_mid = make_guid(2);
    let g_leaf = make_guid(3);
    let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";

    dag.apply_edit(0, g_leaf, &DecEditOp::Upsert { record: make_dec(g_leaf, g_mid, style), is_throw: false }).unwrap();
    dag.apply_edit(0, g_root, &DecEditOp::Upsert { record: make_dec(g_root, Guid::ZERO, style), is_throw: false }).unwrap();
    dag.apply_edit(0, g_mid, &DecEditOp::Upsert { record: make_dec(g_mid, g_root, style), is_throw: false }).unwrap();

    assert_eq!(dag.topological_create_order(), vec![g_root, g_mid, g_leaf]);
    assert_eq!(dag.descendants_destroy_order(g_root), vec![g_leaf, g_mid, g_root]);

    // Held-GUID protection against another peer
    dag.set_held_guid(1, Some(g_leaf));
    assert!(matches!(
        dag.apply_edit(2, g_leaf, &DecEditOp::Delete { cascade_children: false }),
        Err(DecDagError::HeldByAnotherPeer { holder: 1, .. })
    ));
    dag.set_held_guid(1, None);

    // Cycle rejection: linking root -> leaf (3-node cycle) is rejected.
    let mut cyclic = make_dec(g_root, g_leaf, style);
    cyclic.guid = g_root;
    assert!(dag.would_create_cycle(g_root, g_leaf));
    assert_eq!(
        dag.apply_edit(0, g_root, &DecEditOp::Upsert { record: cyclic.clone(), is_throw: false }),
        Err(DecDagError::CycleDetected { guid: g_root, parent: g_leaf })
    );
    // And even if a corrupted save seeded a cycle via seed_from_records, traversals terminate safely.
    let mut seeded_cycle = ZoneDecDag::new("TutHome");
    seeded_cycle.seed_from_records([
        cyclic,
        make_dec(g_mid, g_root, style),
        make_dec(g_leaf, g_mid, style),
    ]);
    assert_eq!(seeded_cycle.topological_create_order().len(), 3);
    assert_eq!(seeded_cycle.descendants_destroy_order(g_root).len(), 3);

    // Cross-player Undo conflict pruning
    let mut undo_stack = vec![g_root, g_mid, g_leaf];
    assert!(prune_undo_conflict(&mut undo_stack, g_mid));
    assert_eq!(undo_stack, vec![g_root, g_leaf]);

    // Reconcile diff: local has obsolete extra + modified root; auth has clean root->mid->leaf
    let mut auth = ZoneDecDag::new("TutHome");
    auth.apply_edit(0, g_root, &DecEditOp::Upsert { record: make_dec(g_root, Guid::ZERO, style), is_throw: false }).unwrap();
    auth.apply_edit(0, g_mid, &DecEditOp::Upsert { record: make_dec(g_mid, g_root, style), is_throw: false }).unwrap();
    let g_extra = make_guid(99);
    let mut local = BTreeMap::new();
    let mut drifted_root = make_dec(g_root, Guid::ZERO, style);
    drifted_root.start_translation[0] += 50.0; // > 1.0 cm tolerance -> must recreate root + descendant
    local.insert(g_root, drifted_root);
    local.insert(g_mid, make_dec(g_mid, g_root, style));
    local.insert(g_extra, make_dec(g_extra, Guid::ZERO, style));
    let plan = auth.reconcile_against_local(&local);
    // Destroy mid (child) before root (parent), and destroy obsolete g_extra
    let pos_mid = plan.destroy_order.iter().position(|g| *g == g_mid).unwrap();
    let pos_root = plan.destroy_order.iter().position(|g| *g == g_root).unwrap();
    assert!(pos_mid < pos_root);
    assert!(plan.destroy_order.contains(&g_extra));
    // Create root (parent) before mid (child)
    assert_eq!(plan.create_order, vec![g_root, g_mid]);
}

#[test]
fn all_domain_net_messages_postcard_roundtrip() {
    let mut adjs = BTreeMap::new();
    adjs.insert(
        UserAdjustmentType::Spacing,
        AdjustmentRawData {
            float_val: 42.5,
            bool_val: true,
            int_val: 3,
            string_val: "spaced".into(),
            vector_val: [1.0, 2.0, 3.0],
            validated: true,
        },
    );
    adjs.insert(
        UserAdjustmentType::HangingMeshOrientation,
        AdjustmentRawData {
            float_val: 0.0,
            bool_val: false,
            int_val: 1,
            string_val: String::new(),
            vector_val: [0.0, 0.0, 1.0],
            validated: true,
        },
    );
    assert_eq!(UserAdjustmentType::from_ue_byte(5), Some(UserAdjustmentType::Spacing));
    assert_eq!(
        UserAdjustmentType::from_ue_enum_name("Enum_UserAdjustmentType::NewEnumerator6"),
        Some(UserAdjustmentType::HangingMeshOrientation)
    );

    let mut dec = make_dec(
        make_guid(7),
        Guid::ZERO,
        "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
    );
    dec.adjustments = adjs;
    dec.icicle_variant = Some(2);

    let msgs = vec![
        NetMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            mod_version: "1.0.0".into(),
            steam_id: 76561198000000001,
            display_name: "Bean".into(),
        },
        NetMessage::Welcome {
            assigned_peer_id: 1,
            campaign_id: "slot_1".into(),
            host_location_id: "Suburb01".into(),
            config: SessionConfig::default(),
            peers: vec![PeerInfo {
                peer_id: 0,
                steam_id: 76561198000000000,
                display_name: "Host".into(),
                location_id: "Suburb01".into(),
                load_state: PeerLoadState::Settled,
            }],
        },
        NetMessage::PlayerOutfit {
            peer_id: 1,
            slots: [
                Some(OutfitSlot {
                    asset_path: "/Game/Blueprints/Clothing/ClothingItems/Body/CI_Body_Sweater_Flowers1.CI_Body_Sweater_Flowers1".into(),
                    colors: [[1.0, 0.5, 0.2], [0.1, 0.8, 0.4], [0.9, 0.9, 0.9]],
                }),
                None,
                None,
            ],
        },
        NetMessage::DecEditCommit {
            location_id: "Suburb01".into(),
            zone_rev: 12,
            author_peer: 1,
            guid: dec.guid,
            op: DecEditOp::Upsert { record: dec, is_throw: true },
        },
        NetMessage::PurchaseCommit {
            req_id: 9,
            buyer_peer: 1,
            item_asset_path: "/Game/Blueprints/Clothing/ClothingItems/Head/CI_Head_MotorcycleHelmet.CI_Head_MotorcycleHelmet".into(),
            kind: PurchaseKind::Clothing,
            spent_guids: vec![make_guid(1), make_guid(2)],
        },
        NetMessage::CutsceneSkipVoteUpdate {
            seq_name: "LS_01a_ArrivingHome".into(),
            votes_cast: 1,
            votes_required: 2,
            voter_peers: vec![0],
        },
        NetMessage::SaveBundleChunk {
            transfer_id: 1,
            campaign_id: "slot_1".into(),
            file_name: "user_0.sav".into(),
            chunk_index: 0,
            total_chunks: 1,
            compressed_bytes: vec![1, 2, 3, 4],
        },
    ];

    for m in msgs {
        let (ch, frame) = encode_message(&m).expect("encode");
        let (hdr, back) = decode_message(&frame).expect("decode");
        assert_eq!(hdr.channel, ch);
        assert_eq!(back, m);
    }
}

#[test]
fn cutscene_vote_fsm_modes_and_disconnect_safety() {
    let mut fsm = CutsceneVoteFsm::new(CutsceneSkipMode::Unanimous, HOST_PEER_ID);
    assert!(!fsm.start("LS_Inactive_Park", true, [0, 1, 2]));
    assert!(fsm.start("LS_01a_ArrivingHome", true, [0, 1, 2]));
    assert_eq!(fsm.cast_vote(0, true), VoteDecision::Pending { votes_cast: 1, votes_required: 3 });
    assert_eq!(fsm.format_overlay_text(1).1, " to skip (1/3 voted)");
    assert_eq!(fsm.format_overlay_text(0).1, " - Voted! Waiting (1/3)");
    assert!(fsm.format_overlay_text(0).1.is_ascii());

    // Peer 1 votes -> 2/3; Peer 2 disconnects -> immediately commits (2/2)!
    assert_eq!(fsm.cast_vote(1, true), VoteDecision::Pending { votes_cast: 2, votes_required: 3 });
    assert_eq!(fsm.on_peer_left(2), VoteDecision::Commit { seq_name: "LS_01a_ArrivingHome".into() });

    // HostOnly rejects guest, accepts host
    fsm.end();
    fsm.set_mode(CutsceneSkipMode::HostOnly);
    assert!(fsm.start("LS_Tower", true, [0, 1]));
    assert_eq!(fsm.cast_vote(1, true), VoteDecision::HostOnlyDenied);
    assert_eq!(fsm.cast_vote(0, true), VoteDecision::Commit { seq_name: "LS_Tower".into() });

    // Live switch Unanimous -> Majority commits if 2/3 already voted
    fsm.end();
    fsm.set_mode(CutsceneSkipMode::Unanimous);
    assert!(fsm.start("LS_StormHome", true, [0, 1, 2]));
    fsm.cast_vote(0, true);
    fsm.cast_vote(1, true);
    assert_eq!(fsm.set_mode(CutsceneSkipMode::Majority), VoteDecision::Commit { seq_name: "LS_StormHome".into() });
}

#[test]
fn input_conflict_solver_and_four_way_invert_truth_table() {
    let mut solver = InputConflictSolver::with_stock_defaults();
    let jump_kb = ActionSlot::new(ImcContext::HolidayDefault, "IA_Jump_H", "kbm", DeviceSlot::Kbm);
    let jump_pm = ActionSlot::new(ImcContext::PhotoMode, "IA_Jump_H", "kbm", DeviceSlot::Kbm);
    let interact_kb = ActionSlot::new(ImcContext::HolidayDefault, "IA_Interact", "kbm", DeviceSlot::Kbm);

    // Conflict with E (Interact) -> atomic swap updates Jump in BOTH Gameplay & PhotoMode!
    assert!(matches!(solver.check_bind(&jump_kb, Some("E")), BindCheck::Conflict(_)));
    let swapped = solver.apply_bind(&jump_kb, Some("E"), true).unwrap();
    assert_eq!(swapped, vec![interact_kb.clone()]);
    assert_eq!(solver.get(&jump_kb), Some("E"));
    assert_eq!(solver.get(&jump_pm), Some("E"));
    assert_eq!(solver.get(&interact_kb), Some("SpaceBar"));

    // Allowed vanilla shared pair (Interact & CloseDecPanel on Gamepad_FaceButton_Left)
    let interact_gp = ActionSlot::new(ImcContext::HolidayDefault, "IA_Interact", "gamepad", DeviceSlot::Gamepad);
    assert!(matches!(
        solver.check_bind(&interact_gp, Some("Gamepad_FaceButton_Left")),
        BindCheck::SoftSharedPair(_)
    ));

    // Anti-softlock: cannot unbind BOTH IA_Pause and IA_UI_Cancel on KBM
    let pause_kb = ActionSlot::new(ImcContext::HolidayDefault, "IA_Pause", "kbm", DeviceSlot::Kbm);
    let cancel_kb = ActionSlot::new(ImcContext::UserInterface, "IA_UI_Cancel", "kbm", DeviceSlot::Kbm);
    assert!(solver.apply_bind(&pause_kb, None, false).is_ok());
    assert_eq!(solver.check_bind(&cancel_kb, None), BindCheck::AntiSoftlockBlocked);

    // 16-case truth table for 4-way Look Invert (including the Gamepad Y baseline negation)
    for bits in 0u8..16 {
        let cfg = LookConfig {
            mouse_invert_x: (bits & 1) != 0,
            mouse_invert_y: (bits & 2) != 0,
            controller_invert_x: (bits & 4) != 0,
            controller_invert_y: (bits & 8) != 0,
            invert_25d_stick_cursor: false,
        };
        let plan = resolve_look_invert_negate(&cfg);
        assert_eq!(plan.mouse_b_x, cfg.mouse_invert_x);
        assert_eq!(plan.mouse_b_y, cfg.mouse_invert_y);
        assert_eq!(plan.mouse_needs_negate_modifier, cfg.mouse_invert_x || cfg.mouse_invert_y);
        assert_eq!(plan.gamepad_b_x, cfg.controller_invert_x);
        assert_eq!(plan.gamepad_b_y, !cfg.controller_invert_y);
    }
}

#[test]
fn toml_configs_defaults_roundtrip_and_clamping() {
    let coop = CoopConfig::default();
    assert_eq!(coop.max_players, 4);
    assert_eq!(coop.travel_mode, TravelMode::FreeRoam);
    assert_eq!(coop.cutscene_skip_mode, CutsceneSkipMode::Unanimous);
    assert!(coop.head_bounce && coop.nametags);
    let s = coop.to_toml_string().unwrap();
    assert_eq!(CoopConfig::from_toml_str(&s).unwrap(), coop);

    let clamped = CoopConfig::from_toml_str("max_players = 99\nlan_port = 0\n").unwrap();
    assert_eq!(clamped.max_players, 8);
    assert_eq!(clamped.lan_port, DEFAULT_LAN_PORT);

    let mut ctrl = ControlsConfig::default();
    assert_eq!(ctrl.prompts.platform, PromptPlatform::Auto);
    assert!((ctrl.accessibility.scissor_hold_seconds - 0.50).abs() < 1e-6);
    ctrl.bindings
        .entry("IMC_HolidayDefault".into())
        .or_default()
        .insert("IA_Run:kbm".into(), "LeftShift".into());
    let cs = ctrl.to_toml_string().unwrap();
    assert_eq!(ControlsConfig::from_toml_str(&cs).unwrap(), ctrl);

    let ctrl_clamped = ControlsConfig::from_toml_str("[accessibility]\nscissor_hold_seconds = 9.0\n").unwrap();
    assert!((ctrl_clamped.accessibility.scissor_hold_seconds - 1.0).abs() < 1e-6);
}

#[test]
fn sandbox_and_tether_messages_wire_roundtrip_channels_and_unique_ids() {
    let cheat_actions = [
        CheatAction::GrantCoins { amount: 1_000 },
        CheatAction::UnlockAllDecorations,
        CheatAction::UnlockAllOutfits,
        CheatAction::UnlockAllLocations,
        CheatAction::FillCurrentZoneCheer,
        CheatAction::SetFreeShopping { enabled: true },
        CheatAction::SetUnlimitedLights { enabled: true },
        CheatAction::SetMoveSpeedMultiplier { scale_pct: 150 },
        CheatAction::SummonAllToSender,
        CheatAction::SetTimeOfDay(TimeOfDayPreset::Auto),
        CheatAction::SetTimeOfDay(TimeOfDayPreset::Day),
        CheatAction::SetTimeOfDay(TimeOfDayPreset::Evening),
        CheatAction::SetTimeOfDay(TimeOfDayPreset::Night),
        CheatAction::SetTimeOfDay(TimeOfDayPreset::Snowy),
    ];
    assert_eq!(cheat_actions.len(), 14);

    for action in &cheat_actions {
        let msg = NetMessage::CheatActionReq {
            action: action.clone(),
        };
        assert_eq!(msg.msg_type_id(), 12);
        assert_eq!(msg.default_channel(), Channel::ReliableNoNagle);
        let (ch, frame) = encode_message(&msg).expect("encode CheatActionReq");
        assert_eq!(ch, Channel::ReliableNoNagle);
        let (hdr, back) = decode_message(&frame).expect("decode CheatActionReq");
        assert_eq!(hdr.channel, Channel::ReliableNoNagle);
        assert_eq!(hdr.msg_type, 12);
        assert_eq!(back, msg);
    }

    let admin_msg = NetMessage::AdminPermissionsSync {
        admin_peers: vec![1, 3, 7],
    };
    assert_eq!(admin_msg.msg_type_id(), 11);
    assert_eq!(admin_msg.default_channel(), Channel::ReliableNoNagle);
    let (ch, frame) = encode_message(&admin_msg).expect("encode AdminPermissionsSync");
    assert_eq!(ch, Channel::ReliableNoNagle);
    let (hdr, back) = decode_message(&frame).expect("decode AdminPermissionsSync");
    assert_eq!(hdr.msg_type, 11);
    assert_eq!(back, admin_msg);

    let tether_active = NetMessage::PlayerHeldTether {
        peer_id: 2,
        active: true,
        zone_id: "Suburb01".into(),
        style_asset_path: ALL_DECORATION_STYLES[2].into(),
        anchor_pos: [120.5, -340.25, 280.0],
        palette: [0xFF0000FF, 0x00FF00FF, 0x0000FFFF, 0xFFFF00FF, 0xFF00FFFF, 0xFFFFFFFF],
    };
    assert_eq!(tether_active.msg_type_id(), 25);
    assert_eq!(tether_active.default_channel(), Channel::UnreliableNoDelay);
    let (ch, frame) = encode_message(&tether_active).expect("encode active PlayerHeldTether");
    assert_eq!(ch, Channel::UnreliableNoDelay);
    let (hdr, back) = decode_message(&frame).expect("decode active PlayerHeldTether");
    assert_eq!(hdr.channel, Channel::UnreliableNoDelay);
    assert_eq!(hdr.msg_type, 25);
    assert_eq!(back, tether_active);

    let tether_clear = NetMessage::PlayerHeldTether {
        peer_id: 2,
        active: false,
        zone_id: "Suburb01".into(),
        style_asset_path: String::new(),
        anchor_pos: [0.0, 0.0, 0.0],
        palette: [0; 6],
    };
    assert_eq!(tether_clear.msg_type_id(), 25);
    assert_eq!(tether_clear.default_channel(), Channel::ReliableNoNagle);
    let (ch, frame) = encode_message(&tether_clear).expect("encode clear PlayerHeldTether");
    assert_eq!(ch, Channel::ReliableNoNagle);
    let (hdr, back) = decode_message(&frame).expect("decode clear PlayerHeldTether");
    assert_eq!(hdr.channel, Channel::ReliableNoNagle);
    assert_eq!(hdr.msg_type, 25);
    assert_eq!(back, tether_clear);

    let summon = NetMessage::SummonWarp {
        target_location_id: "Midtown".into(),
        target_pos: [1024.0, -512.5, 96.0],
        target_yaw: 135.5,
        sender_peer_id: HOST_PEER_ID,
    };
    assert_eq!(summon.msg_type_id(), 54);
    assert_eq!(summon.default_channel(), Channel::ReliableNoNagle);
    let (ch, frame) = encode_message(&summon).expect("encode SummonWarp");
    assert_eq!(ch, Channel::ReliableNoNagle);
    let (hdr, back) = decode_message(&frame).expect("decode SummonWarp");
    assert_eq!(hdr.channel, Channel::ReliableNoNagle);
    assert_eq!(hdr.msg_type, 54);
    assert_eq!(back, summon);

    // Exhaustive msg_type_id uniqueness across all NetMessage variants
    let all_variants = vec![
        NetMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            mod_version: "1.0.0".into(),
            steam_id: 1,
            display_name: "A".into(),
        },
        NetMessage::Welcome {
            assigned_peer_id: 1,
            campaign_id: "c".into(),
            host_location_id: "Suburb01".into(),
            config: SessionConfig::default(),
            peers: vec![],
        },
        NetMessage::SessionConfigSync(SessionConfig::default()),
        NetMessage::PeerJoined(PeerInfo {
            peer_id: 1,
            steam_id: 2,
            display_name: "B".into(),
            location_id: "Suburb01".into(),
            load_state: PeerLoadState::Loading,
        }),
        NetMessage::PeerLeft { peer_id: 1, reason: "left".into() },
        NetMessage::Kicked { banned: false, reason: "kicked".into() },
        NetMessage::Ping { seq: 1, client_time_ms: 10 },
        NetMessage::Pong { seq: 1, client_time_ms: 10, host_time_ms: 20 },
        NetMessage::HostMigrated { new_host_peer_id: 1, new_host_steam_id: 2 },
        NetMessage::SaveBundleChunk {
            transfer_id: 1,
            campaign_id: "c".into(),
            file_name: "f".into(),
            chunk_index: 0,
            total_chunks: 1,
            compressed_bytes: vec![],
        },
        admin_msg,
        NetMessage::CheatActionReq { action: CheatAction::UnlockAllDecorations },
        NetMessage::PlayerPose(PlayerPose {
            peer_id: 0,
            location_id_hash: 0,
            pos: [0.0; 3],
            yaw_i16: 0,
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        }),
        NetMessage::PlayerAnimEvent {
            peer_id: 0,
            location_id_hash: 0,
            montage: AnimMontageId::Jump,
            play_rate: 1.0,
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::Empty,
            mesh_path: None,
            socket_name: String::new(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [1.0, 1.0, 1.0],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        },
        NetMessage::PlayerOutfit { peer_id: 0, slots: [None, None, None] },
        NetMessage::WorldBouncePad { location_id_hash: 0, pad_pos_cm: [0; 3] },
        tether_active,
        NetMessage::DecHeldLock { peer_id: 0, location_id: "Suburb01".into(), held_guid: None },
        NetMessage::DecEditReq {
            location_id: "Suburb01".into(),
            guid: Guid::ZERO,
            op: DecEditOp::Delete { cascade_children: false },
        },
        NetMessage::DecEditCommit {
            location_id: "Suburb01".into(),
            zone_rev: 1,
            author_peer: 0,
            guid: Guid::ZERO,
            op: DecEditOp::Delete { cascade_children: false },
        },
        NetMessage::ZoneSnapshotBegin {
            transfer_id: 1,
            location_id: "Suburb01".into(),
            zone_rev: 1,
            total_records: 0,
            total_chunks: 1,
        },
        NetMessage::ZoneSnapshotChunk { transfer_id: 1, chunk_index: 0, data: vec![] },
        NetMessage::ZoneSnapshotEnd { transfer_id: 1, location_id: "Suburb01".into(), zone_rev: 1 },
        NetMessage::CheerSync { location_id: "Suburb01".into(), fraction: 0.5, visible: true },
        NetMessage::ZoneCheerCompleted { location_id: "Suburb01".into(), unlocked_location_id: None },
        NetMessage::CoinCollected { peer_id: 0, coin_guid: Guid::ZERO },
        NetMessage::CoinLedgerSync { collected: vec![], spent: vec![] },
        NetMessage::PurchaseReq {
            req_id: 1,
            item_asset_path: ALL_DECORATION_STYLES[0].into(),
            kind: PurchaseKind::Decoration,
            cost: 10,
        },
        NetMessage::PurchaseCommit {
            req_id: 1,
            buyer_peer: 0,
            item_asset_path: ALL_DECORATION_STYLES[0].into(),
            kind: PurchaseKind::Decoration,
            spent_guids: vec![],
        },
        NetMessage::PurchaseDenied { req_id: 1, reason: PurchaseDenyReason::InsufficientCoins },
        NetMessage::CampaignFlagsSync { completed_flags: vec![], unlocked_locations: vec![] },
        NetMessage::PeerLocation {
            peer_id: 0,
            location_id: "Suburb01".into(),
            state: PeerLoadState::Settled,
        },
        NetMessage::FollowHostWarp { target_location_id: "Suburb01".into() },
        NetMessage::TutBarnStage { stage: TutBarnStageKind::Confirmed },
        NetMessage::GarageDoorSync { location_id: "TutHome".into(), z_cm: 0.0, open: false },
        summon,
        NetMessage::NpcVoiceLine {
            location_id: "Suburb01".into(),
            seq: 1,
            npc_class: "NPC".into(),
            speaker_is_bean: false,
            peer_id: 0,
            npc_pos: [0.0; 3],
            line_id: "hi".into(),
        },
        NetMessage::CutsceneStart {
            location_id: "Suburb01".into(),
            seq_name: "LS_Suburb01Intro".into(),
            skippable: true,
        },
        NetMessage::CutsceneReady { peer_id: 0, seq_name: "LS_Suburb01Intro".into() },
        NetMessage::CutsceneClock { seq_name: "LS_Suburb01Intro".into(), time_sec: 1.0 },
        NetMessage::CutsceneSkipVote {
            seq_name: "LS_Suburb01Intro".into(),
            peer_id: 0,
            voted: true,
        },
        NetMessage::CutsceneSkipVoteUpdate {
            seq_name: "LS_Suburb01Intro".into(),
            votes_cast: 1,
            votes_required: 2,
            voter_peers: vec![0],
        },
        NetMessage::CutsceneSkipCommit { seq_name: "LS_Suburb01Intro".into() },
        NetMessage::CutsceneEnded { seq_name: "LS_Suburb01Intro".into() },
    ];
    let mut seen_ids = BTreeSet::new();
    for msg in &all_variants {
        let id = msg.msg_type_id();
        assert!(seen_ids.insert(id), "duplicate NetMessage::msg_type_id {id}");
        let (ch, bytes) = encode_message(msg).expect("encode variant");
        let (hdr, back) = decode_message(&bytes).expect("decode variant");
        assert_eq!(hdr.channel, ch);
        assert_eq!(hdr.msg_type, id);
        assert_eq!(&back, msg);
    }
    assert_eq!(seen_ids.len(), all_variants.len());
}

#[test]
fn session_config_sandbox_defaults_and_clamping_helpers() {
    let cfg = SessionConfig::default();
    assert!(!cfg.free_shopping);
    assert!(!cfg.unlimited_lights);
    assert_eq!(PROTOCOL_VERSION, 2);
    assert_eq!(pose_flags::IS_FLYING, 1 << 6);
    assert_eq!(pose_flags::IS_FLIGHT_BOOST, 1 << 7);
    assert_eq!(pose_flags::IS_FLYING & pose_flags::IS_HIDDEN_IN_SCENE, 0);
    assert_eq!(pose_flags::IS_FLYING & pose_flags::IS_FLIGHT_BOOST, 0);
    assert_eq!(CoopConfig::default().flight_mode, FlightMode::Off);
    let partial_coop = CoopConfig::from_toml_str("max_players = 5\n").expect("coop serde default");
    assert_eq!(partial_coop.flight_mode, FlightMode::Off);
    assert!(!FlightMode::Off.is_enabled());
    assert!(!FlightMode::Off.has_sparkles());
    assert!(FlightMode::Plain.is_enabled());
    assert!(!FlightMode::Plain.has_sparkles());
    assert_eq!(FlightMode::Plain.to_pose_sparkle_u8(), 0);
    assert_eq!(FlightMode::Gold.to_pose_sparkle_u8(), 1);
    assert_eq!(FlightMode::Silver.to_pose_sparkle_u8(), 2);
    assert_eq!(FlightMode::Rgb.to_pose_sparkle_u8(), 3);
    assert_eq!(FlightMode::from_pose_sparkle_u8(0), FlightMode::Plain);
    assert_eq!(FlightMode::from_pose_sparkle_u8(1), FlightMode::Gold);
    assert_eq!(FlightMode::from_pose_sparkle_u8(2), FlightMode::Silver);
    assert_eq!(FlightMode::from_pose_sparkle_u8(3), FlightMode::Rgb);
    assert_eq!(FlightMode::from_pose_sparkle_u8(99), FlightMode::Plain);
    assert_eq!(FlightMode::Off.next(), FlightMode::Gold);
    assert_eq!(FlightMode::Gold.next(), FlightMode::Silver);
    assert_eq!(FlightMode::Silver.next(), FlightMode::Rgb);
    assert_eq!(FlightMode::Rgb.next(), FlightMode::Plain);
    assert_eq!(FlightMode::Plain.next(), FlightMode::Off);
    for m in FlightMode::ALL {
        assert_eq!(FlightMode::parse_str(m.as_str()), Some(m));
        assert_eq!(FlightMode::parse_str(m.label()), Some(m));
    }
    assert_eq!(FlightMode::parse_str("invalid"), None);
    let mut coop_cfg = CoopConfig::default();
    coop_cfg.flight_mode = FlightMode::Silver;
    let coop_toml = coop_cfg.to_toml_string().expect("coop toml");
    assert_eq!(CoopConfig::from_toml_str(&coop_toml).unwrap().flight_mode, FlightMode::Silver);
    assert_eq!(cfg.move_speed_pct, MIN_MOVE_SPEED_PCT);
    assert_eq!(cfg.sanitized_move_speed_pct(), 100);

    // Partial TOML deserialization fills sandbox fields via #[serde(default)]
    let partial: SessionConfig = toml::from_str("max_players = 6\n").expect("serde default");
    assert_eq!(partial.max_players, 6);
    assert!(!partial.free_shopping);
    assert!(!partial.unlimited_lights);
    assert_eq!(partial.move_speed_pct, 100);

    let low = SessionConfig { move_speed_pct: 25, ..SessionConfig::default() };
    let mid = SessionConfig { move_speed_pct: 150, ..SessionConfig::default() };
    let high = SessionConfig { move_speed_pct: 999, ..SessionConfig::default() };
    assert_eq!(low.sanitized_move_speed_pct(), 100);
    assert_eq!(mid.sanitized_move_speed_pct(), 150);
    assert_eq!(high.sanitized_move_speed_pct(), 200);

    assert_eq!(clamp_move_speed_pct(0), MIN_MOVE_SPEED_PCT);
    assert_eq!(clamp_move_speed_pct(99), MIN_MOVE_SPEED_PCT);
    assert_eq!(clamp_move_speed_pct(100), 100);
    assert_eq!(clamp_move_speed_pct(150), 150);
    assert_eq!(clamp_move_speed_pct(200), MAX_MOVE_SPEED_PCT);
    assert_eq!(clamp_move_speed_pct(u16::MAX), MAX_MOVE_SPEED_PCT);

    assert_eq!(clamp_cheat_coins(0), 0);
    assert_eq!(clamp_cheat_coins(1), 1);
    assert_eq!(clamp_cheat_coins(1_000), 1_000);
    assert_eq!(clamp_cheat_coins(MAX_CHEAT_GRANT_COINS), MAX_CHEAT_GRANT_COINS);
    assert_eq!(clamp_cheat_coins(MAX_CHEAT_GRANT_COINS + 1), MAX_CHEAT_GRANT_COINS);
    assert_eq!(clamp_cheat_coins(u32::MAX), MAX_CHEAT_GRANT_COINS);

    // Wire roundtrip with non-default sandbox settings
    let custom = SessionConfig {
        free_shopping: true,
        unlimited_lights: true,
        move_speed_pct: 200,
        time_of_day: TimeOfDayPreset::Snowy,
        ..SessionConfig::default()
    };
    let msg = NetMessage::SessionConfigSync(custom.clone());
    let (ch, bytes) = encode_message(&msg).expect("encode SessionConfigSync");
    assert_eq!(ch, Channel::ReliableNoNagle);
    let (_, back) = decode_message(&bytes).expect("decode SessionConfigSync");
    assert_eq!(back, NetMessage::SessionConfigSync(custom.clone()));

    // Late-joiner Welcome snapshot preserves active Time of Day preset.
    let welcome = NetMessage::Welcome {
        assigned_peer_id: 2,
        campaign_id: "coop_tod".into(),
        host_location_id: "School".into(),
        config: custom,
        peers: vec![],
    };
    let (_, wbytes) = encode_message(&welcome).expect("encode Welcome");
    let (_, wback) = decode_message(&wbytes).expect("decode Welcome");
    assert_eq!(wback, welcome);

    // TimeOfDayPreset helpers & parsing.
    assert_eq!(TimeOfDayPreset::default(), TimeOfDayPreset::Auto);
    for p in TimeOfDayPreset::ALL {
        assert_eq!(TimeOfDayPreset::parse_str(p.as_str()), Some(p));
        assert_eq!(TimeOfDayPreset::parse_str(p.label()), Some(p));
        assert_eq!(TimeOfDayPreset::parse_str(p.display_name()), Some(p));
    }
    assert_eq!(TimeOfDayPreset::parse_str("zone_default"), Some(TimeOfDayPreset::Auto));
    assert_eq!(TimeOfDayPreset::parse_str("dusk"), Some(TimeOfDayPreset::Evening));
    assert_eq!(TimeOfDayPreset::parse_str("invalid"), None);
}

#[test]
fn verified_shipping_catalogs_decorations_clothing_and_locations() {
    // 66 unique decoration styles, all valid, including Gold Tinsel and all 3 ValentinesLunar items
    assert_eq!(ALL_DECORATION_STYLES.len(), 66);
    let mut dec_set = BTreeSet::new();
    for &style in ALL_DECORATION_STYLES {
        assert!(dec_set.insert(style), "duplicate decoration style: {style}");
        assert!(
            is_valid_decoration_style_path(style),
            "decoration style failed validator: {style}"
        );
    }
    assert!(dec_set.contains(
        "/Game/Blueprints/DecorationData/Cables/DS_Cable_TinselGold.DS_Cable_TinselGold"
    ));
    assert!(dec_set.contains(
        "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_Lollipop_Heart.DS_Prop_Lollipop_Heart"
    ));
    assert!(dec_set.contains(
        "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart"
    ));
    assert!(dec_set.contains(
        "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern"
    ));

    // 36 unique clothing items: 11 CI_* + 23 CL_* + 2 PDA_CL_*
    assert_eq!(ALL_CLOTHING_ITEM_PATHS.len(), 36);
    let mut cloth_set = BTreeSet::new();
    let mut ci_count = 0usize;
    let mut cl_count = 0usize;
    let mut pda_cl_count = 0usize;
    for &(path, section) in ALL_CLOTHING_ITEM_PATHS {
        assert!(cloth_set.insert(path), "duplicate clothing item: {path}");
        assert!(
            is_valid_clothing_asset_path(path),
            "clothing item failed validator: {path}"
        );
        match section {
            0 => assert!(path.contains("/Body/"), "section 0 must be Body: {path}"),
            1 => assert!(path.contains("/Neck/"), "section 1 must be Neck: {path}"),
            2 => assert!(path.contains("/Head/"), "section 2 must be Head: {path}"),
            other => panic!("unexpected clothing section {other} for {path}"),
        }
        let stem = path.rsplit('/').next().unwrap().split('.').next().unwrap();
        if stem.starts_with("CI_") {
            ci_count += 1;
        } else if stem.starts_with("CL_") {
            cl_count += 1;
        } else if stem.starts_with("PDA_CL_") {
            pda_cl_count += 1;
        } else {
            panic!("unexpected clothing stem prefix: {stem}");
        }
    }
    assert_eq!(ci_count, 11);
    assert_eq!(cl_count, 23);
    assert_eq!(pda_cl_count, 2);
    assert!(cloth_set.contains(
        "/Game/Blueprints/Clothing/ClothingItems/Body/ElfSuit/PDA_CL_ElfSuit.PDA_CL_ElfSuit"
    ));
    assert!(cloth_set.contains(
        "/Game/Blueprints/Clothing/ClothingItems/Body/SantaSuit/PDA_CL_SantaSuit.PDA_CL_SantaSuit"
    ));
    assert!(!is_valid_clothing_asset_path(
        "/Game/Blueprints/Clothing/ClothingItems/Body/ElfSuit/PDA_CL_"
    ));

    // CoinLedgerCrdt authorizes PDA_CL_* clothing unlocks
    let mut ledger = CoinLedgerCrdt::new();
    ledger.collect(make_guid(10));
    assert!(ledger
        .authorize_purchase(
            "/Game/Blueprints/Clothing/ClothingItems/Body/SantaSuit/PDA_CL_SantaSuit.PDA_CL_SantaSuit",
            PurchaseKind::Clothing,
            0,
            false,
        )
        .is_ok());

    // 21 unique campaign locations
    assert_eq!(CAMPAIGN_LOCATIONS.len(), 21);
    let mut loc_set = BTreeSet::new();
    for &(id, display, sav_prefix) in CAMPAIGN_LOCATIONS {
        assert!(loc_set.insert(id), "duplicate location id: {id}");
        assert!(!display.is_empty());
        assert!(!sav_prefix.is_empty());
        assert!(is_known_location(id));
    }
}

#[test]
fn player_held_item_rel_scale_wire_roundtrip() {
    let msg = NetMessage::PlayerHeldItem {
        peer_id: 2,
        kind: HeldItemKind::Prop,
        mesh_path: Some("/Game/Meshes/Decorations/Props/TreeLight/SM_TreeLight.SM_TreeLight".into()),
        socket_name: "RightHand".into(),
        rel_pos: [0.0, -1.5, -22.0],
        rel_rot: [0.0, 0.0, -45.0],
        rel_scale: [0.5, 0.5, 0.5],
        bulb_palette: None,
        is_neon: false,
        mat_overrides: Vec::new(),
    };
    let (_ch, wire) = encode_message(&msg).expect("encode PlayerHeldItem with rel_scale");
    let (_hdr, decoded) = decode_message(&wire).expect("decode PlayerHeldItem with rel_scale");
    assert_eq!(decoded, msg);
}

#[test]
fn player_held_item_mat_overrides_wire_roundtrip() {
    let msg = NetMessage::PlayerHeldItem {
        peer_id: 1,
        kind: HeldItemKind::Ornament,
        mesh_path: Some("/Game/Meshes/Decorations/Ornaments/Ornament01_HiRes.Ornament01_HiRes".into()),
        socket_name: "RightHand".into(),
        rel_pos: [0.0; 3],
        rel_rot: [0.0; 3],
        rel_scale: [0.15, 0.15, 0.15],
        bulb_palette: None,
        is_neon: false,
        mat_overrides: vec![
            (0, "/Game/Meshes/Decorations/Ornaments/MI_OrnamentSimple_Red.MI_OrnamentSimple_Red".into()),
            (1, "/Game/Meshes/Decorations/Ornaments/MI_Ornament01.MI_Ornament01".into()),
        ],
    };
    let (_ch, wire) = encode_message(&msg).expect("encode PlayerHeldItem with mat_overrides");
    let (_hdr, decoded) = decode_message(&wire).expect("decode PlayerHeldItem with mat_overrides");
    assert_eq!(decoded, msg);
}
