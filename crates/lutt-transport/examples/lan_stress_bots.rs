//! Authentic multi-bot encrypted LAN UDP stress harness for Scenario 7 (4-Player Light-Throw Overload).
//!
//! Spawns `N` (default 3) real `LanTransport` clients (X25519 + ChaCha20-Poly1305 + ARQ Ch0/Ch1 + Ch2)
//! against a live UE5 Host, streams 25 Hz `PlayerPose` + `PlayerOutfit` + `PlayerHeldItem` + throw
//! `PlayerAnimEvent`, blasts concurrent `DecEditReq` light placements & curve/tension adjustments,
//! tracks per-bot `ZoneDecDag` convergence, and reports exact RTT percentiles & disconnect/error counts.

use lutt_protocol::crdt::CoinLedgerCrdt;
use lutt_protocol::dec_dag::ZoneDecDag;
use lutt_protocol::messages::{
    pose_flags, AdjustmentRawData, AnimMontageId, DecEditOp, DecorationRecord, HeldItemKind,
    NetMessage, OutfitSlot, PeerLoadState, PlayerPose, PurchaseDenyReason, PurchaseKind,
    UserAdjustmentType,
};
use lutt_protocol::{hash_location_id, Guid, PeerId, HOST_PEER_ID};
use lutt_transport::{CoopTransport, LanClientConfig, LanTransport, TransportEvent};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const DEC_CLASS_CABLE: &str = "/Game/Blueprints/Cables/BP_Decoration_Cable.BP_Decoration_Cable_C";
const DEC_CLASS_ORNAMENT: &str =
    "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_LunarLantern.BP_Dec_Ornament_LunarLantern_C";
const DEC_CLASS_PROP: &str = "/Game/Blueprints/Decorations/Props/BP_Decoration_Prop.BP_Decoration_Prop_C";

const CABLE_STYLES: &[&str] = &[
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite",
    "/Game/Blueprints/DecorationData/Cables/DS_Cable_Tinsel.DS_Cable_Tinsel",
    "/Game/Blueprints/DecorationData/Cables/DS_Cable_Garland.DS_Cable_Garland",
    "/Game/Meshes/Decorations/ValentinesLunar/DS_StringLights_Hearts.DS_StringLights_Hearts",
];

const ORN_STYLES: &[&str] = &[
    "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Gold.DS_Ornament_Gold",
];

const PROP_STYLES: &[&str] = &[
    "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_Lollipop_Heart.DS_Prop_Lollipop_Heart",
    "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
    "/Game/Blueprints/Decorations/Props/Snowman/DS_Prop_Snowman.DS_Prop_Snowman",
    "/Game/Blueprints/Decorations/Props/GingerbreadHouse/DS_Prop_GingerbreadHouse.DS_Prop_GingerbreadHouse",
    "/Game/Blueprints/Decorations/Props/CandyCaneLight/DS_Prop_CandyCaneLight.DS_Prop_CandyCaneLight",
];

const BOT_OUTFITS: &[(&str, &str, &str, [[f32; 3]; 3], [[f32; 3]; 3], [[f32; 3]; 3])] = &[
    (
        "/Game/Blueprints/Clothing/ClothingItems/Body/Sweater1/CI_Body_Sweater_Flowers1.CI_Body_Sweater_Flowers1",
        "/Game/Blueprints/Clothing/ClothingItems/Neck/Bowtie/CL_Bowtie.CL_Bowtie",
        "/Game/Blueprints/Clothing/ClothingItems/Head/SkiMask1/CI_Head_SkiMask1.CI_Head_SkiMask1",
        [[0.20, 0.78, 0.95], [0.95, 0.80, 0.20], [0.15, 0.45, 0.85]],
        [[0.95, 0.20, 0.35], [0.98, 0.92, 0.25], [0.20, 0.85, 0.65]],
        [[0.95, 0.25, 0.40], [0.95, 0.95, 0.95], [0.20, 0.75, 0.65]],
    ),
    (
        "/Game/Blueprints/Clothing/ClothingItems/Body/Sweater3/CI_Body_Sweater_Striped.CI_Body_Sweater_Striped",
        "/Game/Blueprints/Clothing/ClothingItems/Neck/CandycaneNecklace/CL_CandycaneNecklace.CL_CandycaneNecklace",
        "/Game/Blueprints/Clothing/ClothingItems/Head/MotorcycleHelmet/CI_Head_MotorcycleHelmet.CI_Head_MotorcycleHelmet",
        [[0.92, 0.25, 0.72], [0.22, 0.90, 0.58], [0.98, 0.88, 0.28]],
        [[0.96, 0.16, 0.22], [0.98, 0.98, 0.98], [0.18, 0.82, 0.36]],
        [[0.95, 0.55, 0.15], [0.15, 0.80, 0.92], [0.95, 0.95, 0.95]],
    ),
    (
        "/Game/Blueprints/Clothing/ClothingItems/Body/Sweater4/CI_Body_Sweater_Christmas.CI_Body_Sweater_Christmas",
        "/Game/Blueprints/Clothing/ClothingItems/Neck/ElfCollar/CL_ElfCollar.CL_ElfCollar",
        "/Game/Blueprints/Clothing/ClothingItems/Head/SantaHat/CL_Hat_Santa.CL_Hat_Santa",
        [[0.18, 0.85, 0.35], [0.95, 0.18, 0.22], [0.98, 0.92, 0.32]],
        [[0.15, 0.78, 0.32], [0.98, 0.82, 0.22], [0.95, 0.18, 0.22]],
        [[0.95, 0.12, 0.18], [0.98, 0.98, 0.98], [0.95, 0.85, 0.25]],
    ),
    (
        "/Game/Blueprints/Clothing/ClothingItems/Body/CharacterOutfits/Dolly/CL_Overalls.CL_Overalls",
        "/Game/Blueprints/Clothing/ClothingItems/Neck/LightNecklace/CL_LightNecklace.CL_LightNecklace",
        "/Game/Blueprints/Clothing/ClothingItems/Head/WizardHat/CL_WizardHat.CL_WizardHat",
        [[0.22, 0.42, 0.92], [0.96, 0.76, 0.24], [0.85, 0.28, 0.55]],
        [[0.98, 0.85, 0.20], [0.25, 0.92, 0.95], [0.95, 0.30, 0.78]],
        [[0.38, 0.18, 0.88], [0.98, 0.88, 0.32], [0.20, 0.85, 0.92]],
    ),
    (
        "/Game/Blueprints/Clothing/ClothingItems/Body/CharacterOutfits/Firefighter/CL_Firefighter.CL_Firefighter",
        "/Game/Blueprints/Clothing/ClothingItems/Neck/ChristmasCollar/CL_ChristmasCollar.CL_ChristmasCollar",
        "/Game/Blueprints/Clothing/ClothingItems/Head/Reindeer/CL_Reindeer.CL_Reindeer",
        [[0.88, 0.18, 0.14], [0.98, 0.86, 0.18], [0.18, 0.18, 0.22]],
        [[0.14, 0.72, 0.28], [0.95, 0.22, 0.22], [0.98, 0.88, 0.25]],
        [[0.62, 0.38, 0.20], [0.95, 0.15, 0.18], [0.85, 0.72, 0.48]],
    ),
    (
        "/Game/Blueprints/Clothing/ClothingItems/Body/ChristmasTree/CL_Body_ChristmasTreeSuit.CL_Body_ChristmasTreeSuit",
        "/Game/Blueprints/Clothing/ClothingItems/Neck/OrnamentNecklace/CL_OrnamentNecklace.CL_OrnamentNecklace",
        "/Game/Blueprints/Clothing/ClothingItems/Head/PropellerHat/CL_PropellerHat.CL_PropellerHat",
        [[0.12, 0.68, 0.26], [0.98, 0.84, 0.20], [0.92, 0.20, 0.36]],
        [[0.96, 0.24, 0.38], [0.22, 0.86, 0.94], [0.98, 0.86, 0.22]],
        [[0.96, 0.32, 0.18], [0.20, 0.78, 0.96], [0.98, 0.92, 0.22]],
    ),
    (
        "/Game/Blueprints/Clothing/ClothingItems/Body/Default_SweaterVersion/CL_DefaultCoatSweaterVersion.CL_DefaultCoatSweaterVersion",
        "/Game/Blueprints/Clothing/ClothingItems/Neck/Bowtie/CL_Bowtie.CL_Bowtie",
        "/Game/Blueprints/Clothing/ClothingItems/Head/EarMuffs/CL_EarMuffs.CL_EarMuffs",
        [[0.74, 0.26, 0.92], [0.25, 0.92, 0.78], [0.98, 0.72, 0.26]],
        [[0.98, 0.45, 0.20], [0.98, 0.92, 0.32], [0.28, 0.78, 0.96]],
        [[0.96, 0.32, 0.66], [0.98, 0.94, 0.96], [0.28, 0.86, 0.82]],
    ),
];

const BOT_HELD_ITEMS: &[HeldItemKind] = &[
    HeldItemKind::StringLight,
    HeldItemKind::Neon,
    HeldItemKind::Prop,
    HeldItemKind::Ornament,
    HeldItemKind::Garland,
    HeldItemKind::Tinsel,
    HeldItemKind::Scissors,
];

#[derive(Debug, Clone)]
struct ShopItemSpec {
    kind: PurchaseKind,
    cost: u32,
    asset_path: String,
}

#[derive(Debug, Clone)]
struct CliConfig {
    host: SocketAddr,
    bots: usize,
    start_peer_id: PeerId,
    zone: String,
    lights_per_bot: usize,
    adjust_per_bot: usize,
    throw_rate_hz: f64,
    pose_hz: f64,
    center_pos: [f32; 3],
    center_yaw_deg: f32,
    guid_prefix: String,
    connect_timeout_secs: f64,
    hold_secs: f64,
    settle_timeout_secs: f64,
    expected_total_lights: usize,
    ready_file: Option<PathBuf>,
    go_file: Option<PathBuf>,
    done_file: Option<PathBuf>,
    out_json: Option<PathBuf>,
    bot_zones: Vec<String>,
    warp_file: Option<PathBuf>,
    warp_target: Option<String>,
    post_warp_lights_per_bot: usize,
    children_per_bot: usize,
    undo_per_bot: usize,
    coins_per_bot: usize,
    shop_items: Vec<ShopItemSpec>,
    outfit_swaps_per_bot: usize,
    bike_and_bounce: bool,
    churn_cycles: usize,
    churn_bots: usize,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1:27888".parse().expect("valid default host"),
            bots: 3,
            start_peer_id: 1,
            zone: "Suburb01".to_string(),
            lights_per_bot: 40,
            adjust_per_bot: 10,
            throw_rate_hz: 14.0,
            pose_hz: 25.0,
            center_pos: [0.0, 0.0, 150.0],
            center_yaw_deg: 0.0,
            guid_prefix: "b700".to_string(),
            connect_timeout_secs: 15.0,
            hold_secs: 5.0,
            settle_timeout_secs: 20.0,
            expected_total_lights: 0,
            ready_file: None,
            go_file: None,
            done_file: None,
            out_json: None,
            bot_zones: Vec::new(),
            warp_file: None,
            warp_target: None,
            post_warp_lights_per_bot: 0,
            children_per_bot: 0,
            undo_per_bot: 0,
            coins_per_bot: 0,
            shop_items: Vec::new(),
            outfit_swaps_per_bot: 0,
            bike_and_bounce: false,
            churn_cycles: 0,
            churn_bots: 0,
        }
    }
}

fn parse_args() -> Result<CliConfig, String> {
    let mut cfg = CliConfig::default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0usize;
    while i < args.len() {
        let flag = args[i].as_str();
        if flag == "--help" || flag == "-h" {
            return Err("USAGE: lan_stress_bots --host 127.0.0.1:27888 --bots 3 --zone Suburb01 --lights-per-bot 40 --adjust-per-bot 10 --throw-rate-hz 14 --pose-hz 25 --center-pos x,y,z --center-yaw deg [--ready-file p] [--go-file p] [--done-file p] [--out-json p]".to_string());
        }
        let next = |idx: &mut usize| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag {
            "--host" => {
                cfg.host = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --host: {e}"))?;
            }
            "--bots" => {
                cfg.bots = next(&mut i)?
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --bots: {e}"))?
                    .clamp(1, 7);
            }
            "--start-peer-id" => {
                cfg.start_peer_id = next(&mut i)?
                    .parse::<u8>()
                    .map_err(|e| format!("invalid --start-peer-id: {e}"))?
                    .max(1);
            }
            "--zone" => cfg.zone = next(&mut i)?,
            "--lights-per-bot" => {
                cfg.lights_per_bot = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --lights-per-bot: {e}"))?;
            }
            "--adjust-per-bot" => {
                cfg.adjust_per_bot = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --adjust-per-bot: {e}"))?;
            }
            "--throw-rate-hz" => {
                cfg.throw_rate_hz = next(&mut i)?
                    .parse::<f64>()
                    .map_err(|e| format!("invalid --throw-rate-hz: {e}"))?
                    .clamp(1.0, 120.0);
            }
            "--pose-hz" => {
                cfg.pose_hz = next(&mut i)?
                    .parse::<f64>()
                    .map_err(|e| format!("invalid --pose-hz: {e}"))?
                    .clamp(1.0, 60.0);
            }
            "--center-pos" => {
                let raw = next(&mut i)?;
                let parts: Vec<f32> = raw
                    .split(',')
                    .map(|s| s.trim().parse::<f32>())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("invalid --center-pos: {e}"))?;
                if parts.len() != 3 {
                    return Err("--center-pos requires x,y,z".to_string());
                }
                cfg.center_pos = [parts[0], parts[1], parts[2]];
            }
            "--center-yaw" => {
                cfg.center_yaw_deg = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --center-yaw: {e}"))?;
            }
            "--guid-prefix" => {
                let raw = next(&mut i)?;
                if raw.len() != 4 || !raw.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err("--guid-prefix must be 4 hex chars".to_string());
                }
                cfg.guid_prefix = raw.to_ascii_lowercase();
            }
            "--connect-timeout-secs" => {
                cfg.connect_timeout_secs = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --connect-timeout-secs: {e}"))?;
            }
            "--hold-secs" => {
                cfg.hold_secs = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --hold-secs: {e}"))?;
            }
            "--settle-timeout-secs" => {
                cfg.settle_timeout_secs = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --settle-timeout-secs: {e}"))?;
            }
            "--expected-total-lights" => {
                cfg.expected_total_lights = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --expected-total-lights: {e}"))?;
            }
            "--ready-file" => cfg.ready_file = Some(PathBuf::from(next(&mut i)?)),
            "--go-file" => cfg.go_file = Some(PathBuf::from(next(&mut i)?)),
            "--done-file" => cfg.done_file = Some(PathBuf::from(next(&mut i)?)),
            "--out-json" => cfg.out_json = Some(PathBuf::from(next(&mut i)?)),
            "--bot-zones" => {
                let raw = next(&mut i)?;
                cfg.bot_zones = raw
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "--warp-file" => cfg.warp_file = Some(PathBuf::from(next(&mut i)?)),
            "--warp-target" => cfg.warp_target = Some(next(&mut i)?),
            "--post-warp-lights-per-bot" => {
                cfg.post_warp_lights_per_bot = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --post-warp-lights-per-bot: {e}"))?;
            }
            "--children-per-bot" => {
                cfg.children_per_bot = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --children-per-bot: {e}"))?;
            }
            "--undo-per-bot" => {
                cfg.undo_per_bot = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --undo-per-bot: {e}"))?;
            }
            "--coins-per-bot" => {
                cfg.coins_per_bot = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --coins-per-bot: {e}"))?;
            }
            "--shop-items" => {
                let raw = next(&mut i)?;
                for entry in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    let parts: Vec<&str> = entry.splitn(3, ':').collect();
                    if parts.len() != 3 {
                        return Err(format!("invalid --shop-items entry '{entry}' (want kind:cost:path)"));
                    }
                    let kind = match parts[0].to_ascii_lowercase().as_str() {
                        "dec" | "decoration" => PurchaseKind::Decoration,
                        "cloth" | "clothing" => PurchaseKind::Clothing,
                        other => return Err(format!("invalid shop kind '{other}'")),
                    };
                    let cost = parts[1]
                        .parse::<u32>()
                        .map_err(|e| format!("invalid shop cost '{}': {e}", parts[1]))?;
                    cfg.shop_items.push(ShopItemSpec {
                        kind,
                        cost,
                        asset_path: parts[2].to_string(),
                    });
                }
            }
            "--outfit-swaps-per-bot" => {
                cfg.outfit_swaps_per_bot = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --outfit-swaps-per-bot: {e}"))?;
            }
            "--bike-and-bounce" => {
                cfg.bike_and_bounce = true;
            }
            "--churn-cycles" => {
                cfg.churn_cycles = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --churn-cycles: {e}"))?;
            }
            "--churn-bots" => {
                cfg.churn_bots = next(&mut i)?
                    .parse()
                    .map_err(|e| format!("invalid --churn-bots: {e}"))?;
            }
            other => return Err(format!("unknown flag: {other}")),
        }
        i += 1;
    }
    Ok(cfg)
}

#[inline]
fn yaw_deg_to_i16(deg: f32) -> i16 {
    let mut norm = deg % 360.0;
    if norm > 180.0 {
        norm -= 360.0;
    } else if norm < -180.0 {
        norm += 360.0;
    }
    ((norm / 180.0) * 32767.0).round().clamp(-32767.0, 32767.0) as i16
}

#[inline]
fn vel_f32_to_i16(vel: [f32; 3]) -> [i16; 3] {
    [
        vel[0].round().clamp(i16::MIN as f32, i16::MAX as f32) as i16,
        vel[1].round().clamp(i16::MIN as f32, i16::MAX as f32) as i16,
        vel[2].round().clamp(i16::MIN as f32, i16::MAX as f32) as i16,
    ]
}

fn make_bot_guid(prefix4: &str, bot_idx: usize, seq: usize) -> Guid {
    let hex = format!(
        "{prefix4}{:04x}1111222233334444{:08x}",
        (bot_idx + 1) & 0xFFFF,
        seq + 1
    );
    Guid::from_hex(&hex).expect("valid 32-hex guid")
}

fn world_offset(center: [f32; 3], yaw_deg: f32, fwd: f32, right: f32, up: f32) -> [f64; 3] {
    let rad = yaw_deg.to_radians();
    let (sy, cy) = rad.sin_cos();
    let fx = cy;
    let fy = sy;
    let rx = -sy;
    let ry = cy;
    [
        (center[0] + fx * fwd + rx * right) as f64,
        (center[1] + fy * fwd + ry * right) as f64,
        (center[2] + up) as f64,
    ]
}

fn build_bot_decoration(
    cfg: &CliConfig,
    bot_idx: usize,
    seq: usize,
    guid: Guid,
) -> (DecorationRecord, bool) {
    let lane = (bot_idx as f32) - ((cfg.bots as f32 - 1.0) * 0.5);
    let col = (seq % 8) as f32;
    let row = (seq / 8) as f32;
    let fwd = 280.0 + row * 95.0 + (bot_idx as f32) * 18.0;
    let right = lane * 260.0 + (col - 3.5) * 34.0;
    let up = 35.0 + ((seq % 5) as f32) * 32.0;

    let kind = seq % 5;
    if kind <= 2 {
        // 60% string lights / neon cables / tinsel / garland so the street glows!
        let style = CABLE_STYLES[(seq + bot_idx) % CABLE_STYLES.len()];
        let start = world_offset(cfg.center_pos, cfg.center_yaw_deg, fwd, right, up + 45.0);
        let end = world_offset(cfg.center_pos, cfg.center_yaw_deg, fwd + 110.0, right + 95.0, up + 55.0);
        let mid = [
            (start[0] + end[0]) * 0.5,
            (start[1] + end[1]) * 0.5,
            (start[2] + end[2]) * 0.5 - 24.0,
        ];
        let rec = DecorationRecord {
            guid,
            class_path: DEC_CLASS_CABLE.to_string(),
            start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
            start_translation: start,
            start_scale: [1.0, 1.0, 1.0],
            end_location: end,
            length: 145.0,
            parent_guid: Guid::ZERO,
            style_path: style.to_string(),
            adjustments: BTreeMap::new(),
            particle_positions: vec![start, mid, end],
            rendered_mesh_scale: [1.0, 1.0, 1.0],
            icicle_variant: None,
        };
        (rec, true)
    } else if kind == 3 {
        let style = ORN_STYLES[(seq + bot_idx) % ORN_STYLES.len()];
        let pos = world_offset(cfg.center_pos, cfg.center_yaw_deg, fwd + 40.0, right, up + 25.0);
        let rec = DecorationRecord {
            guid,
            class_path: DEC_CLASS_ORNAMENT.to_string(),
            start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
            start_translation: pos,
            start_scale: [1.0, 1.0, 1.0],
            end_location: pos,
            length: 0.0,
            parent_guid: Guid::ZERO,
            style_path: style.to_string(),
            adjustments: BTreeMap::new(),
            particle_positions: Vec::new(),
            rendered_mesh_scale: [1.0, 1.0, 1.0],
            icicle_variant: None,
        };
        (rec, false)
    } else {
        let style = PROP_STYLES[(seq + bot_idx) % PROP_STYLES.len()];
        let pos = world_offset(cfg.center_pos, cfg.center_yaw_deg, fwd + 20.0, right, 10.0);
        let rec = DecorationRecord {
            guid,
            class_path: DEC_CLASS_PROP.to_string(),
            start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
            start_translation: pos,
            start_scale: [1.0, 1.0, 1.0],
            end_location: pos,
            length: 0.0,
            parent_guid: Guid::ZERO,
            style_path: style.to_string(),
            adjustments: BTreeMap::new(),
            particle_positions: Vec::new(),
            rendered_mesh_scale: [1.0, 1.0, 1.0],
            icicle_variant: None,
        };
        (rec, false)
    }
}

#[derive(Debug, Clone, Serialize)]
struct LatencyStats {
    samples: usize,
    min: f64,
    avg: f64,
    p50: f64,
    p95: f64,
    p99: f64,
    max: f64,
}

fn compute_stats(raw: &[f64]) -> LatencyStats {
    if raw.is_empty() {
        return LatencyStats {
            samples: 0,
            min: 0.0,
            avg: 0.0,
            p50: 0.0,
            p95: 0.0,
            p99: 0.0,
            max: 0.0,
        };
    }
    let mut vals: Vec<f64> = raw.iter().copied().filter(|v| v.is_finite()).collect();
    vals.sort_by(|a, b| a.total_cmp(b));
    let n = vals.len();
    let pct = |p: f64| -> f64 {
        let idx = (((n - 1) as f64) * p).round() as usize;
        vals[idx.min(n - 1)]
    };
    let sum: f64 = vals.iter().sum();
    let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
    LatencyStats {
        samples: n,
        min: r3(vals[0]),
        avg: r3(sum / n as f64),
        p50: r3(pct(0.50)),
        p95: r3(pct(0.95)),
        p99: r3(pct(0.99)),
        max: r3(vals[n - 1]),
    }
}

fn make_coin_guid(prefix4: &str, bot_idx: usize, seq: usize) -> Guid {
    let hex = format!(
        "{prefix4}{:04x}c01ec01e55556666{:08x}",
        (bot_idx + 1) & 0xFFFF,
        seq + 1
    );
    Guid::from_hex(&hex).expect("valid 32-hex coin guid")
}

fn make_child_guid(prefix4: &str, bot_idx: usize, seq: usize) -> Guid {
    let hex = format!(
        "{prefix4}{:04x}c411d41177778888{:08x}",
        (bot_idx + 1) & 0xFFFF,
        seq + 1
    );
    Guid::from_hex(&hex).expect("valid 32-hex child guid")
}

fn sha256_lines(lines: &[String]) -> String {
    let mut hasher = Sha256::new();
    for g in lines {
        hasher.update(g.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn dag_guids_and_sha(dag: &ZoneDecDag) -> (Vec<String>, String) {
    let mut guids: Vec<String> = dag.records().keys().map(Guid::to_hex).collect();
    guids.sort();
    let hex = sha256_lines(&guids);
    (guids, hex)
}

fn ledger_sha(ledger: &CoinLedgerCrdt) -> String {
    let mut lines: Vec<String> = Vec::new();
    for g in ledger.all_collected() {
        lines.push(format!("C:{}", g.to_hex()));
    }
    for g in ledger.spent_coins() {
        lines.push(format!("S:{}", g.to_hex()));
    }
    sha256_lines(&lines)
}

fn shop_sha(dec: &BTreeSet<String>, cloth: &BTreeSet<String>) -> String {
    let mut lines: Vec<String> = Vec::new();
    for d in dec {
        lines.push(format!("D:{d}"));
    }
    for c in cloth {
        lines.push(format!("C:{c}"));
    }
    sha256_lines(&lines)
}

struct PendingAdjust {
    zone: String,
    guid: Guid,
    kind: u8, // 0 = Tension, 1 = RefineCurve
    start: [f64; 3],
    end: [f64; 3],
}

struct BotClient {
    idx: usize,
    name: String,
    steam_id: u64,
    peer_id: PeerId,
    transport: LanTransport,
    connected: bool,
    announced: bool,
    current_zone: String,
    current_loc_hash: u32,
    warped: bool,
    target_lights: usize,
    disconnects: u32,
    churn_disconnects_planned: u32,
    churn_reconnects_ok: u32,
    reconnect_at: Option<Instant>,
    is_churn_bot: bool,
    disconnect_reasons: Vec<String>,
    transport_errors: Vec<String>,
    zones: BTreeMap<String, ZoneDecDag>,
    max_zone_rev: u64,
    next_light_seq: usize,
    sent_guids: HashMap<Guid, bool>,
    pending_upsert_rtt: HashMap<Guid, Instant>,
    pending_edit_rtt: HashMap<Guid, Instant>,
    pending_adjusts: VecDeque<PendingAdjust>,
    pending_children: VecDeque<(String, Guid, [f64; 3])>,
    pending_deletes: VecDeque<(String, Guid)>,
    adjusts_queued: usize,
    adjusts_sent: usize,
    refines_sent: usize,
    children_queued: usize,
    children_sent: usize,
    deletes_queued: usize,
    deletes_sent: usize,
    coins_sent: usize,
    shop_reqs_sent: usize,
    outfit_swaps_sent: usize,
    bounce_pads_sent: usize,
    in_bike: bool,
    ledger: CoinLedgerCrdt,
    owned_decorations: BTreeSet<String>,
    owned_clothing: BTreeSet<String>,
    cheer_by_zone: BTreeMap<String, (f32, bool)>,
    cheer_sync_rx: u64,
    purchases_committed: u64,
    purchases_denied_owned: u64,
    purchases_denied_coins: u64,
    purchases_denied_invalid: u64,
    own_commits_acked: usize,
    total_commits_rx: u64,
    remote_poses_rx: u64,
    snapshot_chunks_rx: u64,
    zone_snapshots_completed: u64,
    last_snapshot_records: u32,
    poses_sent: u64,
    anim_events_sent: u64,
    commit_rtts_ms: Vec<f64>,
    keepalive_srtt_ms: Vec<f64>,
    last_pos: [f32; 3],
    last_pose_at: Instant,
    last_throw_at: Instant,
    last_ping_sample_at: Instant,
    last_commit_at: Instant,
    last_outfit_at: Instant,
}

impl BotClient {
    fn connect(idx: usize, cfg: &CliConfig) -> Result<Self, String> {
        let name = format!("StressBot{}", idx + 1);
        let steam_id = 76561199000007000u64 + (idx as u64) + 1;
        let transport = LanTransport::connect(LanClientConfig::new(cfg.host, &name, steam_id))
            .map_err(|e| format!("bot {name} connect failed: {e}"))?;
        let now = Instant::now();
        let init_pos = bot_orbit_pos(cfg, idx, 0.0);
        let init_zone = cfg
            .bot_zones
            .get(idx)
            .cloned()
            .unwrap_or_else(|| cfg.zone.clone());
        let init_hash = hash_location_id(&init_zone);
        let mut zones = BTreeMap::new();
        zones.insert(cfg.zone.clone(), ZoneDecDag::new(&cfg.zone));
        zones.entry(init_zone.clone())
            .or_insert_with(|| ZoneDecDag::new(&init_zone));
        if let Some(ref wt) = cfg.warp_target {
            zones.entry(wt.clone()).or_insert_with(|| ZoneDecDag::new(wt));
        }
        let is_churn_bot = cfg.churn_cycles > 0
            && cfg.churn_bots > 0
            && idx >= cfg.bots.saturating_sub(cfg.churn_bots);
        Ok(Self {
            idx,
            name,
            steam_id,
            peer_id: cfg.start_peer_id.saturating_add(idx as u8),
            transport,
            connected: false,
            announced: false,
            current_zone: init_zone,
            current_loc_hash: init_hash,
            warped: false,
            target_lights: cfg.lights_per_bot,
            disconnects: 0,
            churn_disconnects_planned: 0,
            churn_reconnects_ok: 0,
            reconnect_at: None,
            is_churn_bot,
            disconnect_reasons: Vec::new(),
            transport_errors: Vec::new(),
            zones,
            max_zone_rev: 0,
            next_light_seq: 0,
            sent_guids: HashMap::new(),
            pending_upsert_rtt: HashMap::new(),
            pending_edit_rtt: HashMap::new(),
            pending_adjusts: VecDeque::new(),
            pending_children: VecDeque::new(),
            pending_deletes: VecDeque::new(),
            adjusts_queued: 0,
            adjusts_sent: 0,
            refines_sent: 0,
            children_queued: 0,
            children_sent: 0,
            deletes_queued: 0,
            deletes_sent: 0,
            coins_sent: 0,
            shop_reqs_sent: 0,
            outfit_swaps_sent: 0,
            bounce_pads_sent: 0,
            in_bike: cfg.bike_and_bounce && idx % 2 == 1,
            ledger: CoinLedgerCrdt::default(),
            owned_decorations: BTreeSet::new(),
            owned_clothing: BTreeSet::new(),
            cheer_by_zone: BTreeMap::new(),
            cheer_sync_rx: 0,
            purchases_committed: 0,
            purchases_denied_owned: 0,
            purchases_denied_coins: 0,
            purchases_denied_invalid: 0,
            own_commits_acked: 0,
            total_commits_rx: 0,
            remote_poses_rx: 0,
            snapshot_chunks_rx: 0,
            zone_snapshots_completed: 0,
            last_snapshot_records: 0,
            poses_sent: 0,
            anim_events_sent: 0,
            commit_rtts_ms: Vec::new(),
            keepalive_srtt_ms: Vec::new(),
            last_pos: init_pos,
            last_pose_at: now - Duration::from_millis(100),
            last_throw_at: now - Duration::from_millis(200),
            last_ping_sample_at: now,
            last_commit_at: now,
            last_outfit_at: now,
        })
    }

    fn send_outfit_and_held(&mut self, variant: usize) {
        let (body, neck, head, body_cols, neck_cols, head_cols) =
            BOT_OUTFITS[(self.idx + variant) % BOT_OUTFITS.len()];
        let _ = self.transport.send_message(
            HOST_PEER_ID,
            &NetMessage::PlayerOutfit {
                peer_id: self.peer_id,
                slots: [
                    Some(OutfitSlot {
                        asset_path: body.to_string(),
                        colors: body_cols,
                    }),
                    Some(OutfitSlot {
                        asset_path: neck.to_string(),
                        colors: neck_cols,
                    }),
                    Some(OutfitSlot {
                        asset_path: head.to_string(),
                        colors: head_cols,
                    }),
                ],
            },
        );
        let held_kind = BOT_HELD_ITEMS[(self.idx + variant) % BOT_HELD_ITEMS.len()];
        let _ = self.transport.send_message(
            HOST_PEER_ID,
            &NetMessage::PlayerHeldItem {
                peer_id: self.peer_id,
                kind: held_kind,
                mesh_path: None,
                socket_name: String::new(),
                rel_pos: [0.0, 0.0, 0.0],
                rel_rot: [0.0, 0.0, 0.0],
                rel_scale: [0.0, 0.0, 0.0],
                bulb_palette: None,
                is_neon: (self.idx + variant) % 2 == 0,
                mat_overrides: Vec::new(),
            },
        );
    }

    fn announce(&mut self, cfg: &CliConfig) {
        if self.announced || !self.connected {
            return;
        }
        self.announced = true;
        let _ = self.transport.send_message(
            HOST_PEER_ID,
            &NetMessage::PeerLocation {
                peer_id: self.peer_id,
                location_id: self.current_zone.clone(),
                state: PeerLoadState::Settled,
            },
        );
        self.send_outfit_and_held(self.outfit_swaps_sent);
        let mut flags = pose_flags::IS_AIMING;
        if self.in_bike {
            flags |= pose_flags::IS_IN_BIKE;
        }
        let pose = PlayerPose {
            peer_id: self.peer_id,
            location_id_hash: self.current_loc_hash,
            pos: self.last_pos,
            yaw_i16: yaw_deg_to_i16(cfg.center_yaw_deg + 180.0),
            vel: [0, 0, 0],
            flags,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        };
        let _ = self
            .transport
            .send_message(HOST_PEER_ID, &NetMessage::PlayerPose(pose));
        self.poses_sent += 1;
    }

    fn warp_to(&mut self, cfg: &CliConfig, target_zone: &str) {
        if self.warped && self.current_zone == target_zone {
            return;
        }
        self.warped = true;
        self.current_zone = target_zone.to_string();
        self.current_loc_hash = hash_location_id(target_zone);
        self.zones
            .entry(self.current_zone.clone())
            .or_insert_with(|| ZoneDecDag::new(&self.current_zone));
        self.target_lights = self.target_lights.saturating_add(cfg.post_warp_lights_per_bot);
        if !self.connected {
            return;
        }
        let _ = self.transport.send_message(
            HOST_PEER_ID,
            &NetMessage::PeerLocation {
                peer_id: self.peer_id,
                location_id: self.current_zone.clone(),
                state: PeerLoadState::Loading,
            },
        );
        let _ = self.transport.send_message(
            HOST_PEER_ID,
            &NetMessage::PeerLocation {
                peer_id: self.peer_id,
                location_id: self.current_zone.clone(),
                state: PeerLoadState::Settled,
            },
        );
    }

    fn start_planned_churn_drop(&mut self, offline_ms: u64) {
        if !self.connected {
            return;
        }
        self.transport.shutdown();
        self.connected = false;
        self.announced = false;
        // Planned socket drop mid-burst intentionally abandons any in-flight RTT probes
        // whose commit ACKs arrive on the closed socket (state reconciles via ZoneSnapshot on reconnect).
        self.pending_upsert_rtt.clear();
        self.pending_edit_rtt.clear();
        self.churn_disconnects_planned += 1;
        self.reconnect_at = Some(Instant::now() + Duration::from_millis(offline_ms));
    }

    fn maybe_complete_churn_reconnect(&mut self, cfg: &CliConfig) {
        let Some(at) = self.reconnect_at else {
            return;
        };
        if Instant::now() < at {
            return;
        }
        self.reconnect_at = None;
        match LanTransport::connect(LanClientConfig::new(cfg.host, &self.name, self.steam_id)) {
            Ok(t) => {
                self.transport = t;
                self.connected = false;
                self.announced = false;
                self.churn_reconnects_ok += 1;
            }
            Err(e) => {
                self.transport_errors.push(format!("churn reconnect: {e}"));
            }
        }
    }

    fn poll_events(&mut self, cfg: &CliConfig) {
        if self.reconnect_at.is_some() {
            return;
        }
        for ev in self.transport.poll() {
            match ev {
                TransportEvent::PeerConnected { peer_id, .. } if peer_id == HOST_PEER_ID => {
                    self.connected = true;
                    self.announce(cfg);
                }
                TransportEvent::PeerDisconnected { reason, .. } => {
                    self.connected = false;
                    self.disconnects += 1;
                    self.disconnect_reasons.push(reason);
                }
                TransportEvent::Kicked { reason, .. } => {
                    self.connected = false;
                    self.disconnects += 1;
                    self.disconnect_reasons.push(format!("kicked:{reason}"));
                }
                TransportEvent::Error(e) => {
                    self.transport_errors.push(e);
                }
                TransportEvent::Packet { msg, .. } => match msg {
                    NetMessage::Welcome {
                        assigned_peer_id, ..
                    } => {
                        if assigned_peer_id != HOST_PEER_ID {
                            self.peer_id = assigned_peer_id;
                        }
                    }
                    NetMessage::FollowHostWarp { target_location_id } => {
                        self.warp_to(cfg, &target_location_id);
                    }
                    NetMessage::DecEditCommit {
                        location_id,
                        zone_rev,
                        author_peer,
                        guid,
                        op,
                    } => {
                        self.total_commits_rx += 1;
                        if location_id == cfg.zone {
                            self.max_zone_rev = self.max_zone_rev.max(zone_rev);
                        }
                        self.last_commit_at = Instant::now();
                        let dag = self
                            .zones
                            .entry(location_id.clone())
                            .or_insert_with(|| ZoneDecDag::new(&location_id));
                        let _ = dag.apply_edit(author_peer, guid, &op);
                        if self.sent_guids.contains_key(&guid)
                            && author_peer != HOST_PEER_ID
                            && author_peer != self.peer_id
                        {
                            self.peer_id = author_peer;
                        }
                        match &op {
                            DecEditOp::Upsert { record, .. } => {
                                if let Some(sent_at) = self.pending_upsert_rtt.remove(&guid) {
                                    self.commit_rtts_ms
                                        .push(sent_at.elapsed().as_secs_f64() * 1000.0);
                                    self.own_commits_acked += 1;
                                    let is_cable = self.sent_guids.get(&guid) == Some(&true);
                                    if is_cable && self.children_queued < cfg.children_per_bot {
                                        self.children_queued += 1;
                                        let mid = [
                                            (record.start_translation[0] + record.end_location[0]) * 0.5,
                                            (record.start_translation[1] + record.end_location[1]) * 0.5,
                                            (record.start_translation[2] + record.end_location[2]) * 0.5,
                                        ];
                                        self.pending_children.push_back((location_id.clone(), guid, mid));
                                    } else if is_cable && self.adjusts_queued < cfg.adjust_per_bot {
                                        let kind = (self.adjusts_queued % 2) as u8;
                                        self.adjusts_queued += 1;
                                        self.pending_adjusts.push_back(PendingAdjust {
                                            zone: location_id.clone(),
                                            guid,
                                            kind,
                                            start: record.start_translation,
                                            end: record.end_location,
                                        });
                                    } else if !is_cable
                                        && record.parent_guid.is_zero()
                                        && self.deletes_queued < cfg.undo_per_bot
                                    {
                                        self.deletes_queued += 1;
                                        self.pending_deletes.push_back((location_id.clone(), guid));
                                    }
                                }
                            }
                            DecEditOp::ApplyAdjustment { .. }
                            | DecEditOp::RefineCurve { .. }
                            | DecEditOp::Delete { .. } => {
                                if let Some(sent_at) = self.pending_edit_rtt.remove(&guid) {
                                    self.commit_rtts_ms
                                        .push(sent_at.elapsed().as_secs_f64() * 1000.0);
                                    self.own_commits_acked += 1;
                                }
                            }
                        }
                    }
                    NetMessage::CoinCollected { coin_guid, .. } => {
                        self.ledger.collect(coin_guid);
                        self.last_commit_at = Instant::now();
                    }
                    NetMessage::CoinLedgerSync { collected, spent } => {
                        self.ledger.merge_slices(&collected, &spent);
                    }
                    NetMessage::PurchaseCommit {
                        item_asset_path,
                        kind,
                        spent_guids,
                        ..
                    } => {
                        self.ledger.apply_spent_commit(&spent_guids);
                        match kind {
                            PurchaseKind::Decoration => {
                                self.owned_decorations.insert(item_asset_path);
                            }
                            PurchaseKind::Clothing => {
                                self.owned_clothing.insert(item_asset_path);
                            }
                        }
                        self.purchases_committed += 1;
                        self.last_commit_at = Instant::now();
                    }
                    NetMessage::PurchaseDenied { reason, .. } => match reason {
                        PurchaseDenyReason::AlreadyOwned => self.purchases_denied_owned += 1,
                        PurchaseDenyReason::InsufficientCoins => self.purchases_denied_coins += 1,
                        PurchaseDenyReason::InvalidAssetPath => self.purchases_denied_invalid += 1,
                    },
                    NetMessage::CheerSync {
                        location_id,
                        fraction,
                        visible,
                    } => {
                        if fraction.is_finite() {
                            self.cheer_by_zone
                                .insert(location_id, (fraction.clamp(0.0, 1.0), visible));
                            self.cheer_sync_rx += 1;
                        }
                    }
                    NetMessage::ZoneCheerCompleted { location_id, .. } => {
                        self.cheer_by_zone.insert(location_id, (1.0, true));
                        self.cheer_sync_rx += 1;
                    }
                    NetMessage::PlayerPose(_) => {
                        self.remote_poses_rx += 1;
                    }
                    NetMessage::ZoneSnapshotBegin { total_records, .. } => {
                        self.last_snapshot_records = total_records;
                    }
                    NetMessage::ZoneSnapshotChunk { .. } => {
                        self.snapshot_chunks_rx += 1;
                    }
                    NetMessage::ZoneSnapshotEnd { .. } => {
                        self.zone_snapshots_completed += 1;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        if self.connected && self.last_ping_sample_at.elapsed() >= Duration::from_millis(250) {
            self.last_ping_sample_at = Instant::now();
            if let Some(ms) = self.transport.peer_ping_ms(HOST_PEER_ID) {
                self.keepalive_srtt_ms.push(ms as f64);
            }
        }
    }

    fn step_pose(&mut self, cfg: &CliConfig, t_secs: f64, pose_period: Duration) {
        if !self.connected || self.last_pose_at.elapsed() < pose_period {
            return;
        }
        let dt = self.last_pose_at.elapsed().as_secs_f32().max(0.01);
        self.last_pose_at = Instant::now();
        let next_pos = bot_orbit_pos(cfg, self.idx, t_secs);
        let vel = [
            (next_pos[0] - self.last_pos[0]) / dt,
            (next_pos[1] - self.last_pos[1]) / dt,
            (next_pos[2] - self.last_pos[2]) / dt,
        ];
        self.last_pos = next_pos;
        let yaw = cfg.center_yaw_deg + 165.0 + ((t_secs as f32 * 1.4 + self.idx as f32).sin() * 35.0);
        let mut flags = pose_flags::IS_SPRINTING | pose_flags::IS_AIMING;
        if self.in_bike {
            flags |= pose_flags::IS_IN_BIKE;
        }
        let pose = PlayerPose {
            peer_id: self.peer_id,
            location_id_hash: self.current_loc_hash,
            pos: next_pos,
            yaw_i16: yaw_deg_to_i16(yaw),
            vel: vel_f32_to_i16(vel),
            flags,
            aim_pitch_i8: 12,
            flight_sparkle: 0,
        };
        let _ = self
            .transport
            .send_message(HOST_PEER_ID, &NetMessage::PlayerPose(pose));
        self.poses_sent += 1;
    }

    fn step_extras(&mut self, cfg: &CliConfig) {
        if !self.connected {
            return;
        }
        // Emit deterministic coins early so shop buys have balance.
        while self.coins_sent < cfg.coins_per_bot {
            let coin_guid = make_coin_guid(&cfg.guid_prefix, self.idx, self.coins_sent);
            self.coins_sent += 1;
            let _ = self.transport.send_message(
                HOST_PEER_ID,
                &NetMessage::CoinCollected {
                    peer_id: self.peer_id,
                    coin_guid,
                },
            );
        }
        // Simultaneous shop stampede once coins are collected & burst started.
        if self.shop_reqs_sent < cfg.shop_items.len()
            && self.next_light_seq >= 2
            && (cfg.coins_per_bot == 0 || self.ledger.balance() > 0)
        {
            let spec = &cfg.shop_items[self.shop_reqs_sent];
            let req_id = ((self.idx as u32 + 1) * 1000) + (self.shop_reqs_sent as u32 + 1);
            self.shop_reqs_sent += 1;
            let _ = self.transport.send_message(
                HOST_PEER_ID,
                &NetMessage::PurchaseReq {
                    req_id,
                    item_asset_path: spec.asset_path.clone(),
                    kind: spec.kind,
                    cost: spec.cost,
                },
            );
        }
        // Periodic outfit + held-item + bike + bounce-pad swaps during burst.
        if self.outfit_swaps_sent < cfg.outfit_swaps_per_bot
            && self.last_outfit_at.elapsed() >= Duration::from_millis(900)
        {
            self.last_outfit_at = Instant::now();
            self.outfit_swaps_sent += 1;
            if cfg.bike_and_bounce {
                self.in_bike = !self.in_bike;
                let pad_pos = [
                    self.last_pos[0].round() as i32,
                    self.last_pos[1].round() as i32,
                    self.last_pos[2].round() as i32,
                ];
                let _ = self.transport.send_message(
                    HOST_PEER_ID,
                    &NetMessage::WorldBouncePad {
                        location_id_hash: self.current_loc_hash,
                        pad_pos_cm: pad_pos,
                    },
                );
                self.bounce_pads_sent += 1;
            }
            self.send_outfit_and_held(self.outfit_swaps_sent);
        }
    }

    fn step_throw(&mut self, cfg: &CliConfig, throw_period: Duration) -> bool {
        if !self.connected {
            return false;
        }
        let has_work = self.next_light_seq < self.target_lights
            || !self.pending_children.is_empty()
            || !self.pending_adjusts.is_empty()
            || !self.pending_deletes.is_empty();
        if !has_work || self.last_throw_at.elapsed() < throw_period {
            return has_work;
        }
        self.last_throw_at = Instant::now();
        if self.next_light_seq < self.target_lights {
            let seq = self.next_light_seq;
            self.next_light_seq += 1;
            let guid = make_bot_guid(&cfg.guid_prefix, self.idx, seq);
            let (rec, is_cable) = build_bot_decoration(cfg, self.idx, seq, guid);
            self.sent_guids.insert(guid, is_cable);
            self.pending_upsert_rtt.insert(guid, Instant::now());
            let _ = self.transport.send_message(
                HOST_PEER_ID,
                &NetMessage::DecEditReq {
                    location_id: self.current_zone.clone(),
                    guid,
                    op: DecEditOp::Upsert {
                        record: rec,
                        is_throw: true,
                    },
                },
            );
            if seq % 3 == 0 {
                let montage = match (seq / 3 + self.idx) % 3 {
                    0 => AnimMontageId::Throw01,
                    1 => AnimMontageId::ThrowVar2,
                    _ => AnimMontageId::ThrowVar3,
                };
                let _ = self.transport.send_message(
                    HOST_PEER_ID,
                    &NetMessage::PlayerAnimEvent {
                        peer_id: self.peer_id,
                        location_id_hash: self.current_loc_hash,
                        montage,
                        play_rate: 1.0,
                    },
                );
                self.anim_events_sent += 1;
            }
        } else if let Some((zone, parent_guid, pos)) = self.pending_children.pop_front() {
            let cseq = self.children_sent;
            self.children_sent += 1;
            let guid = make_child_guid(&cfg.guid_prefix, self.idx, cseq);
            let style = ORN_STYLES[(cseq + self.idx) % ORN_STYLES.len()];
            let rec = DecorationRecord {
                guid,
                class_path: DEC_CLASS_ORNAMENT.to_string(),
                start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
                start_translation: pos,
                start_scale: [1.0, 1.0, 1.0],
                end_location: pos,
                length: 0.0,
                parent_guid,
                style_path: style.to_string(),
                adjustments: BTreeMap::new(),
                particle_positions: Vec::new(),
                rendered_mesh_scale: [1.0, 1.0, 1.0],
                icicle_variant: None,
            };
            self.sent_guids.insert(guid, false);
            self.pending_upsert_rtt.insert(guid, Instant::now());
            let _ = self.transport.send_message(
                HOST_PEER_ID,
                &NetMessage::DecEditReq {
                    location_id: zone,
                    guid,
                    op: DecEditOp::Upsert {
                        record: rec,
                        is_throw: false,
                    },
                },
            );
        } else if let Some(adj) = self.pending_adjusts.pop_front() {
            self.pending_edit_rtt.insert(adj.guid, Instant::now());
            let op = if adj.kind == 0 {
                self.adjusts_sent += 1;
                DecEditOp::ApplyAdjustment {
                    kind: UserAdjustmentType::Tension,
                    data: AdjustmentRawData {
                        float_val: 0.48 + (self.idx as f64) * 0.08,
                        bool_val: false,
                        int_val: 0,
                        string_val: String::new(),
                        vector_val: [0.0, 0.0, 0.0],
                        validated: true,
                    },
                }
            } else {
                self.refines_sent += 1;
                let mid = [
                    (adj.start[0] + adj.end[0]) * 0.5,
                    (adj.start[1] + adj.end[1]) * 0.5,
                    (adj.start[2] + adj.end[2]) * 0.5 - 38.0,
                ];
                DecEditOp::RefineCurve {
                    particle_positions: vec![adj.start, mid, adj.end],
                }
            };
            let _ = self.transport.send_message(
                HOST_PEER_ID,
                &NetMessage::DecEditReq {
                    location_id: adj.zone,
                    guid: adj.guid,
                    op,
                },
            );
        } else if let Some((zone, guid)) = self.pending_deletes.pop_front() {
            self.deletes_sent += 1;
            self.pending_edit_rtt.insert(guid, Instant::now());
            let _ = self.transport.send_message(
                HOST_PEER_ID,
                &NetMessage::DecEditReq {
                    location_id: zone,
                    guid,
                    op: DecEditOp::Delete {
                        cascade_children: true,
                    },
                },
            );
        }
        self.next_light_seq < self.target_lights
            || !self.pending_children.is_empty()
            || !self.pending_adjusts.is_empty()
            || !self.pending_deletes.is_empty()
    }
}

fn bot_orbit_pos(cfg: &CliConfig, idx: usize, t_secs: f64) -> [f32; 3] {
    let lane = (idx as f32) - ((cfg.bots as f32 - 1.0) * 0.5);
    let phase = (t_secs as f32) * 1.15 + (idx as f32) * 2.1;
    let is_back_row = (idx % 2) == 1;
    let (spacing, fwd_base, row_step, sway_right) = if cfg.bots >= 5 {
        // Wide perspective-compensated two-row amphitheater arc across the viewport:
        // widen back-row lateral spacing (~1.18x) for the +95 cm depth offset so back-row bots
        // (e.g. idx=1 StressBot2) never align along the camera ray directly behind front-row
        // neighbors (e.g. idx=2 StressBot3) in 5-7 bot stress runs.
        let lateral_scale = if is_back_row { 1.18 } else { 1.0 };
        (
            175.0 * lateral_scale,
            330.0 + if is_back_row { 95.0 } else { 0.0 },
            16.0,
            8.0,
        )
    } else {
        (145.0, 300.0 + (idx as f32) * 35.0, 48.0, 35.0)
    };
    let fwd = fwd_base + phase.cos() * row_step;
    let right = lane * spacing + phase.sin() * sway_right;
    let pt = world_offset(cfg.center_pos, cfg.center_yaw_deg, fwd, right, 0.0);
    [pt[0] as f32, pt[1] as f32, pt[2] as f32]
}

#[derive(Debug, Serialize)]
struct ZoneConvReport {
    all_bots_equal: bool,
    bot_counts: Vec<usize>,
    bot_sha256s: Vec<String>,
    guids_count: usize,
}

#[derive(Debug, Serialize)]
struct ProgressionConvReport {
    all_bots_coin_balance_equal: bool,
    all_bots_ledger_sha_equal: bool,
    all_bots_shop_equal: bool,
    all_bots_cheer_equal: bool,
    coin_balance: usize,
    coins_collected: usize,
    coins_spent: usize,
    ledger_sha256: String,
    owned_decorations: Vec<String>,
    owned_clothing: Vec<String>,
    cheer_by_zone: BTreeMap<String, (f32, bool)>,
    total_purchases_committed: u64,
    total_purchases_denied_owned: u64,
    total_purchases_denied_coins: u64,
    total_purchases_denied_invalid: u64,
}

#[derive(Debug, Serialize)]
struct PerBotReport {
    name: String,
    peer_id: PeerId,
    current_zone: String,
    connected_at_end: bool,
    is_churn_bot: bool,
    disconnects: u32,
    churn_disconnects_planned: u32,
    churn_reconnects_ok: u32,
    disconnect_reasons: Vec<String>,
    transport_errors: Vec<String>,
    dag_count: usize,
    dag_sha256: String,
    zone_counts: BTreeMap<String, usize>,
    max_zone_rev: u64,
    lights_sent: usize,
    children_sent: usize,
    adjusts_sent: usize,
    refines_sent: usize,
    deletes_sent: usize,
    coins_sent: usize,
    shop_reqs_sent: usize,
    outfit_swaps_sent: usize,
    bounce_pads_sent: usize,
    coin_balance: usize,
    ledger_sha256: String,
    shop_sha256: String,
    cheer_sync_rx: u64,
    own_commits_acked: usize,
    pending_unacked: usize,
    total_commits_rx: u64,
    poses_sent: u64,
    anim_events_sent: u64,
    remote_poses_rx: u64,
    snapshot_chunks_rx: u64,
    zone_snapshots_completed: u64,
    last_snapshot_records: u32,
    rtt_ms: LatencyStats,
    keepalive_srtt_ms: LatencyStats,
}

#[derive(Debug, Serialize)]
struct TotalsReport {
    lights_sent: usize,
    children_sent: usize,
    adjusts_sent: usize,
    refines_sent: usize,
    deletes_sent: usize,
    coins_sent: usize,
    shop_reqs_sent: usize,
    outfit_swaps_sent: usize,
    bounce_pads_sent: usize,
    own_commits_acked: usize,
    pending_unacked: usize,
    total_commits_rx: u64,
    poses_sent: u64,
    anim_events_sent: u64,
    remote_poses_rx: u64,
    snapshot_chunks_rx: u64,
    zone_snapshots_completed: u64,
    churn_disconnects_planned: u32,
    churn_reconnects_ok: u32,
}

#[derive(Debug, Serialize)]
struct ConvergenceReport {
    all_bots_equal: bool,
    all_zones_equal: bool,
    bot_dag_counts: Vec<usize>,
    bot_dag_sha256s: Vec<String>,
    expected_total_lights: usize,
    meets_expected_count: bool,
    guids: Vec<String>,
    per_zone: BTreeMap<String, ZoneConvReport>,
    progression: ProgressionConvReport,
}

#[derive(Debug, Serialize)]
struct StressReport {
    ok: bool,
    host: String,
    zone: String,
    bots_requested: usize,
    bots_connected_initial: usize,
    bots_connected_end: usize,
    total_disconnects: u32,
    total_transport_errors: usize,
    burst_elapsed_secs: f64,
    settle_elapsed_secs: f64,
    total_elapsed_secs: f64,
    totals: TotalsReport,
    rtt_ms: LatencyStats,
    keepalive_srtt_ms: LatencyStats,
    convergence: ConvergenceReport,
    per_bot: Vec<PerBotReport>,
}

fn primary_dag<'a>(b: &'a BotClient, zone: &str) -> &'a ZoneDecDag {
    b.zones
        .get(zone)
        .unwrap_or_else(|| b.zones.values().next().expect("bot has at least one zone"))
}

fn steady_bots<'a>(bots: &'a [BotClient]) -> Vec<&'a BotClient> {
    let non_churn: Vec<&BotClient> = bots.iter().filter(|b| !b.is_churn_bot).collect();
    if non_churn.is_empty() {
        bots.iter().collect()
    } else {
        non_churn
    }
}

fn all_bots_converged(bots: &[BotClient], cfg: &CliConfig) -> bool {
    let steady = steady_bots(bots);
    if steady.is_empty() {
        return false;
    }
    let primary_zone = cfg.warp_target.as_deref().unwrap_or(&cfg.zone);
    let mut all_zone_names: BTreeSet<String> = BTreeSet::new();
    for b in &steady {
        for z in b.zones.keys() {
            all_zone_names.insert(z.clone());
        }
    }
    for z in &all_zone_names {
        let first_dag = steady[0].zones.get(z);
        let first_len = first_dag.map(|d| d.len()).unwrap_or(0);
        let first_sha = first_dag
            .map(|d| dag_guids_and_sha(d).1)
            .unwrap_or_else(|| sha256_lines(&[]));
        if z == primary_zone && cfg.expected_total_lights > 0 && first_len < cfg.expected_total_lights {
            return false;
        }
        if !steady.iter().all(|b| {
            let d = b.zones.get(z);
            let l = d.map(|x| x.len()).unwrap_or(0);
            let s = d
                .map(|x| dag_guids_and_sha(x).1)
                .unwrap_or_else(|| sha256_lines(&[]));
            l == first_len && s == first_sha
        }) {
            return false;
        }
    }
    bots.iter().all(|b| {
        b.connected
            && b.reconnect_at.is_none()
            && b.pending_upsert_rtt.is_empty()
            && b.pending_edit_rtt.is_empty()
            && b.pending_adjusts.is_empty()
            && b.pending_children.is_empty()
            && b.pending_deletes.is_empty()
            && b.coins_sent >= cfg.coins_per_bot
            && b.shop_reqs_sent >= cfg.shop_items.len()
    })
}

fn main() {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    };

    let t_start = Instant::now();
    let pose_period = Duration::from_secs_f64(1.0 / cfg.pose_hz);
    let throw_period = Duration::from_secs_f64(1.0 / cfg.throw_rate_hz);
    let primary_zone = cfg.warp_target.clone().unwrap_or_else(|| cfg.zone.clone());

    // Step 1: Connect all N peers sequentially so Host assigns deterministic peer IDs.
    let mut bots: Vec<BotClient> = Vec::with_capacity(cfg.bots);
    for idx in 0..cfg.bots {
        match BotClient::connect(idx, &cfg) {
            Ok(b) => bots.push(b),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        let stagger_end = Instant::now() + Duration::from_millis(100);
        while Instant::now() < stagger_end {
            let t = t_start.elapsed().as_secs_f64();
            for b in &mut bots {
                b.poll_events(&cfg);
                b.step_pose(&cfg, t, pose_period);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    let conn_deadline = Instant::now() + Duration::from_secs_f64(cfg.connect_timeout_secs);
    while Instant::now() < conn_deadline {
        let t = t_start.elapsed().as_secs_f64();
        for b in &mut bots {
            b.poll_events(&cfg);
            b.step_pose(&cfg, t, pose_period);
        }
        if bots.iter().all(|b| b.connected && b.announced) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let bots_connected_initial = bots.iter().filter(|b| b.connected).count();

    // Warm-up poses for 0.6s so Host spawns all live remote proxies before ready-file.
    let warmup_end = Instant::now() + Duration::from_millis(600);
    while Instant::now() < warmup_end {
        let t = t_start.elapsed().as_secs_f64();
        for b in &mut bots {
            b.poll_events(&cfg);
            b.step_pose(&cfg, t, pose_period);
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    if let Some(ref ready_path) = cfg.ready_file {
        let ready_json = serde_json::json!({
            "ready": bots_connected_initial == cfg.bots,
            "bots_connected": bots_connected_initial,
            "bots_requested": cfg.bots,
            "peer_ids": bots.iter().map(|b| b.peer_id).collect::<Vec<_>>(),
            "zones": bots.iter().map(|b| b.current_zone.clone()).collect::<Vec<_>>(),
        });
        if let Some(parent) = ready_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(ready_path, serde_json::to_string_pretty(&ready_json).unwrap_or_default());
    }

    // Step 2: Wait for --go-file (if specified) while streaming 25Hz poses.
    if let Some(ref go_path) = cfg.go_file {
        let go_deadline = Instant::now() + Duration::from_secs(60);
        while !go_path.exists() && Instant::now() < go_deadline {
            let t = t_start.elapsed().as_secs_f64();
            for b in &mut bots {
                b.poll_events(&cfg);
                b.step_pose(&cfg, t, pose_period);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // Step 3: Concurrent burst + optional warp convergence + optional peer churn.
    let t_burst = Instant::now();
    let burst_deadline = t_burst + Duration::from_secs_f64(cfg.settle_timeout_secs + 45.0);
    let mut warp_triggered = cfg.warp_file.is_none();
    let mut churn_completed_cycles = 0usize;
    let mut next_churn_at = t_burst + Duration::from_millis(1200);
    while Instant::now() < burst_deadline {
        let t = t_start.elapsed().as_secs_f64();
        if !warp_triggered {
            if let Some(ref wp) = cfg.warp_file {
                if wp.exists() {
                    warp_triggered = true;
                    for b in &mut bots {
                        b.warp_to(&cfg, &primary_zone);
                    }
                }
            }
        }
        if cfg.churn_cycles > 0
            && cfg.churn_bots > 0
            && churn_completed_cycles < cfg.churn_cycles
            && Instant::now() >= next_churn_at
            && bots.iter().filter(|b| b.is_churn_bot).all(|b| b.connected && b.reconnect_at.is_none())
        {
            churn_completed_cycles += 1;
            next_churn_at = Instant::now() + Duration::from_millis(2400);
            for b in &mut bots {
                if b.is_churn_bot {
                    b.start_planned_churn_drop(650);
                }
            }
        }
        let mut any_sending = false;
        let mut any_awaiting_followup = false;
        for b in &mut bots {
            b.maybe_complete_churn_reconnect(&cfg);
            b.poll_events(&cfg);
            b.step_pose(&cfg, t, pose_period);
            b.step_extras(&cfg);
            if b.step_throw(&cfg, throw_period) {
                any_sending = true;
            }
            if b.reconnect_at.is_some() || !b.connected {
                any_awaiting_followup = true;
            }
            if b.connected
                && ((b.adjusts_queued < cfg.adjust_per_bot
                    || b.children_queued < cfg.children_per_bot
                    || b.deletes_queued < cfg.undo_per_bot)
                    && !b.pending_upsert_rtt.is_empty())
            {
                any_awaiting_followup = true;
            }
            if b.outfit_swaps_sent < cfg.outfit_swaps_per_bot
                || b.shop_reqs_sent < cfg.shop_items.len()
                || b.coins_sent < cfg.coins_per_bot
            {
                any_awaiting_followup = true;
            }
        }
        let churn_done = churn_completed_cycles >= cfg.churn_cycles
            && bots.iter().all(|b| b.connected && b.reconnect_at.is_none());
        if warp_triggered && churn_done && !any_sending && !any_awaiting_followup {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let burst_elapsed_secs = (t_burst.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;

    // Step 4: Wait for multi-zone decoration + progression convergence across all peers.
    let t_settle = Instant::now();
    let settle_deadline = t_settle + Duration::from_secs_f64(cfg.settle_timeout_secs);
    while Instant::now() < settle_deadline {
        let t = t_start.elapsed().as_secs_f64();
        for b in &mut bots {
            b.maybe_complete_churn_reconnect(&cfg);
            b.poll_events(&cfg);
            b.step_pose(&cfg, t, pose_period);
            b.step_extras(&cfg);
            let _ = b.step_throw(&cfg, throw_period);
        }
        let quiet_ok = bots
            .iter()
            .all(|b| b.connected && b.last_commit_at.elapsed() >= Duration::from_millis(750));
        if all_bots_converged(&bots, &cfg) && quiet_ok {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let settle_elapsed_secs = (t_settle.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;

    // Step 5: Hold steady-state 25Hz animation until --done-file (or --hold-secs).
    let t_hold = Instant::now();
    let hold_max = if cfg.done_file.is_some() {
        Duration::from_secs_f64(cfg.hold_secs + 45.0)
    } else {
        Duration::from_secs_f64(cfg.hold_secs)
    };
    while t_hold.elapsed() < hold_max {
        if let Some(ref done_path) = cfg.done_file {
            if done_path.exists() {
                break;
            }
        }
        let t = t_start.elapsed().as_secs_f64();
        for b in &mut bots {
            b.maybe_complete_churn_reconnect(&cfg);
            b.poll_events(&cfg);
            b.step_pose(&cfg, t, pose_period);
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    // Build final metrics BEFORE clean shutdown.
    let mut all_rtts: Vec<f64> = Vec::new();
    let mut all_ka: Vec<f64> = Vec::new();
    let mut per_bot = Vec::with_capacity(bots.len());
    let mut bot_dag_counts = Vec::with_capacity(bots.len());
    let mut bot_dag_sha256s = Vec::with_capacity(bots.len());
    let mut canonical_guids: Vec<String> = Vec::new();
    let mut all_zone_names: BTreeSet<String> = BTreeSet::new();
    for b in &bots {
        for z in b.zones.keys() {
            all_zone_names.insert(z.clone());
        }
    }
    let mut totals = TotalsReport {
        lights_sent: 0,
        children_sent: 0,
        adjusts_sent: 0,
        refines_sent: 0,
        deletes_sent: 0,
        coins_sent: 0,
        shop_reqs_sent: 0,
        outfit_swaps_sent: 0,
        bounce_pads_sent: 0,
        own_commits_acked: 0,
        pending_unacked: 0,
        total_commits_rx: 0,
        poses_sent: 0,
        anim_events_sent: 0,
        remote_poses_rx: 0,
        snapshot_chunks_rx: 0,
        zone_snapshots_completed: 0,
        churn_disconnects_planned: 0,
        churn_reconnects_ok: 0,
    };
    let mut total_disconnects = 0u32;
    let mut total_transport_errors = 0usize;
    let mut bots_connected_end = 0usize;

    for (i, b) in bots.iter().enumerate() {
        if b.connected {
            bots_connected_end += 1;
        }
        total_disconnects += b.disconnects;
        total_transport_errors += b.transport_errors.len();
        all_rtts.extend_from_slice(&b.commit_rtts_ms);
        all_ka.extend_from_slice(&b.keepalive_srtt_ms);
        let pdag = primary_dag(b, &primary_zone);
        let (guids, sha) = dag_guids_and_sha(pdag);
        if i == 0 {
            canonical_guids = guids;
        }
        bot_dag_counts.push(pdag.len());
        bot_dag_sha256s.push(sha.clone());
        let zone_counts: BTreeMap<String, usize> = b
            .zones
            .iter()
            .map(|(z, d)| (z.clone(), d.len()))
            .collect();
        let pend = b.pending_upsert_rtt.len() + b.pending_edit_rtt.len();
        totals.lights_sent += b.next_light_seq;
        totals.children_sent += b.children_sent;
        totals.adjusts_sent += b.adjusts_sent;
        totals.refines_sent += b.refines_sent;
        totals.deletes_sent += b.deletes_sent;
        totals.coins_sent += b.coins_sent;
        totals.shop_reqs_sent += b.shop_reqs_sent;
        totals.outfit_swaps_sent += b.outfit_swaps_sent;
        totals.bounce_pads_sent += b.bounce_pads_sent;
        totals.own_commits_acked += b.own_commits_acked;
        totals.pending_unacked += pend;
        totals.total_commits_rx += b.total_commits_rx;
        totals.poses_sent += b.poses_sent;
        totals.anim_events_sent += b.anim_events_sent;
        totals.remote_poses_rx += b.remote_poses_rx;
        totals.snapshot_chunks_rx += b.snapshot_chunks_rx;
        totals.zone_snapshots_completed += b.zone_snapshots_completed;
        totals.churn_disconnects_planned += b.churn_disconnects_planned;
        totals.churn_reconnects_ok += b.churn_reconnects_ok;

        per_bot.push(PerBotReport {
            name: b.name.clone(),
            peer_id: b.peer_id,
            current_zone: b.current_zone.clone(),
            connected_at_end: b.connected,
            is_churn_bot: b.is_churn_bot,
            disconnects: b.disconnects,
            churn_disconnects_planned: b.churn_disconnects_planned,
            churn_reconnects_ok: b.churn_reconnects_ok,
            disconnect_reasons: b.disconnect_reasons.clone(),
            transport_errors: b.transport_errors.clone(),
            dag_count: pdag.len(),
            dag_sha256: sha,
            zone_counts,
            max_zone_rev: b.max_zone_rev,
            lights_sent: b.next_light_seq,
            children_sent: b.children_sent,
            adjusts_sent: b.adjusts_sent,
            refines_sent: b.refines_sent,
            deletes_sent: b.deletes_sent,
            coins_sent: b.coins_sent,
            shop_reqs_sent: b.shop_reqs_sent,
            outfit_swaps_sent: b.outfit_swaps_sent,
            bounce_pads_sent: b.bounce_pads_sent,
            coin_balance: b.ledger.balance(),
            ledger_sha256: ledger_sha(&b.ledger),
            shop_sha256: shop_sha(&b.owned_decorations, &b.owned_clothing),
            cheer_sync_rx: b.cheer_sync_rx,
            own_commits_acked: b.own_commits_acked,
            pending_unacked: pend,
            total_commits_rx: b.total_commits_rx,
            poses_sent: b.poses_sent,
            anim_events_sent: b.anim_events_sent,
            remote_poses_rx: b.remote_poses_rx,
            snapshot_chunks_rx: b.snapshot_chunks_rx,
            zone_snapshots_completed: b.zone_snapshots_completed,
            last_snapshot_records: b.last_snapshot_records,
            rtt_ms: compute_stats(&b.commit_rtts_ms),
            keepalive_srtt_ms: compute_stats(&b.keepalive_srtt_ms),
        });
    }

    let steady = steady_bots(&bots);
    let mut per_zone = BTreeMap::new();
    for z in &all_zone_names {
        let mut counts = Vec::with_capacity(steady.len());
        let mut shas = Vec::with_capacity(steady.len());
        let mut first_guids_count = 0usize;
        for (i, b) in steady.iter().enumerate() {
            let (cnt, sha) = b
                .zones
                .get(z)
                .map(|d| (d.len(), dag_guids_and_sha(d).1))
                .unwrap_or_else(|| (0, sha256_lines(&[])));
            if i == 0 {
                first_guids_count = cnt;
            }
            counts.push(cnt);
            shas.push(sha);
        }
        let eq = !shas.is_empty() && shas.iter().all(|s| s == &shas[0]);
        per_zone.insert(
            z.clone(),
            ZoneConvReport {
                all_bots_equal: eq,
                bot_counts: counts,
                bot_sha256s: shas,
                guids_count: first_guids_count,
            },
        );
    }

    let first_steady = steady.first().copied().unwrap_or(&bots[0]);
    let first_bal = first_steady.ledger.balance();
    let first_lsha = ledger_sha(&first_steady.ledger);
    let first_ssha = shop_sha(&first_steady.owned_decorations, &first_steady.owned_clothing);
    let first_cheer = &first_steady.cheer_by_zone;
    let prog_conv = ProgressionConvReport {
        all_bots_coin_balance_equal: steady.iter().all(|b| b.ledger.balance() == first_bal),
        all_bots_ledger_sha_equal: steady.iter().all(|b| ledger_sha(&b.ledger) == first_lsha),
        all_bots_shop_equal: steady
            .iter()
            .all(|b| shop_sha(&b.owned_decorations, &b.owned_clothing) == first_ssha),
        all_bots_cheer_equal: steady.iter().all(|b| &b.cheer_by_zone == first_cheer),
        coin_balance: first_bal,
        coins_collected: first_steady.ledger.all_collected().len(),
        coins_spent: first_steady.ledger.spent_coins().len(),
        ledger_sha256: first_lsha,
        owned_decorations: first_steady.owned_decorations.iter().cloned().collect(),
        owned_clothing: first_steady.owned_clothing.iter().cloned().collect(),
        cheer_by_zone: first_cheer.clone(),
        total_purchases_committed: first_steady.purchases_committed,
        total_purchases_denied_owned: bots.iter().map(|b| b.purchases_denied_owned).sum(),
        total_purchases_denied_coins: bots.iter().map(|b| b.purchases_denied_coins).sum(),
        total_purchases_denied_invalid: bots.iter().map(|b| b.purchases_denied_invalid).sum(),
    };

    let steady_primary_shas: Vec<String> = steady
        .iter()
        .map(|b| dag_guids_and_sha(primary_dag(b, &primary_zone)).1)
        .collect();
    let steady_primary_counts: Vec<usize> = steady
        .iter()
        .map(|b| primary_dag(b, &primary_zone).len())
        .collect();

    for b in &mut bots {
        b.transport.shutdown();
    }
    let all_bots_equal = !steady_primary_shas.is_empty()
        && steady_primary_shas.iter().all(|s| s == &steady_primary_shas[0]);
    let all_zones_equal = per_zone.values().all(|z| z.all_bots_equal);
    let meets_expected_count = cfg.expected_total_lights == 0
        || steady_primary_counts
            .iter()
            .all(|&c| c >= cfg.expected_total_lights);
    let churn_ok = if cfg.churn_cycles > 0 && cfg.churn_bots > 0 {
        totals.churn_reconnects_ok == (cfg.churn_cycles * cfg.churn_bots) as u32
    } else {
        true
    };
    let prog_ok = prog_conv.all_bots_coin_balance_equal
        && prog_conv.all_bots_ledger_sha_equal
        && prog_conv.all_bots_shop_equal
        && prog_conv.all_bots_cheer_equal;
    let ok = bots_connected_initial == cfg.bots
        && bots_connected_end == cfg.bots
        && total_disconnects == 0
        && total_transport_errors == 0
        && totals.pending_unacked == 0
        && all_bots_equal
        && all_zones_equal
        && meets_expected_count
        && churn_ok
        && prog_ok;

    let report = StressReport {
        ok,
        host: cfg.host.to_string(),
        zone: primary_zone,
        bots_requested: cfg.bots,
        bots_connected_initial,
        bots_connected_end,
        total_disconnects,
        total_transport_errors,
        burst_elapsed_secs,
        settle_elapsed_secs,
        total_elapsed_secs: (t_start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
        totals,
        rtt_ms: compute_stats(&all_rtts),
        keepalive_srtt_ms: compute_stats(&all_ka),
        convergence: ConvergenceReport {
            all_bots_equal,
            all_zones_equal,
            bot_dag_counts,
            bot_dag_sha256s,
            expected_total_lights: cfg.expected_total_lights,
            meets_expected_count,
            guids: canonical_guids,
            per_zone,
            progression: prog_conv,
        },
        per_bot,
    };

    let json_text = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string());
    if let Some(ref out_path) = cfg.out_json {
        if let Some(parent) = out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(out_path, &json_text);
    }
    println!("{json_text}");
    if !ok {
        std::process::exit(1);
    }
}
