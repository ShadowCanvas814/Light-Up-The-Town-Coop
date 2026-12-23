//! Offline unit tests for in-DLL co-op save isolation and gameplay sync.
//!
//! All filesystem tests operate exclusively in unique per-test temp directories under
//! `std::env::temp_dir()`; real `%LOCALAPPDATA%\LightUpTheTown\Saved\SaveGames\` is NEVER touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use lutt_gvas::lutt_ops::{extract_user_options, extract_user_summary, list_user_option_keys};
use lutt_gvas::{
    decode, encode, CustomVersion, GvasFile, GvasHeader, GvasString, PropertyTag, PropertyTypeName,
    PropertyValue,
};
use lutt_protocol::messages::NetMessage;

use crate::sync::save_isolation::*;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);
static GLOBAL_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

struct GlobalSyncTestGuard {
    _ui: std::sync::MutexGuard<'static, ()>,
    _sync: std::sync::MutexGuard<'static, ()>,
}

fn lock_global_sync_tests() -> GlobalSyncTestGuard {
    let _ui = crate::ui::COOP_UI_TEST_MUTEX
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _sync = GLOBAL_LIFECYCLE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    GlobalSyncTestGuard { _ui, _sync }
}

struct SaveIsolationResetGuard;

impl Drop for SaveIsolationResetGuard {
    fn drop(&mut self) {
        let _ = leave_coop_campaign(None);
        set_save_games_dir_override(None);
        let mut msgs = Vec::new();
        crate::sync::sync_session_state(
            None,
            false,
            true,
            0,
            lutt_protocol::messages::TravelMode::FreeRoam,
            true,
            &mut msgs,
        );
    }
}

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(tag: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("lutt_sync_iso_test_{tag}_{pid}_{seq}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp sandbox");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn synthetic_header(class_name: &str) -> GvasHeader {
    GvasHeader {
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
            guid: [0x11; 16],
            version: 1,
        }],
        save_game_class_name: GvasString::from(class_name),
        header_prefix_byte: 0,
    }
}

fn make_master_sav() -> Vec<u8> {
    let f = GvasFile {
        header: synthetic_header("/Game/Blueprints/SaveGame/Save_Master.Save_Master_C"),
        properties: vec![PropertyTag {
            name: GvasString::from("UserSaves"),
            type_name: PropertyTypeName {
                name: GvasString::from("ArrayProperty"),
                inners: vec![PropertyTypeName::simple("StrProperty")],
            },
            flags: 0,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Array(vec![PropertyValue::Str(GvasString::from("user_0"))]),
        }],
        trailer: vec![0, 0, 0, 0],
    };
    encode(&f)
}

fn make_user_sav(
    location: &str,
    unlocked: &[&str],
    res_pct: f64,
    sfx_vol: f64,
) -> Vec<u8> {
    let opt_struct_type = PropertyTypeName {
        name: GvasString::from("StructProperty"),
        inners: vec![PropertyTypeName {
            name: GvasString::from("Struct_OptionSave"),
            inners: vec![PropertyTypeName::simple(
                "/Game/UserInterface/Options/SaveGame/Struct_OptionSave",
            )],
        }],
    };
    let res_val = build_struct_option_save_value("", res_pct, 0, false, [0, 0, 0, 255], [0.0; 3], "");
    let sfx_val = build_struct_option_save_value("", sfx_vol, 0, true, [0, 0, 0, 255], [0.0; 3], "");

    let f = GvasFile {
        header: synthetic_header("/Game/Blueprints/SaveGame/Save_User.Save_User_C"),
        properties: vec![
            PropertyTag {
                name: GvasString::from("SaveSystemVersion"),
                type_name: PropertyTypeName::simple("IntProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Int32(1),
            },
            PropertyTag {
                name: GvasString::from("CurrentLocation"),
                type_name: PropertyTypeName::simple("StrProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Str(GvasString::from(location)),
            },
            PropertyTag {
                name: GvasString::from("UnlockedLocations"),
                type_name: PropertyTypeName {
                    name: GvasString::from("ArrayProperty"),
                    inners: vec![PropertyTypeName::simple("StrProperty")],
                },
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Array(
                    unlocked
                        .iter()
                        .map(|s| PropertyValue::Str(GvasString::from(*s)))
                        .collect(),
                ),
            },
            PropertyTag {
                name: GvasString::from("UserOptions"),
                type_name: PropertyTypeName {
                    name: GvasString::from("MapProperty"),
                    inners: vec![PropertyTypeName::simple("StrProperty"), opt_struct_type],
                },
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Map {
                    keys_to_remove: Vec::new(),
                    entries: vec![
                        (PropertyValue::Str(GvasString::from("ResolutionPercent")), res_val),
                        (PropertyValue::Str(GvasString::from("volume_sfx")), sfx_val),
                    ],
                },
            },
        ],
        trailer: vec![0, 0, 0, 0],
    };
    encode(&f)
}

fn make_level_sav(slot_name: &str) -> Vec<u8> {
    let f = GvasFile {
        header: synthetic_header("/Game/Blueprints/SaveGame/Save_Level.Save_Level_C"),
        properties: vec![PropertyTag {
            name: GvasString::from("SaveSlotName"),
            type_name: PropertyTypeName::simple("StrProperty"),
            flags: 0,
            array_index: None,
            property_guid: None,
            extensions: None,
            value: PropertyValue::Str(GvasString::from(slot_name)),
        }],
        trailer: vec![0, 0, 0, 0],
    };
    encode(&f)
}

fn read_option_float(gvas: &GvasFile, key: &str) -> Option<f64> {
    let tag = extract_user_options(gvas)?;
    let PropertyValue::Map { entries, .. } = tag.value else {
        return None;
    };
    let (_, val) = entries
        .iter()
        .find(|(k, _)| matches!(k, PropertyValue::Str(s) if s.as_str() == key))?;
    let PropertyValue::Struct(fields) = val else {
        return None;
    };
    fields.iter().find_map(|f| match &f.value {
        PropertyValue::Double(v) if f.name.as_str().starts_with("Float_11_") => Some(*v),
        _ => None,
    })
}

#[test]
fn path_traversal_and_slot_validation_rejects_all_escapes() {
    let bad_slots = [
        "",
        "   ",
        "..",
        "../user_0",
        "Coop/../../user_0",
        "C:\\Users\\evil\\user_0",
        "user_0:ads",
        "/user_0",
        "\\user_0",
        "user_0/",
        "a//b",
        "user_0\0tail",
        "bad\nname",
        "CON",
        "NUL.sav",
        "slot*wild",
        "trailing.",
        "trailing ",
    ];
    for s in bad_slots {
        assert!(validate_slot_name(s).is_err(), "must reject slot {s:?}");
    }
    assert_eq!(validate_slot_name("user_0").unwrap(), "user_0");
    assert_eq!(
        validate_slot_name("Coop\\slot_1\\user_0").unwrap(),
        "Coop/slot_1/user_0"
    );

    for bad_cid in ["", "..", "a/b", "a\\b", "c:d", "_guest_cache", "_blocked", ".dot", "COM1"] {
        assert!(validate_campaign_id(bad_cid).is_err(), "must reject cid {bad_cid:?}");
    }
    assert_eq!(validate_campaign_id("slot_1-xmas").unwrap(), "slot_1-xmas");

    for bad_file in ["../user_0.sav", "Coop/user_0.sav", "user_0.txt", ".sav", "user_0"] {
        assert!(
            validate_bundle_file_name(bad_file).is_err(),
            "must reject bundle file {bad_file:?}"
        );
    }
    assert_eq!(
        validate_bundle_file_name("Suburb01Edit_0.sav").unwrap(),
        "Suburb01Edit_0.sav"
    );
}

#[test]
fn dual_defense_rewrite_and_path_guard_enforces_solo_readonly() {
    // Inactive -> solo passthrough, traversal still rejected
    assert_eq!(
        evaluate_save_game_path_guard("user_0", None),
        SavePathDecision::PassThrough { already_isolated: false }
    );
    assert!(matches!(
        evaluate_save_game_path_guard("../user_0", None),
        SavePathDecision::Rejected { .. }
    ));

    // Active Host -> Layer 1 rewrites once, Layer 2 confirms isolation or catches raw bypasses
    let prefix = "Coop/slot_1";
    assert_eq!(
        rewrite_slot_name_if_active("user_0", prefix).unwrap(),
        RewriteOutcome::Rewritten("Coop/slot_1/user_0".to_string())
    );
    assert_eq!(
        rewrite_slot_name_if_active("Coop/slot_1/user_0", prefix).unwrap(),
        RewriteOutcome::AlreadyIsolated("Coop/slot_1/user_0".to_string())
    );
    assert!(matches!(
        rewrite_slot_name_if_active("Coop/slot_2/user_0", prefix),
        Err(SaveIsolationError::SoloOrCrossCampaignBlocked(_))
    ));
    assert_eq!(
        evaluate_save_game_path_guard("Coop/slot_1/user_0", Some(prefix)),
        SavePathDecision::PassThrough { already_isolated: true }
    );
    assert_eq!(
        evaluate_save_game_path_guard("user_0", Some(prefix)),
        SavePathDecision::Redirected("Coop/slot_1/user_0".to_string())
    );
    assert!(matches!(
        evaluate_save_game_path_guard("Coop/slot_2/user_0", Some(prefix)),
        SavePathDecision::Rejected { .. }
    ));
}

#[test]
fn save_games_dir_honors_test_root_and_saveddirsuffix() {
    let app = Path::new(r"C:\Users\Player\AppData\Local");
    let test_root = Path::new(r"C:\Temp\lutt_bg_root");
    assert_eq!(
        resolve_save_games_dir_from(Some(test_root), Some("BgP3"), Some(app)),
        PathBuf::from(r"C:\Temp\lutt_bg_root\SaveGames")
    );
    assert_eq!(
        resolve_save_games_dir_from(Some(Path::new(r"C:\Temp\SaveGames")), None, Some(app)),
        PathBuf::from(r"C:\Temp\SaveGames")
    );
    assert_eq!(
        resolve_save_games_dir_from(None, Some("BgVerifyP3"), Some(app)),
        PathBuf::from(r"C:\Users\Player\AppData\Local\LightUpTheTown\SavedBgVerifyP3\SaveGames")
    );
    assert_eq!(
        resolve_save_games_dir_from(None, Some("../escape"), Some(app)),
        PathBuf::from(r"C:\Users\Player\AppData\Local\LightUpTheTown\Saved\SaveGames")
    );
    assert_eq!(
        parse_saved_dir_suffix_from_args(["game.exe", "-saveddirsuffix=BgP3"]).as_deref(),
        Some("BgP3")
    );
    assert_eq!(
        parse_saved_dir_suffix_from_args(["game.exe", "-SavedDirSuffix", "IsoTest"]).as_deref(),
        Some("IsoTest")
    );
}

#[test]
fn gvas_user_options_graft_and_reverse_mirror() {
    let sb = TempSandbox::new("gvas_opts");
    let save_dir = sb.path();
    let coop_dir = coop_campaign_dir(save_dir, "slot_alpha").unwrap();
    fs::create_dir_all(&coop_dir).unwrap();

    let solo_bytes = make_user_sav("Tutorial_Home", &["Tutorial_Home"], 100.0, 0.85);
    let coop_bytes = make_user_sav("Midtown01", &["Tutorial_Home", "Midtown01"], 55.0, 0.25);
    fs::write(save_dir.join("user_0.sav"), &solo_bytes).unwrap();
    fs::write(coop_dir.join("user_0.sav"), &coop_bytes).unwrap();

    // Graft local solo UserOptions into co-op user_0.sav
    assert!(graft_local_user_options_into_coop(save_dir, &coop_dir).unwrap());
    let grafted = decode(&fs::read(coop_dir.join("user_0.sav")).unwrap()).unwrap();
    assert_eq!(extract_user_summary(&grafted).current_location, "Midtown01");
    assert_eq!(read_option_float(&grafted, "ResolutionPercent"), Some(100.0));
    assert_eq!(read_option_float(&grafted, "volume_sfx"), Some(0.85));
    // Solo file untouched by graft
    assert_eq!(fs::read(save_dir.join("user_0.sav")).unwrap(), solo_bytes);

    // Reverse mirror a vanilla option edit back to solo user_0.sav
    let new_res = build_struct_option_save_value("", 75.0, 0, false, [0, 0, 0, 255], [0.0; 3], "");
    assert!(mirror_user_option_to_solo(save_dir, "ResolutionPercent", new_res).unwrap());
    let solo_after = decode(&fs::read(save_dir.join("user_0.sav")).unwrap()).unwrap();
    assert_eq!(read_option_float(&solo_after, "ResolutionPercent"), Some(75.0));
    assert_eq!(read_option_float(&solo_after, "volume_sfx"), Some(0.85));
    assert_eq!(extract_user_summary(&solo_after).current_location, "Tutorial_Home");

    // Mod-internal option keys MUST NEVER pollute solo user_0.sav
    let mod_val = build_struct_option_save_value("on", 1.0, 1, true, [0; 4], [0.0; 3], "");
    assert!(!mirror_user_option_to_solo(save_dir, "LUTT_MOD_MOUSE_INVERT_Y", mod_val.clone()).unwrap());
    assert!(!mirror_user_option_to_solo(save_dir, "LUTT_COOP_MAX_PLAYERS", mod_val).unwrap());
    let keys = list_user_option_keys(&decode(&fs::read(save_dir.join("user_0.sav")).unwrap()).unwrap());
    assert_eq!(keys, vec!["ResolutionPercent".to_string(), "volume_sfx".to_string()]);
}

#[test]
fn catalog_crud_create_clone_list_and_delete() {
    let sb = TempSandbox::new("catalog_crud");
    let save_dir = sb.path();

    let solo_master = make_master_sav();
    let solo_user = make_user_sav("Suburb01Edit", &["Tutorial_Home", "Suburb01Edit", "Midtown01"], 90.0, 0.7);
    let solo_level = make_level_sav("Tutorial_Home_0");
    fs::write(save_dir.join("MasterSaveData.sav"), &solo_master).unwrap();
    fs::write(save_dir.join("user_0.sav"), &solo_user).unwrap();
    fs::write(save_dir.join("Tutorial_Home_0.sav"), &solo_level).unwrap();

    assert!(list_slots_in(save_dir).unwrap().is_empty());

    let s1 = create_slot_in(save_dir, "slot_1", "Cozy Winter Town", 76561198000000001).unwrap();
    assert_eq!(s1.campaign_id, "slot_1");
    assert!(!s1.cloned_from_solo);
    assert!(matches!(
        create_slot_in(save_dir, "slot_1", "Dup", 1),
        Err(SaveIsolationError::SlotAlreadyExists(_))
    ));

    let s2 = clone_solo_to_slot_in(save_dir, "slot_2", "Solo Clone", 76561198000000001).unwrap();
    assert!(s2.cloned_from_solo);
    assert_eq!(s2.current_location, "Suburb01Edit");
    assert_eq!(s2.unlocked_locations_count, 3);
    let slot2_dir = coop_campaign_dir(save_dir, "slot_2").unwrap();
    assert_eq!(fs::read(slot2_dir.join("MasterSaveData.sav")).unwrap(), solo_master);
    assert_eq!(fs::read(slot2_dir.join("user_0.sav")).unwrap(), solo_user);
    assert_eq!(fs::read(slot2_dir.join("Tutorial_Home_0.sav")).unwrap(), solo_level);

    // Solo saves remain 100% byte-identical
    assert_eq!(fs::read(save_dir.join("MasterSaveData.sav")).unwrap(), solo_master);
    assert_eq!(fs::read(save_dir.join("user_0.sav")).unwrap(), solo_user);
    assert_eq!(fs::read(save_dir.join("Tutorial_Home_0.sav")).unwrap(), solo_level);

    let all = list_slots_in(save_dir).unwrap();
    assert_eq!(all.len(), 2);

    assert!(delete_slot_in(save_dir, "slot_2", false).unwrap());
    assert!(!slot2_dir.exists());
    assert!(!delete_slot_in(save_dir, "slot_2", false).unwrap());
    assert_eq!(list_slots_in(save_dir).unwrap().len(), 1);
}

#[test]
fn zstd_bootstrap_bundle_roundtrip_strips_host_grafts_guest_and_rejects_tamper() {
    let host_sb = TempSandbox::new("bundle_host");
    let guest_sb = TempSandbox::new("bundle_guest");

    // Host populates Coop/winter_coop/
    let host_dir = coop_campaign_dir(host_sb.path(), "winter_coop").unwrap();
    fs::create_dir_all(&host_dir).unwrap();
    fs::write(host_dir.join("MasterSaveData.sav"), make_master_sav()).unwrap();
    fs::write(
        host_dir.join("user_0.sav"),
        make_user_sav("Midtown01", &["Tutorial_Home", "Midtown01"], 60.0, 0.2),
    )
    .unwrap();
    fs::write(host_dir.join("Midtown01_0.sav"), make_level_sav("Midtown01_0")).unwrap();

    // Pack zstd bundle and verify Host UserOptions are stripped inside stream
    let zstd_bytes = pack_bootstrap_bundle_in(host_sb.path(), "winter_coop").unwrap();
    let raw_uncompressed = zstd::stream::decode_all(zstd_bytes.as_slice()).unwrap();
    assert!(raw_uncompressed.starts_with(b"LUTTSAV1"));

    // Stream through NetMessage::SaveBundleChunk & reassemble out-of-order
    let chunks = split_bundle_into_net_chunks(42, "winter_coop", &zstd_bytes, 1024).unwrap();
    assert!(!chunks.is_empty());
    let mut asm = BootstrapChunkAssembler::new();
    let mut reassembled = None;
    for msg in chunks.into_iter().rev() {
        if let NetMessage::SaveBundleChunk {
            transfer_id,
            campaign_id,
            chunk_index,
            total_chunks,
            compressed_bytes,
            ..
        } = msg
        {
            if let Some(done) = asm
                .push_chunk(transfer_id, &campaign_id, chunk_index, total_chunks, compressed_bytes)
                .unwrap()
            {
                reassembled = Some(done);
            }
        }
    }
    let (cid, wire_bytes) = reassembled.expect("bundle reassembled");
    assert_eq!(cid, "winter_coop");
    assert_eq!(wire_bytes, zstd_bytes);

    // Guest has own solo user_0.sav + a stale file in guest cache
    let guest_solo = make_user_sav("Tutorial_Home", &["Tutorial_Home"], 125.0, 0.95);
    fs::write(guest_sb.path().join("user_0.sav"), &guest_solo).unwrap();
    let (stale_cache_dir, _) =
        guest_cache_dir_and_prefix(guest_sb.path(), 76561198000000009, "winter_coop").unwrap();
    fs::create_dir_all(&stale_cache_dir).unwrap();
    fs::write(stale_cache_dir.join("StaleOldZone_0.sav"), make_level_sav("StaleOldZone_0")).unwrap();

    // Unpack atomically into Guest cache (without mutating global active flag)
    let info = unpack_bootstrap_bundle_in(
        guest_sb.path(),
        76561198000000009,
        "winter_coop",
        &wire_bytes,
        false,
    )
    .unwrap();
    assert_eq!(info.rel_prefix, "Coop/_guest_cache/76561198000000009_winter_coop");
    assert!(info.user_options_grafted);
    assert_eq!(info.files_written.len(), 3);
    assert!(!stale_cache_dir.join("StaleOldZone_0.sav").exists());

    // Guest cache user_0.sav has Host campaign progress + Guest UserOptions!
    let unpacked_user = decode(&fs::read(info.cache_dir.join("user_0.sav")).unwrap()).unwrap();
    assert_eq!(extract_user_summary(&unpacked_user).current_location, "Midtown01");
    assert_eq!(read_option_float(&unpacked_user, "ResolutionPercent"), Some(125.0));
    assert_eq!(read_option_float(&unpacked_user, "volume_sfx"), Some(0.95));
    // Guest solo user_0.sav stays 100% untouched
    assert_eq!(fs::read(guest_sb.path().join("user_0.sav")).unwrap(), guest_solo);

    // Tampered / traversal bundle is rejected cleanly before writing anything
    let mut bad_env = b"LUTTSAV1".to_vec();
    bad_env.extend_from_slice(&1u16.to_le_bytes());
    bad_env.extend_from_slice(&4u16.to_le_bytes());
    bad_env.extend_from_slice(b"evil");
    bad_env.extend_from_slice(&1u16.to_le_bytes());
    let evil_name = b"../pwn.sav";
    bad_env.extend_from_slice(&(evil_name.len() as u16).to_le_bytes());
    bad_env.extend_from_slice(evil_name);
    bad_env.extend_from_slice(&4u32.to_le_bytes());
    bad_env.extend_from_slice(b"GVAS");
    bad_env.extend_from_slice(&0u64.to_le_bytes());
    let bad_zstd = zstd::stream::encode_all(bad_env.as_slice(), 1).unwrap();
    assert!(unpack_bootstrap_bundle_in(guest_sb.path(), 99, "evil", &bad_zstd, false).is_err());
    assert!(!guest_sb.path().join("pwn.sav").exists());
}

#[test]
fn lifecycle_enter_leave_active_delete_guard_and_status_json() {
    let _guard = lock_global_sync_tests();
    let _reset = SaveIsolationResetGuard;
    let sb = TempSandbox::new("lifecycle");
    set_save_games_dir_override(Some(sb.path().to_path_buf()));

    let _ = leave_coop_campaign(None);
    assert!(!is_coop_save_active());
    assert_eq!(active_campaign_id(), None);

    create_slot("slot_life", "Lifecycle Test", 12345).unwrap();
    let entered = enter_coop_campaign("slot_life").unwrap();
    assert_eq!(entered.rel_prefix, "Coop/slot_life");
    assert!(is_coop_save_active());
    assert_eq!(active_campaign_id().as_deref(), Some("slot_life"));

    // Active slot cannot be deleted while in use
    assert!(matches!(
        delete_slot("slot_life"),
        Err(SaveIsolationError::SlotCurrentlyActive(_))
    ));

    // status_json serializes cleanly with live telemetry
    let json_val: serde_json::Value =
        serde_json::from_str(&status_json()).expect("valid status_json");
    assert_eq!(json_val["coop_save_active"], true);
    assert_eq!(json_val["mode"], "host");
    assert_eq!(json_val["active_campaign_id"], "slot_life");
    assert_eq!(json_val["slot_count"], 1);

    let rep = leave_coop_campaign(None).unwrap();
    assert!(rep.was_active);
    assert_eq!(rep.previous_campaign_id.as_deref(), Some("slot_life"));
    assert!(!is_coop_save_active());
    assert_eq!(active_campaign_id(), None);

    // Idempotent second leave
    let rep2 = leave_coop_campaign(None).unwrap();
    assert!(!rep2.was_active);

    // Slot can now be deleted cleanly
    assert!(delete_slot("slot_life").unwrap());

    // Verify top-level pack_bootstrap_bundle + unpack_bootstrap_bundle activates guest cache
    create_slot("slot_guest_rt", "Host World", 9001).unwrap();
    let host_dir = coop_campaign_dir(sb.path(), "slot_guest_rt").unwrap();
    fs::write(host_dir.join("MasterSaveData.sav"), make_master_sav()).unwrap();
    fs::write(
        host_dir.join("user_0.sav"),
        make_user_sav("Suburb01Edit", &["Tutorial_Home", "Suburb01Edit"], 50.0, 0.3),
    )
    .unwrap();
    fs::write(
        sb.path().join("user_0.sav"),
        make_user_sav("Tutorial_Home", &["Tutorial_Home"], 110.0, 0.9),
    )
    .unwrap();

    let packed = pack_bootstrap_bundle("slot_guest_rt").unwrap();
    let guest_info = unpack_bootstrap_bundle(76561198000000777, "slot_guest_rt", &packed).unwrap();
    assert!(guest_info.user_options_grafted);
    assert!(is_coop_save_active());
    assert_eq!(active_campaign_id().as_deref(), Some("slot_guest_rt"));
    assert_eq!(
        active_rel_prefix().as_deref(),
        Some("Coop/_guest_cache/76561198000000777_slot_guest_rt")
    );
    let gjson: serde_json::Value = serde_json::from_str(&status_json()).unwrap();
    assert_eq!(gjson["mode"], "guest_cache");
    assert_eq!(gjson["host_steam_id"], 76561198000000777u64);

    let g_leave = leave_coop_campaign(None).unwrap();
    assert!(g_leave.was_active);
    assert!(!is_coop_save_active());
    set_save_games_dir_override(None);
}

#[test]
fn get_save_game_path_aob_parses_and_real_solo_user_save_readonly_bundle_graft() {
    let parsed = lutt_ue5::aob::parse_pattern(GET_SAVE_GAME_PATH_AOB).expect("valid AOB");
    assert_eq!(parsed.len(), 60);
    assert_eq!(GET_SAVE_GAME_PATH_EXPECTED_RVA, 0x03a1_ca80);

    // Strictly READ-ONLY check against real workstation user_0.sav (if installed) in TempSandbox
    let Some(local_app) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let real_user = PathBuf::from(local_app)
        .join("LightUpTheTown")
        .join("Saved")
        .join("SaveGames")
        .join("user_0.sav");
    if !real_user.is_file() {
        return;
    }
    let orig_bytes = fs::read(&real_user).expect("read-only read real user_0.sav");
    let sb = TempSandbox::new("real_ro_graft");
    fs::write(sb.path().join("user_0.sav"), &orig_bytes).unwrap();
    let host_dir = coop_campaign_dir(sb.path(), "real_slot").unwrap();
    fs::create_dir_all(&host_dir).unwrap();
    fs::write(host_dir.join("user_0.sav"), &orig_bytes).unwrap();

    let packed = pack_bootstrap_bundle_in(sb.path(), "real_slot").unwrap();
    let info = unpack_bootstrap_bundle_in(sb.path(), 42, "real_slot", &packed, false).unwrap();
    assert!(info.user_options_grafted);
    let unpacked = decode(&fs::read(info.cache_dir.join("user_0.sav")).unwrap()).unwrap();
    assert_eq!(extract_user_summary(&unpacked).user_options_count, 16);
    assert_eq!(extract_user_summary(&unpacked).level_saves_keys_to_remove, 2);

    // Verify real solo save on disk was NEVER modified
    assert_eq!(fs::read(&real_user).unwrap(), orig_bytes);
}

#[test]
fn sync_session_state_exit_resets_proxies_and_reconnect_restores_peer_tracking() {
    let _guard = lock_global_sync_tests();
    let _reset = SaveIsolationResetGuard;
    let mut out_msgs = Vec::new();
    let mut out_toasts = Vec::new();

    // Enter session as Guest (#1) in Suburb01 and track Host (#0) proxy.
    crate::sync::sync_session_state(
        None,
        true,
        false,
        1,
        lutt_protocol::messages::TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    let _ = crate::sync::execute_gameplay_rpc(
        None,
        crate::sync::GameplayRpcOp::EnterWorld {
            location: Some("Suburb01".to_string()),
        },
        &mut out_msgs,
        &mut out_toasts,
    );
    crate::sync::handle_net_message(
        None,
        0,
        "HostSoak",
        &NetMessage::PeerLocation {
            peer_id: 0,
            location_id: "Suburb01".to_string(),
            state: lutt_protocol::messages::PeerLoadState::Settled,
        },
        &mut out_msgs,
        &mut out_toasts,
    );
    let _ = crate::sync::tick_gameplay(None, 0.05, &mut out_msgs, &mut out_toasts);
    assert_eq!(crate::sync::snapshot_gameplay_sync().proxies.active_proxy_count, 1);

    // Leaving session MUST reset proxies before clearing so zero zombie proxies remain.
    out_msgs.clear();
    crate::sync::sync_session_state(
        None,
        false,
        true,
        0,
        lutt_protocol::messages::TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    assert_eq!(crate::sync::snapshot_gameplay_sync().proxies.active_proxy_count, 0);

    // Reconnecting in Suburb01 and receiving PeerLocation(0, Suburb01, Settled) immediately
    // repopulates Host proxy tracking on next tick.
    crate::sync::sync_session_state(
        None,
        true,
        false,
        1,
        lutt_protocol::messages::TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    crate::sync::handle_net_message(
        None,
        0,
        "HostSoak",
        &NetMessage::PeerLocation {
            peer_id: 0,
            location_id: "Suburb01".to_string(),
            state: lutt_protocol::messages::PeerLoadState::Settled,
        },
        &mut out_msgs,
        &mut out_toasts,
    );
    let _ = crate::sync::tick_gameplay(None, 0.05, &mut out_msgs, &mut out_toasts);
    let snap = crate::sync::snapshot_gameplay_sync();
    assert_eq!(snap.proxies.active_proxy_count, 1);
    assert!(snap.proxies.peers.iter().any(|p| p.peer_id == 0 && p.settled && p.zone == "Suburb01"));

    // Clean up global singleton state for subsequent tests.
    crate::sync::sync_session_state(
        None,
        false,
        true,
        0,
        lutt_protocol::messages::TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
}

#[test]
fn p1_8_utf8_multibyte_slot_names_do_not_panic_save_isolation() {
    // Previously `slot[..prefix_with_slash.len()]` panicked when a multi-byte UTF-8 char
    // straddled byte index 5 (`"Coop/".len()`).
    for slot in [
        "aaaa\u{1F384}",
        "Coop\u{1F384}/user_0",
        "\u{1F384}\u{1F385}/save_0",
        "ééé_slot",
    ] {
        let rewritten = rewrite_slot_name_if_active(slot, "Coop/winter");
        assert!(rewritten.is_ok(), "unexpected error for {slot:?}: {rewritten:?}");
        let decision = evaluate_save_game_path_guard(slot, Some("Coop/winter"));
        assert!(
            matches!(decision, SavePathDecision::Redirected { .. }),
            "expected Redirected for {slot:?}, got {decision:?}"
        );
    }
}

#[test]
fn bootstrap_bundle_audit_chunk_caps_byte_caps_and_campaign_mismatch() {
    use crate::sync::bootstrap_bundle::{MAX_BOOTSTRAP_CHUNKS, MAX_BOOTSTRAP_COMPRESSED_BYTES};

    let mut asm = BootstrapChunkAssembler::new();
    // 1. Rejects total_chunks > MAX_BOOTSTRAP_CHUNKS (e.g. u16::MAX DoS).
    assert!(asm
        .push_chunk(1, "slot_a", 0, MAX_BOOTSTRAP_CHUNKS + 1, vec![1, 2, 3])
        .is_err());
    assert!(asm.push_chunk(1, "slot_a", 0, u16::MAX, vec![1, 2, 3]).is_err());

    // 2. Rejects accumulated compressed_bytes exceeding MAX_BOOTSTRAP_COMPRESSED_BYTES.
    let big_chunk = vec![0xAA; (MAX_BOOTSTRAP_COMPRESSED_BYTES / 2) + 1024];
    assert!(asm
        .push_chunk(2, "slot_a", 0, 2, big_chunk.clone())
        .unwrap()
        .is_none());
    assert!(
        asm.push_chunk(2, "slot_a", 1, 2, big_chunk).is_err(),
        "accumulated compressed bytes exceeding cap must be rejected"
    );

    // 3. Rejects unpack when envelope's embedded campaign_id differs from expected campaign_id.
    let host_sb = TempSandbox::new("cid_mismatch_host");
    let guest_sb = TempSandbox::new("cid_mismatch_guest");
    let host_dir = coop_campaign_dir(host_sb.path(), "real_town").unwrap();
    fs::create_dir_all(&host_dir).unwrap();
    fs::write(host_dir.join("MasterSaveData.sav"), make_master_sav()).unwrap();
    let packed = pack_bootstrap_bundle_in(host_sb.path(), "real_town").unwrap();

    let mismatch =
        unpack_bootstrap_bundle_in(guest_sb.path(), 77, "different_town", &packed, false);
    assert!(
        mismatch.is_err(),
        "unpack must reject mismatched embedded campaign_id"
    );
}

#[test]
fn audit_3p4p_01_host_star_relay_stamps_authoritative_peer_id_and_scrim_is_opaque() {
    use lutt_protocol::hash_location_id;
    use lutt_protocol::messages::{AnimMontageId, HeldItemKind, PlayerPose, TravelMode};

    // Co-op UI outer scrim should be fully opaque (1.0).
    assert!(
        (crate::ui::registry::COLOR_SCRIM.a - 1.0).abs() < 1e-6,
        "ui::registry::COLOR_SCRIM.a={}",
        crate::ui::registry::COLOR_SCRIM.a
    );

    let _guard = lock_global_sync_tests();
    let _reset = SaveIsolationResetGuard;
    let mut out_msgs = Vec::new();
    let mut out_toasts = Vec::new();

    // Host session with Guests 1, 2, 3 connected in Suburb01.
    crate::sync::sync_session_state(None, true, true, 0, TravelMode::FreeRoam, true, &mut out_msgs);
    let _ = crate::sync::execute_gameplay_rpc(
        None,
        crate::sync::GameplayRpcOp::EnterWorld {
            location: Some("Suburb01".to_string()),
        },
        &mut out_msgs,
        &mut out_toasts,
    );
    for pid in [1u8, 2, 3] {
        crate::sync::on_peer_connected(pid, &mut out_msgs);
    }
    out_msgs.clear();

    // Even if newly-connected Peer 2 temporarily sent a stale `peer_id: 1` before processing
    // Welcome, Host MUST stamp authoritative `peer_id: 2` when relaying to Peers 1 and 3.
    let sub_hash = hash_location_id("Suburb01");
    assert!(crate::sync::handle_net_message(
        None,
        2,
        "Guest2",
        &NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: sub_hash,
            pos: [333.0, 444.0, 50.0],
            yaw_i16: 0,
            vel: [0, 0, 0],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        }),
        &mut out_msgs,
        &mut out_toasts,
    ));
    assert!(crate::sync::handle_net_message(
        None,
        2,
        "Guest2",
        &NetMessage::PlayerAnimEvent {
            peer_id: 1,
            location_id_hash: sub_hash,
            montage: AnimMontageId::Throw01,
            play_rate: 1.0,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    assert!(crate::sync::handle_net_message(
        None,
        2,
        "Guest2",
        &NetMessage::PlayerHeldItem {
            peer_id: 1,
            kind: HeldItemKind::Neon,
            mesh_path: None,
            socket_name: String::new(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.64, 0.64, 0.64],
            bulb_palette: None,
            is_neon: true,
            mat_overrides: Vec::new(),
        },
        &mut out_msgs,
        &mut out_toasts,
    ));

    // Relayed to peers 1 and 3 (never echoed back to peer 2), all stamped with `peer_id == 2`.
    let relayed_to_1: Vec<&NetMessage> = out_msgs
        .iter()
        .filter(|(t, _)| *t == Some(1))
        .map(|(_, m)| m)
        .collect();
    let relayed_to_3: Vec<&NetMessage> = out_msgs
        .iter()
        .filter(|(t, _)| *t == Some(3))
        .map(|(_, m)| m)
        .collect();
    assert!(out_msgs.iter().all(|(t, _)| *t != Some(2)));
    assert_eq!(relayed_to_1.len(), 3);
    assert_eq!(relayed_to_3.len(), 3);
    assert!(relayed_to_1
        .iter()
        .any(|m| matches!(m, NetMessage::PlayerPose(p) if p.peer_id == 2)));
    assert!(relayed_to_1
        .iter()
        .any(|m| matches!(m, NetMessage::PlayerAnimEvent { peer_id: 2, .. })));
    assert!(relayed_to_1
        .iter()
        .any(|m| matches!(m, NetMessage::PlayerHeldItem { peer_id: 2, .. })));

    // Clean up global singleton state.
    out_msgs.clear();
    crate::sync::sync_session_state(None, false, true, 0, TravelMode::FreeRoam, true, &mut out_msgs);
}

// ============================================================================
// Multi-player synchronization and stress test suites:
// ============================================================================

const TEST_CABLE_CLASS: &str =
    "/Game/Blueprints/Cables/BP_Decoration_Cable.BP_Decoration_Cable_C";
const TEST_ORNAMENT_CLASS: &str =
    "/Game/Blueprints/Decorations/BP_Decoration_Ornament.BP_Decoration_Ornament_C";
const TEST_PROP_CLASS: &str =
    "/Game/Blueprints/Decorations/BP_Decoration_Prop.BP_Decoration_Prop_C";
const TEST_STYLE_WARM_WHITE: &str =
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
const TEST_STYLE_NEON: &str =
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon";
const TEST_STYLE_LUNAR_LANTERN: &str =
    "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern";
const TEST_STYLE_NEON_HEART: &str =
    "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart";

fn make_test_guid(tag: u32, idx: u32) -> lutt_protocol::Guid {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&tag.to_le_bytes());
    b[4..8].copy_from_slice(&idx.to_le_bytes());
    let mix = tag.wrapping_mul(0x9E37_79B1) ^ idx.wrapping_mul(0x85EB_CA6B);
    b[8..12].copy_from_slice(&mix.to_le_bytes());
    b[12..16].copy_from_slice(&idx.wrapping_add(1).to_le_bytes());
    lutt_protocol::Guid::new(b)
}

fn make_cable_rec(
    guid: lutt_protocol::Guid,
    style: &str,
    x: f64,
    with_adj: bool,
) -> lutt_protocol::messages::DecorationRecord {
    use lutt_protocol::messages::{AdjustmentRawData, DecorationRecord, UserAdjustmentType};
    let mut adjustments = std::collections::BTreeMap::new();
    if with_adj {
        adjustments.insert(
            UserAdjustmentType::Tension,
            AdjustmentRawData {
                float_val: 18.0,
                bool_val: false,
                int_val: 0,
                string_val: String::new(),
                vector_val: [0.0, 0.0, -18.0],
                validated: true,
            },
        );
    }
    DecorationRecord {
        guid,
        class_path: TEST_CABLE_CLASS.to_string(),
        start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
        start_translation: [x, 100.0, 220.0],
        start_scale: [1.0, 1.0, 1.0],
        end_location: [x + 150.0, 100.0, 220.0],
        length: 165.0,
        parent_guid: lutt_protocol::Guid::ZERO,
        style_path: style.to_string(),
        adjustments,
        particle_positions: vec![
            [x, 100.0, 220.0],
            [x + 75.0, 100.0, 205.0],
            [x + 150.0, 100.0, 220.0],
        ],
        rendered_mesh_scale: [1.0, 1.0, 1.0],
        icicle_variant: None,
    }
}

fn make_ornament_rec(
    guid: lutt_protocol::Guid,
    parent: lutt_protocol::Guid,
    style: &str,
    x: f64,
) -> lutt_protocol::messages::DecorationRecord {
    lutt_protocol::messages::DecorationRecord {
        guid,
        class_path: TEST_ORNAMENT_CLASS.to_string(),
        start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
        start_translation: [x, 100.0, 205.0],
        start_scale: [1.0, 1.0, 1.0],
        end_location: [x, 100.0, 205.0],
        length: 0.0,
        parent_guid: parent,
        style_path: style.to_string(),
        adjustments: std::collections::BTreeMap::new(),
        particle_positions: Vec::new(),
        rendered_mesh_scale: [1.0, 1.0, 1.0],
        icicle_variant: None,
    }
}

fn make_level_sav_with_decorations(
    slot_name: &str,
    records: &[lutt_protocol::messages::DecorationRecord],
) -> Vec<u8> {
    let mut dec_entries = Vec::with_capacity(records.len());
    for rec in records {
        let tf_struct = PropertyValue::Struct(vec![
            PropertyTag {
                name: GvasString::from("Rotation"),
                type_name: PropertyTypeName {
                    name: GvasString::from("StructProperty"),
                    inners: vec![PropertyTypeName::simple("Quat")],
                },
                flags: 0x08,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Quat(rec.start_rotation_quat),
            },
            PropertyTag {
                name: GvasString::from("Translation"),
                type_name: PropertyTypeName {
                    name: GvasString::from("StructProperty"),
                    inners: vec![PropertyTypeName::simple("Vector")],
                },
                flags: 0x08,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Vector(rec.start_translation),
            },
            PropertyTag {
                name: GvasString::from("Scale3D"),
                type_name: PropertyTypeName {
                    name: GvasString::from("StructProperty"),
                    inners: vec![PropertyTypeName::simple("Vector")],
                },
                flags: 0x08,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Vector(rec.start_scale),
            },
        ]);

        let particles: Vec<PropertyValue> = rec
            .particle_positions
            .iter()
            .copied()
            .map(PropertyValue::Vector)
            .collect();

        let dec_struct = PropertyValue::Struct(vec![
            PropertyTag {
                name: GvasString::from("GUID_0"),
                type_name: PropertyTypeName {
                    name: GvasString::from("StructProperty"),
                    inners: vec![PropertyTypeName::simple("Guid")],
                },
                flags: 0x08,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Guid(rec.guid.0),
            },
            PropertyTag {
                name: GvasString::from("Class_0"),
                type_name: PropertyTypeName::simple("ObjectProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Object(GvasString::from(rec.class_path.as_str())),
            },
            PropertyTag {
                name: GvasString::from("StartTransform_0"),
                type_name: PropertyTypeName {
                    name: GvasString::from("StructProperty"),
                    inners: vec![PropertyTypeName::simple("Transform")],
                },
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: tf_struct,
            },
            PropertyTag {
                name: GvasString::from("EndLocation_0"),
                type_name: PropertyTypeName {
                    name: GvasString::from("StructProperty"),
                    inners: vec![PropertyTypeName::simple("Vector")],
                },
                flags: 0x08,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Vector(rec.end_location),
            },
            PropertyTag {
                name: GvasString::from("Length_0"),
                type_name: PropertyTypeName::simple("DoubleProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Double(rec.length),
            },
            PropertyTag {
                name: GvasString::from("ParentDecoration_0"),
                type_name: PropertyTypeName {
                    name: GvasString::from("StructProperty"),
                    inners: vec![PropertyTypeName::simple("Guid")],
                },
                flags: 0x08,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Guid(rec.parent_guid.0),
            },
            PropertyTag {
                name: GvasString::from("DecStyleInfo_0"),
                type_name: PropertyTypeName::simple("ObjectProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Object(GvasString::from(rec.style_path.as_str())),
            },
            PropertyTag {
                name: GvasString::from("ParticlePositions_0"),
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
        dec_entries.push((PropertyValue::Guid(rec.guid.0), dec_struct));
    }

    let f = GvasFile {
        header: synthetic_header("/Game/Blueprints/SaveGame/Save_Level.Save_Level_C"),
        properties: vec![
            PropertyTag {
                name: GvasString::from("SaveSlotName"),
                type_name: PropertyTypeName::simple("StrProperty"),
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: PropertyValue::Str(GvasString::from(slot_name)),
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
    encode(&f)
}

fn deliver_prog_messages(
    peers: &mut [crate::sync::progression::ProgressionSyncManager],
    sender: u8,
    msgs: Vec<(Option<u8>, NetMessage)>,
) {
    let mut dummy_out = Vec::new();
    let mut dummy_toasts = Vec::new();
    for (target, msg) in msgs {
        match target {
            Some(pid) => {
                if let Some(p) = peers.get_mut(pid as usize) {
                    p.on_net_message(None, sender, "Peer", &msg, &mut dummy_out, &mut dummy_toasts);
                }
            }
            None => {
                for (idx, p) in peers.iter_mut().enumerate() {
                    if idx as u8 != sender {
                        p.on_net_message(None, sender, "Peer", &msg, &mut dummy_out, &mut dummy_toasts);
                    }
                }
            }
        }
    }
    if !dummy_out.is_empty() {
        deliver_prog_messages(peers, 0, dummy_out);
    }
}

#[test]
fn t2_and_t10_sync_4p_8p_shop_stampede_and_chained_host_migration_a_to_b_to_c() {
    use crate::sync::cinematics::CinematicsSyncManager;
    use crate::sync::decorations::{DecorationSyncManager, ALL_DECORATION_STYLES};
    use crate::sync::progression::ProgressionSyncManager;
    use lutt_protocol::messages::{PeerLoadState, PurchaseKind, TravelMode};
    use lutt_protocol::HOST_PEER_ID;

    let _guard = lock_global_sync_tests();
    let _reset = SaveIsolationResetGuard;

    // ------------------------------------------------------------------------
    // PART A: 4P & 8P Last-Coin Shop Stampede (identical item + distinct items)
    // ------------------------------------------------------------------------
    for lobby_size in [4usize, 8usize] {
        let mut peers: Vec<ProgressionSyncManager> = (0..lobby_size)
            .map(|pid| {
                let mut m = ProgressionSyncManager::default();
                m.set_session(true, pid == 0, pid as u8);
                m.set_zone_state("Suburb01", true);
                m
            })
            .collect();

        // Seed 5 shared coins across all peers (balance == 5).
        for c in 0..5u32 {
            let mut out = Vec::new();
            let _ = peers[0].rpc_collect_coin(None, make_test_guid(100, c), &mut out);
            deliver_prog_messages(&mut peers, 0, out);
        }
        for p in &peers {
            assert_eq!(p.snapshot().coin_balance, 5);
        }

        // Round 1: All `lobby_size` peers race the same cost-3 item (`DS_StringLight_Neon`).
        let mut req_msgs: Vec<(u8, Vec<(Option<u8>, NetMessage)>)> = Vec::new();
        let mut host_broadcasts = Vec::new();
        let mut toasts = Vec::new();
        for pid in (1..lobby_size).rev() {
            let mut out = Vec::new();
            let _ = peers[pid].rpc_request_purchase(
                None,
                TEST_STYLE_NEON.to_string(),
                PurchaseKind::Decoration,
                3,
                &mut out,
                &mut toasts,
            );
            assert_eq!(peers[pid].pending_local_reqs_len(), 1);
            req_msgs.push((pid as u8, out));
        }
        // Host also races locally on the exact same item.
        let _ = peers[0].rpc_request_purchase(
            None,
            TEST_STYLE_NEON.to_string(),
            PurchaseKind::Decoration,
            3,
            &mut host_broadcasts,
            &mut toasts,
        );
        // Host arbitrates every guest's in-flight PurchaseReq.
        let mut host_replies = host_broadcasts;
        for (sender, msgs) in req_msgs {
            for (_, m) in msgs {
                peers[0].on_net_message(None, sender, "Guest", &m, &mut host_replies, &mut toasts);
            }
        }
        let commits_w1 = host_replies
            .iter()
            .filter(|(_, m)| matches!(m, NetMessage::PurchaseCommit { .. }))
            .count();
        let denies_w1 = host_replies
            .iter()
            .filter(|(_, m)| matches!(m, NetMessage::PurchaseDenied { .. }))
            .count();
        assert_eq!(commits_w1, 1, "round 1 ({lobby_size}P) must commit exactly once");
        assert_eq!(denies_w1, lobby_size - 1, "round 1 ({lobby_size}P) must deny remaining guests");
        deliver_prog_messages(&mut peers, HOST_PEER_ID, host_replies);

        for (pid, p) in peers.iter().enumerate() {
            let snap = p.snapshot();
            assert_eq!(snap.coin_balance, 2, "peer {pid} balance after round 1");
            assert_eq!(snap.coins_spent_total, 3, "peer {pid} spent after round 1");
            assert_eq!(snap.owned_decorations, vec![TEST_STYLE_NEON.to_string()]);
            assert_eq!(p.pending_local_reqs_len(), 0, "peer {pid} orphaned reqs after round 1");
        }

        // Round 2: All `lobby_size` peers race different cost-2 items on the final 2 coins.
        let distinct_items: Vec<&str> = ALL_DECORATION_STYLES
            .iter()
            .copied()
            .filter(|s| *s != TEST_STYLE_NEON)
            .take(lobby_size)
            .collect();
        let mut wave2_reqs: Vec<(u8, Vec<(Option<u8>, NetMessage)>)> = Vec::new();
        for pid in 1..lobby_size {
            let mut out = Vec::new();
            let _ = peers[pid].rpc_request_purchase(
                None,
                distinct_items[pid].to_string(),
                PurchaseKind::Decoration,
                2,
                &mut out,
                &mut toasts,
            );
            wave2_reqs.push((pid as u8, out));
        }
        let mut wave2_replies = Vec::new();
        // Process Guest #1 first so a Guest wins the final 2 coins, then Guests 2..N + Host lose!
        for (sender, msgs) in wave2_reqs {
            for (_, m) in msgs {
                peers[0].on_net_message(None, sender, "Guest", &m, &mut wave2_replies, &mut toasts);
            }
        }
        let _ = peers[0].rpc_request_purchase(
            None,
            distinct_items[0].to_string(),
            PurchaseKind::Decoration,
            2,
            &mut wave2_replies,
            &mut toasts,
        );
        let commits_w2 = wave2_replies
            .iter()
            .filter(|(_, m)| matches!(m, NetMessage::PurchaseCommit { .. }))
            .count();
        let denies_w2 = wave2_replies
            .iter()
            .filter(|(_, m)| matches!(m, NetMessage::PurchaseDenied { .. }))
            .count();
        assert_eq!(commits_w2, 1, "round 2 ({lobby_size}P) must commit exactly once on last 2 coins");
        assert_eq!(denies_w2, lobby_size - 2, "round 2 ({lobby_size}P) remaining guests must be denied");
        deliver_prog_messages(&mut peers, HOST_PEER_ID, wave2_replies);

        let expected_owned = peers[0].snapshot().owned_decorations;
        assert_eq!(expected_owned.len(), 2, "exactly 2 total items owned across 2 waves");
        for (pid, p) in peers.iter().enumerate() {
            let snap = p.snapshot();
            assert_eq!(snap.coin_balance, 0, "peer {pid} balance must be 0 (never negative)");
            assert_eq!(snap.coins_spent_total, 5, "peer {pid} spent must equal 5");
            assert_eq!(snap.owned_decorations, expected_owned, "peer {pid} owned convergence");
            assert_eq!(p.pending_local_reqs_len(), 0, "peer {pid} 0 orphaned reqs");
        }
    }

    // ------------------------------------------------------------------------
    // PART B: Chained Host Migration A -> B -> C mid-shop, mid-burst, mid-vote, mid-snapshot
    // ------------------------------------------------------------------------
    let sb = TempSandbox::new("t10_chained_mig");
    set_save_games_dir_override(Some(sb.path().to_path_buf()));

    // Host A creates & enters "winter_town" with real GVAS saves.
    let host_a_dir = coop_campaign_dir(sb.path(), "winter_town").unwrap();
    fs::create_dir_all(&host_a_dir).unwrap();
    let g_cable_1 = make_test_guid(200, 1);
    let g_orn_1 = make_test_guid(200, 2);
    let rec_cable_1 = make_cable_rec(g_cable_1, TEST_STYLE_WARM_WHITE, 100.0, true);
    let rec_orn_1 = make_ornament_rec(g_orn_1, g_cable_1, TEST_STYLE_LUNAR_LANTERN, 175.0);
    fs::write(host_a_dir.join("MasterSaveData.sav"), make_master_sav()).unwrap();
    fs::write(
        host_a_dir.join("user_0.sav"),
        make_user_sav("Suburb01", &["TutHome", "Suburb01"], 100.0, 0.8),
    )
    .unwrap();
    fs::write(
        host_a_dir.join("Suburb01Edit_0.sav"),
        make_level_sav_with_decorations("Suburb01Edit_0", &[rec_cable_1.clone(), rec_orn_1.clone()]),
    )
    .unwrap();
    let bundle_a = pack_bootstrap_bundle_in(sb.path(), "winter_town").unwrap();

    // Guest B unpacks Host A's bundle and activates GuestCache.
    let info_b = unpack_bootstrap_bundle_in(sb.path(), 1001, "winter_town", &bundle_a, true).unwrap();
    assert_eq!(info_b.rel_prefix, "Coop/_guest_cache/1001_winter_town");

    // Set up Guest B (peer 1) and Surviving Guest D (peer 3, keeps peer_id=3 across migration!)
    // in mid-shop, mid-burst, mid-snapshot, and mid-cutscene-barrier state.
    let mut dec_b = DecorationSyncManager::default();
    let mut dec_c = DecorationSyncManager::default();
    let mut dec_d = DecorationSyncManager::default();
    let mut prog_b = ProgressionSyncManager::default();
    let mut prog_c = ProgressionSyncManager::default();
    let mut prog_d = ProgressionSyncManager::default();
    let mut cin_b = CinematicsSyncManager::default();
    let mut cin_d = CinematicsSyncManager::default();

    dec_b.set_session(true, false, 1);
    dec_c.set_session(true, false, 2);
    dec_d.set_session(true, false, 3);
    dec_b.set_local_zone("Suburb01");
    dec_c.set_local_zone("Suburb01");
    dec_d.set_local_zone("Suburb01");

    prog_b.set_session(true, false, 1);
    prog_c.set_session(true, false, 2);
    prog_d.set_session(true, false, 3);
    prog_b.set_zone_state("Suburb01", true);
    prog_c.set_zone_state("Suburb01", true);
    prog_d.set_zone_state("Suburb01", true);

    cin_b.set_session(true, false, 1, None);
    cin_d.set_session(true, false, 3, None);
    cin_b.set_zone_context(None, "Suburb01", true, vec![0, 1, 2, 3], Some([0.0; 3]));
    cin_d.set_zone_context(None, "Suburb01", true, vec![0, 1, 2, 3], Some([0.0; 3]));

    // Sync initial 2 decorations + 4 coins from Host A to B, C, D.
    let mut tmp_out = Vec::new();
    let mut tmp_toasts = Vec::new();
    let initial_commits = [
        NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 1,
            author_peer: HOST_PEER_ID,
            guid: g_cable_1,
            op: lutt_protocol::messages::DecEditOp::Upsert {
                record: rec_cable_1.clone(),
                is_throw: false,
            },
        },
        NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 2,
            author_peer: HOST_PEER_ID,
            guid: g_orn_1,
            op: lutt_protocol::messages::DecEditOp::Upsert {
                record: rec_orn_1.clone(),
                is_throw: false,
            },
        },
    ];
    for m in &initial_commits {
        dec_b.on_net_message(None, HOST_PEER_ID, m, &mut tmp_out);
        dec_c.on_net_message(None, HOST_PEER_ID, m, &mut tmp_out);
        dec_d.on_net_message(None, HOST_PEER_ID, m, &mut tmp_out);
    }
    let init_coins: Vec<_> = (0..4u32).map(|i| make_test_guid(201, i)).collect();
    let ledger_msg = NetMessage::CoinLedgerSync {
        collected: init_coins,
        spent: Vec::new(),
    };
    prog_b.on_net_message(None, HOST_PEER_ID, "HostA", &ledger_msg, &mut tmp_out, &mut tmp_toasts);
    prog_c.on_net_message(None, HOST_PEER_ID, "HostA", &ledger_msg, &mut tmp_out, &mut tmp_toasts);
    prog_d.on_net_message(None, HOST_PEER_ID, "HostA", &ledger_msg, &mut tmp_out, &mut tmp_toasts);

    // Put B and D into in-flight shop request + partial ZoneSnapshot + active cutscene barrier!
    let _ = prog_b.rpc_request_purchase(
        None,
        TEST_STYLE_NEON.to_string(),
        PurchaseKind::Decoration,
        2,
        &mut tmp_out,
        &mut tmp_toasts,
    );
    let _ = prog_d.rpc_request_purchase(
        None,
        TEST_STYLE_NEON.to_string(),
        PurchaseKind::Decoration,
        2,
        &mut tmp_out,
        &mut tmp_toasts,
    );
    assert_eq!(prog_b.pending_local_reqs_len(), 1);
    assert_eq!(prog_d.pending_local_reqs_len(), 1);

    let snap_begin = NetMessage::ZoneSnapshotBegin {
        transfer_id: 99,
        location_id: "Suburb01".to_string(),
        zone_rev: 3,
        total_records: 5,
        total_chunks: 2,
    };
    let snap_chunk0 = NetMessage::ZoneSnapshotChunk {
        transfer_id: 99,
        chunk_index: 0,
        data: vec![0xAA; 128],
    };
    dec_b.on_net_message(None, HOST_PEER_ID, &snap_begin, &mut tmp_out);
    dec_b.on_net_message(None, HOST_PEER_ID, &snap_chunk0, &mut tmp_out);
    dec_d.on_net_message(None, HOST_PEER_ID, &snap_begin, &mut tmp_out);
    dec_d.on_net_message(None, HOST_PEER_ID, &snap_chunk0, &mut tmp_out);
    assert_eq!(dec_b.incoming_snapshots_len(), 1);
    assert_eq!(dec_d.incoming_snapshots_len(), 1);

    // Both Guest B and Guest D are inside an active story cutscene started by Host A
    // (with Guest B also mid-pause during the cutscene) before Host A crashes abruptly!
    let cs_start = NetMessage::CutsceneStart {
        location_id: "Suburb01".to_string(),
        seq_name: "LS_Suburb01Intro".to_string(),
        skippable: true,
    };
    cin_b.on_net_message(None, HOST_PEER_ID, &cs_start, &mut tmp_out);
    cin_b.on_game_paused_changed(None, true);
    cin_d.on_net_message(None, HOST_PEER_ID, &cs_start, &mut tmp_out);
    assert!(cin_b.is_cutscene_active());
    assert!(cin_d.is_cutscene_active());

    // Populate global sync singleton as Guest B with live remote proxies before Host A crashes.
    tmp_out.clear();
    crate::sync::sync_session_state(None, true, false, 1, TravelMode::FreeRoam, true, &mut tmp_out);
    let _ = crate::sync::execute_gameplay_rpc(
        None,
        crate::sync::GameplayRpcOp::EnterWorld {
            location: Some("Suburb01".to_string()),
        },
        &mut tmp_out,
        &mut tmp_toasts,
    );
    crate::sync::handle_net_message(
        None,
        HOST_PEER_ID,
        "HostA",
        &NetMessage::PeerLocation {
            peer_id: HOST_PEER_ID,
            location_id: "Suburb01".to_string(),
            state: PeerLoadState::Settled,
        },
        &mut tmp_out,
        &mut tmp_toasts,
    );
    let _ = crate::sync::tick_gameplay(None, 0.05, &mut tmp_out, &mut tmp_toasts);
    assert_eq!(crate::sync::snapshot_gameplay_sync().proxies.active_proxy_count, 1);

    // === MIGRATION 1: Host A crashes abruptly -> Guest B becomes Host B ===
    let target_b = promote_guest_cache_to_host_campaign_in(sb.path(), 2002, None).unwrap();
    assert_eq!(target_b.campaign_id, "migrated_winter_town");
    assert_eq!(target_b.rel_prefix, "Coop/migrated_winter_town");
    assert!(is_coop_save_active());
    assert_eq!(active_campaign_id().as_deref(), Some("migrated_winter_town"));
    // Promoted Host B must immediately be able to pack a valid bootstrap bundle!
    let bundle_b = pack_bootstrap_bundle_in(sb.path(), &target_b.campaign_id).unwrap();
    assert!(!bundle_b.is_empty());

    // Role flip on global sync singleton despawns all old Host A / peer proxies (0 ghost proxies).
    tmp_out.clear();
    crate::sync::sync_session_state(None, true, true, HOST_PEER_ID, TravelMode::FreeRoam, true, &mut tmp_out);
    assert_eq!(crate::sync::snapshot_gameplay_sync().proxies.active_proxy_count, 0);

    // Role flip on B's sync managers clears orphaned shop reqs, partial snapshots, & cutscene barrier
    // while preserving the campaign's ZoneDecDag and CoinLedger!
    dec_b.set_session(true, true, HOST_PEER_ID);
    prog_b.set_session(true, true, HOST_PEER_ID);
    cin_b.set_session(true, true, HOST_PEER_ID, None);
    assert_eq!(prog_b.pending_local_reqs_len(), 0);
    assert_eq!(dec_b.incoming_snapshots_len(), 0);
    assert!(cin_b.sequence_unpauses() >= 1);
    assert_eq!(dec_b.zone_dag("Suburb01").unwrap().len(), 2);
    assert_eq!(prog_b.snapshot().coin_balance, 4);

    // Surviving Guest D keeps SAME local_peer_id=3 (`session_changed == false`), so
    // `on_peer_disconnected(HOST_PEER_ID)` MUST still clean up D's orphaned shop req,
    // stranded ZoneSnapshot transfer, and paused cutscene barrier!
    prog_d.on_peer_disconnected(HOST_PEER_ID);
    dec_d.on_peer_disconnected(HOST_PEER_ID);
    cin_d.on_peer_disconnected(None, HOST_PEER_ID);
    assert_eq!(prog_d.pending_local_reqs_len(), 0);
    assert_eq!(dec_d.incoming_snapshots_len(), 0);
    assert!(cin_d.sequence_unpauses() >= 1);

    // Host B places a 3rd decoration & commits a 2-coin purchase, syncing to C & D.
    let g_prop_b = make_test_guid(200, 3);
    let rec_prop_b = lutt_protocol::messages::DecorationRecord {
        guid: g_prop_b,
        class_path: TEST_PROP_CLASS.to_string(),
        start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
        start_translation: [300.0, 200.0, 0.0],
        start_scale: [1.0, 1.0, 1.0],
        end_location: [300.0, 200.0, 0.0],
        length: 0.0,
        parent_guid: lutt_protocol::Guid::ZERO,
        style_path: TEST_STYLE_NEON_HEART.to_string(),
        adjustments: std::collections::BTreeMap::new(),
        particle_positions: Vec::new(),
        rendered_mesh_scale: [1.0, 1.0, 1.0],
        icicle_variant: None,
    };
    let mut b_dec_out = Vec::new();
    dec_b.rpc_place_decoration(None, rec_prop_b.clone(), false, &mut b_dec_out).unwrap();
    for (_, m) in &b_dec_out {
        dec_c.on_net_message(None, HOST_PEER_ID, m, &mut tmp_out);
        dec_d.on_net_message(None, HOST_PEER_ID, m, &mut tmp_out);
    }
    let mut b_prog_out = Vec::new();
    let _ = prog_b.rpc_request_purchase(
        None,
        TEST_STYLE_NEON.to_string(),
        PurchaseKind::Decoration,
        2,
        &mut b_prog_out,
        &mut tmp_toasts,
    );
    for (_, m) in &b_prog_out {
        prog_c.on_net_message(None, HOST_PEER_ID, "HostB", m, &mut tmp_out, &mut tmp_toasts);
        prog_d.on_net_message(None, HOST_PEER_ID, "HostB", m, &mut tmp_out, &mut tmp_toasts);
    }

    // Host B writes updated level save & packs bundle; Guest C unpacks it into GuestCache.
    fs::write(
        target_b.campaign_dir.join("Suburb01Edit_0.sav"),
        make_level_sav_with_decorations(
            "Suburb01Edit_0",
            &[rec_cable_1, rec_orn_1, rec_prop_b],
        ),
    )
    .unwrap();
    let bundle_b2 = pack_bootstrap_bundle_in(sb.path(), &target_b.campaign_id).unwrap();
    // Plant a stale `.sav` file inside `Coop/migrated_winter_town` to prove chained promotion cleans it.
    fs::write(target_b.campaign_dir.join("StaleOldZone_0.sav"), make_level_sav("StaleOldZone_0")).unwrap();
    let info_c = unpack_bootstrap_bundle_in(sb.path(), 2002, &target_b.campaign_id, &bundle_b2, true).unwrap();
    assert_eq!(info_c.rel_prefix, "Coop/_guest_cache/2002_migrated_winter_town");

    // === MIGRATION 2 (Chained A -> B -> C): Host B crashes -> Guest C becomes Host C ===
    let target_c = promote_guest_cache_to_host_campaign_in(sb.path(), 3003, None).unwrap();
    assert_eq!(
        target_c.campaign_id, "migrated_winter_town",
        "chained migration must NOT double-prefix migrated_migrated_..."
    );
    assert!(
        !target_c.campaign_dir.join("StaleOldZone_0.sav").exists(),
        "stale .sav from previous migration slot must be purged"
    );
    // Idempotent re-promotion while already Host returns the same target cleanly.
    let target_c_again = promote_guest_cache_to_host_campaign_in(sb.path(), 3003, None).unwrap();
    assert_eq!(target_c_again.campaign_id, target_c.campaign_id);
    assert!(!pack_bootstrap_bundle_in(sb.path(), &target_c.campaign_id).unwrap().is_empty());

    // C promotes sync managers to Host, sends snapshot & ledger to D -> exact convergence!
    dec_c.set_session(true, true, HOST_PEER_ID);
    prog_c.set_session(true, true, HOST_PEER_ID);
    let mut c_snap_msgs = Vec::new();
    dec_c.send_zone_snapshot_to_peer(None, 3, "Suburb01", &mut c_snap_msgs);
    for (_, m) in &c_snap_msgs {
        dec_d.on_net_message(None, HOST_PEER_ID, m, &mut tmp_out);
    }
    let mut c_prog_msgs = Vec::new();
    prog_c.on_peer_connected(3, &mut c_prog_msgs);
    for (_, m) in &c_prog_msgs {
        prog_d.on_net_message(None, HOST_PEER_ID, "HostC", m, &mut tmp_out, &mut tmp_toasts);
    }
    assert_eq!(dec_c.zone_dag("Suburb01").unwrap().len(), 3);
    assert_eq!(dec_d.zone_dag("Suburb01").unwrap().len(), 3);
    assert_eq!(
        dec_c.zone_dag("Suburb01").unwrap().topological_create_order(),
        dec_d.zone_dag("Suburb01").unwrap().topological_create_order()
    );
    assert_eq!(prog_c.snapshot().coin_balance, 2);
    assert_eq!(prog_d.snapshot().coin_balance, 2);
    assert_eq!(prog_c.pending_local_reqs_len(), 0);
    assert_eq!(prog_d.pending_local_reqs_len(), 0);

    // Also verify promoting from `"pending"` fallback creates `migrated_<steam_id>` cleanly.
    let _ = leave_coop_campaign(None);
    let _ = enter_guest_pending_isolation_in(sb.path(), 5555).unwrap();
    let target_pending = promote_guest_cache_to_host_campaign_in(sb.path(), 6666, None).unwrap();
    assert_eq!(target_pending.campaign_id, "migrated_6666");
}

#[test]
fn t3_sync_solo_isolation_zero_bleed_seed_guard_and_250_queued_ops_purge() {
    use crate::sync::cinematics::CinematicsSyncManager;
    use crate::sync::decorations::DecorationSyncManager;
    use crate::sync::outfits::{OutfitSyncManager, ALL_CLOTHING_ASSETS, SECTION_BODY};
    use crate::sync::progression::ProgressionSyncManager;
    use crate::sync::proxies::{ProxySyncManager, COAT_SWAP_HELD_REATTACH_DELAY_SECS};
    use lutt_protocol::messages::{OutfitSlot, PurchaseKind};
    use lutt_protocol::HOST_PEER_ID;

    let _guard = lock_global_sync_tests();
    let _reset = SaveIsolationResetGuard;
    let sb = TempSandbox::new("t3_iso_bleed");
    set_save_games_dir_override(Some(sb.path().to_path_buf()));
    let _ = leave_coop_campaign(None);

    // ------------------------------------------------------------------------
    // Part A: Solo -> Co-op early isolation and seed_zone_from_disk solo guard
    // ------------------------------------------------------------------------
    let solo_cable = make_cable_rec(make_test_guid(300, 1), TEST_STYLE_WARM_WHITE, 50.0, false);
    let solo_master = make_master_sav();
    let solo_user = make_user_sav("Suburb01", &["TutHome", "Suburb01"], 95.0, 0.7);
    let solo_level = make_level_sav_with_decorations("Suburb01Edit_0", &[solo_cable]);
    fs::write(sb.path().join("MasterSaveData.sav"), &solo_master).unwrap();
    fs::write(sb.path().join("user_0.sav"), &solo_user).unwrap();
    fs::write(sb.path().join("Suburb01Edit_0.sav"), &solo_level).unwrap();

    // When `active_rel_prefix()` is None, `seed_zone_from_disk` MUST return 0 and NEVER read solo saves!
    assert_eq!(active_rel_prefix(), None);
    let mut dec = DecorationSyncManager::default();
    dec.set_session(true, true, HOST_PEER_ID);
    assert_eq!(dec.seed_zone_from_disk("Suburb01"), 0);
    assert_eq!(dec.zones_len(), 0);

    // Early guest pending isolation BEFORE bootstrap arrives activates COOP_SAVE_ACTIVE fail-closed.
    let pending_prefix = enter_guest_pending_isolation_in(sb.path(), 7777).unwrap();
    assert_eq!(pending_prefix, "Coop/_guest_cache/7777_pending");
    assert!(is_coop_save_active());
    assert!(matches!(
        evaluate_save_game_path_guard("user_0", active_rel_prefix().as_deref()),
        SavePathDecision::Redirected { .. }
    ));
    // Pending guest cache has no level .sav, so solo Suburb01Edit_0.sav MUST NOT bleed in.
    assert_eq!(dec.seed_zone_from_disk("Suburb01"), 0);
    assert_eq!(fs::read(sb.path().join("MasterSaveData.sav")).unwrap(), solo_master);
    assert_eq!(fs::read(sb.path().join("user_0.sav")).unwrap(), solo_user);
    assert_eq!(fs::read(sb.path().join("Suburb01Edit_0.sav")).unwrap(), solo_level);

    // ------------------------------------------------------------------------
    // Part B: No Campaign A -> Campaign B state bleed on set_session(false)
    // ------------------------------------------------------------------------
    let camp_a_dir = coop_campaign_dir(sb.path(), "camp_a").unwrap();
    let camp_b_dir = coop_campaign_dir(sb.path(), "camp_b").unwrap();
    fs::create_dir_all(&camp_a_dir).unwrap();
    fs::create_dir_all(&camp_b_dir).unwrap();
    let rec_a = make_cable_rec(make_test_guid(301, 1), TEST_STYLE_NEON, 10.0, true);
    let rec_b = make_cable_rec(make_test_guid(302, 1), TEST_STYLE_WARM_WHITE, 900.0, false);
    fs::write(
        camp_a_dir.join("Suburb01Edit_0.sav"),
        make_level_sav_with_decorations("Suburb01Edit_0", &[rec_a.clone()]),
    )
    .unwrap();
    fs::write(
        camp_b_dir.join("Suburb01Edit_0.sav"),
        make_level_sav_with_decorations("Suburb01Edit_0", &[rec_b.clone()]),
    )
    .unwrap();

    let mut dec_ab = DecorationSyncManager::default();
    let mut prog_ab = ProgressionSyncManager::default();
    let mut out = Vec::new();
    let mut toasts = Vec::new();

    // Populate Campaign A thoroughly.
    dec_ab.set_session(true, true, HOST_PEER_ID);
    assert_eq!(dec_ab.seed_zone_from_dir("Suburb01", &camp_a_dir), 1);
    dec_ab.set_local_zone("Suburb01");
    let orn_a = make_ornament_rec(make_test_guid(301, 2), rec_a.guid, TEST_STYLE_LUNAR_LANTERN, 50.0);
    dec_ab.rpc_place_decoration(None, orn_a, false, &mut out).unwrap();
    assert_eq!(dec_ab.zones_len(), 1);
    assert_eq!(dec_ab.seeded_from_disk_len(), 1);
    assert!(dec_ab.local_applied_total() >= 1);

    prog_ab.set_session(true, true, HOST_PEER_ID);
    prog_ab.set_zone_state("Suburb01", true);
    for c in 0..5u32 {
        let _ = prog_ab.rpc_collect_coin(None, make_test_guid(303, c), &mut out);
    }
    let _ = prog_ab.rpc_request_purchase(
        None,
        TEST_STYLE_NEON.to_string(),
        PurchaseKind::Decoration,
        2,
        &mut out,
        &mut toasts,
    );
    let _ = prog_ab.rpc_request_purchase(
        None,
        ALL_CLOTHING_ASSETS[0].0.to_string(),
        PurchaseKind::Clothing,
        1,
        &mut out,
        &mut toasts,
    );
    let _ = prog_ab.rpc_set_cheer(None, 1.0, true, Some("Downtown".to_string()), &mut out, &mut toasts);
    let _ = prog_ab.rpc_sync_flag(None, Some("flag_a".to_string()), Some("Midtown".to_string()), &mut out);
    assert!(prog_ab.snapshot().coins_collected_total == 5);
    assert!(!prog_ab.snapshot().owned_decorations.is_empty());
    assert!(!prog_ab.snapshot().owned_clothing.is_empty());
    assert!(!prog_ab.snapshot().unlocked_locations.is_empty());
    assert!(!prog_ab.snapshot().completed_flags.is_empty());
    assert!(!prog_ab.snapshot().cheer_completed_zones.is_empty());

    // Leave Campaign A (`set_session(false)`) -> EVERY campaign-scoped collection MUST be empty!
    dec_ab.set_session(false, false, HOST_PEER_ID);
    prog_ab.set_session(false, false, HOST_PEER_ID);
    assert_eq!(dec_ab.zones_len(), 0);
    assert_eq!(dec_ab.local_applied_total(), 0);
    assert_eq!(dec_ab.local_children_total(), 0);
    assert_eq!(dec_ab.seeded_from_disk_len(), 0);
    let ps = prog_ab.snapshot();
    assert_eq!(ps.coin_balance, 0);
    assert_eq!(ps.coins_collected_total, 0);
    assert_eq!(ps.coins_spent_total, 0);
    assert!(ps.owned_decorations.is_empty());
    assert!(ps.owned_clothing.is_empty());
    assert!(ps.unlocked_locations.is_empty());
    assert!(ps.completed_flags.is_empty());
    assert!(ps.cheer_completed_zones.is_empty());
    assert_eq!(ps.cheer_fraction, 0.0);
    assert_eq!(prog_ab.pending_local_reqs_len(), 0);

    // Enter Campaign B -> must re-seed Suburb01 from Campaign B dir with ZERO Campaign A records!
    dec_ab.set_session(true, true, HOST_PEER_ID);
    assert_eq!(dec_ab.seed_zone_from_dir("Suburb01", &camp_b_dir), 1);
    let dag_b = dec_ab.zone_dag("Suburb01").unwrap();
    assert_eq!(dag_b.len(), 1);
    assert!(dag_b.get(&rec_b.guid).is_some());
    assert!(dag_b.get(&rec_a.guid).is_none());

    // ------------------------------------------------------------------------
    // Part C: 250 queued decoration ops cleared on delete and zone travel
    // ------------------------------------------------------------------------
    let mut dec_q = DecorationSyncManager::default();
    dec_q.set_session(true, true, HOST_PEER_ID);
    dec_q.set_local_zone("Suburb01");
    out.clear();

    let mut parent_guids = Vec::with_capacity(125);
    let mut child_guids = Vec::with_capacity(125);
    for i in 0..125u32 {
        let pg = make_test_guid(310, i);
        let cg = make_test_guid(311, i);
        parent_guids.push(pg);
        child_guids.push(cg);
        let cab = make_cable_rec(pg, TEST_STYLE_WARM_WHITE, (i as f64) * 20.0, true);
        let orn = make_ornament_rec(cg, pg, TEST_STYLE_LUNAR_LANTERN, (i as f64) * 20.0 + 10.0);
        // `is_throw: true` on cables enqueues curve refines (x2), adjustment (x1), and swing settle (x1) = 4 ops/cable = 500 queued ops!
        dec_q.rpc_place_decoration(None, cab, true, &mut out).unwrap();
        dec_q.rpc_place_decoration(None, orn, false, &mut out).unwrap();
    }
    assert_eq!(dec_q.zone_dag("Suburb01").unwrap().len(), 250);
    assert_eq!(dec_q.pending_adjustments_len(), 125);
    assert_eq!(dec_q.pending_curve_refines_len(), 250);
    assert_eq!(dec_q.pending_swing_settles_len(), 125);

    // Cascade-delete the first 60 parent cables -> 60 parents + 60 children removed & queued ops purged!
    for &pg in &parent_guids[..60] {
        dec_q.rpc_remove_decoration(None, pg, true, &mut out).unwrap();
    }
    assert_eq!(dec_q.zone_dag("Suburb01").unwrap().len(), 130);
    assert_eq!(dec_q.pending_adjustments_len(), 65);
    assert_eq!(dec_q.pending_curve_refines_len(), 130);
    assert_eq!(dec_q.pending_swing_settles_len(), 65);

    // Travel to Downtown while 260 ops remain queued -> ALL deferred queues & echo suppression cleared!
    dec_q.set_local_zone("Downtown");
    assert_eq!(dec_q.pending_adjustments_len(), 0);
    assert_eq!(dec_q.pending_curve_refines_len(), 0);
    assert_eq!(dec_q.pending_swing_settles_len(), 0);
    assert_eq!(dec_q.pending_prop_finalizes_len(), 0);
    assert_eq!(dec_q.pending_ue_ops_len(), 0);
    assert_eq!(dec_q.echo_suppression_len(), 0);

    // Ticking in Downtown MUST emit ZERO cross-zone RefineCurve / ApplyAdjustment packets.
    out.clear();
    for _ in 0..20 {
        dec_q.tick(None, 0.15, &mut out);
    }
    assert!(out.is_empty(), "unexpected cross-zone ops after travel: {out:?}");

    // ------------------------------------------------------------------------
    // Part D: 250ms coat-swap held re-attach + post-travel RGB re-assert,
    //         and pause-during-cutscene recovery + tutorial prompt isolation
    // ------------------------------------------------------------------------
    let mut outfits = OutfitSyncManager::default();
    let mut proxies = ProxySyncManager::default();
    outfits.set_session(true, HOST_PEER_ID);
    proxies.set_session(true, HOST_PEER_ID, true, None);
    proxies.set_local_zone_state("Suburb01", true, false, false, None);
    proxies.set_peer_zone(1, "Suburb01", true, None);

    let body_a = ALL_CLOTHING_ASSETS.iter().find(|(_, s)| *s == SECTION_BODY).unwrap().0;
    let body_b = ALL_CLOTHING_ASSETS
        .iter()
        .filter(|(_, s)| *s == SECTION_BODY)
        .nth(1)
        .unwrap()
        .0;
    let slot_a = OutfitSlot {
        asset_path: body_a.to_string(),
        colors: [[0.85, 0.16, 0.16], [1.0, 1.0, 1.0], [1.0, 1.0, 1.0]],
    };
    let slot_b = OutfitSlot {
        asset_path: body_b.to_string(),
        colors: [[0.14, 0.45, 0.22], [1.0, 1.0, 1.0], [1.0, 1.0, 1.0]],
    };

    // Initial outfit apply on peer 1.
    assert!(outfits.on_remote_outfit(1, [Some(slot_a.clone()), None, None]));
    out.clear();
    proxies.tick(None, 0.05, &mut outfits, &mut out);
    assert_eq!(proxies.peer_held_dirty_and_delay(1), Some((false, None)));

    // Swap Body coat -> immediate held_dirty + 250ms delayed re-attach timer!
    assert!(outfits.on_remote_outfit(1, [Some(slot_b), None, None]));
    proxies.tick(None, 0.05, &mut outfits, &mut out);
    assert_eq!(
        proxies.peer_held_dirty_and_delay(1),
        Some((true, Some(COAT_SWAP_HELD_REATTACH_DELAY_SECS)))
    );
    // Advance 0.30s -> delayed 250ms timer fires and clears countdown while leaving held_dirty=true.
    proxies.tick(None, 0.15, &mut outfits, &mut out);
    assert!(proxies.peer_held_dirty_and_delay(1).unwrap().1.is_some());
    proxies.tick(None, 0.15, &mut outfits, &mut out);
    assert_eq!(proxies.peer_held_dirty_and_delay(1), Some((true, None)));

    // Local outfit + custom RGB immediately re-broadcasts after zone transition settles.
    let _ = outfits.set_local_outfit_override(None, SECTION_BODY, Some(slot_a), &mut out);
    out.clear();
    outfits.set_local_zone("Downtown", false);
    outfits.set_local_zone("Downtown", true);
    outfits.tick(None, 0.02, &mut out);
    assert!(
        out.iter().any(|(_, m)| matches!(m, NetMessage::PlayerOutfit { .. })),
        "settled zone transition must immediately re-broadcast local outfit + RGB"
    );

    // Pause-during-cutscene recovery and local-only tutorial prompt isolation.
    let mut cin = CinematicsSyncManager::default();
    cin.set_session(true, false, 1, None);
    cin.set_zone_context(None, "TutHome", true, vec![0, 1], Some([0.0; 3]));
    out.clear();
    cin.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::CutsceneStart {
            location_id: "TutHome".to_string(),
            seq_name: "LS_HomeTutEnd".to_string(),
            skippable: true,
        },
        &mut out,
    );
    assert!(cin.is_cutscene_active());
    cin.on_game_paused_changed(None, true);
    assert!(cin.is_game_paused_during_cutscene());
    cin.on_game_paused_changed(None, false);
    assert!(!cin.is_game_paused_during_cutscene());
    assert!(cin.pause_recoveries() >= 1);
    assert!(cin.sequence_unpauses() >= 1);

    out.clear();
    assert!(cin.on_local_tutorial_prompt(None, "UI_TutorialPrompt_BellflowerHardware"));
    assert!(cin.on_local_tutorial_prompt(None, "NoraShopTutorial"));
    assert!(cin.tutorial_prompts_isolated() >= 2);
    assert!(
        !out.iter().any(|(_, m)| matches!(m, NetMessage::CutsceneStart { .. })),
        "local tutorial prompts must never emit CutsceneStart"
    );
}

#[test]
fn t4_sync_nan_inf_coord_fuzzing_host_authority_reject_and_snapshot_caps() {
    use crate::sync::cinematics::CinematicsSyncManager;
    use crate::sync::decorations::DecorationSyncManager;
    use crate::sync::outfits::OutfitSyncManager;
    use crate::sync::progression::ProgressionSyncManager;
    use crate::sync::proxies::{
        is_valid_proxy_net_message, lerp_angle_deg, normalize_angle_deg, pitch_deg_to_i8,
        vel_f32_to_i16, ProxySyncManager,
    };
    use crate::sync::streaming::StreamingSyncManager;
    use lutt_protocol::hash_location_id;
    use lutt_protocol::messages::{
        AdjustmentRawData, AnimMontageId, DecEditOp, HeldItemKind, PlayerPose, PurchaseDenyReason,
        PurchaseKind, TravelMode, TutBarnStageKind, UserAdjustmentType,
    };
    use lutt_protocol::HOST_PEER_ID;

    // ------------------------------------------------------------------------
    // Part A: sanitize_dt and NaN/Inf/1e30 fuzzing across all 6 sync managers
    // ------------------------------------------------------------------------
    for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0, -0.001] {
        assert_eq!(crate::sync::sanitize_dt(bad_dt, 0.25), 0.0);
    }
    assert_eq!(crate::sync::sanitize_dt(1.0e30, 0.25), 0.25);
    assert_eq!(crate::sync::sanitize_dt(0.05, f32::NAN), 0.0);
    assert_eq!(crate::sync::sanitize_dt(0.05, -1.0), 0.0);

    assert_eq!(normalize_angle_deg(f32::NAN), 0.0);
    assert_eq!(normalize_angle_deg(f32::INFINITY), 0.0);
    assert!(lerp_angle_deg(f32::NAN, 90.0, f32::NAN).is_finite());
    assert_eq!(pitch_deg_to_i8(f32::NAN), 0);
    assert_eq!(vel_f32_to_i16([f32::NAN, f32::INFINITY, f32::NEG_INFINITY]), [0, 0, 0]);

    let mut proxies = ProxySyncManager::default();
    let mut outfits = OutfitSyncManager::default();
    let mut dec = DecorationSyncManager::default();
    let mut prog = ProgressionSyncManager::default();
    let mut stream = StreamingSyncManager::default();
    let mut cin = CinematicsSyncManager::default();

    let mut out = Vec::new();
    let mut toasts = Vec::new();

    proxies.set_session(true, 1, true, None);
    proxies.set_local_zone_state("Suburb01", true, false, false, None);
    proxies.set_peer_zone(HOST_PEER_ID, "Suburb01", true, None);
    outfits.set_session(true, 1);
    dec.set_session(true, false, 1);
    dec.set_local_zone("Suburb01");
    prog.set_session(true, false, 1);
    prog.set_zone_state("Suburb01", true);
    stream.set_session(true, false, 1, TravelMode::FollowHost, &mut out);
    let _ = stream.rpc_travel_to(None, "Suburb01", false, &mut out, &mut toasts);
    cin.set_session(true, false, 1, None);
    cin.set_zone_context(None, "Suburb01", true, vec![0, 1], Some([0.0; 3]));

    // Hammer every manager's tick() with NaN, +Inf, -Inf, and 1e30 dt -> ZERO NaN clock poison!
    for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0e30, -5.0] {
        proxies.tick(None, bad_dt, &mut outfits, &mut out);
        outfits.tick(None, bad_dt, &mut out);
        dec.tick(None, bad_dt, &mut out);
        prog.tick(None, bad_dt, &mut out, &mut toasts);
        stream.tick(None, bad_dt, false, &[], &mut out, &mut toasts);
        cin.tick(None, bad_dt, &mut out);
    }
    let clock_before = proxies.clock_secs();
    assert!(clock_before.is_finite(), "proxy clock must stay finite after hostile dt");
    proxies.tick(None, 0.05, &mut outfits, &mut out);
    assert!(
        proxies.clock_secs() > clock_before && proxies.clock_secs().is_finite(),
        "proxy clock must continue advancing normally after hostile dt"
    );

    // Hostile proxy payloads (`NaN`, `Inf`, `1e30`, `-2e7`).
    let sub_hash = hash_location_id("Suburb01");
    let hostile_proxy_msgs = [
        NetMessage::PlayerPose(PlayerPose {
            peer_id: 0,
            location_id_hash: sub_hash,
            pos: [f32::NAN, 0.0, 0.0],
            yaw_i16: 0,
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        }),
        NetMessage::PlayerPose(PlayerPose {
            peer_id: 0,
            location_id_hash: sub_hash,
            pos: [f32::INFINITY, 10.0, 20.0],
            yaw_i16: 0,
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        }),
        NetMessage::PlayerPose(PlayerPose {
            peer_id: 0,
            location_id_hash: sub_hash,
            pos: [1.0e30, 0.0, 0.0],
            yaw_i16: 0,
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        }),
        NetMessage::PlayerPose(PlayerPose {
            peer_id: 0,
            location_id_hash: sub_hash,
            pos: [-2.0e7, 0.0, 0.0],
            yaw_i16: 0,
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        }),
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::StringLight,
            mesh_path: None,
            socket_name: String::new(),
            rel_pos: [f32::NAN, 0.0, 0.0],
            rel_rot: [0.0; 3],
            rel_scale: [1.0; 3],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::StringLight,
            mesh_path: None,
            socket_name: String::new(),
            rel_pos: [0.0; 3],
            rel_rot: [f32::INFINITY, 0.0, 0.0],
            rel_scale: [1.0; 3],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::StringLight,
            mesh_path: None,
            socket_name: String::new(),
            rel_pos: [1.0e30, 0.0, 0.0],
            rel_rot: [0.0; 3],
            rel_scale: [1.0; 3],
            bulb_palette: Some([[f32::NAN, 1.0, 1.0]; 6]),
            is_neon: false,
            mat_overrides: Vec::new(),
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::Prop,
            mesh_path: None,
            socket_name: String::new(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [-1.0, 0.5, 0.5],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::Prop,
            mesh_path: None,
            socket_name: String::new(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [f32::NAN, 1.0, 1.0],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::Prop,
            mesh_path: None,
            socket_name: String::new(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [50.0, 50.0, 50.0],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::Ornament,
            mesh_path: Some("/Game/Meshes/Decorations/Ornaments/Ornament01_HiRes.Ornament01_HiRes".into()),
            socket_name: "RightHand".into(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.15; 3],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: vec![(5, "/Game/Meshes/Decorations/Ornaments/MI_OrnamentSimple_Red.MI_OrnamentSimple_Red".into())],
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::Ornament,
            mesh_path: Some("/Game/Meshes/Decorations/Ornaments/Ornament01_HiRes.Ornament01_HiRes".into()),
            socket_name: "RightHand".into(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.15; 3],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: vec![(0, "/Game/../Engine/BadMat.BadMat".into())],
        },
        NetMessage::PlayerHeldItem {
            peer_id: 0,
            kind: HeldItemKind::Ornament,
            mesh_path: Some("/Game/Meshes/Decorations/Ornaments/Ornament01_HiRes.Ornament01_HiRes".into()),
            socket_name: "RightHand".into(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.15; 3],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: vec![
                (0, "/Game/Meshes/Decorations/Ornaments/MI_Ornament01.MI_Ornament01".into()),
                (0, "/Game/Meshes/Decorations/Ornaments/MI_Ornament02.MI_Ornament02".into()),
            ],
        },
        NetMessage::PlayerAnimEvent {
            peer_id: 0,
            location_id_hash: sub_hash,
            montage: AnimMontageId::Throw01,
            play_rate: f32::NAN,
        },
    ];
    for hm in &hostile_proxy_msgs {
        assert!(!is_valid_proxy_net_message(hm), "must reject hostile proxy msg: {hm:?}");
        proxies.on_net_message(None, HOST_PEER_ID, hm);
    }

    // Hostile CheerSync, GarageDoorSync, CutsceneClock, NpcVoiceLine, DecEditCommit, ZoneSnapshot.
    prog.on_net_message(
        None,
        HOST_PEER_ID,
        "Host",
        &NetMessage::CheerSync {
            location_id: "Suburb01".to_string(),
            fraction: f32::NAN,
            visible: true,
        },
        &mut out,
        &mut toasts,
    );
    prog.on_net_message(
        None,
        HOST_PEER_ID,
        "Host",
        &NetMessage::CheerSync {
            location_id: "Suburb01".to_string(),
            fraction: f32::INFINITY,
            visible: true,
        },
        &mut out,
        &mut toasts,
    );
    assert_eq!(prog.snapshot().cheer_fraction, 0.0);
    assert!(prog.rpc_set_cheer(None, f32::NAN, true, None, &mut out, &mut toasts).is_err());

    stream.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::GarageDoorSync {
            location_id: "Suburb01".to_string(),
            z_cm: f32::NAN,
            open: true,
        },
        &mut out,
        &mut toasts,
    );
    assert_eq!(stream.snapshot().garage_syncs_applied, 0);
    assert!(stream.rpc_set_garage_door(None, f32::INFINITY, &mut out).is_err());

    cin.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::CutsceneClock {
            seq_name: "LS_Suburb01Intro".to_string(),
            time_sec: f32::NAN,
        },
        &mut out,
    );
    cin.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::NpcVoiceLine {
            peer_id: HOST_PEER_ID,
            location_id: "Suburb01".to_string(),
            npc_class: "BP_NPC_Nora_C".to_string(),
            npc_pos: [f32::NAN, 0.0, 0.0],
            line_id: "VO_Test".to_string(),
            speaker_is_bean: false,
            seq: 1,
        },
        &mut out,
    );
    assert_eq!(cin.snapshot().voice_lines_replayed, 0);

    // Hostile decoration coordinates in DecEditCommit AND inside compressed ZoneSnapshot!
    let mut bad_rec = make_cable_rec(make_test_guid(400, 1), TEST_STYLE_NEON, 0.0, false);
    bad_rec.start_translation = [f64::NAN, 0.0, 0.0];
    dec.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 1,
            author_peer: HOST_PEER_ID,
            guid: bad_rec.guid,
            op: DecEditOp::Upsert {
                record: bad_rec.clone(),
                is_throw: false,
            },
        },
        &mut out,
    );
    dec.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 2,
            author_peer: HOST_PEER_ID,
            guid: make_test_guid(400, 2),
            op: DecEditOp::RefineCurve {
                particle_positions: vec![[1.0e30, 0.0, 0.0]],
            },
        },
        &mut out,
    );
    dec.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 3,
            author_peer: HOST_PEER_ID,
            guid: make_test_guid(400, 2),
            op: DecEditOp::ApplyAdjustment {
                kind: UserAdjustmentType::Tension,
                data: AdjustmentRawData {
                    float_val: f64::INFINITY,
                    bool_val: false,
                    int_val: 0,
                    string_val: String::new(),
                    vector_val: [0.0; 3],
                    validated: true,
                },
            },
        },
        &mut out,
    );
    assert_eq!(dec.zones_len(), 0, "hostile DecEditCommits must not enter zone graph");

    // Compressed ZoneSnapshot containing 1 valid record + 1 out-of-bounds (`1e30`) record:
    // JSON serializes `1e30` cleanly, and `finish_incoming_snapshot` MUST filter it out!
    let good_rec = make_cable_rec(make_test_guid(400, 10), TEST_STYLE_WARM_WHITE, 100.0, false);
    let mut oob_rec = make_cable_rec(make_test_guid(400, 11), TEST_STYLE_WARM_WHITE, 1.0e30, false);
    oob_rec.end_location = [1.0e30, 0.0, 0.0];
    let snap_json = serde_json::to_vec(&vec![good_rec.clone(), oob_rec.clone()]).unwrap();
    let snap_zstd = zstd::bulk::compress(&snap_json, 1).unwrap();
    dec.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::ZoneSnapshotBegin {
            transfer_id: 500,
            location_id: "Suburb01".to_string(),
            zone_rev: 4,
            total_records: 2,
            total_chunks: 1,
        },
        &mut out,
    );
    dec.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::ZoneSnapshotChunk {
            transfer_id: 500,
            chunk_index: 0,
            data: snap_zstd,
        },
        &mut out,
    );
    dec.on_net_message(
        None,
        HOST_PEER_ID,
        &NetMessage::ZoneSnapshotEnd {
            transfer_id: 500,
            location_id: "Suburb01".to_string(),
            zone_rev: 4,
        },
        &mut out,
    );
    let dag = dec.zone_dag("Suburb01").unwrap();
    assert!(dag.get(&good_rec.guid).is_some(), "valid record in snapshot must survive");
    assert!(dag.get(&oob_rec.guid).is_none(), "1e30 record in snapshot must be filtered out");

    // ------------------------------------------------------------------------
    // Part B: Host-authority spoof rejection (Guest->Guest and Guest->Host)
    // ------------------------------------------------------------------------
    let spoof_peer: u8 = 2;
    let spoof_guid = make_test_guid(401, 1);
    let spoof_rec = make_cable_rec(spoof_guid, TEST_STYLE_NEON, 55.0, false);
    let spoof_dec_commit = NetMessage::DecEditCommit {
        location_id: "Suburb01".to_string(),
        zone_rev: 99,
        author_peer: spoof_peer,
        guid: spoof_guid,
        op: DecEditOp::Upsert {
            record: spoof_rec,
            is_throw: false,
        },
    };
    let spoof_prog_msgs = [
        NetMessage::CheerSync {
            location_id: "Suburb01".to_string(),
            fraction: 0.99,
            visible: true,
        },
        NetMessage::ZoneCheerCompleted {
            location_id: "Suburb01".to_string(),
            unlocked_location_id: Some("Midtown".to_string()),
        },
        NetMessage::CoinLedgerSync {
            collected: vec![make_test_guid(402, 1)],
            spent: Vec::new(),
        },
        NetMessage::PurchaseCommit {
            req_id: 1,
            buyer_peer: spoof_peer,
            item_asset_path: TEST_STYLE_NEON.to_string(),
            kind: PurchaseKind::Decoration,
            spent_guids: Vec::new(),
        },
        NetMessage::PurchaseDenied {
            req_id: 1,
            reason: PurchaseDenyReason::InsufficientCoins,
        },
    ];

    // 1. Guest (peer 1) must reject all Host-only messages sent by non-host peer 2.
    dec.on_net_message(None, spoof_peer, &spoof_dec_commit, &mut out);
    assert!(dec.zone_dag("Suburb01").unwrap().get(&spoof_guid).is_none());
    dec.on_net_message(
        None,
        spoof_peer,
        &NetMessage::ZoneSnapshotBegin {
            transfer_id: 777,
            location_id: "Downtown".to_string(),
            zone_rev: 1,
            total_records: 1,
            total_chunks: 1,
        },
        &mut out,
    );
    assert_eq!(dec.incoming_snapshots_len(), 0);

    for m in &spoof_prog_msgs {
        prog.on_net_message(None, spoof_peer, "EvilGuest", m, &mut out, &mut toasts);
    }
    let ps = prog.snapshot();
    assert_eq!(ps.cheer_fraction, 0.0);
    assert!(ps.cheer_completed_zones.is_empty());
    assert_eq!(ps.coins_collected_total, 0);
    assert!(ps.owned_decorations.is_empty());
    assert_eq!(ps.purchases_denied, 0);

    stream.on_net_message(
        None,
        spoof_peer,
        &NetMessage::TutBarnStage {
            stage: TutBarnStageKind::Confirmed,
        },
        &mut out,
        &mut toasts,
    );
    stream.on_net_message(
        None,
        spoof_peer,
        &NetMessage::GarageDoorSync {
            location_id: "Suburb01".to_string(),
            z_cm: 200.0,
            open: true,
        },
        &mut out,
        &mut toasts,
    );
    assert_eq!(stream.snapshot().tut_barn_stage, None);
    assert_eq!(stream.snapshot().garage_syncs_applied, 0);

    // 2. Host (peer 0) must ALSO reject Host-only messages forged by a Guest (`from = 1`)!
    let mut host_dec = DecorationSyncManager::default();
    let mut host_prog = ProgressionSyncManager::default();
    host_dec.set_session(true, true, HOST_PEER_ID);
    host_dec.set_local_zone("Suburb01");
    host_prog.set_session(true, true, HOST_PEER_ID);
    host_prog.set_zone_state("Suburb01", true);

    host_dec.on_net_message(None, 1, &spoof_dec_commit, &mut out);
    assert_eq!(host_dec.zones_len(), 0);
    for m in &spoof_prog_msgs {
        host_prog.on_net_message(None, 1, "EvilGuest", m, &mut out, &mut toasts);
    }
    assert_eq!(host_prog.snapshot().coins_collected_total, 0);
    assert!(host_prog.snapshot().owned_decorations.is_empty());
    assert!(host_prog.snapshot().cheer_completed_zones.is_empty());

    // ------------------------------------------------------------------------
    // PART C: incoming_snapshots count cap (<= 8) & aggregate byte cap (<= 16 MiB)
    // ------------------------------------------------------------------------
    for tid in 1..=12u32 {
        dec.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::ZoneSnapshotBegin {
                transfer_id: tid,
                location_id: "Suburb01".to_string(),
                zone_rev: tid as u64,
                total_records: 10,
                total_chunks: 10,
            },
            &mut out,
        );
        dec.tick(None, 0.05, &mut out);
    }
    assert!(
        dec.incoming_snapshots_len() <= 8,
        "incoming_snapshots count must stay <= 8, got {}",
        dec.incoming_snapshots_len()
    );

    // Push 4 MiB chunks across active transfers -> aggregate MUST NEVER exceed 16 MiB!
    let chunk_4m = vec![0x5Au8; 4 * 1024 * 1024];
    for cidx in 0..6u16 {
        dec.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::ZoneSnapshotChunk {
                transfer_id: 12,
                chunk_index: cidx,
                data: chunk_4m.clone(),
            },
            &mut out,
        );
    }
    assert!(
        dec.incoming_snapshot_buffered_bytes() <= 16 * 1024 * 1024,
        "incoming_snapshots bytes must stay <= 16 MiB, got {}",
        dec.incoming_snapshot_buffered_bytes()
    );
    assert_eq!(dec.incoming_snapshot_buffered_bytes(), 16 * 1024 * 1024);
}

#[test]
fn t11_sync_mega_town_1000_dec_4_zones_7_peer_late_join_unicode_and_cold_reload() {
    use crate::sync::bootstrap_bundle::{
        split_bundle_into_net_chunks, BootstrapChunkAssembler, DEFAULT_BOOTSTRAP_CHUNK_BYTES,
    };
    use crate::sync::decorations::DecorationSyncManager;
    use crate::sync::progression::ProgressionSyncManager;
    use lutt_protocol::HOST_PEER_ID;

    let host_sb = TempSandbox::new("t11_mega_host");
    let camp_dir = coop_campaign_dir(host_sb.path(), "mega_town_2026").unwrap();
    fs::create_dir_all(&camp_dir).unwrap();

    // Deterministic xorshift64 for realistic high-entropy settled cable particle curves so the
    // real 1,000-decoration zstd bootstrap bundle genuinely exceeds 1 MiB (> 1,048,576 bytes).
    let mut rng: u64 = 0xD1B5_4A32_D192_ED03;
    let mut next_f64 = || -> f64 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let frac = (rng as f64) / (u64::MAX as f64);
        (frac - 0.5) * 8000.0
    };

    let zones = [
        ("TutHome", "Tutorial_Home_0.sav"),
        ("Suburb01", "Suburb01Edit_0.sav"),
        ("Downtown", "Downtown01B_0.sav"),
        ("Midtown", "Midtown01_0.sav"),
    ];
    let styles = [
        (TEST_CABLE_CLASS, TEST_STYLE_WARM_WHITE),
        (TEST_CABLE_CLASS, TEST_STYLE_NEON),
        (TEST_ORNAMENT_CLASS, TEST_STYLE_LUNAR_LANTERN),
        (TEST_PROP_CLASS, TEST_STYLE_NEON_HEART),
    ];

    let mut expected_records_by_zone: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    for (z_idx, (loc_id, file_name)) in zones.iter().enumerate() {
        let mut recs = Vec::with_capacity(250);
        for d_idx in 0..250u32 {
            let guid = make_test_guid(1100 + z_idx as u32, d_idx);
            let (cls, style) = styles[(d_idx as usize) % styles.len()];
            // Every 4th ornament attaches to an earlier cable parent in the same zone.
            let parent_guid = if cls == TEST_ORNAMENT_CLASS && d_idx >= 4 {
                make_test_guid(1100 + z_idx as u32, d_idx - 2)
            } else {
                lutt_protocol::Guid::ZERO
            };
            // 48 varied 3D f64 points per decoration (~1.15 KiB high-entropy IEEE-754 data)
            // -> 1,000 decorations produces a genuine > 1 MiB zstd-compressed bundle!
            let particles: Vec<[f64; 3]> = (0..48)
                .map(|_| [next_f64(), next_f64(), next_f64()])
                .collect();
            let start = [next_f64(), next_f64(), 120.0];
            let end = [next_f64(), next_f64(), 120.0];
            recs.push(lutt_protocol::messages::DecorationRecord {
                guid,
                class_path: cls.to_string(),
                start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
                start_translation: start,
                start_scale: [1.0, 1.0, 1.0],
                end_location: end,
                length: 200.0,
                parent_guid,
                style_path: style.to_string(),
                adjustments: std::collections::BTreeMap::new(),
                particle_positions: particles,
                rendered_mesh_scale: [1.0, 1.0, 1.0],
                icicle_variant: None,
            });
        }
        let slot_stem = file_name.trim_end_matches(".sav");
        let sav_bytes = make_level_sav_with_decorations(slot_stem, &recs);
        fs::write(camp_dir.join(file_name), &sav_bytes).unwrap();
        expected_records_by_zone.insert(*loc_id, recs.len());
    }

    // Build Host MasterSaveData.sav + user_0.sav with extreme UTF-16 emoji/CJK/RTL/255-char Steam
    // names, collected/spent coins, unlocked locations, and Host-private UserOptions.
    let extreme_unicode_name = format!(
        "🎄👨‍👩‍👧‍👦✨\u{202E}ライトアップ町\u{202C}_Éclair_{}",
        "Z".repeat(220)
    );
    assert!(extreme_unicode_name.chars().count() >= 240);
    let mut host_user_gvas = decode(&make_user_sav(
        "Downtown",
        &["TutHome", "Suburb01", "Downtown", "Midtown"],
        100.0,
        0.95,
    ))
    .unwrap();
    host_user_gvas.properties.push(PropertyTag {
        name: GvasString::from("PlayerSteamDisplayName"),
        type_name: PropertyTypeName::simple("StrProperty"),
        flags: 0,
        array_index: None,
        property_guid: None,
        extensions: None,
        value: PropertyValue::Str(GvasString::from(extreme_unicode_name.as_str())),
    });
    let coin_guids: Vec<lutt_protocol::Guid> = (0..12u32).map(|i| make_test_guid(1150, i)).collect();
    let spent_guids: Vec<lutt_protocol::Guid> = coin_guids[..4].to_vec();
    host_user_gvas.properties.push(PropertyTag {
        name: GvasString::from("Coins"),
        type_name: PropertyTypeName {
            name: GvasString::from("ArrayProperty"),
            inners: vec![PropertyTypeName {
                name: GvasString::from("StructProperty"),
                inners: vec![PropertyTypeName::simple("Guid")],
            }],
        },
        flags: 0,
        array_index: None,
        property_guid: None,
        extensions: None,
        value: PropertyValue::Array(
            coin_guids
                .iter()
                .map(|g| PropertyValue::Guid(g.0))
                .collect(),
        ),
    });
    host_user_gvas.properties.push(PropertyTag {
        name: GvasString::from("SpentCoins"),
        type_name: PropertyTypeName {
            name: GvasString::from("ArrayProperty"),
            inners: vec![PropertyTypeName {
                name: GvasString::from("StructProperty"),
                inners: vec![PropertyTypeName::simple("Guid")],
            }],
        },
        flags: 0,
        array_index: None,
        property_guid: None,
        extensions: None,
        value: PropertyValue::Array(
            spent_guids
                .iter()
                .map(|g| PropertyValue::Guid(g.0))
                .collect(),
        ),
    });
    let host_user_bytes = encode(&host_user_gvas);
    fs::write(camp_dir.join("MasterSaveData.sav"), make_master_sav()).unwrap();
    fs::write(camp_dir.join("user_0.sav"), &host_user_bytes).unwrap();

    // 1. Pack > 1 MiB zstd bootstrap bundle & split into wire chunks.
    let packed_bundle = pack_bootstrap_bundle_in(host_sb.path(), "mega_town_2026").unwrap();
    assert!(
        packed_bundle.len() > 1_048_576,
        "Mega-Town 1,000-dec zstd bundle must exceed 1 MiB, got {} bytes",
        packed_bundle.len()
    );
    let bundle_chunks = split_bundle_into_net_chunks(
        42,
        "mega_town_2026",
        &packed_bundle,
        DEFAULT_BOOTSTRAP_CHUNK_BYTES,
    )
    .unwrap();
    assert!(bundle_chunks.len() >= 20, "expected >=20 chunks for >1MiB bundle");

    // 2. Simultaneous 7-peer late-join: interleave chunk delivery into 7 Guest assemblers,
    //    unpack each with distinct Guest local solo UserOptions, and verify graft + Unicode fidelity!
    let guest_sandboxes: Vec<TempSandbox> = (1..=7)
        .map(|p| TempSandbox::new(&format!("t11_guest_{p}")))
        .collect();
    let mut guest_solo_orig = Vec::with_capacity(7);
    for (idx, sb) in guest_sandboxes.iter().enumerate() {
        let peer_num = idx + 1;
        let res = 50.0 + (peer_num as f64) * 5.0;
        let sfx = 0.1 * (peer_num as f64);
        let solo_u = make_user_sav("TutHome", &["TutHome"], res, sfx);
        fs::write(sb.path().join("user_0.sav"), &solo_u).unwrap();
        guest_solo_orig.push((res, sfx, solo_u));
    }

    let mut assemblers: Vec<BootstrapChunkAssembler> =
        (0..7).map(|_| BootstrapChunkAssembler::new()).collect();
    let mut assembled_bundles: Vec<Option<(String, Vec<u8>)>> = vec![None; 7];
    for chunk_msg in &bundle_chunks {
        let NetMessage::SaveBundleChunk {
            transfer_id,
            campaign_id,
            chunk_index,
            total_chunks,
            compressed_bytes,
            ..
        } = chunk_msg
        else {
            panic!("expected SaveBundleChunk");
        };
        for g_idx in 0..7 {
            if let Some(done) = assemblers[g_idx]
                .push_chunk(
                    *transfer_id,
                    campaign_id,
                    *chunk_index,
                    *total_chunks,
                    compressed_bytes.clone(),
                )
                .unwrap()
            {
                assembled_bundles[g_idx] = Some(done);
            }
        }
    }

    for g_idx in 0..7 {
        let (cid, bytes) = assembled_bundles[g_idx]
            .as_ref()
            .expect("every late-joining peer must finish bundle assembly");
        assert_eq!(cid, "mega_town_2026");
        assert_eq!(bytes.as_slice(), packed_bundle.as_slice());

        let sb = &guest_sandboxes[g_idx];
        let info = unpack_bootstrap_bundle_in(sb.path(), 9001, cid, bytes, false).unwrap();
        assert!(info.user_options_grafted);
        assert_eq!(info.files_written.len(), 6); // Master + user_0 + 4 zones

        let unpacked_user = decode(&fs::read(info.cache_dir.join("user_0.sav")).unwrap()).unwrap();
        let (exp_res, exp_sfx, ref orig_solo) = guest_solo_orig[g_idx];
        assert_eq!(read_option_float(&unpacked_user, "ResolutionPercent"), Some(exp_res));
        assert_eq!(read_option_float(&unpacked_user, "volume_sfx"), Some(exp_sfx));
        // Extreme UTF-16 emoji/CJK/RTL/255-char Steam name survived pack + strip + graft + decode!
        let saved_name = unpacked_user
            .find_property("PlayerSteamDisplayName")
            .and_then(|p| match &p.value {
                PropertyValue::Str(s) => Some(s.as_str()),
                _ => None,
            });
        assert_eq!(saved_name, Some(extreme_unicode_name.as_str()));
        // Solo save on disk remained byte-identical!
        assert_eq!(fs::read(sb.path().join("user_0.sav")).unwrap(), *orig_solo);
    }

    // 3. Host seeds all 1,000 decorations from disk across 4 zones & streams ZoneSnapshots to
    //    all 7 late-joining Guest DecorationSyncManagers -> 8-way exact ZoneDecDag convergence!
    let mut host_dec = DecorationSyncManager::default();
    host_dec.set_session(true, true, HOST_PEER_ID);
    let mut total_seeded = 0usize;
    for &(loc_id, _) in &zones {
        let seeded = host_dec.seed_zone_from_dir(loc_id, &camp_dir);
        assert_eq!(seeded, expected_records_by_zone[loc_id]);
        total_seeded += seeded;
    }
    assert_eq!(total_seeded, 1_000, "Host must seed all 1,000 decorations across 4 zones");

    let mut guest_decs: Vec<DecorationSyncManager> = (1..=7u8)
        .map(|pid| {
            let mut m = DecorationSyncManager::default();
            m.set_session(true, false, pid);
            m
        })
        .collect();

    let mut dummy_out = Vec::new();
    for &(loc_id, _) in &zones {
        for (g_idx, g_dec) in guest_decs.iter_mut().enumerate() {
            let peer_id = (g_idx + 1) as u8;
            let mut snap_msgs = Vec::new();
            host_dec.send_zone_snapshot_to_peer(None, peer_id, loc_id, &mut snap_msgs);
            assert!(snap_msgs.len() >= 3, "snapshot for {loc_id} must include Begin/Chunk/End");
            for (_, msg) in &snap_msgs {
                g_dec.on_net_message(None, HOST_PEER_ID, msg, &mut dummy_out);
            }
        }
    }

    for &(loc_id, _) in &zones {
        let host_dag = host_dec.zone_dag(loc_id).unwrap();
        let host_order = host_dag.topological_create_order();
        assert_eq!(host_order.len(), 250);
        for (g_idx, g_dec) in guest_decs.iter().enumerate() {
            let g_dag = g_dec
                .zone_dag(loc_id)
                .unwrap_or_else(|| panic!("guest {} missing zone {loc_id}", g_idx + 1));
            assert_eq!(
                g_dag.topological_create_order(),
                host_order,
                "8-way zone graph order mismatch on zone {loc_id} peer {}",
                g_idx + 1
            );
            for guid in &host_order {
                let h_rec = host_dag.get(guid).unwrap();
                let g_rec = g_dag.get(guid).unwrap();
                assert_eq!(g_rec.parent_guid, h_rec.parent_guid);
                assert_eq!(g_rec.style_path, h_rec.style_path);
                assert_eq!(g_rec.particle_positions.len(), h_rec.particle_positions.len());
            }
        }
    }

    // 4. Cold-restart reload fidelity: tear down Host completely, construct fresh managers,
    //    reload all 4 zones + user_0.sav from disk -> 100% exact 1,000-dec & CoinLedger match!
    let mut cold_dec = DecorationSyncManager::default();
    cold_dec.set_session(true, true, HOST_PEER_ID);
    let mut cold_total = 0usize;
    for &(loc_id, _) in &zones {
        let n = cold_dec.seed_zone_from_dir(loc_id, &camp_dir);
        assert_eq!(n, 250);
        cold_total += n;
        assert_eq!(
            cold_dec.zone_dag(loc_id).unwrap().topological_create_order(),
            host_dec.zone_dag(loc_id).unwrap().topological_create_order()
        );
    }
    assert_eq!(cold_total, 1_000);

    let mut cold_prog = ProgressionSyncManager::default();
    cold_prog.set_session(true, true, HOST_PEER_ID);
    cold_prog
        .seed_from_user_save_bytes(&fs::read(camp_dir.join("user_0.sav")).unwrap())
        .unwrap();
    let cold_ps = cold_prog.snapshot();
    assert_eq!(cold_ps.coins_collected_total, 12);
    assert_eq!(cold_ps.coins_spent_total, 4);
    assert_eq!(cold_ps.coin_balance, 8);
    assert_eq!(cold_ps.unlocked_locations.len(), 4);
}

#[test]
fn bug_live_h1_01_02_fresh_campaign_zero_file_bootstrap_and_session_transition() {
    let _guard = lock_global_sync_tests();
    let _reset = SaveIsolationResetGuard;
    let host_sb = TempSandbox::new("h1_01_host");
    let guest_sb = TempSandbox::new("h1_01_guest");

    // 1. Fresh Host campaign slot with 0 `.sav` files yet MUST pack & unpack cleanly
    //    so Guest never gets stuck waiting on `guest_bootstrap_pending`.
    create_slot_in(host_sb.path(), "fresh_town", "Fresh Town", 76561198000000123).unwrap();
    let packed = pack_bootstrap_bundle_in(host_sb.path(), "fresh_town")
        .expect("fresh campaign with 0 .sav files must pack valid empty bootstrap bundle");
    let chunks = split_bundle_into_net_chunks(7, "fresh_town", &packed, 1024).unwrap();
    assert_eq!(chunks.len(), 1);

    let solo_u0 = make_user_sav("TutHome", &["TutHome"], 85.0, 0.45);
    fs::write(guest_sb.path().join("user_0.sav"), &solo_u0).unwrap();
    let (cache_dir, _) =
        guest_cache_dir_and_prefix(guest_sb.path(), 76561198000000123, "fresh_town").unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(cache_dir.join("StaleOld_0.sav"), make_level_sav("StaleOld_0")).unwrap();

    let mut asm = BootstrapChunkAssembler::new();
    let mut assembled = None;
    for c in chunks {
        if let NetMessage::SaveBundleChunk {
            transfer_id,
            campaign_id,
            chunk_index,
            total_chunks,
            compressed_bytes,
            ..
        } = c
        {
            assembled = asm
                .push_chunk(transfer_id, &campaign_id, chunk_index, total_chunks, compressed_bytes)
                .unwrap();
        }
    }
    let (cid, bytes) = assembled.expect("zero-file bootstrap bundle must reassemble");
    assert_eq!(cid, "fresh_town");
    let info = unpack_bootstrap_bundle_in(guest_sb.path(), 76561198000000123, &cid, &bytes, false)
        .expect("zero-file bootstrap bundle must unpack cleanly");
    assert!(info.files_written.is_empty());
    assert!(
        !cache_dir.join("StaleOld_0.sav").exists(),
        "stale .sav files must still be purged on fresh 0-file unpack"
    );
    assert_eq!(
        fs::read(guest_sb.path().join("user_0.sav")).unwrap(),
        solo_u0,
        "Guest solo user_0.sav must remain byte-identical"
    );

    // 2. `sync_session_state` returns `true` on transition so `ui::push_gameplay_session_state`
    //    can re-announce connected transport peers.
    use lutt_protocol::{messages::TravelMode, HOST_PEER_ID};
    let mut out = Vec::new();
    let _ = crate::sync::sync_session_state(None, false, true, HOST_PEER_ID, TravelMode::FreeRoam, true, &mut out);
    assert!(crate::sync::sync_session_state(None, true, false, 1, TravelMode::FreeRoam, true, &mut out));
    assert!(!crate::sync::sync_session_state(None, true, false, 1, TravelMode::FreeRoam, true, &mut out));
    let _ = crate::sync::sync_session_state(None, false, true, HOST_PEER_ID, TravelMode::FreeRoam, true, &mut out);
}

#[test]
fn bug_live_main_menu_idle_does_not_stick_local_loading_screen_and_not_playable() {
    let _guard = lock_global_sync_tests();
    use crate::sync::streaming::StreamingSyncManager;
    use lutt_protocol::messages::PeerLoadState;

    // 1. Simulate the Title Screen (`Home_Int_MENU`) where `is_playable_zone("Home_Int_MENU") == false`
    //    sets `local_load_state` to `PeerLoadState::Loading` with no travel pending.
    let mut mgr = StreamingSyncManager::default();
    let mut msgs = Vec::new();
    let mut toasts = Vec::new();
    mgr.set_local_zone_for_test("Home_Int_MENU", PeerLoadState::Loading);

    assert!(mgr.is_idle_main_menu());
    assert!(
        !mgr.is_loading_hud_hidden(None),
        "idle Home_Int_MENU must NOT latch LOCAL_LOADING_SCREEN=true"
    );
    assert!(!mgr.evaluate_loading_hud_hidden(false, false, false));
    assert!(!mgr.should_scan_loading_widgets(false, false));

    // 2. Real loading movie, black camera fade, or visible loading widget STILL suppress HUD on Home_Int_MENU.
    assert!(mgr.should_scan_loading_widgets(true, false));
    assert!(mgr.should_scan_loading_widgets(false, true));
    assert!(mgr.evaluate_loading_hud_hidden(true, false, false));
    assert!(mgr.evaluate_loading_hud_hidden(false, true, false));
    assert!(mgr.evaluate_loading_hud_hidden(false, false, true));
    // Clear grace window back to idle.
    mgr.tick(None, 5.0, false, &[], &mut msgs, &mut toasts);
    assert!(!mgr.is_loading_hud_hidden(None));

    // 3. Queuing world entry from Main Menu (while still on `Home_Int_MENU`) OR entering a playable
    //    zone in `Loading` state immediately flips `is_idle_main_menu == false` and hides HUD.
    mgr.set_pending_world_entry_for_test(Some("Suburb01"));
    assert!(!mgr.is_idle_main_menu());
    assert!(mgr.is_loading_hud_hidden(None));
    assert!(mgr.evaluate_loading_hud_hidden(false, false, false));
    assert!(mgr.should_scan_loading_widgets(false, false));
    mgr.set_pending_world_entry_for_test(None);
    mgr.set_local_zone_for_test("Suburb01", PeerLoadState::Loading);
    assert!(!mgr.is_idle_main_menu());
    assert!(mgr.is_loading_hud_hidden(None));
    assert!(mgr.evaluate_loading_hud_hidden(false, false, false));
    assert!(mgr.should_scan_loading_widgets(false, false));

    // 4. `sync::is_in_playable_world()` must return `false` on `Home_Int_MENU` and `Credits`,
    //    and `true` on real playable zones (`Suburb01`).
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Home_Int_MENU", PeerLoadState::Loading);
    }
    assert!(
        !crate::sync::is_in_playable_world(),
        "Home_Int_MENU must not be reported as playable world"
    );
    let _ = crate::sync::tick_gameplay(None, 0.05, &mut msgs, &mut toasts);
    assert!(
        !crate::sync::is_local_loading_screen(),
        "LOCAL_LOADING_SCREEN must stay false when idle on Home_Int_MENU"
    );
    assert!(
        crate::ui::should_allow_ui_mutation(crate::sync::is_local_loading_screen()),
        "W_MainMenu_C injection & Main Menu modals must be permitted on idle Home_Int_MENU"
    );
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Credits", PeerLoadState::Loading);
    }
    assert!(!crate::sync::is_in_playable_world());
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Suburb01", PeerLoadState::Settled);
    }
    assert!(crate::sync::is_in_playable_world());
    // Restore default state for subsequent tests.
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Home_Int_MENU", PeerLoadState::Settled);
    }
}

#[test]
fn sandbox_authority_mod_lifecycle_and_all_9_cheat_actions() {
    let _guard = lock_global_sync_tests();
    use crate::sync::{
        execute_gameplay_rpc, execute_sandbox_cheat, is_peer_authorized_admin,
        on_peer_connected, on_peer_disconnected, snapshot_gameplay_sync,
        snapshot_gameplay_sync_json, sync_admin_peers, sync_sandbox_config, sync_session_state,
        GameplayRpcOp, SandboxConfigPatch,
    };
    use lutt_protocol::messages::{
        CheatAction, NetMessage, PeerLoadState, PurchaseKind, TravelMode,
    };
    use lutt_protocol::{
        ALL_CLOTHING_ITEM_PATHS, ALL_DECORATION_STYLES, CAMPAIGN_LOCATIONS, HOST_PEER_ID,
        MAX_CHEAT_GRANT_COINS, MAX_MOVE_SPEED_PCT, MIN_MOVE_SPEED_PCT,
    };

    let mut out_msgs = Vec::new();
    let mut out_toasts = Vec::new();

    // 0. Reset to out-of-session: solo sandbox execution MUST be rejected.
    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    assert!(execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::GrantCoins { amount: 100 },
        &mut out_msgs,
        &mut out_toasts,
    )
    .is_err());

    // 1. Start Host session in Suburb01 with Peer 1 and Peer 2 connected.
    assert!(sync_session_state(
        None,
        true,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    ));
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Suburb01", PeerLoadState::Settled);
        st.progression.set_zone_state("Suburb01", true);
    }
    on_peer_connected(1, &mut out_msgs);
    on_peer_connected(2, &mut out_msgs);
    out_msgs.clear();
    out_toasts.clear();

    assert!(is_peer_authorized_admin(HOST_PEER_ID));
    assert!(!is_peer_authorized_admin(1));
    assert!(!is_peer_authorized_admin(2));

    // 2. Non-Mod Guest spoof MUST be rejected & increment rejected_cheat_reqs with zero mutations.
    let spoof = execute_sandbox_cheat(
        None,
        2,
        "SneakyGuest",
        CheatAction::GrantCoins { amount: 500 },
        &mut out_msgs,
        &mut out_toasts,
    );
    assert!(spoof.is_err());
    assert!(out_msgs.is_empty());
    let snap = snapshot_gameplay_sync();
    assert_eq!(snap.sandbox.rejected_cheat_reqs, 1);
    assert_eq!(snap.sandbox.executed_cheat_reqs, 0);
    assert_eq!(snap.progression.coin_balance, 0);

    // 3. Promote Peer 2 to Moderator -> authorized!
    sync_admin_peers(&[2]);
    assert!(is_peer_authorized_admin(2));
    assert!(!is_peer_authorized_admin(1));

    // Action #1: GrantCoins (normal + clamped above MAX_CHEAT_GRANT_COINS)
    assert_eq!(
        execute_sandbox_cheat(
            None,
            2,
            "Clara",
            CheatAction::GrantCoins { amount: 250 },
            &mut out_msgs,
            &mut out_toasts,
        )
        .unwrap(),
        None
    );
    assert_eq!(
        execute_sandbox_cheat(
            None,
            HOST_PEER_ID,
            "Host",
            CheatAction::GrantCoins { amount: 99_999 },
            &mut out_msgs,
            &mut out_toasts,
        )
        .unwrap(),
        None
    );
    let snap = snapshot_gameplay_sync();
    assert_eq!(
        snap.progression.coin_balance,
        250 + MAX_CHEAT_GRANT_COINS as usize
    );
    // Verify deterministic SB-prefixed GUIDs broadcasted in CoinLedgerSync
    let ledger_syncs: Vec<_> = out_msgs
        .iter()
        .filter_map(|(t, m)| match m {
            NetMessage::CoinLedgerSync { collected, spent } if t.is_none() => {
                Some((collected.len(), spent.len(), collected[0]))
            }
            _ => None,
        })
        .collect();
    assert_eq!(ledger_syncs.len(), 2);
    assert_eq!(ledger_syncs[1].0, 250 + MAX_CHEAT_GRANT_COINS as usize);
    assert_eq!(ledger_syncs[1].1, 0);
    assert_eq!(&ledger_syncs[0].2 .0[0..2], &[0x53, 0x42]);

    // Action #2: UnlockAllDecorations (66 styles, 100% dedup on repeat, zero toast spam on Guest)
    out_msgs.clear();
    out_toasts.clear();
    assert_eq!(
        execute_sandbox_cheat(
            None,
            HOST_PEER_ID,
            "Host",
            CheatAction::UnlockAllDecorations,
            &mut out_msgs,
            &mut out_toasts,
        )
        .unwrap(),
        None
    );
    let dec_commits: Vec<_> = out_msgs
        .iter()
        .filter(|(t, m)| {
            t.is_none()
                && matches!(
                    m,
                    NetMessage::PurchaseCommit {
                        req_id: 0,
                        kind: PurchaseKind::Decoration,
                        spent_guids,
                        ..
                    } if spent_guids.is_empty()
                )
        })
        .collect();
    assert_eq!(dec_commits.len(), ALL_DECORATION_STYLES.len());
    assert_eq!(dec_commits.len(), 66);
    assert_eq!(out_toasts.len(), 1);
    // Feed all 66 PurchaseCommits into a fresh Guest ProgressionSyncManager: 66 owned, 0 toasts!
    let mut guest_prog = crate::sync::progression::ProgressionSyncManager::default();
    guest_prog.set_session(true, false, 1);
    let mut g_out = Vec::new();
    let mut g_toasts = Vec::new();
    for (_, m) in &out_msgs {
        guest_prog.on_net_message(None, HOST_PEER_ID, "Host", m, &mut g_out, &mut g_toasts);
    }
    assert_eq!(guest_prog.snapshot().owned_decorations.len(), 66);
    assert!(g_toasts.is_empty(), "bulk req_id=0 unlock must emit 0 per-item toasts");
    // Repeat UnlockAllDecorations -> 0 new messages!
    out_msgs.clear();
    execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::UnlockAllDecorations,
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert!(out_msgs.is_empty());

    // Action #3: UnlockAllOutfits (36 items incl. PDA_CL_ElfSuit & PDA_CL_SantaSuit, 100% dedup)
    out_msgs.clear();
    out_toasts.clear();
    execute_sandbox_cheat(
        None,
        2,
        "Clara",
        CheatAction::UnlockAllOutfits,
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    let outfit_commits: Vec<_> = out_msgs
        .iter()
        .filter(|(t, m)| {
            t.is_none()
                && matches!(
                    m,
                    NetMessage::PurchaseCommit {
                        req_id: 0,
                        kind: PurchaseKind::Clothing,
                        spent_guids,
                        ..
                    } if spent_guids.is_empty()
                )
        })
        .collect();
    assert_eq!(outfit_commits.len(), ALL_CLOTHING_ITEM_PATHS.len());
    assert_eq!(outfit_commits.len(), 36);
    for (_, m) in &out_msgs {
        guest_prog.on_net_message(None, HOST_PEER_ID, "Host", m, &mut g_out, &mut g_toasts);
    }
    let g_snap = guest_prog.snapshot();
    assert_eq!(g_snap.owned_clothing.len(), 36);
    assert!(g_snap
        .owned_clothing
        .iter()
        .any(|p| p.contains("PDA_CL_ElfSuit")));
    assert!(g_snap
        .owned_clothing
        .iter()
        .any(|p| p.contains("PDA_CL_SantaSuit")));
    assert!(g_toasts.is_empty());
    // Repeat UnlockAllOutfits -> 0 new messages!
    out_msgs.clear();
    execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::UnlockAllOutfits,
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert!(out_msgs.is_empty());

    // Action #4: UnlockAllLocations (21 campaign neighborhoods, deduplicated)
    out_msgs.clear();
    out_toasts.clear();
    execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::UnlockAllLocations,
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert_eq!(out_msgs.len(), 1);
    match &out_msgs[0].1 {
        NetMessage::CampaignFlagsSync {
            unlocked_locations, ..
        } => {
            assert_eq!(unlocked_locations.len(), CAMPAIGN_LOCATIONS.len());
            assert_eq!(unlocked_locations.len(), 21);
        }
        other => panic!("expected CampaignFlagsSync, got {other:?}"),
    }
    out_msgs.clear();
    execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::UnlockAllLocations,
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert!(out_msgs.is_empty(), "second UnlockAllLocations must be deduplicated");

    // Action #5: FillCurrentZoneCheer
    out_msgs.clear();
    out_toasts.clear();
    execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::FillCurrentZoneCheer,
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert!(out_msgs.iter().any(|(_, m)| matches!(
        m,
        NetMessage::CheerSync { location_id, fraction, visible: true }
            if location_id == "Suburb01" && (*fraction - 1.0).abs() < 1e-5
    )));
    assert!(out_msgs.iter().any(|(_, m)| matches!(
        m,
        NetMessage::ZoneCheerCompleted { location_id, .. } if location_id == "Suburb01"
    )));

    // Action #6: SetFreeShopping
    let patch = execute_sandbox_cheat(
        None,
        2,
        "Clara",
        CheatAction::SetFreeShopping { enabled: true },
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert_eq!(
        patch,
        Some(SandboxConfigPatch {
            free_shopping: Some(true),
            unlimited_lights: None,
            move_speed_pct: None,
            time_of_day: None,
        })
    );
    assert!(snapshot_gameplay_sync().sandbox.free_shopping);
    assert!(snapshot_gameplay_sync().progression.free_shopping);

    // Action #7: SetUnlimitedLights
    let patch = execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::SetUnlimitedLights { enabled: true },
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert_eq!(
        patch,
        Some(SandboxConfigPatch {
            free_shopping: None,
            unlimited_lights: Some(true),
            move_speed_pct: None,
            time_of_day: None,
        })
    );

    // Action #8: SetMoveSpeedMultiplier (clamping below 100 and above 200)
    let patch_low = execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::SetMoveSpeedMultiplier { scale_pct: 25 },
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert_eq!(patch_low.unwrap().move_speed_pct, Some(MIN_MOVE_SPEED_PCT));
    let patch_high = execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::SetMoveSpeedMultiplier { scale_pct: 999 },
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert_eq!(patch_high.unwrap().move_speed_pct, Some(MAX_MOVE_SPEED_PCT));
    let patch_mid = execute_gameplay_rpc(
        None,
        GameplayRpcOp::ExecuteCheat {
            from_peer: 2,
            from_name: "Clara".to_string(),
            action: CheatAction::SetMoveSpeedMultiplier { scale_pct: 150 },
        },
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert_eq!(patch_mid["move_speed_pct"], 150);

    // Action #9: SummonAllToSender (Host in Suburb01)
    out_msgs.clear();
    execute_sandbox_cheat(
        None,
        HOST_PEER_ID,
        "Host",
        CheatAction::SummonAllToSender,
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert!(out_msgs.iter().any(|(t, m)| {
        t.is_none()
            && matches!(
                m,
                NetMessage::SummonWarp {
                    target_location_id,
                    sender_peer_id,
                    ..
                } if target_location_id == "Suburb01" && *sender_peer_id == HOST_PEER_ID
            )
    }));

    // Verify GameplaySyncSnapshot JSON includes the complete `sandbox` block.
    let snap_json: serde_json::Value =
        serde_json::from_str(&snapshot_gameplay_sync_json()).unwrap();
    assert_eq!(snap_json["sandbox"]["admin_peers"], serde_json::json!([2]));
    assert_eq!(snap_json["sandbox"]["free_shopping"], true);
    assert_eq!(snap_json["sandbox"]["unlimited_lights"], true);
    assert_eq!(snap_json["sandbox"]["move_speed_pct"], 150);
    assert_eq!(snap_json["sandbox"]["rejected_cheat_reqs"], 1);
    assert!(snap_json["sandbox"]["executed_cheat_reqs"].as_u64().unwrap() >= 11);

    // Disconnect Mod Peer 2 -> removed from admin_peers immediately!
    on_peer_disconnected(None, 2);
    assert!(!is_peer_authorized_admin(2));
    assert!(execute_sandbox_cheat(
        None,
        2,
        "Clara",
        CheatAction::GrantCoins { amount: 10 },
        &mut out_msgs,
        &mut out_toasts,
    )
    .is_err());

    // Re-promote Peer 1, then simulate HostMigrated (role flip) -> clears admin_peers & sandbox config!
    sync_admin_peers(&[1]);
    assert!(is_peer_authorized_admin(1));
    sync_sandbox_config(
        None,
        true,
        true,
        200,
        lutt_protocol::messages::TimeOfDayPreset::Night,
    );
    assert!(sync_session_state(
        None,
        true,
        false,
        1,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    ));
    let migrated_snap = snapshot_gameplay_sync();
    assert!(migrated_snap.sandbox.admin_peers.is_empty());
    assert!(!migrated_snap.sandbox.free_shopping);
    assert!(!migrated_snap.sandbox.unlimited_lights);
    assert_eq!(migrated_snap.sandbox.move_speed_pct, MIN_MOVE_SPEED_PCT);
    assert_eq!(
        migrated_snap.sandbox.time_of_day,
        lutt_protocol::messages::TimeOfDayPreset::Auto
    );

    // Session exit cleans everything back to defaults.
    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    let exited_snap = snapshot_gameplay_sync();
    assert!(exited_snap.sandbox.admin_peers.is_empty());
    assert!(!exited_snap.sandbox.free_shopping);
    assert!(!exited_snap.sandbox.unlimited_lights);
    assert_eq!(exited_snap.sandbox.move_speed_pct, MIN_MOVE_SPEED_PCT);
}

#[test]
fn sandbox_free_shopping_zero_coin_arbitration_and_move_speed_math() {
    use crate::sync::progression::ProgressionSyncManager;
    use crate::sync::proxies::{
        compute_sandbox_pawn_speeds, compute_summon_offset_pos, SUMMON_LATERAL_OFFSET_CM,
    };
    use lutt_protocol::messages::{NetMessage, PurchaseDenyReason, PurchaseKind};
    use lutt_protocol::{ALL_CLOTHING_ITEM_PATHS, ALL_DECORATION_STYLES, HOST_PEER_ID};

    let mut host = ProgressionSyncManager::default();
    host.set_session(true, true, HOST_PEER_ID);
    let mut msgs = Vec::new();
    let mut toasts = Vec::new();

    // 1. With 0 coins and free_shopping == false: Guest PurchaseReq(cost=50) DENIED.
    let dec_path = ALL_DECORATION_STYLES[0].to_string();
    host.on_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PurchaseReq {
            req_id: 1,
            item_asset_path: dec_path.clone(),
            kind: PurchaseKind::Decoration,
            cost: 50,
        },
        &mut msgs,
        &mut toasts,
    );
    assert!(matches!(
        msgs.as_slice(),
        [(
            Some(1),
            NetMessage::PurchaseDenied {
                req_id: 1,
                reason: PurchaseDenyReason::InsufficientCoins
            }
        )]
    ));

    // 2. Enable Free Shopping: same 0-coin PurchaseReq(cost=50) APPROVED with spent_guids = []!
    msgs.clear();
    host.set_free_shopping(true);
    assert!(host.free_shopping());
    host.on_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PurchaseReq {
            req_id: 2,
            item_asset_path: dec_path.clone(),
            kind: PurchaseKind::Decoration,
            cost: 50,
        },
        &mut msgs,
        &mut toasts,
    );
    assert!(matches!(
        msgs.as_slice(),
        [(
            None,
            NetMessage::PurchaseCommit {
                req_id: 2,
                buyer_peer: 1,
                kind: PurchaseKind::Decoration,
                spent_guids,
                ..
            }
        )] if spent_guids.is_empty()
    ));

    // 3. With 25 coins in wallet + Free Shopping ON: buying a 25-coin outfit leaves all 25 coins intact!
    msgs.clear();
    assert_eq!(host.grant_sandbox_coins(None, 25, &mut msgs), 25);
    msgs.clear();
    let elf_suit = ALL_CLOTHING_ITEM_PATHS
        .iter()
        .find(|(p, _)| p.contains("PDA_CL_ElfSuit"))
        .unwrap()
        .0
        .to_string();
    host.on_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PurchaseReq {
            req_id: 3,
            item_asset_path: elf_suit,
            kind: PurchaseKind::Clothing,
            cost: 25,
        },
        &mut msgs,
        &mut toasts,
    );
    assert_eq!(host.snapshot().coin_balance, 25);
    assert!(matches!(
        msgs.as_slice(),
        [(None, NetMessage::PurchaseCommit { req_id: 3, spent_guids, .. })] if spent_guids.is_empty()
    ));

    // 4. Session exit resets free_shopping to false!
    host.set_session(false, true, HOST_PEER_ID);
    assert!(!host.free_shopping());

    // 5. Move speed & throw distance scaling math (verified BP_HolidayCharacter_C baselines: 200 / 500 / 400 / 3500)
    assert_eq!(
        compute_sandbox_pawn_speeds(100, false, false),
        (200.0, 500.0, 400.0, 200.0, 3500.0)
    );
    assert_eq!(
        compute_sandbox_pawn_speeds(100, true, false),
        (200.0, 500.0, 400.0, 500.0, 3500.0)
    );
    assert_eq!(
        compute_sandbox_pawn_speeds(150, false, true),
        (300.0, 750.0, 600.0, 300.0, 7000.0)
    );
    assert_eq!(
        compute_sandbox_pawn_speeds(200, true, false),
        (400.0, 1000.0, 800.0, 1000.0, 3500.0)
    );
    // Out-of-range clamped cleanly to [100, 200]
    assert_eq!(
        compute_sandbox_pawn_speeds(50, false, false),
        (200.0, 500.0, 400.0, 200.0, 3500.0)
    );
    assert_eq!(
        compute_sandbox_pawn_speeds(500, true, true),
        (400.0, 1000.0, 800.0, 1000.0, 7000.0)
    );

    // 6. Summon +120cm lateral offset fans peers around sender without stacking and rejects NaN.
    let base = [1000.0, 2000.0, 150.0];
    let p1 = compute_summon_offset_pos(base, 0.0, 1).unwrap();
    let p2 = compute_summon_offset_pos(base, 0.0, 2).unwrap();
    let d1 = ((p1[0] - base[0]).hypot(p1[1] - base[1]) - SUMMON_LATERAL_OFFSET_CM).abs();
    let d2 = ((p2[0] - base[0]).hypot(p2[1] - base[1]) - SUMMON_LATERAL_OFFSET_CM).abs();
    assert!(d1 < 1e-3 && d2 < 1e-3);
    assert!((p1[0] - p2[0]).hypot(p1[1] - p2[1]) > 50.0);
    assert!(compute_summon_offset_pos([f32::NAN, 0.0, 0.0], 0.0, 1).is_none());
}

#[test]
fn sandbox_summon_warp_routing_and_held_tether_star_relay() {
    let _guard = lock_global_sync_tests();
    use crate::sync::{
        execute_sandbox_cheat, handle_net_message, on_peer_connected, snapshot_gameplay_sync,
        sync_admin_peers, sync_session_state, tick_gameplay,
    };
    use lutt_protocol::messages::{
        CheatAction, NetMessage, PeerLoadState, PlayerPose, TravelMode,
    };
    use lutt_protocol::{hash_location_id, HOST_PEER_ID};

    let mut out_msgs = Vec::new();
    let mut out_toasts = Vec::new();

    // 1. Guest session in TutHome receives SummonWarp -> spoofed/self ignored, Host cross-zone travels!
    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    assert!(sync_session_state(
        None,
        true,
        false,
        1,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    ));
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("TutHome", PeerLoadState::Settled);
    }
    // Let post-load grace (2.2s, dt clamped <= 0.25s) clear cleanly.
    for _ in 0..10 {
        let _ = tick_gameplay(None, 0.25, &mut out_msgs, &mut out_toasts);
    }
    out_msgs.clear();
    out_toasts.clear();

    // Spoofed SummonWarp from non-Host peer 2 MUST be ignored.
    assert!(handle_net_message(
        None,
        2,
        "Guest2",
        &NetMessage::SummonWarp {
            target_location_id: "Suburb01".to_string(),
            target_pos: [100.0, 200.0, 50.0],
            target_yaw: 90.0,
            sender_peer_id: 2,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    assert_eq!(snapshot_gameplay_sync().sandbox.summon_warps_received, 0);
    assert_eq!(snapshot_gameplay_sync().streaming.local_location_id, "TutHome");

    // Self-sent SummonWarp (sender_peer_id == local_peer_id = 1) MUST be ignored.
    assert!(handle_net_message(
        None,
        HOST_PEER_ID,
        "Host",
        &NetMessage::SummonWarp {
            target_location_id: "Suburb01".to_string(),
            target_pos: [100.0, 200.0, 50.0],
            target_yaw: 90.0,
            sender_peer_id: 1,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    assert_eq!(snapshot_gameplay_sync().sandbox.summon_warps_received, 0);

    // Authentic Host SummonWarp to Suburb01 moves Guest across zones!
    assert!(handle_net_message(
        None,
        HOST_PEER_ID,
        "Host",
        &NetMessage::SummonWarp {
            target_location_id: "Suburb01".to_string(),
            target_pos: [450.0, -320.0, 120.0],
            target_yaw: 45.0,
            sender_peer_id: HOST_PEER_ID,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    let snap = snapshot_gameplay_sync();
    assert_eq!(snap.sandbox.summon_warps_received, 1);
    assert_eq!(snap.streaming.local_location_id, "Suburb01");

    // Same-zone SummonWarp increments summon_warps_received without leaving Suburb01.
    out_toasts.clear();
    assert!(handle_net_message(
        None,
        HOST_PEER_ID,
        "Host",
        &NetMessage::SummonWarp {
            target_location_id: "Suburb01".to_string(),
            target_pos: [550.0, -220.0, 120.0],
            target_yaw: 180.0,
            sender_peer_id: HOST_PEER_ID,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    assert_eq!(snapshot_gameplay_sync().sandbox.summon_warps_received, 2);
    assert!(!out_toasts.is_empty());

    // 2. Host session: Mod Guest Peer 2 triggers SummonAllToSender -> Host broadcasts SummonWarp
    //    AND warps Host itself to Peer 2's zone; plus PlayerHeldTether Host star-relay stamps peer_id!
    assert!(sync_session_state(
        None,
        true,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    ));
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("TutHome", PeerLoadState::Settled);
    }
    on_peer_connected(1, &mut out_msgs);
    on_peer_connected(2, &mut out_msgs);
    sync_admin_peers(&[2]);
    // Register Peer 2 in Midtown with a live pose.
    assert!(handle_net_message(
        None,
        2,
        "Clara",
        &NetMessage::PeerLocation {
            peer_id: 2,
            location_id: "Midtown".to_string(),
            state: PeerLoadState::Settled,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    for _ in 0..10 {
        let _ = tick_gameplay(None, 0.25, &mut out_msgs, &mut out_toasts);
    }
    assert!(handle_net_message(
        None,
        2,
        "Clara",
        &NetMessage::PlayerPose(PlayerPose {
            peer_id: 2,
            location_id_hash: hash_location_id("Midtown"),
            pos: [1200.0, -800.0, 95.0],
            vel: [0i16; 3],
            yaw_i16: 1350,
            aim_pitch_i8: 0,
            flags: 0,
            flight_sparkle: 0,
        }),
        &mut out_msgs,
        &mut out_toasts,
    ));

    out_msgs.clear();
    out_toasts.clear();
    execute_sandbox_cheat(
        None,
        2,
        "Clara",
        CheatAction::SummonAllToSender,
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert!(out_msgs.iter().any(|(t, m)| {
        t.is_none()
            && matches!(
                m,
                NetMessage::SummonWarp {
                    target_location_id,
                    sender_peer_id: 2,
                    ..
                } if target_location_id == "Midtown"
            )
    }));
    // Host itself also warped to Clara's zone!
    assert_eq!(snapshot_gameplay_sync().streaming.local_location_id, "Midtown");
    assert_eq!(snapshot_gameplay_sync().sandbox.summon_warps_received, 1);

    // 3. PlayerHeldTether Host star-relay: Peer 1 spoofing peer_id=99 gets stamped to peer_id=1
    //    and relayed ONLY to Peer 2; NaN anchor_pos dropped!
    out_msgs.clear();
    assert!(handle_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PlayerHeldTether {
            peer_id: 99,
            active: true,
            zone_id: "Midtown".to_string(),
            style_asset_path:
                "/Game/Blueprints/DecorationData/Cables/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite"
                    .to_string(),
            anchor_pos: [100.0, 200.0, 300.0],
            palette: [0xFFE6B3; 6],
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    let relayed_tethers: Vec<_> = out_msgs
        .iter()
        .filter(|(_, m)| matches!(m, NetMessage::PlayerHeldTether { .. }))
        .collect();
    assert_eq!(relayed_tethers.len(), 1);
    assert_eq!(relayed_tethers[0].0, Some(2));
    match &relayed_tethers[0].1 {
        NetMessage::PlayerHeldTether { peer_id, .. } => assert_eq!(*peer_id, 1),
        _ => unreachable!(),
    }

    // NaN anchor_pos must NOT be relayed!
    out_msgs.clear();
    assert!(handle_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PlayerHeldTether {
            peer_id: 1,
            active: true,
            zone_id: "Midtown".to_string(),
            style_asset_path:
                "/Game/Blueprints/DecorationData/Cables/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite"
                    .to_string(),
            anchor_pos: [f32::NAN, 0.0, 0.0],
            palette: [0xFFE6B3; 6],
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    assert!(out_msgs.is_empty());

    // Cleanup back to idle.
    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
}

#[test]
fn bug_w2b_02_mid_travel_summon_warp_redirects_after_load_and_reconciles_decorations_zone() {
    let _guard = lock_global_sync_tests();
    use crate::sync::{
        execute_sandbox_cheat, handle_net_message, on_peer_connected, sync_admin_peers,
        sync_session_state, tick_gameplay,
    };
    use lutt_protocol::messages::{CheatAction, NetMessage, PeerLoadState, TravelMode};
    use lutt_protocol::HOST_PEER_ID;

    let mut out_msgs = Vec::new();
    let mut out_toasts = Vec::new();

    let _ = sync_session_state(
        None,
        true,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    on_peer_connected(1, &mut out_msgs);
    sync_admin_peers(&[1]);

    // Peer 1 (Mod Guest) is settled in Suburb01.
    assert!(handle_net_message(
        None,
        1,
        "GuestMod",
        &NetMessage::PeerLocation {
            peer_id: 1,
            location_id: "Suburb01".to_string(),
            state: PeerLoadState::Settled,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));

    // Host enters Loading into Midtown (simulating an in-flight `ChangeLevelEvent` to Midtown).
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Midtown", PeerLoadState::Loading);
        // Simulate stale `decorations.local_zone` still on "Suburb01" with `local_dirty` already consumed.
        st.decorations.set_local_zone("Suburb01");
        let _ = st.streaming.take_dirty_zone_events();
    }

    // 1. Mid-travel `SummonAllToSender` arrives from Mod Guest in Suburb01 while Host is Loading Midtown.
    out_msgs.clear();
    out_toasts.clear();
    let res = execute_sandbox_cheat(
        None,
        1,
        "GuestMod",
        CheatAction::SummonAllToSender,
        &mut out_msgs,
        &mut out_toasts,
    );
    assert!(res.is_ok(), "Mod Guest SummonAllToSender must succeed");
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(st.streaming.local_location_id(), "Midtown");
        assert!(st.streaming.has_pending_travel_to("Suburb01"));
        assert!(
            st.pending_summon_warp
                .as_ref()
                .is_some_and(|(loc, _, _)| loc == "Suburb01"),
            "pending_summon_warp must persist across in-flight load"
        );
    }

    // 2. Host's in-flight Midtown load finishes (`Loading -> Settled`), opening the post-load grace window.
    //    Externally reported `snapshot().local_load_state` MUST stay `Loading` while redirecting to Suburb01,
    //    AND `decorations.local_zone` must reconcile to `"Midtown"` immediately on tick!
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Midtown", PeerLoadState::Settled);
        let _ = st.streaming.take_dirty_zone_events();
        // Force stale decorations zone without `local_dirty` to prove unconditional reconciliation.
        st.decorations.set_local_zone("TutHome");
    }
    let _ = tick_gameplay(None, 0.20, &mut out_msgs, &mut out_toasts);
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(
            st.decorations.local_zone(),
            "Midtown",
            "decorations.local_zone must reconcile even when local_dirty was false"
        );
        assert_eq!(
            st.streaming.snapshot().local_load_state,
            PeerLoadState::Loading,
            "snapshot must not report Settled in Midtown while deferred summon redirect to Suburb01 is pending"
        );
        assert!(st.pending_summon_warp.is_some());
    }

    // 3. Advance past post-load settle grace -> Host immediately redirects to Suburb01, settles,
    //    clears `pending_summon_warp`, and reconciles `decorations.local_zone` to `"Suburb01"`.
    for _ in 0..15 {
        let _ = tick_gameplay(None, 0.20, &mut out_msgs, &mut out_toasts);
    }
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(st.streaming.local_location_id(), "Suburb01");
        assert_eq!(st.streaming.snapshot().local_load_state, PeerLoadState::Settled);
        assert_eq!(st.decorations.local_zone(), "Suburb01");
        assert!(st.pending_summon_warp.is_none());
        assert!(!st.streaming.has_pending_travel());
    }

    // 4. Even if `pending_local_travel` is cleared externally while `pending_summon_warp` targets
    //    another zone (`Midtown`), tick immediately re-triggers travel to `Midtown`!
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.pending_summon_warp = Some(("Midtown".to_string(), [10.0, 20.0, 30.0], 90.0));
        st.streaming.clear_pending_local_travel();
    }
    let _ = tick_gameplay(None, 0.20, &mut out_msgs, &mut out_toasts);
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(st.streaming.local_location_id(), "Midtown");
        assert_eq!(st.decorations.local_zone(), "Midtown");
        assert!(st.pending_summon_warp.is_none());
    }

    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
}

#[test]
fn live_cable_physics_pause_cutscene_and_origin_guards_integration() {
    let _guard = lock_global_sync_tests();
    use crate::sync::decorations::{HeldTetherPhase, ThrowFlightStage, DEFAULT_HELD_TETHER_PALETTE};
    use crate::sync::{
        execute_gameplay_rpc, handle_net_message, on_peer_connected, sync_session_state,
        tick_gameplay, GameplayRpcOp,
    };
    use lutt_protocol::messages::{
        DecEditOp, NetMessage, PeerLoadState, PlayerPose, TravelMode,
    };
    use lutt_protocol::{hash_location_id, Guid, HOST_PEER_ID};

    let mut out_msgs = Vec::new();
    let mut out_toasts = Vec::new();

    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    assert!(sync_session_state(
        None,
        true,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    ));
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Suburb01", PeerLoadState::Settled);
    }
    on_peer_connected(1, &mut out_msgs);
    assert!(handle_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PeerLocation {
            peer_id: 1,
            location_id: "Suburb01".to_string(),
            state: PeerLoadState::Settled,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    for _ in 0..10 {
        let _ = tick_gameplay(None, 0.25, &mut out_msgs, &mut out_toasts);
    }

    // 1. Uninitialized origin pose (0,0,0) must NOT expose a throw hand origin.
    assert!(handle_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: hash_location_id("Suburb01"),
            pos: [0.0, 0.0, 0.0],
            yaw_i16: 0,
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        }),
        &mut out_msgs,
        &mut out_toasts,
    ));
    let _ = tick_gameplay(None, 0.05, &mut out_msgs, &mut out_toasts);
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert!(st.proxies.peer_throw_hand_origin(1, "Suburb01").is_none());
    }

    // 2. Valid same-zone peer pose -> PlayerHeldTether enters Throw1Flight immediately ->
    //    SetGamePaused(true) freezes Throw1Flight clock -> unpause transitions to HeldLive.
    assert!(handle_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: hash_location_id("Suburb01"),
            pos: [200.0, 300.0, 60.0],
            yaw_i16: 900,
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        }),
        &mut out_msgs,
        &mut out_toasts,
    ));
    let _ = tick_gameplay(None, 0.05, &mut out_msgs, &mut out_toasts);

    let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
    assert!(handle_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PlayerHeldTether {
            peer_id: 1,
            active: true,
            zone_id: "Suburb01".to_string(),
            style_asset_path: style.to_string(),
            anchor_pos: [450.0, 360.0, 300.0],
            palette: DEFAULT_HELD_TETHER_PALETTE,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(
            st.decorations.remote_held_tether_phase(1),
            Some(HeldTetherPhase::Throw1Flight)
        );
    }

    // Pause game via RPC -> 1.0s of ticks must freeze Throw1Flight completely.
    execute_gameplay_rpc(
        None,
        GameplayRpcOp::SetGamePaused { paused: true },
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    for _ in 0..5 {
        let _ = tick_gameplay(None, 0.20, &mut out_msgs, &mut out_toasts);
    }
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(
            st.decorations.remote_held_tether_phase(1),
            Some(HeldTetherPhase::Throw1Flight)
        );
    }

    // Unpause -> finishes Throw1Flight and reaches HeldLive.
    execute_gameplay_rpc(
        None,
        GameplayRpcOp::SetGamePaused { paused: false },
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    let _ = tick_gameplay(None, 0.20, &mut out_msgs, &mut out_toasts);
    let _ = tick_gameplay(None, 0.20, &mut out_msgs, &mut out_toasts);
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(
            st.decorations.remote_held_tether_phase(1),
            Some(HeldTetherPhase::HeldLive)
        );
    }

    // 3. Throw #2 handoff launches Throw2Flight; triggering cutscene hides/settles cleanly.
    let cable_guid = Guid::new([0xC1; 16]);
    let mut rec = make_cable_rec(cable_guid, style, 455.0, false);
    rec.start_translation = [455.0, 362.0, 300.0];
    rec.end_location = [760.0, 380.0, 305.0];
    rec.particle_positions = vec![rec.start_translation, [605.0, 370.0, 275.0], rec.end_location];
    assert!(handle_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::DecEditReq {
            location_id: "Suburb01".to_string(),
            guid: cable_guid,
            op: DecEditOp::Upsert {
                record: rec,
                is_throw: true,
            },
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(
            st.decorations.active_throw_flight_stage(cable_guid),
            Some(ThrowFlightStage::Throw2Flight)
        );
    }
    execute_gameplay_rpc(
        None,
        GameplayRpcOp::TriggerCutscene {
            seq_name: "LS_TestCableHide".to_string(),
            skippable: true,
            is_bink: false,
        },
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    let _ = tick_gameplay(None, 0.05, &mut out_msgs, &mut out_toasts);
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(st.decorations.active_throw_flights_len(), 0);
        assert_eq!(st.decorations.active_remote_held_tethers_len(), 0);
    }

    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
}

#[test]
fn wardrobe_open_while_cutscene_hidden_false_settles_live_cable_flights_and_tethers() {
    let _guard = lock_global_sync_tests();
    use crate::sync::decorations::{HeldTetherPhase, ThrowFlightStage, DEFAULT_HELD_TETHER_PALETTE};
    use crate::sync::{
        handle_net_message, on_peer_connected, reconcile_scene_hide_transition,
        sync_session_state, tick_gameplay,
    };
    use lutt_protocol::messages::{
        DecEditOp, NetMessage, PeerLoadState, PlayerPose, TravelMode,
    };
    use lutt_protocol::{hash_location_id, Guid, HOST_PEER_ID};

    let mut out_msgs = Vec::new();
    let mut out_toasts = Vec::new();
    let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";

    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    assert!(sync_session_state(
        None,
        true,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    ));
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        st.streaming
            .set_local_zone_for_test("Suburb01", PeerLoadState::Settled);
    }
    on_peer_connected(1, &mut out_msgs);
    on_peer_connected(2, &mut out_msgs);
    for (pid, name, pos) in [
        (1u8, "Guest1", [200.0_f32, 300.0, 60.0]),
        (2u8, "Guest2", [260.0_f32, 340.0, 60.0]),
    ] {
        assert!(handle_net_message(
            None,
            pid,
            name,
            &NetMessage::PeerLocation {
                peer_id: pid,
                location_id: "Suburb01".to_string(),
                state: PeerLoadState::Settled,
            },
            &mut out_msgs,
            &mut out_toasts,
        ));
        assert!(handle_net_message(
            None,
            pid,
            name,
            &NetMessage::PlayerPose(PlayerPose {
                peer_id: pid,
                location_id_hash: hash_location_id("Suburb01"),
                pos,
                yaw_i16: 0,
                vel: [0; 3],
                flags: 0,
                aim_pitch_i8: 0,
                flight_sparkle: 0,
            }),
            &mut out_msgs,
            &mut out_toasts,
        ));
    }
    for _ in 0..4 {
        let _ = tick_gameplay(None, 0.05, &mut out_msgs, &mut out_toasts);
    }

    // Peer 1 holds a live tether; Peer 2 launches an active remote throw flight.
    assert!(handle_net_message(
        None,
        1,
        "Guest1",
        &NetMessage::PlayerHeldTether {
            peer_id: 1,
            active: true,
            zone_id: "Suburb01".to_string(),
            style_asset_path: style.to_string(),
            anchor_pos: [520.0, 360.0, 320.0],
            palette: DEFAULT_HELD_TETHER_PALETTE,
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    let cable_guid = Guid::new([0xD4; 16]);
    let mut rec = make_cable_rec(cable_guid, style, 480.0, false);
    rec.start_translation = [480.0, 380.0, 310.0];
    rec.end_location = [780.0, 390.0, 315.0];
    rec.particle_positions = vec![rec.start_translation, [630.0, 385.0, 285.0], rec.end_location];
    assert!(handle_net_message(
        None,
        2,
        "Guest2",
        &NetMessage::DecEditReq {
            location_id: "Suburb01".to_string(),
            guid: cable_guid,
            op: DecEditOp::Upsert {
                record: rec,
                is_throw: true,
            },
        },
        &mut out_msgs,
        &mut out_toasts,
    ));
    {
        let st = super::gameplay_state_lock().lock().unwrap();
        assert_eq!(
            st.decorations.remote_held_tether_phase(1),
            Some(HeldTetherPhase::Throw1Flight)
        );
        assert_eq!(
            st.decorations.active_throw_flight_stage(cable_guid),
            Some(ThrowFlightStage::Throw1Flight)
        );
        assert!(!st.last_cutscene_hidden);
        assert!(!st.last_wardrobe_hidden);
    }

    // L5-01: Opening wardrobe while `cutscene_hidden == false` MUST immediately settle all
    // active throw flights and clear all remote cosmetic held tethers on the same transition!
    {
        let mut st = super::gameplay_state_lock().lock().unwrap();
        reconcile_scene_hide_transition(&mut st, "Suburb01", true, false, true, false, None);
        assert!(!st.last_cutscene_hidden);
        assert!(st.last_wardrobe_hidden);
        assert_eq!(st.decorations.active_throw_flights_len(), 0);
        assert_eq!(st.decorations.active_remote_held_tethers_len(), 0);
        // Closing wardrobe resets flag cleanly without re-triggering hide.
        reconcile_scene_hide_transition(&mut st, "Suburb01", true, false, false, false, None);
        assert!(!st.last_wardrobe_hidden);
    }

    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
}

#[test]
fn time_of_day_resolver_handles_lighting_filter_public_typo_and_cross_zone_fallback() {
    use crate::sync::time_of_day::{
        is_lighting_sublevel_name, resolve_target_lighting_level, short_sublevel_name,
    };
    use lutt_protocol::messages::TimeOfDayPreset;

    // Never match geometry, master, menu, or wardrobe maps.
    for non_light in [
        "00_MasterLevel1",
        "Suburb01",
        "School",
        "PublicBuildings01",
        "Downtown01B",
        "Home_Int_MENU",
        "Wardrobe",
        "/Game/Levels/Suburb01.Suburb01",
        "BP_DecorationManager",
    ] {
        assert!(
            !is_lighting_sublevel_name(non_light),
            "non-lighting map must never match: {non_light}"
        );
    }

    let available: Vec<String> = [
        "LightingScenario_TutHome_Morning",
        "LightingScenario_TutHome_Dusk",
        "LightingTrainFoggy",
        "Lighting_DowntownDay",
        "Lighting_DowntownEvening",
        "Lighting_DowntownNight",
        "Lighting_DowntownSnowy",
        "Lighting_PublicDay",
        "Lighting_PublicEvening",
        "Lighting_PublicNIght", // exact vanilla .utoc capital-I typo
        "Lighting_SchoolEvening",
        "Lighting_SchoolNight",
        "Lighting_SchoolSnowy",
        "Lighting_Suburb01Day",
        "Lighting_Suburb01Evening",
        "Lighting_Suburb01Night",
        "Lighting_Suburb03Evening",
        "Lighting_Suburb03Night",
        "Lighting_TrainStationDay",
        "Lighting_TrainStationEvening",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    for lvl in &available {
        assert!(is_lighting_sublevel_name(lvl), "lighting map must match: {lvl}");
    }
    assert_eq!(
        short_sublevel_name("/Game/Levels/LightingScenarios/Lighting_PublicNIght.Lighting_PublicNIght"),
        "Lighting_PublicNIght"
    );

    // Native exact matches + vanilla Lighting_PublicNIght typo handling.
    assert_eq!(
        resolve_target_lighting_level("Public", TimeOfDayPreset::Night, Some("Lighting_PublicDay"), &available),
        Some(("Lighting_PublicNIght".to_string(), false))
    );
    assert_eq!(
        resolve_target_lighting_level("Suburb01", TimeOfDayPreset::Night, Some("Lighting_Suburb01Day"), &available),
        Some(("Lighting_Suburb01Night".to_string(), false))
    );
    assert_eq!(
        resolve_target_lighting_level("School", TimeOfDayPreset::Snowy, Some("Lighting_SchoolNight"), &available),
        Some(("Lighting_SchoolSnowy".to_string(), false))
    );
    assert_eq!(
        resolve_target_lighting_level("TutHome", TimeOfDayPreset::Day, Some("LightingScenario_TutHome_Dusk"), &available),
        Some(("LightingScenario_TutHome_Morning".to_string(), false))
    );
    assert_eq!(
        resolve_target_lighting_level("TrainStation", TimeOfDayPreset::Snowy, Some("Lighting_TrainStationDay"), &available),
        Some(("LightingTrainFoggy".to_string(), false))
    );

    // Cross-zone universal fallbacks for zones missing a preset.
    assert_eq!(
        resolve_target_lighting_level("School", TimeOfDayPreset::Day, Some("Lighting_SchoolNight"), &available),
        Some(("Lighting_Suburb01Day".to_string(), true))
    );
    assert_eq!(
        resolve_target_lighting_level("Suburb01", TimeOfDayPreset::Snowy, Some("Lighting_Suburb01Day"), &available),
        Some(("Lighting_SchoolSnowy".to_string(), true))
    );
    assert_eq!(
        resolve_target_lighting_level("Suburb03", TimeOfDayPreset::Day, Some("Lighting_Suburb03Night"), &available),
        Some(("Lighting_Suburb01Day".to_string(), true))
    );

    // Auto restores the zone's recorded native default.
    assert_eq!(
        resolve_target_lighting_level("Suburb01", TimeOfDayPreset::Auto, Some("Lighting_Suburb01Day"), &available),
        Some(("Lighting_Suburb01Day".to_string(), false))
    );
}

#[test]
fn time_of_day_state_machine_serializes_rapid_spam_zone_travel_and_leave_restore() {
    use crate::sync::time_of_day::{
        LightingSwapCommand, LiveLightingEntry, TimeOfDaySyncManager,
    };
    use lutt_protocol::messages::TimeOfDayPreset;

    fn mk_entries(loaded: &[&str], pending: &[&str]) -> Vec<LiveLightingEntry> {
        let names = [
            "Lighting_Suburb01Day",
            "Lighting_Suburb01Evening",
            "Lighting_Suburb01Night",
            "Lighting_SchoolEvening",
            "Lighting_SchoolNight",
            "Lighting_SchoolSnowy",
        ];
        names
            .into_iter()
            .map(|n| {
                let on = loaded.iter().any(|x| x.eq_ignore_ascii_case(n));
                let p = pending.iter().any(|x| x.eq_ignore_ascii_case(n));
                LiveLightingEntry {
                    name: n.to_string(),
                    is_loaded: on,
                    is_visible: on && !p,
                    should_be_loaded: on,
                    is_pending: p,
                }
            })
            .collect()
    }

    let mut mgr = TimeOfDaySyncManager::default();
    // Arrive in Suburb01 (default Day): records default and stays idle.
    let e0 = mk_entries(&["Lighting_Suburb01Day"], &[]);
    assert_eq!(mgr.step_state_machine("Suburb01", &e0, 0.016), LightingSwapCommand::Noop);
    assert_eq!(mgr.snapshot().zone_default_lighting.as_deref(), Some("Lighting_Suburb01Day"));
    assert_eq!(mgr.snapshot().loaded_lighting_count, 1);

    // Rapid preset spam: Day -> Evening -> Night -> Snowy -> Night before unload finishes.
    mgr.set_desired_preset(TimeOfDayPreset::Evening);
    assert_eq!(
        mgr.step_state_machine("Suburb01", &e0, 0.016),
        LightingSwapCommand::Unload(vec!["Lighting_Suburb01Day".to_string()])
    );
    // While Suburb01Day is unloading (pending), user rapidly clicks Night -> Snowy -> Night.
    let e_unloading = mk_entries(&["Lighting_Suburb01Day"], &["Lighting_Suburb01Day"]);
    mgr.set_desired_preset(TimeOfDayPreset::Night);
    assert_eq!(mgr.step_state_machine("Suburb01", &e_unloading, 0.05), LightingSwapCommand::WaitPending);
    mgr.set_desired_preset(TimeOfDayPreset::Snowy);
    assert_eq!(mgr.step_state_machine("Suburb01", &e_unloading, 0.05), LightingSwapCommand::WaitPending);
    mgr.set_desired_preset(TimeOfDayPreset::Night);
    assert_eq!(mgr.step_state_machine("Suburb01", &e_unloading, 0.05), LightingSwapCommand::WaitPending);

    // Once Suburb01Day finishes unloading (0 loaded), manager loads ONLY final target (Night).
    let e_empty = mk_entries(&[], &[]);
    assert_eq!(
        mgr.step_state_machine("Suburb01", &e_empty, 0.016),
        LightingSwapCommand::Load("Lighting_Suburb01Night".to_string())
    );
    let e_loading = mk_entries(&["Lighting_Suburb01Night"], &["Lighting_Suburb01Night"]);
    assert_eq!(mgr.step_state_machine("Suburb01", &e_loading, 0.05), LightingSwapCommand::WaitPending);
    let e_night = mk_entries(&["Lighting_Suburb01Night"], &[]);
    assert_eq!(
        mgr.step_state_machine("Suburb01", &e_night, 0.016),
        LightingSwapCommand::FinishSyncLoadedLevels("Lighting_Suburb01Night".to_string())
    );
    assert_eq!(mgr.step_state_machine("Suburb01", &e_night, 0.016), LightingSwapCommand::Noop);
    assert_eq!(mgr.snapshot().loaded_lighting_count, 1);
    assert_eq!(mgr.snapshot().active_lighting_level.as_deref(), Some("Lighting_Suburb01Night"));

    // Zone travel to School while Suburb01Night accidentally stayed loaded alongside SchoolNight:
    // manager records SchoolNight as School's native default and unloads leftover Suburb01Night!
    mgr.set_desired_preset(TimeOfDayPreset::Day);
    let e_school_stacked = mk_entries(&["Lighting_Suburb01Night", "Lighting_SchoolNight"], &[]);
    let cmd = mgr.step_state_machine("School", &e_school_stacked, 0.016);
    assert_eq!(
        cmd,
        LightingSwapCommand::Unload(vec![
            "Lighting_Suburb01Night".to_string(),
            "Lighting_SchoolNight".to_string(),
        ])
    );
    assert_eq!(mgr.snapshot().zone_default_lighting.as_deref(), Some("Lighting_SchoolNight"));
    assert_eq!(mgr.snapshot().target_lighting_level.as_deref(), Some("Lighting_Suburb01Day"));
    assert!(mgr.snapshot().used_cross_zone_fallback);

    // After unload, loads cross-zone Day (Lighting_Suburb01Day) cleanly.
    assert_eq!(
        mgr.step_state_machine("School", &e_empty, 0.016),
        LightingSwapCommand::Load("Lighting_Suburb01Day".to_string())
    );
    let e_school_day = mk_entries(&["Lighting_Suburb01Day"], &[]);
    assert_eq!(
        mgr.step_state_machine("School", &e_school_day, 0.016),
        LightingSwapCommand::FinishSyncLoadedLevels("Lighting_Suburb01Day".to_string())
    );

    // Leaving session resets preset to Auto and restores School's native Lighting_SchoolNight.
    mgr.on_leave_session();
    assert_eq!(mgr.desired_preset(), TimeOfDayPreset::Auto);
    assert_eq!(
        mgr.step_state_machine("School", &e_school_day, 0.016),
        LightingSwapCommand::Unload(vec!["Lighting_Suburb01Day".to_string()])
    );
    assert_eq!(
        mgr.step_state_machine("School", &e_empty, 0.016),
        LightingSwapCommand::Load("Lighting_SchoolNight".to_string())
    );
    let e_school_night = mk_entries(&["Lighting_SchoolNight"], &[]);
    assert_eq!(
        mgr.step_state_machine("School", &e_school_night, 0.016),
        LightingSwapCommand::FinishSyncLoadedLevels("Lighting_SchoolNight".to_string())
    );
    assert_eq!(mgr.snapshot().loaded_lighting_count, 1);
    assert_eq!(mgr.snapshot().active_lighting_level.as_deref(), Some("Lighting_SchoolNight"));
}

#[test]
fn time_of_day_sandbox_auth_spoof_rejection_and_late_join_sync() {
    use crate::sync::{
        execute_sandbox_cheat, snapshot_gameplay_sync, sync_admin_peers, sync_sandbox_config,
        sync_session_state, SandboxConfigPatch,
    };
    use lutt_protocol::messages::{CheatAction, TimeOfDayPreset, TravelMode};
    use lutt_protocol::{HOST_PEER_ID, MIN_MOVE_SPEED_PCT};
    let _g = lock_global_sync_tests();
    let mut out_msgs = Vec::new();
    let mut out_toasts = Vec::new();
    let _ = sync_session_state(
        None,
        true,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    sync_admin_peers(&[2]);

    // Unauthorized Guest Peer 3 spoof is rejected and counted.
    let err = execute_sandbox_cheat(
        None,
        3,
        "Spoofer",
        CheatAction::SetTimeOfDay(TimeOfDayPreset::Night),
        &mut out_msgs,
        &mut out_toasts,
    );
    assert!(err.is_err());
    assert_eq!(snapshot_gameplay_sync().sandbox.rejected_cheat_reqs, 1);
    assert_eq!(snapshot_gameplay_sync().sandbox.time_of_day, TimeOfDayPreset::Auto);

    // Promoted Moderator Peer 2 succeeds, emits coalesced toast, and returns patch.
    let patch = execute_sandbox_cheat(
        None,
        2,
        "Clara",
        CheatAction::SetTimeOfDay(TimeOfDayPreset::Night),
        &mut out_msgs,
        &mut out_toasts,
    )
    .unwrap();
    assert_eq!(
        patch,
        Some(SandboxConfigPatch {
            free_shopping: None,
            unlimited_lights: None,
            move_speed_pct: None,
            time_of_day: Some(TimeOfDayPreset::Night),
        })
    );
    assert_eq!(snapshot_gameplay_sync().sandbox.time_of_day, TimeOfDayPreset::Night);
    assert!(out_toasts.iter().any(|(m, _)| m == "Time of Day: Night"));

    // Late-joiner guest receiving sync_sandbox_config adopts Host's active preset.
    sync_sandbox_config(None, false, false, MIN_MOVE_SPEED_PCT, TimeOfDayPreset::Snowy);
    assert_eq!(snapshot_gameplay_sync().sandbox.time_of_day, TimeOfDayPreset::Snowy);

    // Leaving session resets Time of Day back to Auto.
    let _ = sync_session_state(
        None,
        false,
        true,
        HOST_PEER_ID,
        TravelMode::FreeRoam,
        true,
        &mut out_msgs,
    );
    assert_eq!(snapshot_gameplay_sync().sandbox.time_of_day, TimeOfDayPreset::Auto);
}

#[test]
fn time_of_day_duplicate_streaming_entries_aggregate_and_preserve_primary_order() {
    use crate::sync::time_of_day::{aggregate_lighting_entries, LiveLightingEntry};

    // Mirrors vanilla `00_MasterLevel1` having 2 `LevelStreamingDynamic` objects for
    // `Lighting_SchoolNight` and `Lighting_SchoolEvening`.
    let raw = vec![
        (
            LiveLightingEntry {
                name: "Lighting_SchoolNight".to_string(),
                is_loaded: true,
                is_visible: true,
                should_be_loaded: true,
                is_pending: false,
            },
            101usize,
        ),
        (
            LiveLightingEntry {
                name: "Lighting_SchoolEvening".to_string(),
                is_loaded: false,
                is_visible: false,
                should_be_loaded: false,
                is_pending: false,
            },
            102usize,
        ),
        (
            LiveLightingEntry {
                name: "Lighting_SchoolNight".to_string(),
                is_loaded: false,
                is_visible: false,
                should_be_loaded: false,
                is_pending: false,
            },
            201usize,
        ),
        (
            LiveLightingEntry {
                name: "Lighting_SchoolEvening".to_string(),
                is_loaded: false,
                is_visible: false,
                should_be_loaded: false,
                is_pending: true,
            },
            202usize,
        ),
    ];
    let agg = aggregate_lighting_entries(raw);
    assert_eq!(agg.len(), 2);
    assert_eq!(agg[0].0.name, "Lighting_SchoolNight");
    assert!(agg[0].0.is_loaded && agg[0].0.is_visible && agg[0].0.should_be_loaded);
    assert_eq!(agg[0].1, vec![101, 201]); // primary preserved first, both retained for Unload
    assert_eq!(agg[1].0.name, "Lighting_SchoolEvening");
    assert!(agg[1].0.is_pending);
    assert_eq!(agg[1].1, vec![102, 202]);
}

#[test]
fn time_of_day_state_machine_recovers_from_stalled_load_timeout() {
    use crate::sync::time_of_day::{
        LightingSwapCommand, LiveLightingEntry, TimeOfDaySyncManager,
    };
    use lutt_protocol::messages::TimeOfDayPreset;

    let mut mgr = TimeOfDaySyncManager::default();
    let e_empty = vec![LiveLightingEntry {
        name: "Lighting_SchoolEvening".to_string(),
        is_loaded: false,
        is_visible: false,
        should_be_loaded: false,
        is_pending: false,
    }];
    mgr.set_desired_preset(TimeOfDayPreset::Evening);
    assert_eq!(
        mgr.step_state_machine("School", &e_empty, 0.016),
        LightingSwapCommand::Load("Lighting_SchoolEvening".to_string())
    );
    // Simulate UE stalling with should_be_loaded=true for >6s -> increments swaps_timed_out & retries.
    let e_stalled = vec![LiveLightingEntry {
        name: "Lighting_SchoolEvening".to_string(),
        is_loaded: false,
        is_visible: false,
        should_be_loaded: true,
        is_pending: false,
    }];
    assert_eq!(
        mgr.step_state_machine("School", &e_stalled, 2.0),
        LightingSwapCommand::WaitPending
    );
    assert_eq!(
        mgr.step_state_machine("School", &e_stalled, 5.0),
        LightingSwapCommand::Load("Lighting_SchoolEvening".to_string())
    );
    assert_eq!(mgr.snapshot().swaps_timed_out, 1);
}
