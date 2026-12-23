//! Decoration synchronization (`BP_DecorationManager_C`) across all 66 styles,
//! parent-child dependency ordering, cable/tinsel/garland/neon/prop/icicle syncing,
//! cross-player Undo protection, GVAS disk seeding, and zstd-compressed zone snapshots.

use core::ffi::c_void;
use core::mem::size_of;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

use lutt_gvas::{decode as decode_gvas, PropertyValue};
use lutt_protocol::dec_dag::{prune_undo_conflict, records_equivalent, ZoneDecDag};
use lutt_protocol::messages::{
    AdjustmentRawData, DecEditOp, DecorationRecord, NetMessage, UserAdjustmentType,
};
use lutt_protocol::{
    is_valid_decoration_class_path, is_valid_decoration_style_path, Guid, PeerId,
    CAMPAIGN_LOCATIONS, HOST_PEER_ID,
};
use lutt_ue5::{
    global_name_pool, invoke_process_event, is_in_mod_call, is_readable_range, read_bool_property,
    resolve_property_offset, static_find_object, static_load_object, with_mod_call_guard,
    EngineGlobals, FArrayProperty, FGuid, FLinearColor, FMemory, FName, FProperty, FQuat, FRotator,
    FString, FStructProperty, FTransform, FVector, FWeakObjectPtr, TArray, UClass, UFunction,
    UObject, UStruct, UeFString,
};
use serde::Serialize;

use crate::logger;
use crate::sync::save_isolation;
use crate::ui::registry::ue_ui;

/// All 66 verified `DS_*` decoration styles in Steam AppID 3419910 (v1.2.1 BuildID 27616768 / v1.2.0 BuildID 27239059)
/// (22 cables/string lights, 8 ornaments, 36 props, including the 3 `/Game/Meshes/Decorations/ValentinesLunar/` assets).
pub const ALL_DECORATION_STYLES: &[&str] = &[
    // Cables & String Lights (22)
    "/Game/Blueprints/DecorationData/Cables/DS_Cable_Garland.DS_Cable_Garland",
    "/Game/Blueprints/DecorationData/Cables/DS_Cable_Tinsel.DS_Cable_Tinsel",
    "/Game/Blueprints/DecorationData/Cables/DS_Cable_TinselGold.DS_Cable_TinselGold",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_BigBulb.DS_StringLight_BigBulb",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Blue.DS_StringLight_Blue",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_CoolWhite.DS_StringLight_CoolWhite",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Green.DS_StringLight_Green",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Heart.DS_StringLight_Heart",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Icicle.DS_StringLight_Icicle",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_LanternLarge.DS_StringLight_LanternLarge",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_LanternSmall.DS_StringLight_LanternSmall",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_ModernMulticolor.DS_StringLight_ModernMulticolor",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Orange.DS_StringLight_Orange",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Pink.DS_StringLight_Pink",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Purple.DS_StringLight_Purple",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Red.DS_StringLight_Red",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_RedGreen.DS_StringLight_RedGreen",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Stars.DS_StringLight_Stars",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WhiteFlicker.DS_StringLight_WhiteFlicker",
    // Ornaments (8, including ValentinesLunar LunarLantern)
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Blue.DS_Ornament_Blue",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Gold.DS_Ornament_Gold",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Green.DS_Ornament_Green",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Pink.DS_Ornament_Pink",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Red.DS_Ornament_Red",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Stripe.DS_Ornament_Stripe",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_White.DS_Ornament_White",
    "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern",
    // Props (36, including ValentinesLunar Lollipop_Heart & NeonHeart)
    "/Game/Blueprints/Decorations/Props/BigOrnament/DS_Prop_BigOrnament.DS_Prop_BigOrnament",
    "/Game/Blueprints/Decorations/Props/CandyCane/DS_Prop_CandyCane.DS_Prop_CandyCane",
    "/Game/Blueprints/Decorations/Props/CandyCaneLight/DS_Prop_CandyCaneLight.DS_Prop_CandyCaneLight",
    "/Game/Blueprints/Decorations/Props/Cookies/DS_Prop_Cookies.DS_Prop_Cookies",
    "/Game/Blueprints/Decorations/Props/Gingerbread/DS_Prop_Gingerbread.DS_Prop_Gingerbread",
    "/Game/Blueprints/Decorations/Props/GingerbreadHouse/DS_Prop_GingerbreadHouse.DS_Prop_GingerbreadHouse",
    "/Game/Blueprints/Decorations/Props/Gumdrop/DS_Prop_Gumdrop.DS_Prop_Gumdrop",
    "/Game/Blueprints/Decorations/Props/Hat/DS_Prop_Hat.DS_Prop_Hat",
    "/Game/Blueprints/Decorations/Props/HotChocolate/DS_Prop_HotChocolate.DS_Prop_HotChocolate",
    "/Game/Blueprints/Decorations/Props/Icicles/DS_Prop_Icicles.DS_Prop_Icicles",
    "/Game/Blueprints/Decorations/Props/Lantern/DS_Prop_Lantern.DS_Prop_Lantern",
    "/Game/Blueprints/Decorations/Props/Lollipop/DS_Prop_Lollipop_CandyCane.DS_Prop_Lollipop_CandyCane",
    "/Game/Blueprints/Decorations/Props/Lollipop/DS_Prop_Lollipop_Rainbow.DS_Prop_Lollipop_Rainbow",
    "/Game/Blueprints/Decorations/Props/Menorah/DS_Prop_Menorah.DS_Prop_Menorah",
    "/Game/Blueprints/Decorations/Props/Mistletoe/DS_Prop_Mistletoe.DS_Prop_Mistletoe",
    "/Game/Blueprints/Decorations/Props/Nutcracker/DS_Prop_Nutcracker.DS_Prop_Nutcracker",
    "/Game/Blueprints/Decorations/Props/OrnamentLight/DS_Prop_OrnamentLight.DS_Prop_OrnamentLight",
    "/Game/Blueprints/Decorations/Props/Plush/DS_Prop_Plush.DS_Prop_Plush",
    "/Game/Blueprints/Decorations/Props/Poinsettia/DS_Prop_Poinsettia.DS_Prop_Poinsettia",
    "/Game/Blueprints/Decorations/Props/PoinsettiaSmall/DS_Prop_PoinsettiaSmall.DS_Prop_PoinsettiaSmall",
    "/Game/Blueprints/Decorations/Props/Present/DS_Prop_Present01.DS_Prop_Present01",
    "/Game/Blueprints/Decorations/Props/PresentSack/DS_Prop_PresentSack.DS_Prop_PresentSack",
    "/Game/Blueprints/Decorations/Props/Ribbon/DS_Prop_Ribbon.DS_Prop_Ribbon",
    "/Game/Blueprints/Decorations/Props/Snowflake/DS_Prop_Snowflake.DS_Prop_Snowflake",
    "/Game/Blueprints/Decorations/Props/Snowglobe/DS_Prop_Snowglobe01.DS_Prop_Snowglobe01",
    "/Game/Blueprints/Decorations/Props/Snowman/DS_Prop_Snowman.DS_Prop_Snowman",
    "/Game/Blueprints/Decorations/Props/Star/DS_Prop_Star.DS_Prop_Star",
    "/Game/Blueprints/Decorations/Props/StarLight/DS_Prop_Starlight.DS_Prop_Starlight",
    "/Game/Blueprints/Decorations/Props/Stocking/DS_Prop_Stocking.DS_Prop_Stocking",
    "/Game/Blueprints/Decorations/Props/Train/DS_Prop_Train.DS_Prop_Train",
    "/Game/Blueprints/Decorations/Props/TreeLight/DS_Prop_TreeLight.DS_Prop_TreeLight",
    "/Game/Blueprints/Decorations/Props/TreeLight02/DS_Prop_TreeLight02.DS_Prop_TreeLight02",
    "/Game/Blueprints/Decorations/Props/Wreath01/DS_Prop_Wreath01.DS_Prop_Wreath01",
    "/Game/Blueprints/Decorations/Props/Wreath02/DS_Prop_Wreath02.DS_Prop_Wreath02",
    "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_Lollipop_Heart.DS_Prop_Lollipop_Heart",
    "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
];

/// Verified 5 random icicle static meshes used by `DS_Prop_Icicles`.
pub const ICICLE_VARIANT_MESHES: [&str; 5] = [
    "/Game/Blueprints/Decorations/Props/Icicles/Icicle1Fix.Icicle1Fix",
    "/Game/Blueprints/Decorations/Props/Icicles/Icicle2Fix.Icicle2Fix",
    "/Game/Blueprints/Decorations/Props/Icicles/Icicle3Fix.Icicle3Fix",
    "/Game/ChristmasTown/Meshes/SM_Icicles01.SM_Icicles01",
    "/Game/ChristmasTown/Meshes/SM_Icicles03.SM_Icicles03",
];

/// Verified Neon tube cable material for `DS_StringLight_Neon`.
pub const NEON_CABLE_MATERIAL_PATH: &str = "/Game/Meshes/Decorations/M_Cable_Neon01.M_Cable_Neon01";

const ECHO_SUPPRESSION_SECS: f32 = 2.0;
const RECENTLY_DELETED_TTL_SECS: f32 = 5.0;
const APPLY_ADJUSTMENT_DELAY_SECS: f32 = 0.20;
const CURVE_REFINE_FIRST_SECS: f32 = 0.40;
const CURVE_REFINE_SECOND_SECS: f32 = 1.20;
const CURVE_REFINE_THIRD_SECS: f32 = 2.00;
const CABLE_SWING_SETTLE_SECS: f32 = 1.10;
const PROP_FINALIZE_TIMEOUT_SECS: f32 = 6.0;
const PROP_IMPACT_FALLBACK_SECS: f32 = 2.5;
const PROP_WIGGLE_FALLBACK_SECS: f32 = 3.5;
const PROP_TRANSFORM_STABLE_SECS: f32 = 0.20;
const PROP_STABLE_LOC_TOL_CM: f64 = 0.5;
const PROP_STABLE_ROT_MIN_DOT: f64 = 0.9999;
const PROP_STABLE_SCALE_TOL: f64 = 0.005;
const LOCAL_ACTOR_READ_RETRY_DELAY_SECS: f32 = 0.25;
const LOCAL_ACTOR_READ_TIMEOUT_SECS: f32 = 10.0;
const CABLE_MIN_SPAN_CM: f64 = 1.0;
const CABLE_DRAG_PAWN_PROXIMITY_CM: f64 = 65.0;
const CABLE_ENDPOINT_TOL_CM: f64 = 2.0;
const CABLE_ENDPOINT_DELTA_TOL_CM: f64 = 15.0;
const CABLE_ENDPOINT_SHIFT_UPSERT_CM: f64 = 5.0;
const CABLE_STABILITY_ENDPOINT_TOL_CM: f64 = 5.0;
const CABLE_LIVE_PARTICLE_SYNC_GRACE_SECS: f32 = 2.5;
const CABLE_HELD_PREVIEW_END_GRACE_SECS: f32 = 1.5;
const CABLE_INTERIOR_DRIFT_TOL_CM: f32 = 3.0;
const SNAPSHOT_CHUNK_BYTES: usize = 48 * 1024;
const MAX_SNAPSHOT_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const MAX_INCOMING_SNAPSHOTS: usize = 8;
const MAX_INCOMING_SNAPSHOT_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const SNAPSHOT_TRANSFER_TTL_SECS: f32 = 30.0;
const MAX_DECORATION_COORD_CM: f64 = 1.0e7;
const MAX_UNDO_STACK_ENTRIES: usize = 64;
const ZSTD_SNAPSHOT_LEVEL: i32 = 3;

/// Legacy two-beat curve duration constant retained for pure-curve utilities.
pub const THROW_FLIGHT_DURATION_SECS: f32 = 0.45;
/// Maximum distance (cm) from a throwing peer's hand origin to target anchors to animate throw flight.
pub const THROW_FLIGHT_MAX_DIST_CM: f32 = 3500.0;
/// Hard cap on concurrent awake remote Verlet cables (held tethers + flying/settling throws).
pub const MAX_LIVE_REMOTE_CABLES: usize = 12;
/// Upper bound on concurrent active throw-flight animations (oldest evicted & snapped to settled curve).
pub const MAX_ACTIVE_THROW_FLIGHTS: usize = MAX_LIVE_REMOTE_CABLES;
/// Upper bound on concurrent active remote prop/ornament parabolic throw-flight animations.
pub const MAX_ACTIVE_PROP_FLIGHTS: usize = 16;
const THROW_FLIGHT_PHASE1_SPLIT: f32 = 0.52;
const THROW_FLIGHT_MIN_UE_PUSH_INTERVAL_SECS: f64 = 0.004;

/// Vanilla LUTT ballistic throw trajectory constants (`SuggestProjectileVelocity_CustomArc` at 2x speed under 4.1g).
pub const VANILLA_THROW_ARC_PARAM: f32 = 0.85;
pub const VANILLA_BASE_GRAVITY_CM_S2: f32 = 980.0;
pub const VANILLA_FAKE_GRAVITY_MULT: f32 = 4.1;
pub const VANILLA_THROW_GRAVITY_CM_S2: f32 =
    VANILLA_BASE_GRAVITY_CM_S2 * VANILLA_FAKE_GRAVITY_MULT;
pub const THROW1_FLIGHT_MIN_SECS: f32 = 0.24;
pub const THROW1_FLIGHT_MAX_SECS: f32 = 0.38;
pub const THROW2_FLIGHT_MIN_SECS: f32 = 0.28;
pub const THROW2_FLIGHT_MAX_SECS: f32 = 0.42;
pub const POST_LANDING_SWING_MIN_SECS: f32 = 0.75;
pub const POST_LANDING_SWING_MAX_SECS: f32 = 1.30;
pub const SWING_SETTLE_SAMPLE_INTERVAL_SECS: f64 = 0.05;
pub const SWING_SETTLE_DISP_THRESHOLD_CM: f32 = 1.5;
pub const CONVERGE_BLEND_DURATION_SECS: f32 = 0.25;
pub const CABLE_TELEPORT_RESET_DIST_CM: f32 = 250.0;
pub const COSMETIC_TETHER_NUM_SEGMENTS: i32 = 18;
pub const REMOTE_LIVE_CABLE_MIN_SEGMENTS: i32 = 12;
pub const REMOTE_LIVE_CABLE_MAX_SEGMENTS: i32 = 20;
pub const REMOTE_CABLE_SUBSTEP_TIME_SECS: f32 = 0.01;
pub const REMOTE_CABLE_SOLVER_ITERATIONS: i32 = 2;
/// Live-verified vanilla `UCableComponent` collision friction & gravity scale for held tethers.
pub const HELD_TETHER_COLLISION_FRICTION: f32 = 0.2;
pub const HELD_TETHER_GRAVITY_SCALE: f32 = 1.0;

/// Pure Verlet physics configuration applied to live remote `UCableComponent` instances.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RemoteCableVerletConfig {
    pub enable_collision: bool,
    pub collision_friction: f32,
    pub gravity_scale: f32,
    pub substep_time: f32,
    pub solver_iterations: i32,
}

/// Returns the live Verlet physics configuration for a remote cable.
/// Enables Chaos particle world collision (`bEnableCollision=true`, `CollisionFriction=0.2`,
/// matching live vanilla) ONLY on cosmetic held tethers once settled in `HeldLive` so they drape
/// cleanly over ramps, railings, and walls without clipping underground, while keeping fast
/// ballistic flights (`Throw1Flight` / `Throw2Flight`) and `PostLandingSwing` snag-free.
pub const fn remote_cable_verlet_config(
    is_cosmetic: bool,
    enable_held_collision: bool,
) -> RemoteCableVerletConfig {
    RemoteCableVerletConfig {
        enable_collision: is_cosmetic && enable_held_collision,
        collision_friction: HELD_TETHER_COLLISION_FRICTION,
        gravity_scale: HELD_TETHER_GRAVITY_SCALE,
        substep_time: REMOTE_CABLE_SUBSTEP_TIME_SECS,
        solver_iterations: REMOTE_CABLE_SOLVER_ITERATIONS,
    }
}

/// Default cable style path fallback when a live held tether's style cannot be resolved.
pub const DEFAULT_HELD_TETHER_STYLE_PATH: &str =
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
/// Default packed warm-white `0x00RRGGBB` 6-bulb palette fallback for live held tethers.
pub const DEFAULT_HELD_TETHER_PALETTE: [u32; 6] = [0x00FF_E6B3; 6];
const BP_DECORATION_CABLE_CLASS_PATH: &str =
    "/Game/Blueprints/Cables/BP_Decoration_Cable.BP_Decoration_Cable_C";
const PATH_BP_LIB_CPP_CDO: &str =
    "/Script/LightUpTheTown.Default__BlueprintFunctionLibrary_CPP";
const PATH_ISM_COMPONENT_CLASS: &str = "/Script/Engine.InstancedStaticMeshComponent";
const LOCAL_HELD_TETHER_MIN_SPAN_CM: f32 = 50.0;
const LOCAL_HELD_TETHER_MAX_HAND_DIST_CM: f32 = 260.0;
const DEFAULT_COSMETIC_BULB_LIGHT_INTENSITY: f32 = 25.0;
const LOCAL_HELD_TETHER_EMIT_INTERVAL_SECS: f64 = 0.10;
const LOCAL_HELD_TETHER_ANCHOR_SHIFT_CM: f32 = 10.0;
const LOCAL_HELD_TETHER_SCAN_INTERVAL_SECS: f64 = 0.05;
const LOCAL_HELD_TETHER_FINALIZE_GRACE_SECS: f64 = 0.85;
const REMOTE_HELD_TETHER_STALE_SECS: f64 = 1.5;
const RECENTLY_CLEARED_TETHER_TTL_SECS: f64 = 2.0;
const REMOTE_HELD_TETHER_SPAN_REBUILD_COOLDOWN_SECS: f64 = 0.50;
const REMOTE_TETHER_ANCHOR_RELAUNCH_CM: f32 = 40.0;
const REMOTE_TETHER_SPAN_REBUILD_DELTA_CM: f32 = 120.0;
const REMOTE_TETHER_SPAN_REBUILD_GROW_RATIO: f32 = 1.35;
const REMOTE_TETHER_SPAN_REBUILD_SHRINK_RATIO: f32 = 0.65;
const REMOTE_TETHER_PHASE2_HANDOFF_RADIUS_CM: f64 = 200.0;

/// Scenario 7 guardrail: maximum live UE5 `CreateDecorationFromSaveInfo` calls per game tick
/// when draining remote decoration bursts or `ZoneSnapshot` catch-ups.
pub const MAX_REMOTE_UE_SPAWNS_PER_TICK: usize = 3;
/// Maximum total queued live UE5 decoration replay ops (spawns, destroys, refines, adjusts) per tick.
pub const MAX_REMOTE_UE_OPS_PER_TICK: usize = 12;
/// Wall-clock time ceiling (ms) per tick for paced live UE5 decoration replay (after the first op).
pub const MAX_REMOTE_UE_REPLAY_BUDGET_MS: f64 = 2.5;
/// Maximum delayed post-spawn UE5 adjustment / curve-refine / swing-settle passes per tick.
pub const MAX_POST_SPAWN_UE_PASSES_PER_TICK: usize = 8;

const DECORATION_ACTOR_CLASSES: &[&str] = &[
    "BP_Decoration_Cable_C",
    "BP_Decoration_Cable_Light_CoolWhite_C",
    "BP_Decoration_Cable_Light_WarmWhite_C",
    "BP_Decoration_Prop_C",
    "BP_Dec_Ornament_BASE_C",
    "BP_Dec_Ornament_LunarLantern_C",
    "BP_Dec_Ornament_BigRed_C",
    "BP_Dec_Ornament_BigBlue_C",
];

#[derive(Debug, Clone, Serialize)]
pub struct DecorationRecordSummary {
    pub guid: String,
    pub class_path: String,
    pub style_path: String,
    pub parent_guid: Option<String>,
    pub adjustments_count: usize,
    pub particles_count: usize,
    pub icicle_variant: Option<u8>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DecorationSyncSnapshot {
    pub in_session: bool,
    pub is_host: bool,
    pub local_peer_id: PeerId,
    pub local_zone: String,
    pub active_zone_rev: u64,
    pub active_zone_count: usize,
    pub cached_zones: usize,
    pub total_cached_decorations: usize,
    pub pending_adjustments: usize,
    pub pending_curve_refines: usize,
    pub pending_prop_finalizes: usize,
    pub pending_ue_spawns: usize,
    pub pending_ue_ops: usize,
    pub ue_spawns_paced_total: u64,
    pub actor_scans_total: u64,
    pub active_throw_flights: usize,
    pub throw_flights_started: u64,
    pub throw_flights_completed: u64,
    pub active_remote_held_tethers: usize,
    pub local_held_tether_active: bool,
    pub remote_tether_phase2_handoffs: u64,
    pub active_snapshot_transfers: usize,
    pub held_guid: Option<String>,
    pub local_undo_stack_len: usize,
    pub undo_guard_prunes: u64,
    pub undo_guard_clears: u64,
    pub commits_applied: u64,
    pub commits_rejected: u64,
    pub echo_suppressed: u64,
    pub zero_twins_deduped: u64,
    pub neon_fixes_applied: u64,
    pub icicle_variants_applied: u64,
    pub snapshots_sent: u64,
    pub snapshots_applied: u64,
    pub disk_zones_seeded: u64,
    pub verified_style_count: usize,
    pub records: Vec<DecorationRecordSummary>,
}

// ---------------------------------------------------------------------------
// Pure Helpers: GUID conversion, cable curves, zero-twin dedup, GVAS seeding
// ---------------------------------------------------------------------------

#[inline]
pub fn fguid_to_guid(f: FGuid) -> Guid {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&f.a.to_le_bytes());
    b[4..8].copy_from_slice(&f.b.to_le_bytes());
    b[8..12].copy_from_slice(&f.c.to_le_bytes());
    b[12..16].copy_from_slice(&f.d.to_le_bytes());
    Guid::new(b)
}

#[inline]
pub fn guid_to_fguid(g: Guid) -> FGuid {
    let b = g.0;
    FGuid {
        a: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        b: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        c: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        d: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
    }
}

#[inline]
pub fn is_cable_record(rec: &DecorationRecord) -> bool {
    rec.class_path.contains("BP_Decoration_Cable")
        || rec.style_path.contains("DS_Cable_")
        || rec.style_path.contains("DS_StringLight_")
}

#[inline]
pub fn is_prop_record(rec: &DecorationRecord) -> bool {
    rec.class_path.contains("BP_Decoration_Prop") || rec.style_path.contains("DS_Prop_")
}

#[inline]
pub fn is_ornament_record(rec: &DecorationRecord) -> bool {
    rec.class_path.contains("BP_Dec_Ornament") || rec.style_path.contains("DS_Ornament_")
}

/// Returns the expected Blueprint actor class leaf when `class_path` targets one of the
/// randomized `DS_Prop_BigOrnament` subclasses (`BigBlue` or `BigRed`).
#[inline]
pub fn expected_big_ornament_class_name(class_path: &str) -> Option<&'static str> {
    if class_path.contains("BP_Dec_Ornament_BigBlue_C") {
        Some("BP_Dec_Ornament_BigBlue_C")
    } else if class_path.contains("BP_Dec_Ornament_BigRed_C") {
        Some("BP_Dec_Ornament_BigRed_C")
    } else {
        None
    }
}

#[inline]
pub fn is_prop_or_ornament_record(rec: &DecorationRecord) -> bool {
    is_prop_record(rec) || is_ornament_record(rec)
}

/// Returns `true` when `mesh_path_or_name` refers to the invisible ornament anchor sphere
/// (`OrnamentAttachSphere`) mounted on `DecStaticMesh` for `BP_Dec_Ornament_*` actors.
#[inline]
pub fn is_ornament_attach_sphere_mesh(mesh_path_or_name: &str) -> bool {
    mesh_path_or_name
        .to_ascii_lowercase()
        .contains("ornamentattachsphere")
}

/// Chooses the settled transform scale for a finalized prop or ornament.
///
/// Ornaments (`BP_Dec_Ornament_*` / `DS_Ornament_*`) mount a `[0.4]` `OrnamentAttachSphere`
/// as their `RootComponent` (`DecStaticMesh`) while scaling the visible `OrnamentMesh` child
/// relative to it (`0.4 * 5.0 = 2.0`). `CreateDecorationFromSaveInfo` multiplies `StartTransform`
/// scale onto the class default root scale, so passing `[0.4]` double-scales `OrnamentMesh` to
/// `0.8` instead of `2.0`. Always emit `[1.0, 1.0, 1.0]` for ornaments to preserve exact `2.0 == 2.0`.
#[inline]
pub fn choose_settled_prop_scale(
    rec: &DecorationRecord,
    actor_scl: [f64; 3],
    dec_mesh_scl: Option<[f64; 3]>,
) -> [f64; 3] {
    if is_ornament_record(rec) {
        [1.0, 1.0, 1.0]
    } else {
        dec_mesh_scl.unwrap_or(actor_scl)
    }
}

/// Returns `true` only when `scale` represents an explicit non-default prop mesh scale.
///
/// `[0.0, 0.0, 0.0]` and the unit sentinel `[1.0, 1.0, 1.0]` skip `SetWorldScale3D` so UE5's
/// native Blueprint default `DecStaticMesh` scale (e.g. CandyCaneLight, Lollipops,
/// GingerbreadHouse, Gumdrop) stays identical across direct spawns and `ZoneSnapshot` replay.
#[inline]
pub fn should_apply_prop_mesh_scale(scale: [f32; 3]) -> bool {
    if !scale.iter().all(|v| v.is_finite() && *v > 0.001 && *v <= 100.0) {
        return false;
    }
    let is_unit_sentinel = (scale[0] - 1.0).abs() <= 1e-3
        && (scale[1] - 1.0).abs() <= 1e-3
        && (scale[2] - 1.0).abs() <= 1e-3;
    !is_unit_sentinel
}

#[inline]
pub fn is_neon_style(style_path: &str) -> bool {
    style_path.contains("DS_StringLight_Neon")
}

/// Returns `true` when a Neon cable/tether component still needs `NEON_CABLE_MATERIAL_PATH`
/// (`M_Cable_Neon01`) applied onto slot 0 (missing material or non-neon default such as `M_CableBase`).
pub fn should_apply_neon_cable_material(
    style_path: &str,
    current_mat_path: Option<&str>,
) -> bool {
    if !is_neon_style(style_path) {
        return false;
    }
    current_mat_path.is_none_or(|p| !p.contains("M_Cable_Neon01"))
}

#[inline]
pub fn is_icicle_style(style_path: &str) -> bool {
    style_path.contains("DS_Prop_Icicles")
}

/// Live UE5 impact/physics probe for a thrown `BP_Decoration_Prop_C` (or `BP_Dec_Ornament_*`) actor.
///
/// Vanilla `BP_Decoration_Prop_C` sets `AttachmentFinalized = true` on `PlayerClickReleased()`
/// while the prop is still flying mid-air (`IsSimulatingPhysics() == true`, `CanSleep1 == false`,
/// `PlaceLocation == (0,0,0)`, tumbling rotation, mid-throw scale `0.20..0.50`). Once the prop
/// actually impacts the wall/ground (`AttachDecToWorldHit`), physics stops, `CanSleep1` flips
/// `true`, `PlaceLocation` becomes non-zero, and the mesh finishes its wiggle/scale-in animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropLiveSettleProbe {
    pub attachment_finalized: bool,
    pub attached_to_local_pawn: bool,
    pub is_prop_class: bool,
    pub simulating_physics: bool,
    pub can_sleep: Option<bool>,
    pub place_location_set: bool,
}

/// Returns `true` only once a thrown prop has detached from hand, stopped flying under physics,
/// and landed on a surface (for `BP_Decoration_Prop_C`: `CanSleep1 == true` or non-zero
/// `PlaceLocation`, with a bounded fallback after `PROP_IMPACT_FALLBACK_SECS`).
#[inline]
pub fn is_prop_actor_landed(probe: PropLiveSettleProbe, elapsed_secs: f32) -> bool {
    if !probe.attachment_finalized || probe.attached_to_local_pawn || probe.simulating_physics {
        return false;
    }
    if probe.is_prop_class && elapsed_secs < PROP_IMPACT_FALLBACK_SECS {
        return probe.can_sleep == Some(true) || probe.place_location_set;
    }
    true
}

/// Absolute dot product of two quaternions (invariant to `q` vs `-q` sign flips).
#[inline]
pub fn quat_abs_dot(a: [f64; 4], b: [f64; 4]) -> f64 {
    (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs()
}

/// Returns `true` when two prop transforms agree within resting stability tolerances.
#[inline]
pub fn prop_transforms_close(
    a_loc: [f64; 3],
    a_rot: [f64; 4],
    a_scl: [f64; 3],
    b_loc: [f64; 3],
    b_rot: [f64; 4],
    b_scl: [f64; 3],
    check_rot: bool,
) -> bool {
    let loc_ok = dist3(a_loc, b_loc) <= PROP_STABLE_LOC_TOL_CM;
    let scl_ok = (0..3).all(|i| (a_scl[i] - b_scl[i]).abs() <= PROP_STABLE_SCALE_TOL);
    let rot_ok = !check_rot || quat_abs_dot(a_rot, b_rot) >= PROP_STABLE_ROT_MIN_DOT;
    loc_ok && scl_ok && rot_ok
}

/// Advances transform stability tracking for a landed prop and returns `true` once location,
/// rotation, and scale have remained settled for `PROP_TRANSFORM_STABLE_SECS` (so post-impact
/// `WiggleAnim01` and scale-in animations have finished before broadcasting to peers).
pub fn advance_prop_transform_stability(
    prev_transform: &mut Option<([f64; 3], [f64; 4], [f64; 3])>,
    stable_secs: &mut f32,
    loc: [f64; 3],
    rot: [f64; 4],
    scl: [f64; 3],
    dt: f32,
    elapsed_secs: f32,
) -> bool {
    if is_origin(loc) || !is_finite_vec3_f64(loc) {
        *prev_transform = None;
        *stable_secs = 0.0;
        return false;
    }
    match *prev_transform {
        None => {
            *prev_transform = Some((loc, rot, scl));
            *stable_secs = 0.0;
            false
        }
        Some((ploc, prot, pscl)) => {
            let check_rot = elapsed_secs < PROP_WIGGLE_FALLBACK_SECS;
            if prop_transforms_close(ploc, prot, pscl, loc, rot, scl, check_rot) {
                *stable_secs += dt.max(0.0);
                *stable_secs >= PROP_TRANSFORM_STABLE_SECS
            } else {
                *prev_transform = Some((loc, rot, scl));
                *stable_secs = 0.0;
                false
            }
        }
    }
}

/// Formats ISM custom-data / apply log fields so 0-ISM styles (e.g. `DS_StringLight_Neon`)
/// log `"na"` instead of a misleading `*_ok=false` token.
#[inline]
pub fn format_cosmetic_ism_log_status(ism_count: usize, ok: bool) -> &'static str {
    if ism_count == 0 {
        "na"
    } else if ok {
        "true"
    } else {
        "false"
    }
}

/// Evaluates whether a queued `PendingPropFinalize` record is ready to commit after live actor
/// re-sampling. Returns `None` while unfinalized, still attached to the local pawn, or still at
/// origin `(0,0,0)`; otherwise returns the updated settled `DecorationRecord` with any queued
/// `adjustments` preserved.
pub fn evaluate_pending_prop_finalize(
    base: &DecorationRecord,
    fresh_sampled: Option<DecorationRecord>,
    attachment_finalized: bool,
    attached_to_local_pawn: bool,
) -> Option<DecorationRecord> {
    if !attachment_finalized || attached_to_local_pawn {
        return None;
    }
    if let Some(mut fresh) = fresh_sampled {
        if !is_origin(fresh.start_translation) && is_finite_vec3_f64(fresh.start_translation) {
            if fresh.adjustments.is_empty() && !base.adjustments.is_empty() {
                fresh.adjustments = base.adjustments.clone();
            }
            if fresh.icicle_variant.is_none() && base.icicle_variant.is_some() {
                fresh.icicle_variant = base.icicle_variant;
            }
            return Some(fresh);
        }
    }
    if !is_origin(base.start_translation) && is_finite_vec3_f64(base.start_translation) {
        return Some(base.clone());
    }
    None
}

/// Returns `true` when `CurrentHeldDecoration` points to an already-finalized, detached world
/// decoration (so `local_held_guid` never stays stuck after a manual prop throw lands).
#[inline]
pub fn should_clear_stuck_held_guid(
    actor_finalized: Option<bool>,
    attached_to_local_pawn: bool,
) -> bool {
    actor_finalized == Some(true) && !attached_to_local_pawn
}

/// Converts UE5 `FRotator` (degrees: pitch Y, yaw Z, roll X) into UE5's `FQuat` (`[x, y, z, w]`).
#[inline]
pub fn ue_rotator_to_quat_f64(pitch_deg: f64, yaw_deg: f64, roll_deg: f64) -> [f64; 4] {
    let half = core::f64::consts::PI / 360.0;
    let (sp, cp) = (pitch_deg * half).sin_cos();
    let (sy, cy) = (yaw_deg * half).sin_cos();
    let (sr, cr) = (roll_deg * half).sin_cos();
    [
        cr * sp * sy - sr * cp * cy,
        -cr * sp * cy - sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
        cr * cp * cy + sr * sp * sy,
    ]
}

#[inline]
fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[inline]
fn is_origin(p: [f64; 3]) -> bool {
    p[0].abs() < 0.01 && p[1].abs() < 0.01 && p[2].abs() < 0.01
}

/// Validates that cable endpoints match `start` and `end` (in either forward `start -> end`
/// or reversed `end -> start` order) within `tol_cm` (default `2.0 cm`).
pub fn endpoints_within_tolerance(
    pts: &[[f64; 3]],
    start: [f64; 3],
    end: [f64; 3],
    tol_cm: f64,
) -> bool {
    if pts.len() < 2 || !tol_cm.is_finite() || tol_cm < 0.0 {
        return false;
    }
    let first = pts[0];
    let last = *pts.last().unwrap();
    let forward = dist3(first, start) <= tol_cm && dist3(last, end) <= tol_cm;
    let reversed = dist3(first, end) <= tol_cm && dist3(last, start) <= tol_cm;
    forward || reversed
}

/// Smoothly distributes small endpoint deltas (`start - pts[0]` and `end - pts[last]`)
/// linearly across all interior points `(1 - t) * d0 + t * d1` while snapping exact endpoints.
fn distribute_endpoint_deltas(pts: &mut [[f64; 3]], start: [f64; 3], end: [f64; 3]) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    let last_idx = n - 1;
    let d0 = [
        start[0] - pts[0][0],
        start[1] - pts[0][1],
        start[2] - pts[0][2],
    ];
    let d1 = [
        end[0] - pts[last_idx][0],
        end[1] - pts[last_idx][1],
        end[2] - pts[last_idx][2],
    ];
    let denom = last_idx as f64;
    for (i, pt) in pts.iter_mut().enumerate() {
        let t = (i as f64) / denom;
        let one_minus_t = 1.0 - t;
        pt[0] += one_minus_t * d0[0] + t * d1[0];
        pt[1] += one_minus_t * d0[1] + t * d1[1];
        pt[2] += one_minus_t * d0[2] + t * d1[2];
    }
    pts[0] = start;
    pts[last_idx] = end;
}

/// Synthesizes a smooth catenary-like fallback curve anchored strictly at `start` and `end`.
pub fn synthesize_catenary_fallback(
    start: [f64; 3],
    end: [f64; 3],
    length_cm: f64,
    num_points: usize,
) -> Vec<[f64; 3]> {
    let count = num_points.max(2);
    let chord = dist3(start, end);
    let slack_sag = if length_cm > chord + 0.5 {
        ((length_cm * length_cm - chord * chord).max(0.0)).sqrt() * 0.35
    } else {
        (chord * 0.08).min(12.0)
    };
    let sag = if slack_sag.is_finite() {
        slack_sag.clamp(0.0, 250.0)
    } else {
        0.0
    };

    let mut out = Vec::with_capacity(count);
    let denom = (count - 1) as f64;
    for i in 0..count {
        let t = (i as f64) / denom;
        let x = start[0] + (end[0] - start[0]) * t;
        let y = start[1] + (end[1] - start[1]) * t;
        let z_lin = start[2] + (end[2] - start[2]) * t;
        let droop = 4.0 * t * (1.0 - t) * sag;
        out.push([x, y, z_lin - droop]);
    }
    out[0] = start;
    *out.last_mut().unwrap() = end;
    out
}

/// Resamples a polyline to exactly `target_count` points via arc-length interpolation,
/// preserving exact start and end coordinates (`match_particle_count`).
pub fn resample_polyline(pts: &[[f64; 3]], target_count: usize) -> Vec<[f64; 3]> {
    if pts.is_empty() || target_count == 0 {
        return Vec::new();
    }
    if target_count == 1 {
        return vec![pts[0]];
    }
    if pts.len() == 1 {
        return vec![pts[0]; target_count];
    }
    if pts.len() == target_count {
        return pts.to_vec();
    }

    let mut cum = Vec::with_capacity(pts.len());
    cum.push(0.0_f64);
    for w in pts.windows(2) {
        cum.push(cum.last().copied().unwrap_or(0.0) + dist3(w[0], w[1]));
    }
    let total = *cum.last().unwrap_or(&0.0);
    if total <= 1e-6 {
        let mut out = vec![pts[0]; target_count];
        *out.last_mut().unwrap() = *pts.last().unwrap();
        return out;
    }

    let mut out = Vec::with_capacity(target_count);
    out.push(pts[0]);
    let denom = (target_count - 1) as f64;
    let mut seg = 0usize;
    for i in 1..(target_count - 1) {
        let target_d = total * (i as f64) / denom;
        while seg + 1 < cum.len() - 1 && cum[seg + 1] < target_d {
            seg += 1;
        }
        let seg_len = (cum[seg + 1] - cum[seg]).max(1e-9);
        let raw_alpha = (target_d - cum[seg]) / seg_len;
        let alpha = if raw_alpha.is_finite() {
            raw_alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let a = pts[seg];
        let b = pts[seg + 1];
        out.push([
            a[0] + (b[0] - a[0]) * alpha,
            a[1] + (b[1] - a[1]) * alpha,
            a[2] + (b[2] - a[2]) * alpha,
        ]);
    }
    out.push(*pts.last().unwrap());
    out
}

/// Ensures a cable record has endpoint-valid `start -> end` particle positions:
/// - Accepts forward (`start -> end`) or reversed (`end -> start`) particle order within
///   `CABLE_ENDPOINT_DELTA_TOL_CM` (15.0 cm), reversing the polyline when needed.
/// - Smoothly distributes small endpoint deltas linearly across interior points so exact bends survive.
/// - Synthesizes a catenary fallback only when particles are missing, non-finite, or far off endpoints.
pub fn ensure_valid_cable_curve(rec: &DecorationRecord, target_points: usize) -> Vec<[f64; 3]> {
    let pts = &rec.particle_positions;
    if pts.len() >= 2 && pts.iter().all(|p| is_finite_vec3_f64(*p)) {
        let first = pts[0];
        let last = *pts.last().unwrap();
        let fwd_err = dist3(first, rec.start_translation).max(dist3(last, rec.end_location));
        let rev_err = dist3(first, rec.end_location).max(dist3(last, rec.start_translation));
        let recovered = if fwd_err <= CABLE_ENDPOINT_DELTA_TOL_CM && fwd_err <= rev_err {
            Some(pts.clone())
        } else if rev_err <= CABLE_ENDPOINT_DELTA_TOL_CM {
            Some(pts.iter().copied().rev().collect::<Vec<_>>())
        } else {
            None
        };
        if let Some(mut curve) = recovered {
            distribute_endpoint_deltas(&mut curve, rec.start_translation, rec.end_location);
            return if target_points >= 2 && target_points != curve.len() {
                resample_polyline(&curve, target_points)
            } else {
                curve
            };
        }
    }
    let count = if target_points >= 2 {
        target_points
    } else {
        rec.particle_positions.len().clamp(8, 32)
    };
    synthesize_catenary_fallback(rec.start_translation, rec.end_location, rec.length, count)
}

/// Resamples `pts` to match the live `UCableComponent::Particles.Num()` (`live_count`) so
/// `SetCableParticleLocations` always hits the fast in-place update branch and never resizes
/// `Cable->Particles` / `NumSegments` while `FCableSceneProxy` holds fixed-size vertex buffers.
pub fn align_cable_particles_to_live_count(
    pts: &[[f64; 3]],
    live_count: usize,
) -> Option<Vec<[f64; 3]>> {
    if live_count < 2
        || live_count > 512
        || pts.len() < 2
        || !pts.iter().all(|p| is_finite_vec3_f64(*p))
    {
        return None;
    }
    if pts.len() == live_count {
        Some(pts.to_vec())
    } else {
        Some(resample_polyline(pts, live_count))
    }
}

/// Computes the maximum point-by-point Euclidean drift (cm) between `live_pts` and `target_pts`
/// across all points (including interior mid-span), resampling `live_pts` to `target_pts.len()`
/// when point counts differ.
pub fn max_polyline_point_drift_cm(live_pts: &[[f32; 3]], target_pts: &[[f32; 3]]) -> f32 {
    if target_pts.is_empty() {
        return 0.0;
    }
    if live_pts.is_empty() {
        return f32::INFINITY;
    }
    let live_f64: Vec<[f64; 3]> = live_pts
        .iter()
        .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
        .collect();
    let target_f64: Vec<[f64; 3]> = target_pts
        .iter()
        .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
        .collect();
    if !live_f64.iter().all(|p| is_finite_vec3_f64(*p)) {
        return f32::INFINITY;
    }
    if !target_f64.iter().all(|p| is_finite_vec3_f64(*p)) {
        return 0.0;
    }
    let aligned = if live_f64.len() == target_f64.len() {
        live_f64
    } else {
        resample_polyline(&live_f64, target_f64.len())
    };
    let mut max_err = 0.0_f64;
    for (a, b) in aligned.iter().zip(target_f64.iter()) {
        let d = dist3(*a, *b);
        if d > max_err {
            max_err = d;
        }
    }
    max_err as f32
}

/// Returns `true` when a replayed cable's live particles have drifted beyond either the
/// 2.0 cm endpoint tolerance or the 3.0 cm interior mid-span drift threshold.
fn cable_needs_drift_settle(live_pts: &[[f64; 3]], rec: &DecorationRecord) -> bool {
    if !endpoints_within_tolerance(
        live_pts,
        rec.start_translation,
        rec.end_location,
        CABLE_ENDPOINT_TOL_CM,
    ) {
        return true;
    }
    let target = ensure_valid_cable_curve(rec, rec.particle_positions.len());
    if target.len() < 2 {
        return false;
    }
    let live_f32: Vec<[f32; 3]> = live_pts
        .iter()
        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
        .collect();
    let target_f32: Vec<[f32; 3]> = target
        .iter()
        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
        .collect();
    max_polyline_point_drift_cm(&live_f32, &target_f32) > CABLE_INTERIOR_DRIFT_TOL_CM
}

#[inline]
fn is_finite_vec3_f32(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn dist3_f32(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[inline]
fn lerp_vec3_f32(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

#[inline]
fn airborne_catenary_sag_cm(a: [f32; 3], b: [f32; 3]) -> f32 {
    (dist3_f32(a, b) * 0.08).clamp(0.0, 42.0)
}

/// Computes a smooth, NaN-safe catenary polyline from End #1 `anchor_pos` (anchored on the
/// house/surface) to the remote peer's live `hand_pos` with exact endpoints (`out[0] == anchor_pos`,
/// `out[last] == hand_pos`) and sag matching stage-1/stage-2 throw-flight boundary continuity.
pub fn compute_held_tether_catenary(
    anchor_pos: [f32; 3],
    hand_pos: [f32; 3],
    num_pts: usize,
) -> Vec<[f32; 3]> {
    if num_pts < 2 || !is_finite_vec3_f32(anchor_pos) || !is_finite_vec3_f32(hand_pos) {
        return Vec::new();
    }
    let n = num_pts.min(512);
    let last = n - 1;
    let inv_last = 1.0 / (last as f32);
    let sag = airborne_catenary_sag_cm(anchor_pos, hand_pos);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        if i == 0 {
            out.push(anchor_pos);
        } else if i == last {
            out.push(hand_pos);
        } else {
            let s = (i as f32) * inv_last;
            let mut pt = lerp_vec3_f32(anchor_pos, hand_pos, s);
            pt[2] -= sag * 4.0 * s * (1.0 - s);
            out.push(pt);
        }
    }
    out
}

/// Packs linear/HDR RGB `[r, g, b]` into `0x00RRGGBB`, preserving hue when channels exceed `1.0`
/// and clamping non-finite or negative components safely to `0`.
pub fn pack_linear_rgb_to_u32(rgb: [f32; 3]) -> u32 {
    let mut r = if rgb[0].is_finite() { rgb[0].max(0.0) } else { 0.0 };
    let mut g = if rgb[1].is_finite() { rgb[1].max(0.0) } else { 0.0 };
    let mut b = if rgb[2].is_finite() { rgb[2].max(0.0) } else { 0.0 };
    let peak = r.max(g).max(b);
    if peak > 1.0 {
        r /= peak;
        g /= peak;
        b /= peak;
    }
    let rb = (r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let gb = (g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let bb = (b.clamp(0.0, 1.0) * 255.0).round() as u32;
    (rb << 16) | (gb << 8) | bb
}

/// Unpacks `0x00RRGGBB` back into normalized `[r, g, b]` in `0.0..=1.0`.
pub fn unpack_u32_to_linear_rgb(packed: u32) -> [f32; 3] {
    let r = ((packed >> 16) & 0xFF) as f32 / 255.0;
    let g = ((packed >> 8) & 0xFF) as f32 / 255.0;
    let b = (packed & 0xFF) as f32 / 255.0;
    [r, g, b]
}

/// Computes the deterministic, wall-clock frame-rate-independent two-beat parabolic throw-flight
/// particle positions for a remote cable flying from `hand_pos` onto settled `target_pts`.
///
/// - Stage 1 (`progress` in `0.0..=0.52`, `u = ease_out_cubic(progress / 0.52)`):
///   Leading tip (`pts[0]`) arcs in a gravity parabola from `hand_pos` -> `target_pts[0]`,
///   while all remaining cable particles trail in a live catenary back to `hand_pos`.
/// - Stage 2 (`progress` in `0.52..1.0`, `v = ease_out_cubic((progress - 0.52) / 0.48)`):
///   `pts[0]` stays anchored at `target_pts[0]`, `pts[last]` arcs in a gravity parabola from
///   `hand_pos` -> `target_pts[last]`, and interior shape offsets blend smoothly from the
///   airborne catenary into `target_pts[i]` with exact C0 continuity at `0.52` and `1.0`.
/// - At `progress >= 1.0` (or `NaN` / short / non-finite input): returns exact `target_pts`.
pub fn compute_throw_flight_particles(
    hand_pos: [f32; 3],
    target_pts: &[[f32; 3]],
    progress: f32,
) -> Vec<[f32; 3]> {
    if target_pts.len() < 2
        || !is_finite_vec3_f32(hand_pos)
        || !target_pts.iter().all(|p| is_finite_vec3_f32(*p))
    {
        return target_pts.to_vec();
    }
    let p = if progress.is_nan() {
        1.0
    } else {
        progress.clamp(0.0, 1.0)
    };
    if p >= 1.0 {
        return target_pts.to_vec();
    }

    let n = target_pts.len();
    let last = n - 1;
    let inv_last = 1.0 / (last as f32);
    let start_target = target_pts[0];
    let end_target = target_pts[last];
    let mut out = Vec::with_capacity(n);

    if p <= THROW_FLIGHT_PHASE1_SPLIT {
        let u = ease_out_cubic(p / THROW_FLIGHT_PHASE1_SPLIT);
        let dist1 = dist3_f32(hand_pos, start_target);
        let arc_lift1 = (dist1 * 0.28 + 45.0).min(180.0) * 4.0 * u * (1.0 - u);
        let mut tip = lerp_vec3_f32(hand_pos, start_target, u);
        tip[2] += arc_lift1;
        let sag = airborne_catenary_sag_cm(tip, hand_pos);
        for i in 0..n {
            let s = (i as f32) * inv_last;
            let mut pt = lerp_vec3_f32(tip, hand_pos, s);
            pt[2] -= sag * 4.0 * s * (1.0 - s);
            out.push(pt);
        }
    } else {
        let v = ease_out_cubic(
            (p - THROW_FLIGHT_PHASE1_SPLIT) / (1.0 - THROW_FLIGHT_PHASE1_SPLIT),
        );
        let dist2 = dist3_f32(hand_pos, end_target);
        let arc_lift2 = (dist2 * 0.24 + 35.0).min(160.0) * 4.0 * v * (1.0 - v);
        let mut tail = lerp_vec3_f32(hand_pos, end_target, v);
        tail[2] += arc_lift2;
        let sag = airborne_catenary_sag_cm(start_target, tail);
        for (i, target_pt) in target_pts.iter().enumerate() {
            if i == 0 {
                out.push(start_target);
            } else if i == last {
                out.push(tail);
            } else {
                let s = (i as f32) * inv_last;
                let chord = lerp_vec3_f32(start_target, tail, s);
                let target_chord = lerp_vec3_f32(start_target, end_target, s);
                let off_x = target_pt[0] - target_chord[0];
                let off_y = target_pt[1] - target_chord[1];
                let off_z = target_pt[2] - target_chord[2];
                let air_sag_z = -sag * 4.0 * s * (1.0 - s);
                out.push([
                    chord[0] + off_x * v,
                    chord[1] + off_y * v,
                    chord[2] + air_sag_z * (1.0 - v) + off_z * v,
                ]);
            }
        }
    }

    out
}

#[inline]
fn is_origin_f32(v: [f32; 3]) -> bool {
    v[0].abs() < 1e-3 && v[1].abs() < 1e-3 && v[2].abs() < 1e-3
}

/// Validates that a throw hand origin and target anchor are finite, non-origin, and within
/// `THROW_FLIGHT_MAX_DIST_CM` (3500 cm).
#[inline]
pub fn is_valid_throw_origin(hand_pos: [f32; 3], target_pos: [f32; 3]) -> bool {
    is_finite_vec3_f32(hand_pos)
        && is_finite_vec3_f32(target_pos)
        && !is_origin_f32(hand_pos)
        && !is_origin_f32(target_pos)
        && dist3_f32(hand_pos, target_pos) <= THROW_FLIGHT_MAX_DIST_CM
}

/// Tight vanilla-matched slack multiplier applied to live remote held tethers (`CableLength = span * 1.02`).
/// With framerate-invariant `SubstepTime = 0.01s`, `SolverIterations = 2`, `NumSegments = 18`,
/// continuous `HeldLive` `CableLength` tracking, and `bEnableCollision = true`, `1.02x` matches
/// vanilla's natural ~62-68 cm catenary sag without dropping 140+ cm underground through ramps
/// while preserving live Verlet sway and full ISM glowing bulb density across long spans.
pub const HELD_TETHER_SLACK_MULTIPLIER: f32 = 1.02;

/// Minimum `CableLength` delta (cm) before smoothly updating `Cable->CableLength` in `HeldLive`
/// so walking away from the anchor never stretches the tether ruler-straight.
pub const HELD_TETHER_LIVE_LENGTH_UPDATE_DELTA_CM: f32 = 15.0;

/// Computes live remote held-tether `CableLength` with tight catenary slack (`span * 1.02`, min `65 cm`).
pub fn held_tether_cable_length_for_span(span_cm: f32) -> f32 {
    let clamped = if span_cm.is_finite() {
        span_cm.clamp(60.0, THROW_FLIGHT_MAX_DIST_CM)
    } else {
        100.0
    };
    (clamped * HELD_TETHER_SLACK_MULTIPLIER).max(65.0)
}

/// Computes `(initial_throw2_cable_len, final_cable_len)` for a remote cable throw flight.
/// When handing off from a held tether (`start_at_phase2 == true`) across a long hand-to-anchor
/// span (`hand_span > final_len * 1.25`), starting `CableLength` at the live hand-to-anchor slack
/// length prevents bulbs from bunching into a detached short stub near anchor #1 during `Throw2Flight`.
pub fn compute_throw2_cable_lengths(
    anchor1: [f32; 3],
    anchor2: [f32; 3],
    hand_pos: [f32; 3],
    record_length_cm: f64,
    start_at_phase2: bool,
) -> (f32, f32) {
    let final_span = dist3_f32(anchor1, anchor2).max(60.0);
    let final_len = if record_length_cm.is_finite() && record_length_cm >= 60.0 {
        (record_length_cm as f32).min(THROW_FLIGHT_MAX_DIST_CM * 1.25)
    } else {
        vanilla_cable_length_for_span(final_span)
    };
    if !start_at_phase2 {
        return (final_len, final_len);
    }
    let hand_span = dist3_f32(anchor1, hand_pos);
    if !hand_span.is_finite() || hand_span <= final_len * 1.25 {
        return (final_len, final_len);
    }
    let initial_len = held_tether_cable_length_for_span(hand_span).max(final_len);
    (initial_len, final_len)
}

/// Smoothstep-interpolates `CableLength` during `Throw2Flight` from `start_len` (`progress = 0`)
/// down to `final_len` (`progress = 1`).
pub fn eval_throw2_cable_length(start_len: f32, final_len: f32, progress: f32) -> f32 {
    let safe_final = if final_len.is_finite() {
        final_len.max(60.0)
    } else {
        60.0
    };
    if !start_len.is_finite() {
        return safe_final;
    }
    let w = smoothstep_f32(progress);
    (start_len + (safe_final - start_len) * w).max(60.0)
}

/// Hysteretic step predicate for quantized `Throw2Flight` `CableLength` + ISM rebuilds so
/// `ISM.GetInstanceCount()` stays synchronized with `Cable->CableLength` (at most ~3-4 steps).
pub fn should_step_throw2_cable_length(current_len: f32, desired_len: f32) -> bool {
    if !current_len.is_finite() || !desired_len.is_finite() || current_len <= 1.0 {
        return false;
    }
    let delta = (desired_len - current_len).abs();
    if delta < 120.0 {
        return false;
    }
    let ratio = desired_len / current_len;
    !(0.72..=1.35).contains(&ratio)
}

/// Validates that a stage-2 handoff particle snapshot from a cosmetic held tether spans from near
/// `anchor1` to near `hand_pos` rather than being collapsed or mid-air truncated.
pub fn is_valid_phase2_seed_particles(
    pts: &[[f32; 3]],
    anchor1: [f32; 3],
    hand_pos: [f32; 3],
) -> bool {
    if pts.len() < 2
        || !pts.iter().all(|p| is_finite_vec3_f32(*p))
        || !is_finite_vec3_f32(anchor1)
        || !is_finite_vec3_f32(hand_pos)
    {
        return false;
    }
    let span = dist3_f32(anchor1, hand_pos);
    if !span.is_finite() || span < 1.0 {
        return false;
    }
    let first = pts[0];
    let last = *pts.last().unwrap();
    let end_tol = (span * 0.35).clamp(120.0, 450.0);
    dist3_f32(first, anchor1) <= end_tol
        && dist3_f32(last, hand_pos) <= end_tol
        && dist3_f32(first, last) >= (span * 0.45).min(span)
}

/// Resolves the authoritative local held-tether anchor position without emitting moving mid-air
/// `K2_GetActorLocation` samples during Throw #1 flight. While `DecStaticMesh` is still simulating
/// physics, uses `IntendedMouseWorldHit.ImpactPoint` when valid, otherwise gates emission (`None`)
/// until landing (`!dec_mesh_simulating`).
pub fn resolve_local_tether_anchor_pos(
    actor_loc: [f32; 3],
    dec_mesh_simulating: bool,
    intended_impact_point: Option<[f32; 3]>,
    local_pawn_pos: Option<[f32; 3]>,
) -> Option<[f32; 3]> {
    if dec_mesh_simulating {
        let hit = intended_impact_point
            .filter(|p| is_finite_vec3_f32(*p) && !is_origin_f32(*p))?;
        if let Some(pawn) = local_pawn_pos {
            let d = dist3_f32(hit, pawn);
            if !d.is_finite()
                || d <= LOCAL_HELD_TETHER_MIN_SPAN_CM
                || d > THROW_FLIGHT_MAX_DIST_CM
            {
                return None;
            }
        }
        return Some(hit);
    }
    (is_finite_vec3_f32(actor_loc) && !is_origin_f32(actor_loc)).then_some(actor_loc)
}

/// Returns the true live ISM bulb count without ever masking `0` via a stale `actor.NumInstances`
/// property value.
#[inline]
pub fn resolve_reported_cosmetic_instances(
    live_ism_instances: usize,
    _stale_actor_num_instances: Option<i32>,
) -> usize {
    live_ism_instances
}

/// Evaluates vanilla `Curve_CableLengthToTaughtness` (`100 cm -> 1.0`, `1000 cm -> 0.5`, linear clamp).
pub fn curve_cable_length_to_tautness(span_cm: f32) -> f32 {
    if !span_cm.is_finite() || span_cm <= 100.0 {
        return 1.0;
    }
    if span_cm >= 1000.0 {
        return 0.5;
    }
    let t = (span_cm - 100.0) / 900.0;
    1.0 - 0.5 * t
}

/// Computes vanilla `CableLength` from span distance using `Curve_CableLengthToTaughtness`.
pub fn vanilla_cable_length_for_span(span_cm: f32) -> f32 {
    let clamped = if span_cm.is_finite() {
        span_cm.clamp(60.0, THROW_FLIGHT_MAX_DIST_CM)
    } else {
        100.0
    };
    (clamped * curve_cable_length_to_tautness(clamped)).max(60.0)
}

/// Computes the vanilla 2x-speed / `4.1g` ballistic flight duration (`ArcParam = 0.85`) clamped to
/// `[0.24, 0.38]s` for Throw #1 and `[0.28, 0.42]s` for Throw #2.
pub fn vanilla_throw_flight_duration_secs(start: [f32; 3], target: [f32; 3], is_throw2: bool) -> f32 {
    let (min_s, max_s) = if is_throw2 {
        (THROW2_FLIGHT_MIN_SECS, THROW2_FLIGHT_MAX_SECS)
    } else {
        (THROW1_FLIGHT_MIN_SECS, THROW1_FLIGHT_MAX_SECS)
    };
    if !is_finite_vec3_f32(start) || !is_finite_vec3_f32(target) {
        return min_s;
    }
    let dist = dist3_f32(start, target).clamp(0.0, THROW_FLIGHT_MAX_DIST_CM);
    let apex_z = start[2].max(target[2]) + dist * (1.0 - VANILLA_THROW_ARC_PARAM);
    let h_up = (apex_z - start[2]).max(1.0);
    let h_down = (apex_z - target[2]).max(1.0);
    let t_1x = (2.0 * h_up / VANILLA_BASE_GRAVITY_CM_S2).sqrt()
        + (2.0 * h_down / VANILLA_BASE_GRAVITY_CM_S2).sqrt();
    let t_2x = t_1x * (2.0 / VANILLA_FAKE_GRAVITY_MULT);
    if !t_2x.is_finite() {
        min_s
    } else {
        t_2x.clamp(min_s, max_s)
    }
}

/// Evaluates an exact constant-gravity (`-4018 cm/s^2`, `4.1g`) ballistic parabola from `start`
/// (`elapsed = 0`) to `target` (`elapsed = duration_secs`), frame-rate invariant across 30..240 Hz.
pub fn eval_vanilla_ballistic_arc(
    start: [f32; 3],
    target: [f32; 3],
    duration_secs: f32,
    elapsed_secs: f32,
) -> [f32; 3] {
    if !is_finite_vec3_f32(start) || !is_finite_vec3_f32(target) {
        return if is_finite_vec3_f32(target) {
            target
        } else {
            [0.0; 3]
        };
    }
    if !duration_secs.is_finite() || duration_secs <= 1e-4 || elapsed_secs.is_nan() {
        return target;
    }
    if elapsed_secs <= 0.0 {
        return start;
    }
    if elapsed_secs >= duration_secs {
        return target;
    }
    let u = (elapsed_secs / duration_secs).clamp(0.0, 1.0);
    let lift = 0.5 * VANILLA_THROW_GRAVITY_CM_S2 * duration_secs * duration_secs * u * (1.0 - u);
    [
        start[0] + (target[0] - start[0]) * u,
        start[1] + (target[1] - start[1]) * u,
        start[2] + (target[2] - start[2]) * u + lift,
    ]
}

#[inline]
pub fn smoothstep_f32(t: f32) -> f32 {
    if !t.is_finite() {
        return 1.0;
    }
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Smoothstep-blends live Verlet particle positions `from_pts` into authoritative `to_pts`,
/// resampling `from_pts` to `to_pts.len()` when counts differ and snapping exact `to_pts` at `>= 1.0`.
pub fn blend_cable_particles(
    from_pts: &[[f32; 3]],
    to_pts: &[[f32; 3]],
    alpha: f32,
) -> Vec<[f32; 3]> {
    if to_pts.len() < 2
        || !to_pts.iter().all(|p| is_finite_vec3_f32(*p))
        || alpha.is_nan()
        || alpha >= 1.0
        || from_pts.len() < 2
        || !from_pts.iter().all(|p| is_finite_vec3_f32(*p))
    {
        return to_pts.to_vec();
    }
    let w = smoothstep_f32(alpha);
    if w >= 1.0 {
        return to_pts.to_vec();
    }
    let aligned_from: Vec<[f32; 3]> = if from_pts.len() == to_pts.len() {
        from_pts.to_vec()
    } else {
        let from_f64: Vec<[f64; 3]> = from_pts
            .iter()
            .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
            .collect();
        resample_polyline(&from_f64, to_pts.len())
            .into_iter()
            .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
            .collect()
    };
    aligned_from
        .iter()
        .zip(to_pts.iter())
        .map(|(&a, &b)| lerp_vec3_f32(a, b, w))
        .collect()
}

/// Hysteretic in-place span rebuild predicate for live held tethers (`|delta| > 120cm` and ratio
/// `> 1.35` or `< 0.65`, gated by `0.50s` cooldown).
#[inline]
pub fn should_rebuild_tether_span(span_cm: f32, spawned_span_cm: f32, cooldown_secs: f64) -> bool {
    cooldown_secs <= 0.0
        && span_cm.is_finite()
        && spawned_span_cm.is_finite()
        && spawned_span_cm > 1.0
        && (span_cm - spawned_span_cm).abs() > REMOTE_TETHER_SPAN_REBUILD_DELTA_CM
        && (span_cm > spawned_span_cm * REMOTE_TETHER_SPAN_REBUILD_GROW_RATIO
            || span_cm < spawned_span_cm * REMOTE_TETHER_SPAN_REBUILD_SHRINK_RATIO)
}

/// Rejects unready, origin, zero-span, non-finite, unfinalized, or in-hand drag-preview
/// cable records so incomplete placements do not leak over the network.
pub fn is_unready_or_invalid_cable_record(
    rec: &DecorationRecord,
    actor_finalized: Option<bool>,
    local_pawn_pos: Option<[f32; 3]>,
) -> bool {
    if !is_cable_record(rec) {
        return false;
    }
    if !is_finite_vec3_f64(rec.start_translation)
        || !is_finite_vec3_f64(rec.end_location)
        || !rec.length.is_finite()
        || rec.length.abs() > MAX_DECORATION_COORD_CM
        || !rec.particle_positions.iter().all(|p| is_finite_vec3_f64(*p))
    {
        return true;
    }
    if is_origin(rec.start_translation) || is_origin(rec.end_location) {
        return true;
    }
    if dist3(rec.start_translation, rec.end_location) < CABLE_MIN_SPAN_CM {
        return true;
    }
    if actor_finalized == Some(false) {
        return true;
    }
    if let Some(pawn) = local_pawn_pos {
        let pawn_f64 = [pawn[0] as f64, pawn[1] as f64, pawn[2] as f64];
        if is_finite_vec3_f64(pawn_f64) {
            let unverified_final = actor_finalized != Some(true);
            let single_end_preview = rec.particle_positions.len() < 2;
            let last_particle_near_pawn = rec
                .particle_positions
                .last()
                .is_some_and(|last| dist3(*last, pawn_f64) <= CABLE_DRAG_PAWN_PROXIMITY_CM);
            if (unverified_final || single_end_preview)
                && (dist3(rec.end_location, pawn_f64) <= CABLE_DRAG_PAWN_PROXIMITY_CM
                    || last_particle_near_pawn)
            {
                return true;
            }
        }
    }
    false
}

fn prop_size_value(rec: &DecorationRecord) -> f64 {
    rec.adjustments
        .get(&UserAdjustmentType::Size)
        .map(|d| d.float_val)
        .unwrap_or(0.0)
}

fn same_prop_placement(a: &DecorationRecord, b: &DecorationRecord) -> bool {
    a.class_path == b.class_path
        && a.style_path == b.style_path
        && dist3(a.start_translation, b.start_translation) <= 1.0
        && (0..4).all(|i| (a.start_rotation_quat[i] - b.start_rotation_quat[i]).abs() <= 0.01)
}

/// Returns `true` if `candidate` is a zero-sized `BP_Decoration_Prop_C` twin duplicate of an
/// already-registered sized prop at the same `(class, transform, style)`.
pub fn is_zero_size_twin(
    candidate: &DecorationRecord,
    existing: &BTreeMap<Guid, DecorationRecord>,
) -> bool {
    if !is_prop_record(candidate) || prop_size_value(candidate).abs() > 1e-4 {
        return false;
    }
    existing.values().any(|other| {
        other.guid != candidate.guid
            && prop_size_value(other).abs() > 1e-4
            && same_prop_placement(candidate, other)
    })
}

/// Returns any existing zero-sized twin GUIDs superseded by a newly-sized `candidate` prop.
fn find_superseded_zero_twins(
    candidate: &DecorationRecord,
    existing: &BTreeMap<Guid, DecorationRecord>,
) -> Vec<Guid> {
    if !is_prop_record(candidate) || prop_size_value(candidate).abs() <= 1e-4 {
        return Vec::new();
    }
    existing
        .values()
        .filter(|other| {
            other.guid != candidate.guid
                && is_prop_record(other)
                && prop_size_value(other).abs() <= 1e-4
                && same_prop_placement(candidate, other)
        })
        .map(|o| o.guid)
        .collect()
}

/// Parse all valid `DecorationRecord` entries out of a `Save_Level_C` GVAS `.sav` byte buffer.
pub fn parse_level_gvas_decorations(bytes: &[u8]) -> Result<Vec<DecorationRecord>, String> {
    let gvas = decode_gvas(bytes).map_err(|e| format!("GVAS decode error: {e}"))?;
    let Some(dec_prop) = gvas.find_property("Decorations") else {
        return Ok(Vec::new());
    };
    let PropertyValue::Map { entries, .. } = &dec_prop.value else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let map_guid = match k {
            PropertyValue::Guid(b) => Guid::new(*b),
            _ => continue,
        };
        let PropertyValue::Struct(fields) = v else {
            continue;
        };

        let mut rec = DecorationRecord {
            guid: map_guid,
            class_path: String::new(),
            start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
            start_translation: [0.0, 0.0, 0.0],
            start_scale: [1.0, 1.0, 1.0],
            end_location: [0.0, 0.0, 0.0],
            length: 0.0,
            parent_guid: Guid::ZERO,
            style_path: String::new(),
            adjustments: BTreeMap::new(),
            particle_positions: Vec::new(),
            rendered_mesh_scale: [1.0, 1.0, 1.0],
            icicle_variant: None,
        };

        for f in fields {
            let name = f.name.as_str();
            if name.starts_with("GUID_") {
                if let PropertyValue::Guid(b) = &f.value {
                    let g = Guid::new(*b);
                    if !g.is_zero() {
                        rec.guid = g;
                    }
                }
            } else if name.starts_with("Class_") {
                if let PropertyValue::Object(s) = &f.value {
                    rec.class_path = s.text.clone();
                }
            } else if name.starts_with("StartTransform_") {
                if let PropertyValue::Struct(tf_fields) = &f.value {
                    for tf in tf_fields {
                        match (tf.name.as_str(), &tf.value) {
                            ("Rotation", PropertyValue::Quat(q)) => rec.start_rotation_quat = *q,
                            ("Translation", PropertyValue::Vector(t)) => rec.start_translation = *t,
                            ("Scale3D", PropertyValue::Vector(s)) => rec.start_scale = *s,
                            _ => {}
                        }
                    }
                }
            } else if name.starts_with("EndLocation_") {
                if let PropertyValue::Vector(v) = &f.value {
                    rec.end_location = *v;
                }
            } else if name.starts_with("Length_") {
                match &f.value {
                    PropertyValue::Double(d) => rec.length = *d,
                    PropertyValue::Float(fv) => rec.length = *fv as f64,
                    _ => {}
                }
            } else if name.starts_with("ParentDecoration_") {
                if let PropertyValue::Guid(b) = &f.value {
                    rec.parent_guid = Guid::new(*b);
                }
            } else if name.starts_with("DecStyleInfo_") {
                if let PropertyValue::Object(s) = &f.value {
                    rec.style_path = s.text.clone();
                }
            } else if name.starts_with("UserAttacherAdjustment_") {
                if let PropertyValue::Map { entries: adj_entries, .. } = &f.value {
                    for (ak, av) in adj_entries {
                        let kind = match ak {
                            PropertyValue::ByteEnum(s) | PropertyValue::Enum(s) => {
                                UserAdjustmentType::from_ue_enum_name(s.as_str())
                            }
                            PropertyValue::Byte(b) => UserAdjustmentType::from_ue_byte(*b),
                            _ => None,
                        };
                        if let (Some(kind), PropertyValue::Struct(afields)) = (kind, av) {
                            let mut raw = AdjustmentRawData {
                                float_val: 0.0,
                                bool_val: false,
                                int_val: 0,
                                string_val: String::new(),
                                vector_val: [0.0; 3],
                                validated: false,
                            };
                            for af in afields {
                                let an = af.name.as_str();
                                if an.starts_with("Float_") {
                                    match &af.value {
                                        PropertyValue::Double(d) => raw.float_val = *d,
                                        PropertyValue::Float(fv) => raw.float_val = *fv as f64,
                                        _ => {}
                                    }
                                } else if an.starts_with("Bool_") {
                                    if let PropertyValue::Bool(b) = &af.value {
                                        raw.bool_val = *b;
                                    }
                                } else if an.starts_with("Int_") {
                                    if let PropertyValue::Int32(i) = &af.value {
                                        raw.int_val = *i;
                                    }
                                } else if an.starts_with("String_") {
                                    if let PropertyValue::Str(s) = &af.value {
                                        raw.string_val = s.text.clone();
                                    }
                                } else if an.starts_with("Vector_") {
                                    if let PropertyValue::Vector(v) = &af.value {
                                        raw.vector_val = *v;
                                    }
                                } else if an.starts_with("Validated_") {
                                    if let PropertyValue::Bool(b) = &af.value {
                                        raw.validated = *b;
                                    }
                                }
                            }
                            rec.adjustments.insert(kind, raw);
                        }
                    }
                }
            } else if name.starts_with("ParticlePositions_") {
                if let PropertyValue::Array(pts) = &f.value {
                    for pt in pts {
                        if let PropertyValue::Vector(v) = pt {
                            rec.particle_positions.push(*v);
                        }
                    }
                }
            }
        }

        let sc = [
            rec.start_scale[0] as f32,
            rec.start_scale[1] as f32,
            rec.start_scale[2] as f32,
        ];
        rec.rendered_mesh_scale = if sc[0].abs() < 1e-4 && sc[1].abs() < 1e-4 && sc[2].abs() < 1e-4 {
            [1.0, 1.0, 1.0]
        } else {
            sc
        };

        if !rec.guid.is_zero()
            && is_valid_decoration_class_path(&rec.class_path)
            && is_valid_decoration_style_path(&rec.style_path)
        {
            out.push(rec);
        }
    }
    Ok(out)
}

/// Resolves the `Save_Level_C` file prefix (e.g. `"Suburb01"` -> `"Suburb01Edit"`) and finds
/// the matching `<Prefix>_<N>.sav` inside `save_dir`.
pub fn find_level_sav_for_location(save_dir: &Path, location_id: &str) -> Option<PathBuf> {
    let prefix = CAMPAIGN_LOCATIONS
        .iter()
        .find(|(id, _, _)| *id == location_id)
        .map(|(_, _, p)| *p)
        .unwrap_or(location_id);
    let prefix_underscore = format!("{prefix}_");
    let entries = std::fs::read_dir(save_dir).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| {
                    name.starts_with(&prefix_underscore)
                        && name.to_ascii_lowercase().ends_with(".sav")
                })
        })
        .collect();
    candidates.sort();
    candidates.pop()
}

// ---------------------------------------------------------------------------
// Internal Queued Work & Transfer State
// ---------------------------------------------------------------------------

fn is_finite_vec3_f64(v: [f64; 3]) -> bool {
    v.iter()
        .all(|c| c.is_finite() && c.abs() <= MAX_DECORATION_COORD_CM)
}

fn is_finite_adjustment(data: &AdjustmentRawData) -> bool {
    data.float_val.is_finite()
        && data.float_val.abs() <= MAX_DECORATION_COORD_CM
        && is_finite_vec3_f64(data.vector_val)
}

fn is_finite_decoration_record(rec: &DecorationRecord) -> bool {
    is_finite_vec3_f64(rec.start_translation)
        && is_finite_vec3_f64(rec.end_location)
        && rec.start_rotation_quat.iter().all(|q| q.is_finite() && q.abs() <= 10.0)
        && rec.start_scale.iter().all(|s| s.is_finite() && s.abs() <= 1.0e4)
        && rec.length.is_finite()
        && rec.length.abs() <= MAX_DECORATION_COORD_CM
        && rec
            .rendered_mesh_scale
            .iter()
            .all(|s| s.is_finite() && s.abs() <= 1.0e4)
        && rec
            .particle_positions
            .iter()
            .all(|p| is_finite_vec3_f64(*p))
        && rec.adjustments.values().all(is_finite_adjustment)
}

fn is_finite_dec_edit_op(op: &DecEditOp) -> bool {
    match op {
        DecEditOp::Upsert { record, .. } => is_finite_decoration_record(record),
        DecEditOp::Delete { .. } => true,
        DecEditOp::RefineCurve { particle_positions } => particle_positions
            .iter()
            .all(|p| is_finite_vec3_f64(*p)),
        DecEditOp::ApplyAdjustment { data, .. } => is_finite_adjustment(data),
    }
}

struct PendingAdjustment {
    zone_epoch: u64,
    location_id: String,
    guid: Guid,
    kind: UserAdjustmentType,
    data: AdjustmentRawData,
    rendered_mesh_scale: Option<[f32; 3]>,
    delay_secs: f32,
}

struct PendingCurveRefine {
    zone_epoch: u64,
    location_id: String,
    guid: Guid,
    delay_secs: f32,
}

struct PendingSwingSettle {
    zone_epoch: u64,
    location_id: String,
    guid: Guid,
    delay_secs: f32,
}

/// Explicit lifecycle stage of a live native UE5 Verlet remote throw flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrowFlightStage {
    /// Cold throw with no prior held tether: Actor (End #1) flies hand -> `target_pts[0]`.
    Throw1Flight,
    /// End #1 pinned at `target_pts[0]`; EndSphere (End #2) flies hand -> `target_pts[last]` while live Verlet whips.
    Throw2Flight,
    /// Both ends pinned; native `UCableComponent` Verlet swings and damps naturally under gravity (`0.75..1.30s`).
    PostLandingSwing,
    /// `Cable` tick disabled; smoothstep-blend live particles into authoritative `target_pts` (`0.25s`) -> sleep.
    ConvergeBlend,
}

impl ThrowFlightStage {
    #[inline]
    fn eviction_priority(self) -> u8 {
        match self {
            Self::ConvergeBlend => 3,
            Self::PostLandingSwing => 2,
            Self::Throw2Flight => 1,
            Self::Throw1Flight => 0,
        }
    }
}

/// Lifecycle phase of an unregistered cosmetic remote held tether.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldTetherPhase {
    /// Kinematic vanilla ballistic Throw #1 fly-out (`hand_pos -> anchor_pos`) trailing live Verlet.
    Throw1Flight,
    /// End #1 pinned at `anchor_pos`; `EndSphere` tracks live peer hand with native Verlet sway.
    HeldLive,
}

#[derive(Debug, Clone)]
struct ActiveThrowFlight {
    zone_epoch: u64,
    location_id: String,
    guid: Guid,
    author_peer: PeerId,
    stage: ThrowFlightStage,
    hand_pos: [f32; 3],
    throw1_start_pos: [f32; 3],
    throw2_start_pos: [f32; 3],
    target_pts: Vec<[f32; 3]>,
    blend_start_pts: Vec<[f32; 3]>,
    prev_swing_particles: Option<Vec<[f32; 3]>>,
    swing_sample_accum_secs: f64,
    stage_elapsed_secs: f64,
    stage_duration_secs: f32,
    elapsed_secs: f64,
    ue_push_accum_secs: f64,
    last_driven_hand_pos: [f32; 3],
    throw2_start_cable_len: f32,
    current_cable_len: f32,
    final_cable_len: f32,
    style_path: String,
    cable_weak: FWeakObjectPtr,
}

#[derive(Debug, Clone)]
struct ActivePropThrowFlight {
    zone_epoch: u64,
    location_id: String,
    guid: Guid,
    author_peer: PeerId,
    start_pos: [f32; 3],
    target_pos: [f32; 3],
    elapsed_secs: f64,
    duration_secs: f32,
}

struct PendingPropFinalize {
    zone_epoch: u64,
    location_id: String,
    record: DecorationRecord,
    elapsed_secs: f32,
    prev_transform: Option<([f64; 3], [f64; 4], [f64; 3])>,
    stable_secs: f32,
}

struct IncomingZoneSnapshot {
    location_id: String,
    zone_rev: u64,
    total_records: u32,
    total_chunks: u16,
    chunks: BTreeMap<u16, Vec<u8>>,
    age_secs: f32,
}

#[derive(Debug, Clone)]
struct PendingLocalActorRead {
    zone_epoch: u64,
    location_id: String,
    actor_weak: FWeakObjectPtr,
    known_guid: Option<Guid>,
    delay_secs: f32,
    elapsed_secs: f32,
    /// Previous sampled `(start_translation, end_location)` for cable settle stability gating.
    prev_cable_endpoints: Option<([f64; 3], [f64; 3])>,
    /// Initial `EndLocation` captured while held (`t_lmb1`) to prevent premature release commits.
    held_preview_end: Option<[f64; 3]>,
    /// Requires at least two consistent samples (0.25s apart) before committing a cable.
    require_cable_stability: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalActorReadOutcome {
    Committed,
    AlreadySynced,
    Requeued,
    Dropped,
}

#[derive(Debug, Clone)]
struct ThrowFlightOrigin {
    author_peer: PeerId,
    hand_pos: [f32; 3],
    start_at_phase2: bool,
    seeded_particles: Option<Vec<[f32; 3]>>,
}

#[derive(Debug, Clone, PartialEq)]
struct LocalHeldTetherSample {
    style_asset_path: String,
    anchor_pos: [f32; 3],
    palette: [u32; 6],
}

#[derive(Debug, Clone)]
struct LocalHeldTetherState {
    zone_id: String,
    style_asset_path: String,
    anchor_pos: [f32; 3],
    palette: [u32; 6],
    emit_accum_secs: f64,
    actor_weak: FWeakObjectPtr,
    actor_guid: Option<Guid>,
    settling_elapsed_secs: Option<f64>,
}

#[derive(Debug, Clone)]
struct RemoteHeldTether {
    zone_epoch: u64,
    zone_id: String,
    style_asset_path: String,
    anchor_pos: [f32; 3],
    palette: [u32; 6],
    phase: HeldTetherPhase,
    throw1_start_pos: [f32; 3],
    throw1_elapsed_secs: f64,
    throw1_duration_secs: f32,
    relaunch_throw1_pending: bool,
    last_rx_elapsed: f64,
    span_rebuild_cooldown_secs: f64,
    spawned_span_cm: f32,
    last_hand_pos: Option<[f32; 3]>,
    last_driven_end_pos: Option<[f32; 3]>,
    actor_weak: FWeakObjectPtr,
    cable_weak: FWeakObjectPtr,
}

#[derive(Debug, Clone)]
struct RecentlyClearedTether {
    zone_epoch: u64,
    zone_id: String,
    anchor_pos: [f32; 3],
    last_hand_pos: Option<[f32; 3]>,
    last_live_particles: Option<Vec<[f32; 3]>>,
    elapsed_secs: f64,
}

#[derive(Debug, Clone)]
enum PendingUeDecOp {
    Spawn {
        zone_epoch: u64,
        zone: String,
        record: DecorationRecord,
        is_throw: bool,
        throw_origin: Option<ThrowFlightOrigin>,
    },
    Destroy {
        zone_epoch: u64,
        zone: String,
        guid: Guid,
        cascade_children: bool,
    },
    RefineCurve {
        zone_epoch: u64,
        zone: String,
        guid: Guid,
        particle_positions: Vec<[f64; 3]>,
    },
    ApplyAdjustment {
        zone_epoch: u64,
        zone: String,
        guid: Guid,
        kind: UserAdjustmentType,
        data: AdjustmentRawData,
    },
}

// ---------------------------------------------------------------------------
// DecorationSyncManager
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct DecorationSyncManager {
    in_session: bool,
    is_host: bool,
    local_peer_id: PeerId,
    local_zone: String,
    zone_epoch: u64,

    zones: HashMap<String, ZoneDecDag>,
    local_applied: HashMap<String, BTreeMap<Guid, DecorationRecord>>,
    /// O(1) parent -> children adjacency index mirroring `local_applied` to avoid O(N^2) graph rebuilds.
    local_children: HashMap<String, HashMap<Guid, HashSet<Guid>>>,
    seeded_from_disk: HashSet<String>,

    /// GC-safe weak refs only; never hold raw `UObject*` across frames.
    manager_weak: FWeakObjectPtr,
    actor_weaks: HashMap<Guid, FWeakObjectPtr>,
    /// Guards `resolve_actor_for_guid` to at most one single-pass `GUObjectArray` scan per tick.
    actor_scan_done_this_tick: bool,

    /// Re-entrancy guard & 2.0s per-GUID outbound echo suppression table.
    is_replaying: bool,
    echo_suppression: HashMap<Guid, f32>,
    /// 5.0s TTL tombstone map (`guid.to_hex() -> remaining_secs`) blocking stale local
    /// upserts or delayed actor reads from resurrecting freshly deleted decorations.
    recently_deleted_guids: HashMap<String, f32>,

    /// Local in-hand decoration filter (`CurrentHeldDecoration`) + deferred release map.
    local_held_guid: Option<Guid>,
    deferred_held: HashMap<Guid, DecorationRecord>,
    /// Initial `EndLocation` / pawn coordinates observed while a cable was held in hand (`t_lmb1`).
    held_preview_ends: HashMap<Guid, [f64; 3]>,
    /// GUIDs submitted by dev RPC on Guest (`replay_local_ue = true`) awaiting Host commit replay.
    pending_local_rpc_guids: HashSet<Guid>,

    /// Bounded per-tick FIFO queue for live UE5 remote decoration replay (Scenario 7 pacing).
    pending_ue_ops: VecDeque<PendingUeDecOp>,

    /// Queued delayed tasks pumped on game-thread `tick`.
    pending_adjustments: Vec<PendingAdjustment>,
    pending_curve_refines: Vec<PendingCurveRefine>,
    pending_swing_settles: Vec<PendingSwingSettle>,
    pending_prop_finalizes: Vec<PendingPropFinalize>,
    pending_local_actor_reads: Vec<PendingLocalActorRead>,
    pending_out_msgs: Vec<(Option<PeerId>, NetMessage)>,

    /// Active visual-only remote parabolic throw-flight animations (bounded to `MAX_ACTIVE_THROW_FLIGHTS`).
    active_throw_flights: BTreeMap<Guid, ActiveThrowFlight>,
    /// Active visual-only remote parabolic throw-flight animations for props & ornaments
    /// (bounded to `MAX_ACTIVE_PROP_FLIGHTS`).
    active_prop_flights: BTreeMap<Guid, ActivePropThrowFlight>,

    /// Local live held-tether tracking (between LMB #1 anchor and LMB #2 release/cancel).
    local_held_tether: Option<LocalHeldTetherState>,
    local_held_tether_scan_accum_secs: f64,

    /// Ephemeral cosmetic remote held-tethers keyed by remote `PeerId`.
    /// Strictly separate from `zones` / `local_applied` / `actor_weaks` / `ZoneDecDag`.
    remote_held_tethers: BTreeMap<PeerId, RemoteHeldTether>,
    /// Short-lived (2.0s) tombstones of recently cleared remote held tethers so a finalized
    /// `DecEditCommit` arriving slightly after `PlayerHeldTether(active=false)` still executes a
    /// smooth second-stage throw handoff (`remote_tether_phase2_handoffs += 1`).
    recently_cleared_tethers: BTreeMap<PeerId, RecentlyClearedTether>,
    /// Weak refs of all spawned cosmetic tether actors (live or pending destroy) so local
    /// scanners and `ProcessEvent` hooks unconditionally ignore them.
    cosmetic_tether_actors: Vec<FWeakObjectPtr>,
    /// Cosmetic tether actors removed while `g == None` (e.g. `set_local_zone`), destroyed on next UE tick.
    pending_cosmetic_destroys: Vec<FWeakObjectPtr>,

    /// Active inbound zstd-compressed `ZoneSnapshot` reassemblies.
    next_transfer_id: u32,
    incoming_snapshots: HashMap<u32, IncomingZoneSnapshot>,

    /// Local `CommandStack` GUID tracker for cross-player Undo safety guard.
    local_undo_stack: Vec<Guid>,

    // Telemetry counters
    undo_guard_prunes: u64,
    undo_guard_clears: u64,
    commits_applied: u64,
    commits_rejected: u64,
    echo_suppressed: u64,
    zero_twins_deduped: u64,
    neon_fixes_applied: u64,
    icicle_variants_applied: u64,
    snapshots_sent: u64,
    snapshots_applied: u64,
    disk_zones_seeded: u64,
    ue_spawns_paced_total: u64,
    actor_scans_total: u64,
    throw_flights_started: u64,
    throw_flights_completed: u64,
    remote_tether_phase2_handoffs: u64,
}

impl DecorationSyncManager {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn set_session(&mut self, in_session: bool, is_host: bool, local_peer_id: PeerId) {
        self.set_session_ue(None, in_session, is_host, local_peer_id);
    }

    pub fn set_session_ue(
        &mut self,
        g: Option<&EngineGlobals>,
        in_session: bool,
        is_host: bool,
        local_peer_id: PeerId,
    ) {
        let role_or_peer_changed = self.in_session
            && in_session
            && (self.is_host != is_host || self.local_peer_id != local_peer_id);
        self.in_session = in_session;
        self.is_host = is_host;
        self.local_peer_id = local_peer_id;
        if !in_session {
            // Full campaign reset so state from an earlier session never carries into the next.
            self.settle_and_clear_all_throw_flights(g, false);
            self.settle_and_clear_all_prop_flights(g);
            self.destroy_all_remote_tethers(g);
            self.recently_cleared_tethers.clear();
            self.local_held_tether = None;
            self.local_held_tether_scan_accum_secs = 0.0;
            self.zones.clear();
            self.local_applied.clear();
            self.local_children.clear();
            self.seeded_from_disk.clear();
            self.zone_epoch = self.zone_epoch.wrapping_add(1);
            self.echo_suppression.clear();
            self.recently_deleted_guids.clear();
            self.deferred_held.clear();
            self.held_preview_ends.clear();
            self.pending_local_rpc_guids.clear();
            self.pending_adjustments.clear();
            self.pending_curve_refines.clear();
            self.pending_swing_settles.clear();
            self.active_throw_flights.clear();
            self.active_prop_flights.clear();
            self.pending_prop_finalizes.clear();
            self.pending_local_actor_reads.clear();
            self.pending_ue_ops.clear();
            self.pending_out_msgs.clear();
            self.incoming_snapshots.clear();
            self.local_held_guid = None;
            self.local_undo_stack.clear();
            self.actor_weaks.clear();
            self.actor_scan_done_this_tick = false;
            self.manager_weak = FWeakObjectPtr::INVALID;
        } else if role_or_peer_changed {
            // Host migration role flip: keep the campaign decoration graph (`zones`/`local_applied`),
            // while clearing transient network transfers, held locks, and cosmetic tethers.
            self.destroy_all_remote_tethers(g);
            self.local_held_tether = None;
            self.local_held_tether_scan_accum_secs = 0.0;
            self.echo_suppression.clear();
            self.deferred_held.clear();
            self.held_preview_ends.clear();
            self.pending_local_rpc_guids.clear();
            self.local_held_guid = None;
            self.pending_out_msgs.clear();
            self.incoming_snapshots.clear();
        }
    }

    pub fn set_local_zone(&mut self, location_id: &str) {
        let trimmed = location_id.trim();
        if trimmed.is_empty() || self.local_zone == trimmed {
            return;
        }
        if self.in_session {
            if let Some(prev) = self.local_held_tether.take() {
                let target = if self.is_host { None } else { Some(HOST_PEER_ID) };
                self.pending_out_msgs.push((
                    target,
                    NetMessage::PlayerHeldTether {
                        peer_id: self.local_peer_id,
                        active: false,
                        zone_id: prev.zone_id,
                        style_asset_path: String::new(),
                        anchor_pos: [0.0; 3],
                        palette: [0; 6],
                    },
                ));
            }
        } else {
            self.local_held_tether = None;
        }
        self.local_held_tether_scan_accum_secs = 0.0;
        self.destroy_all_remote_tethers(None);
        self.recently_cleared_tethers.clear();
        self.local_zone = trimmed.to_string();
        self.zone_epoch = self.zone_epoch.wrapping_add(1);
        self.manager_weak = FWeakObjectPtr::INVALID;
        self.actor_weaks.clear();
        self.actor_scan_done_this_tick = false;
        self.deferred_held.clear();
        self.held_preview_ends.clear();
        self.pending_local_rpc_guids.clear();
        self.local_held_guid = None;
        self.pending_prop_finalizes.clear();
        self.pending_local_actor_reads.clear();
        self.pending_ue_ops.clear();
        self.pending_adjustments.clear();
        self.pending_curve_refines.clear();
        self.pending_swing_settles.clear();
        self.active_throw_flights.clear();
        self.active_prop_flights.clear();
        self.echo_suppression.clear();
        self.recently_deleted_guids.clear();
        self.local_undo_stack.clear();
        if self.is_host {
            self.seed_zone_from_disk(trimmed);
        }
    }

    pub fn on_peer_disconnected(&mut self, peer_id: PeerId) {
        self.on_peer_disconnected_ue(None, peer_id);
    }

    pub fn on_peer_disconnected_ue(&mut self, g: Option<&EngineGlobals>, peer_id: PeerId) {
        for dag in self.zones.values_mut() {
            dag.set_held_guid(peer_id, None);
        }
        if let Some(old) = self.remote_held_tethers.remove(&peer_id) {
            self.queue_or_destroy_cosmetic_actor(g, old.actor_weak);
        }
        self.recently_cleared_tethers.remove(&peer_id);
        let peer_flight_guids: Vec<Guid> = self
            .active_throw_flights
            .iter()
            .filter(|(_, f)| f.author_peer == peer_id)
            .map(|(&guid, _)| guid)
            .collect();
        for guid in peer_flight_guids {
            if let Some(flight) = self.active_throw_flights.remove(&guid) {
                self.finish_and_sleep_throw_flight(g, guid, flight, true);
            }
        }
        let peer_prop_flight_guids: Vec<Guid> = self
            .active_prop_flights
            .iter()
            .filter(|(_, f)| f.author_peer == peer_id)
            .map(|(&guid, _)| guid)
            .collect();
        for guid in peer_prop_flight_guids {
            if let Some(flight) = self.active_prop_flights.remove(&guid) {
                self.finish_prop_flight(g, guid, flight);
            }
        }
        // If the Host drops mid-snapshot transfer, discard partial inbound buffers right away.
        if !self.is_host && peer_id == HOST_PEER_ID {
            self.incoming_snapshots.clear();
        }
    }

    /// Settles & sleeps active remote throw flights and clears cosmetic tethers whenever local
    /// cutscenes or wardrobe previews hide remote players.
    pub fn on_scene_hide_changed(&mut self, g: Option<&EngineGlobals>, hidden: bool) {
        if !hidden {
            return;
        }
        self.destroy_all_remote_tethers(g);
        self.recently_cleared_tethers.clear();
        self.settle_and_clear_all_throw_flights(g, true);
        self.settle_and_clear_all_prop_flights(g);
    }

    /// Seeds `zones[location_id]` from the active co-op campaign's `Save_Level_C` GVAS file on disk
    /// (allowing Host to send canonical snapshots even for zones the Host hasn't visited yet!).
    /// Never falls back to the stock solo `SaveGames` directory.
    pub fn seed_zone_from_disk(&mut self, location_id: &str) -> usize {
        if location_id.is_empty() || self.seeded_from_disk.contains(location_id) {
            return 0;
        }
        let Some(prefix) = save_isolation::active_rel_prefix() else {
            return 0;
        };
        let search_dir = save_isolation::resolve_save_games_dir().join(prefix);
        self.seed_zone_from_dir(location_id, &search_dir)
    }

    pub fn local_zone(&self) -> &str {
        &self.local_zone
    }

    pub fn incoming_snapshot_buffered_bytes(&self) -> usize {
        self.incoming_snapshots
            .values()
            .flat_map(|x| x.chunks.values())
            .map(Vec::len)
            .sum()
    }

    pub fn incoming_snapshots_len(&self) -> usize {
        self.incoming_snapshots.len()
    }

    pub fn pending_adjustments_len(&self) -> usize {
        self.pending_adjustments.len()
    }

    pub fn pending_curve_refines_len(&self) -> usize {
        self.pending_curve_refines.len()
    }

    pub fn pending_prop_finalizes_len(&self) -> usize {
        self.pending_prop_finalizes.len()
    }

    pub fn pending_ue_ops_len(&self) -> usize {
        self.pending_ue_ops.len()
    }

    pub fn pending_swing_settles_len(&self) -> usize {
        self.pending_swing_settles.len()
    }

    pub fn active_throw_flights_len(&self) -> usize {
        self.active_throw_flights.len()
    }

    pub fn active_prop_flights_len(&self) -> usize {
        self.active_prop_flights.len()
    }

    pub fn active_throw_flight_stage(&self, guid: Guid) -> Option<ThrowFlightStage> {
        self.active_throw_flights.get(&guid).map(|f| f.stage)
    }

    pub fn throw_flights_started(&self) -> u64 {
        self.throw_flights_started
    }

    pub fn active_remote_held_tethers_len(&self) -> usize {
        self.remote_held_tethers.len()
    }

    pub fn remote_held_tether_phase(&self, peer_id: PeerId) -> Option<HeldTetherPhase> {
        self.remote_held_tethers.get(&peer_id).map(|t| t.phase)
    }

    pub fn live_remote_cables_len(&self) -> usize {
        self.active_throw_flights.len() + self.remote_held_tethers.len()
    }

    pub fn local_held_tether_active(&self) -> bool {
        self.local_held_tether.is_some()
    }

    pub fn remote_tether_phase2_handoffs(&self) -> u64 {
        self.remote_tether_phase2_handoffs
    }

    pub fn echo_suppression_len(&self) -> usize {
        self.echo_suppression.len()
    }

    pub fn local_applied_total(&self) -> usize {
        self.local_applied.values().map(BTreeMap::len).sum()
    }

    pub fn local_children_total(&self) -> usize {
        self.local_children
            .values()
            .flat_map(HashMap::values)
            .map(HashSet::len)
            .sum()
    }

    pub fn zones_len(&self) -> usize {
        self.zones.len()
    }

    pub fn seeded_from_disk_len(&self) -> usize {
        self.seeded_from_disk.len()
    }

    pub fn zone_dag(&self, location_id: &str) -> Option<&ZoneDecDag> {
        self.zones.get(location_id)
    }

    fn is_recently_deleted(&self, guid: Guid) -> bool {
        if guid.is_zero() {
            return false;
        }
        self.recently_deleted_guids
            .get(&guid.to_hex())
            .is_some_and(|&rem| rem > 0.0)
    }

    fn mark_recently_deleted(&mut self, guid: Guid) {
        if !guid.is_zero() {
            self.recently_deleted_guids
                .insert(guid.to_hex(), RECENTLY_DELETED_TTL_SECS);
        }
    }

    fn clear_recently_deleted(&mut self, guid: Guid) {
        if !guid.is_zero() {
            self.recently_deleted_guids.remove(&guid.to_hex());
        }
    }

    fn purge_queued_ops_for_guids(&mut self, zone: &str, guids: &[Guid], keep_destroy_ops: bool) {
        if guids.is_empty() {
            return;
        }
        let deleted_weaks: Vec<FWeakObjectPtr> = guids
            .iter()
            .filter_map(|g| self.actor_weaks.get(g).copied())
            .filter(|w| !w.is_explicitly_null())
            .collect();
        self.pending_adjustments
            .retain(|p| !(p.location_id == zone && guids.contains(&p.guid)));
        self.pending_curve_refines
            .retain(|p| !(p.location_id == zone && guids.contains(&p.guid)));
        self.pending_swing_settles
            .retain(|p| !(p.location_id == zone && guids.contains(&p.guid)));
        self.active_throw_flights
            .retain(|guid, f| !(f.location_id == zone && guids.contains(guid)));
        self.active_prop_flights
            .retain(|guid, f| !(f.location_id == zone && guids.contains(guid)));
        self.pending_prop_finalizes
            .retain(|p| !(p.location_id == zone && guids.contains(&p.record.guid)));
        self.pending_local_actor_reads.retain(|r| {
            if r.location_id != zone {
                return true;
            }
            if r.known_guid.is_some_and(|kg| guids.contains(&kg)) {
                return false;
            }
            if !r.actor_weak.is_explicitly_null() && deleted_weaks.contains(&r.actor_weak) {
                return false;
            }
            true
        });
        for g in guids {
            self.deferred_held.remove(g);
            self.held_preview_ends.remove(g);
            if !keep_destroy_ops {
                self.pending_local_rpc_guids.remove(g);
            }
            self.mark_recently_deleted(*g);
        }
        self.pending_ue_ops.retain(|op| match op {
            PendingUeDecOp::Spawn {
                zone: z, record, ..
            } => !(z == zone && guids.contains(&record.guid)),
            PendingUeDecOp::RefineCurve { zone: z, guid, .. }
            | PendingUeDecOp::ApplyAdjustment { zone: z, guid, .. } => {
                !(z == zone && guids.contains(guid))
            }
            PendingUeDecOp::Destroy { zone: z, guid, .. } => {
                keep_destroy_ops || !(z == zone && guids.contains(guid))
            }
        });
    }

    /// Testable directory-scoped GVAS disk zone seeder.
    pub fn seed_zone_from_dir(&mut self, location_id: &str, save_dir: &Path) -> usize {
        if location_id.is_empty() || self.seeded_from_disk.contains(location_id) {
            return 0;
        }
        self.seeded_from_disk.insert(location_id.to_string());
        let Some(sav_path) = find_level_sav_for_location(save_dir, location_id) else {
            return 0;
        };
        let Ok(bytes) = std::fs::read(&sav_path) else {
            return 0;
        };
        match self.seed_zone_from_gvas_bytes(location_id, &bytes) {
            Ok(n) => {
                logger::info(
                    "DEC_DISK_SEED",
                    &format!("zone={location_id} file={} records={n}", sav_path.display()),
                );
                n
            }
            Err(err) => {
                logger::warn(
                    "DEC_DISK_SEED",
                    &format!("zone={location_id} file={} err=\"{err}\"", sav_path.display()),
                );
                0
            }
        }
    }

    /// Parses raw `Save_Level_C` GVAS bytes into `zones[location_id]`.
    pub fn seed_zone_from_gvas_bytes(
        &mut self,
        location_id: &str,
        bytes: &[u8],
    ) -> Result<usize, String> {
        let records = parse_level_gvas_decorations(bytes)?;
        let count = records.len();
        let dag = self
            .zones
            .entry(location_id.to_string())
            .or_insert_with(|| ZoneDecDag::new(location_id));
        if dag.is_empty() && count > 0 {
            dag.seed_from_records(records);
            self.disk_zones_seeded = self.disk_zones_seeded.saturating_add(1);
        }
        self.seeded_from_disk.insert(location_id.to_string());
        Ok(count)
    }

    fn enqueue_local_actor_read(
        &mut self,
        g: &EngineGlobals,
        zone: &str,
        actor: *mut UObject,
        known_guid: Option<Guid>,
        delay_secs: f32,
    ) {
        let preview_end = known_guid.and_then(|kg| self.held_preview_ends.get(&kg).copied());
        self.enqueue_local_actor_read_with_options(
            g,
            zone,
            actor,
            known_guid,
            delay_secs,
            preview_end,
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_local_actor_read_with_options(
        &mut self,
        g: &EngineGlobals,
        zone: &str,
        actor: *mut UObject,
        known_guid: Option<Guid>,
        delay_secs: f32,
        held_preview_end: Option<[f64; 3]>,
        require_cable_stability: bool,
    ) {
        if zone.is_empty() || actor.is_null() {
            return;
        }
        if known_guid.is_some_and(|kg| self.is_recently_deleted(kg)) {
            return;
        }
        let weak = unsafe { ue_ui::make_weak(g, actor) };
        if weak.is_explicitly_null() {
            return;
        }
        if let Some(kg) = known_guid {
            if !kg.is_zero() {
                self.actor_weaks.insert(kg, weak);
            }
        }
        if let Some(existing) = self
            .pending_local_actor_reads
            .iter_mut()
            .find(|r| r.actor_weak == weak)
        {
            existing.zone_epoch = self.zone_epoch;
            existing.location_id = zone.to_string();
            if known_guid.is_some() {
                existing.known_guid = known_guid;
            }
            if existing.held_preview_end.is_none() {
                existing.held_preview_end = held_preview_end;
            }
            existing.require_cable_stability |= require_cable_stability;
            existing.delay_secs = existing.delay_secs.min(delay_secs);
            existing.elapsed_secs = 0.0;
        } else if self.pending_local_actor_reads.len() < 64 {
            self.pending_local_actor_reads.push(PendingLocalActorRead {
                zone_epoch: self.zone_epoch,
                location_id: zone.to_string(),
                actor_weak: weak,
                known_guid,
                delay_secs,
                elapsed_secs: 0.0,
                prev_cable_endpoints: None,
                held_preview_end,
                require_cable_stability,
            });
        }
    }

    fn handle_local_destroy_event(&mut self, zone: &str, guid: Guid) -> bool {
        if self.is_echo_suppressed(guid) {
            self.echo_suppressed = self.echo_suppressed.saturating_add(1);
            return false;
        }
        // Immediate cancel cleanup: if the destroyed actor is our active local held tether,
        // clear it and emit `PlayerHeldTether(active=false)` immediately without settle grace.
        if self
            .local_held_tether
            .as_ref()
            .is_some_and(|cur| cur.actor_guid == Some(guid))
        {
            if let Some(prev) = self.local_held_tether.take() {
                if self.in_session {
                    let target = if self.is_host {
                        None
                    } else {
                        Some(HOST_PEER_ID)
                    };
                    self.pending_out_msgs.push((
                        target,
                        NetMessage::PlayerHeldTether {
                            peer_id: self.local_peer_id,
                            active: false,
                            zone_id: prev.zone_id,
                            style_asset_path: String::new(),
                            anchor_pos: [0.0; 3],
                            palette: [0; 6],
                        },
                    ));
                }
            }
        }
        if self.local_held_guid == Some(guid) {
            self.purge_queued_ops_for_guids(zone, &[guid], false);
            self.actor_weaks.remove(&guid);
            return false;
        }
        self.purge_queued_ops_for_guids(zone, &[guid], false);
        let mut queued = Vec::new();
        let ok = self
            .submit_local_edit(
                None,
                zone,
                guid,
                DecEditOp::Delete {
                    cascade_children: true,
                },
                false,
                &mut queued,
            )
            .is_ok();
        self.pending_out_msgs.extend(queued);
        ok
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_local_upsert_event(
        &mut self,
        g: Option<&EngineGlobals>,
        zone: &str,
        rec: DecorationRecord,
        actor_ptr: *mut UObject,
        actor_finalized: Option<bool>,
        local_pawn_pos: Option<[f32; 3]>,
        is_throw: bool,
    ) -> bool {
        if self.is_echo_suppressed(rec.guid) || self.active_prop_flights.contains_key(&rec.guid) {
            self.echo_suppressed = self.echo_suppressed.saturating_add(1);
            return false;
        }
        if self.is_recently_deleted(rec.guid) {
            return false;
        }
        if self.local_held_guid == Some(rec.guid) {
            if is_cable_record(&rec)
                && is_finite_vec3_f64(rec.end_location)
                && !is_origin(rec.end_location)
            {
                self.held_preview_ends.insert(rec.guid, rec.end_location);
            }
            self.deferred_held.insert(rec.guid, rec);
            return false;
        }
        if is_prop_or_ornament_record(&rec) {
            let needs_settle = is_origin(rec.start_translation)
                || actor_finalized == Some(false)
                || (g.is_some()
                    && (is_throw
                        || (!actor_ptr.is_null()
                            && unsafe {
                                !is_prop_actor_landed(
                                    read_prop_live_settle_probe_ue(g.unwrap(), actor_ptr, &rec),
                                    0.0,
                                )
                            })));
            if needs_settle {
                self.enqueue_prop_finalize(zone, rec);
                return false;
            }
        }
        if is_cable_record(&rec) {
            let unready = is_unready_or_invalid_cable_record(&rec, actor_finalized, local_pawn_pos);
            let has_pending_read = self
                .pending_local_actor_reads
                .iter()
                .any(|r| r.known_guid == Some(rec.guid));
            let matches_preview_end = self
                .held_preview_ends
                .get(&rec.guid)
                .is_some_and(|prev| dist3(rec.end_location, *prev) <= CABLE_STABILITY_ENDPOINT_TOL_CM);
            // Live cable throws/in-flight updates must settle through `PendingLocalActorRead`
            // so stale `t_lmb1` preview endpoints never commit before End #2 impacts.
            if unready || (g.is_some() && !actor_ptr.is_null() && (is_throw || has_pending_read || matches_preview_end)) {
                if let Some(g_ref) = g {
                    if !actor_ptr.is_null() {
                        let preview_end = self.held_preview_ends.get(&rec.guid).copied().or_else(|| {
                            (is_throw
                                && is_finite_vec3_f64(rec.end_location)
                                && !is_origin(rec.end_location))
                                .then_some(rec.end_location)
                        });
                        self.enqueue_local_actor_read_with_options(
                            g_ref,
                            zone,
                            actor_ptr,
                            Some(rec.guid),
                            0.15,
                            preview_end,
                            true,
                        );
                    }
                }
                return false;
            }
        }
        let mut queued = Vec::new();
        let ok = self
            .submit_local_upsert(None, zone, rec, is_throw, false, &mut queued)
            .is_ok();
        self.pending_out_msgs.extend(queued);
        ok
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_deferred_held_release(
        &mut self,
        zone: &str,
        released: Guid,
        actor_alive: Option<bool>,
        actor_finalized: Option<bool>,
        local_pawn_pos: Option<[f32; 3]>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> bool {
        let Some(rec) = self.deferred_held.remove(&released) else {
            return false;
        };
        if self.is_recently_deleted(released) || actor_alive == Some(false) {
            return false;
        }
        if is_prop_or_ornament_record(&rec)
            && (is_origin(rec.start_translation) || actor_finalized == Some(false))
        {
            self.enqueue_prop_finalize(zone, rec);
            return false;
        }
        if is_cable_record(&rec)
            && is_unready_or_invalid_cable_record(&rec, actor_finalized, local_pawn_pos)
        {
            return false;
        }
        self.submit_local_upsert(None, zone, rec, true, false, out_msgs)
            .is_ok()
    }

    /// `UObject::ProcessEvent` observer for `BP_DecorationManager_C` mutations.
    /// Never suppresses native local execution (`returns false`); queues validated deltas onto `pending_out_msgs`.
    pub fn on_process_event(
        &mut self,
        g: &EngineGlobals,
        obj: *mut c_void,
        func_name: &str,
        parms: *mut c_void,
    ) -> bool {
        if !self.in_session || self.is_replaying || is_in_mod_call() || obj.is_null() {
            return false;
        }
        if matches!(
            func_name,
            "UpdateDecorationInfoInManager" | "SetAttachmentFinalized"
        ) {
            if !self.local_zone.is_empty() {
                let uobj = obj as *mut UObject;
                if self.is_cosmetic_tether_actor(g, uobj) {
                    return false;
                }
                let known_guid = unsafe { read_actor_dec_guid(g, uobj) };
                if known_guid.is_some_and(|kg| {
                    self.is_recently_deleted(kg) || self.active_prop_flights.contains_key(&kg)
                }) {
                    return false;
                }
                let zone = self.local_zone.clone();
                self.enqueue_local_actor_read(g, &zone, uobj, known_guid, 0.08);
            }
            return false;
        }
        if !matches!(
            func_name,
            "SpawnAndRegisterDecorationV2"
                | "UpdateDecorationInfo"
                | "UpdateDecorationStyle"
                | "SwapDecoration"
                | "AddDecUserAdjustment"
                | "DestroyDecoration"
        ) {
            return false;
        }

        let uobj = obj as *mut UObject;
        unsafe {
            if !is_decoration_manager_obj(g, uobj) {
                return false;
            }
            self.manager_weak = ue_ui::make_weak(g, uobj);
        }

        if self.local_zone.is_empty() || parms.is_null() {
            return false;
        }

        let zone = self.local_zone.clone();
        unsafe {
            match func_name {
                "DestroyDecoration" => {
                    if let Some(guid) = extract_first_guid_from_parms(g, uobj, func_name, parms) {
                        let _ = self.handle_local_destroy_event(&zone, guid);
                    }
                }
                "AddDecUserAdjustment" => {
                    if let Some((guid, kind, data)) =
                        extract_adjustment_from_parms(g, uobj, func_name, parms)
                    {
                        if self.is_echo_suppressed(guid) {
                            self.echo_suppressed = self.echo_suppressed.saturating_add(1);
                            return false;
                        }
                        if self.is_recently_deleted(guid) {
                            return false;
                        }
                        if self.local_held_guid == Some(guid) {
                            if let Some(rec) = self.deferred_held.get_mut(&guid) {
                                rec.adjustments.insert(kind, data);
                            }
                            return false;
                        }
                        let mut queued = Vec::new();
                        let _ = self.submit_local_edit(
                            None,
                            &zone,
                            guid,
                            DecEditOp::ApplyAdjustment { kind, data },
                            false,
                            &mut queued,
                        );
                        self.pending_out_msgs.extend(queued);
                    }
                }
                "SpawnAndRegisterDecorationV2"
                | "UpdateDecorationInfo"
                | "UpdateDecorationStyle"
                | "SwapDecoration" => {
                    if let Some((rec, actor_ptr)) =
                        extract_decoration_record_from_parms(g, uobj, func_name, parms)
                    {
                        if !actor_ptr.is_null() {
                            self.actor_weaks
                                .insert(rec.guid, ue_ui::make_weak(g, actor_ptr));
                        }
                        let effective_actor = if !actor_ptr.is_null() {
                            actor_ptr
                        } else {
                            self.actor_weaks
                                .get(&rec.guid)
                                .copied()
                                .and_then(|w| ue_ui::resolve_weak(g, w))
                                .unwrap_or(core::ptr::null_mut())
                        };
                        let actor_finalized = read_actor_attachment_finalized(g, effective_actor);
                        let local_pawn_pos = if is_cable_record(&rec) {
                            read_local_pawn_pos(g)
                        } else {
                            None
                        };
                        let is_throw = func_name == "SpawnAndRegisterDecorationV2";
                        let _ = self.handle_local_upsert_event(
                            Some(g),
                            &zone,
                            rec,
                            effective_actor,
                            actor_finalized,
                            local_pawn_pos,
                            is_throw,
                        );
                    }
                }
                _ => {}
            }
        }
        false
    }

    pub fn on_net_message(
        &mut self,
        g: Option<&EngineGlobals>,
        from: PeerId,
        msg: &NetMessage,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> bool {
        self.on_net_message_with_hand_origin(g, from, msg, None, out_msgs)
    }

    /// Processes an inbound decoration network message, optionally carrying the throwing peer's
    /// live visible same-zone hand origin `(author_peer_id, hand_pos)` so live incremental remote
    /// cable `Upsert`s animate smoothly from hand -> house without altering wire state.
    pub fn on_net_message_with_hand_origin(
        &mut self,
        g: Option<&EngineGlobals>,
        from: PeerId,
        msg: &NetMessage,
        author_hand_origin: Option<(PeerId, [f32; 3])>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> bool {
        if !self.in_session {
            return false;
        }
        match msg {
            NetMessage::PlayerHeldTether {
                peer_id,
                active,
                zone_id,
                style_asset_path,
                anchor_pos,
                palette,
            } => {
                // On Host, stamp sender identity from transport `from` to prevent spoofing;
                // on Guest, only accept Host-relayed tether packets.
                if !self.is_host && from != HOST_PEER_ID {
                    return true;
                }
                let effective_peer = if self.is_host { from } else { *peer_id };
                if effective_peer == self.local_peer_id || !is_finite_vec3_f32(*anchor_pos) {
                    return true;
                }
                if !*active
                    || self.local_zone.is_empty()
                    || zone_id != &self.local_zone
                {
                    if let Some(old) = self.remote_held_tethers.remove(&effective_peer) {
                        let live_snapshot = g.and_then(|g_ref| {
                            snapshot_weak_cable_particles_f32_ue(g_ref, old.cable_weak)
                        });
                        if !*active
                            && old.zone_epoch == self.zone_epoch
                            && old.zone_id == self.local_zone
                            && !self.local_zone.is_empty()
                        {
                            self.recently_cleared_tethers.insert(
                                effective_peer,
                                RecentlyClearedTether {
                                    zone_epoch: old.zone_epoch,
                                    zone_id: old.zone_id,
                                    anchor_pos: old.anchor_pos,
                                    last_hand_pos: old.last_hand_pos,
                                    last_live_particles: live_snapshot,
                                    elapsed_secs: 0.0,
                                },
                            );
                        }
                        self.queue_or_destroy_cosmetic_actor(g, old.actor_weak);
                    }
                    return true;
                }
                if is_origin_f32(*anchor_pos)
                    || (anchor_pos[0] as f64).abs() > MAX_DECORATION_COORD_CM
                    || (anchor_pos[1] as f64).abs() > MAX_DECORATION_COORD_CM
                    || (anchor_pos[2] as f64).abs() > MAX_DECORATION_COORD_CM
                {
                    return true;
                }
                // Preserve any `recently_cleared_tethers` entry whose anchor is > 200 cm away from
                // the new active tether (chained throw whose prior cable commit is still settling).
                if let Some(rc) = self.recently_cleared_tethers.get(&effective_peer) {
                    if dist3_f32(rc.anchor_pos, *anchor_pos)
                        <= REMOTE_TETHER_PHASE2_HANDOFF_RADIUS_CM as f32
                    {
                        self.recently_cleared_tethers.remove(&effective_peer);
                    }
                }
                let clean_style = if is_valid_decoration_style_path(style_asset_path) {
                    style_asset_path.clone()
                } else {
                    DEFAULT_HELD_TETHER_STYLE_PATH.to_string()
                };
                if !self.remote_held_tethers.contains_key(&effective_peer) {
                    self.enforce_live_remote_cable_cap(g, 1);
                }
                let incoming_hand = author_hand_origin
                    .filter(|(peer, pos)| {
                        *peer == effective_peer && is_valid_throw_origin(*pos, *anchor_pos)
                    })
                    .map(|(_, pos)| pos);
                let mut reused_actor = FWeakObjectPtr::INVALID;
                let mut reused_cable = FWeakObjectPtr::INVALID;
                let mut reused_span = 0.0_f32;
                let mut reused_hand = incoming_hand;
                let mut reused_driven_end = None;
                let mut reused_rebuild_cd = 0.0_f64;
                let mut phase = HeldTetherPhase::Throw1Flight;
                let mut throw1_start_pos = incoming_hand.unwrap_or([0.0; 3]);
                let mut throw1_elapsed_secs = 0.0_f64;
                let mut throw1_duration_secs = incoming_hand
                    .map(|h| vanilla_throw_flight_duration_secs(h, *anchor_pos, false))
                    .unwrap_or(0.0);
                let mut relaunch_throw1_pending = false;

                if let Some(prev) = self.remote_held_tethers.remove(&effective_peer) {
                    if reused_hand.is_none() {
                        reused_hand = prev.last_hand_pos;
                    }
                    let anchor_dist = dist3_f32(prev.anchor_pos, *anchor_pos);
                    if prev.zone_epoch == self.zone_epoch
                        && prev.zone_id == self.local_zone
                        && !self.local_zone.is_empty()
                        && anchor_dist > REMOTE_TETHER_PHASE2_HANDOFF_RADIUS_CM as f32
                    {
                        let live_snapshot = g.and_then(|g_ref| {
                            snapshot_weak_cable_particles_f32_ue(g_ref, prev.cable_weak)
                        });
                        self.recently_cleared_tethers.insert(
                            effective_peer,
                            RecentlyClearedTether {
                                zone_epoch: prev.zone_epoch,
                                zone_id: prev.zone_id.clone(),
                                anchor_pos: prev.anchor_pos,
                                last_hand_pos: prev.last_hand_pos,
                                last_live_particles: live_snapshot,
                                elapsed_secs: 0.0,
                            },
                        );
                    }
                    if prev.zone_epoch == self.zone_epoch
                        && prev.zone_id == *zone_id
                        && prev.style_asset_path == clean_style
                    {
                        reused_actor = prev.actor_weak;
                        reused_cable = prev.cable_weak;
                        reused_span = prev.spawned_span_cm;
                        reused_rebuild_cd = prev.span_rebuild_cooldown_secs;
                        if anchor_dist <= REMOTE_TETHER_ANCHOR_RELAUNCH_CM {
                            // Keep existing persistent actor & live phase uninterrupted (zero churn).
                            phase = prev.phase;
                            throw1_start_pos = prev.throw1_start_pos;
                            throw1_elapsed_secs = prev.throw1_elapsed_secs;
                            throw1_duration_secs = prev.throw1_duration_secs;
                            relaunch_throw1_pending = prev.relaunch_throw1_pending;
                            reused_driven_end = prev.last_driven_end_pos;
                        } else if prev.phase == HeldTetherPhase::Throw1Flight {
                            // Smooth in-flight retarget while Throw #1 is still airborne: update
                            // `anchor_pos` continuously without collapsing particles back to hand.
                            phase = HeldTetherPhase::Throw1Flight;
                            throw1_start_pos = prev.throw1_start_pos;
                            throw1_elapsed_secs = prev.throw1_elapsed_secs;
                            let retarget_start = if !is_origin_f32(prev.throw1_start_pos)
                                && is_finite_vec3_f32(prev.throw1_start_pos)
                            {
                                prev.throw1_start_pos
                            } else {
                                reused_hand.unwrap_or(prev.throw1_start_pos)
                            };
                            throw1_duration_secs = vanilla_throw_flight_duration_secs(
                                retarget_start,
                                *anchor_pos,
                                false,
                            )
                            .max((prev.throw1_elapsed_secs as f32) + 0.05)
                            .min(THROW1_FLIGHT_MAX_SECS + 0.05);
                            relaunch_throw1_pending = false;
                            reused_driven_end = prev.last_driven_end_pos;
                        } else {
                            // Same style, genuinely new anchor after landing (`HeldLive`, > 40 cm):
                            // reuse persistent actor in-place and launch a fresh Throw #1 fly-out.
                            phase = HeldTetherPhase::Throw1Flight;
                            relaunch_throw1_pending = !reused_actor.is_explicitly_null();
                            if let Some(h) = reused_hand.filter(|h| is_valid_throw_origin(*h, *anchor_pos)) {
                                throw1_start_pos = h;
                                throw1_duration_secs =
                                    vanilla_throw_flight_duration_secs(h, *anchor_pos, false);
                            }
                        }
                    } else {
                        self.queue_or_destroy_cosmetic_actor(g, prev.actor_weak);
                    }
                }
                self.remote_held_tethers.insert(
                    effective_peer,
                    RemoteHeldTether {
                        zone_epoch: self.zone_epoch,
                        zone_id: zone_id.clone(),
                        style_asset_path: clean_style,
                        anchor_pos: *anchor_pos,
                        palette: *palette,
                        phase,
                        throw1_start_pos,
                        throw1_elapsed_secs,
                        throw1_duration_secs,
                        relaunch_throw1_pending,
                        last_rx_elapsed: 0.0,
                        span_rebuild_cooldown_secs: reused_rebuild_cd,
                        spawned_span_cm: reused_span,
                        last_hand_pos: reused_hand,
                        last_driven_end_pos: reused_driven_end,
                        actor_weak: reused_actor,
                        cable_weak: reused_cable,
                    },
                );
                true
            }
            NetMessage::DecHeldLock {
                peer_id,
                location_id,
                held_guid,
            } => {
                if !self.is_host && from != HOST_PEER_ID {
                    return true;
                }
                let effective_peer = if self.is_host { from } else { *peer_id };
                let dag = self
                    .zones
                    .entry(location_id.clone())
                    .or_insert_with(|| ZoneDecDag::new(location_id.as_str()));
                dag.set_held_guid(effective_peer, *held_guid);
                if self.is_host {
                    out_msgs.push((
                        None,
                        NetMessage::DecHeldLock {
                            peer_id: effective_peer,
                            location_id: location_id.clone(),
                            held_guid: *held_guid,
                        },
                    ));
                }
                true
            }
            NetMessage::DecEditReq {
                location_id,
                guid,
                op,
            } => {
                if !self.is_host {
                    return true;
                }
                if !is_finite_dec_edit_op(op) {
                    self.commits_rejected = self.commits_rejected.saturating_add(1);
                    return true;
                }
                self.seed_zone_from_disk(location_id);
                // Compute cascade descendants before `apply_edit` removes them from the graph.
                let cascade_guids = self.affected_guids_for_op(location_id, *guid, op);
                let res = {
                    let dag = self
                        .zones
                        .entry(location_id.clone())
                        .or_insert_with(|| ZoneDecDag::new(location_id.as_str()));
                    dag.apply_edit(from, *guid, op)
                };
                match res {
                    Ok(zone_rev) => {
                        self.commits_applied = self.commits_applied.saturating_add(1);
                        if matches!(op, DecEditOp::Delete { .. }) {
                            self.purge_queued_ops_for_guids(
                                location_id,
                                &cascade_guids,
                                g.is_some(),
                            );
                        }
                        if from != self.local_peer_id {
                            self.apply_undo_guard(g, &cascade_guids);
                        }
                        if location_id == &self.local_zone {
                            let throw_origin = self.consume_remote_tether_for_throw(
                                g,
                                from,
                                location_id,
                                op,
                                author_hand_origin,
                            );
                            if g.is_some() {
                                self.enqueue_commit_for_paced_ue_with_origin(
                                    location_id,
                                    *guid,
                                    op,
                                    throw_origin,
                                );
                            } else {
                                self.replay_commit_to_local(
                                    g,
                                    location_id,
                                    *guid,
                                    op,
                                    throw_origin,
                                );
                            }
                        }
                        out_msgs.push((
                            None,
                            NetMessage::DecEditCommit {
                                location_id: location_id.clone(),
                                zone_rev,
                                author_peer: from,
                                guid: *guid,
                                op: op.clone(),
                            },
                        ));
                    }
                    Err(err) => {
                        self.commits_rejected = self.commits_rejected.saturating_add(1);
                        logger::warn(
                            "DEC_EDIT_REJECT",
                            &format!("from={from} zone={location_id} guid={guid} err=\"{err}\""),
                        );
                    }
                }
                true
            }
            NetMessage::DecEditCommit {
                location_id,
                zone_rev: _,
                author_peer,
                guid,
                op,
            } => {
                // Host-authoritative commit: guests only accept commits from `HOST_PEER_ID`.
                if self.is_host || from != HOST_PEER_ID {
                    self.commits_rejected = self.commits_rejected.saturating_add(1);
                    return true;
                }
                if !is_finite_dec_edit_op(op) {
                    self.commits_rejected = self.commits_rejected.saturating_add(1);
                    return true;
                }
                let cascade_guids = self.affected_guids_for_op(location_id, *guid, op);
                let applied = {
                    let dag = self
                        .zones
                        .entry(location_id.clone())
                        .or_insert_with(|| ZoneDecDag::new(location_id.as_str()));
                    // Clear stale foreign holder on authoritative commit so guest mirror never rejects Host.
                    if let Some(holder) = dag.foreign_holder(*author_peer, *guid) {
                        dag.set_held_guid(holder, None);
                    }
                    dag.apply_edit(*author_peer, *guid, op).is_ok()
                };
                if applied {
                    self.commits_applied = self.commits_applied.saturating_add(1);
                    let is_self_author = *author_peer == self.local_peer_id;
                    // Consume `pending_local_rpc_guids` BEFORE `purge_queued_ops_for_guids` so
                    // Guest self-initiated deletes still run UE actor destruction.
                    let allow_self_rpc_replay = location_id == &self.local_zone
                        && is_self_author
                        && !matches!(op, DecEditOp::RefineCurve { .. })
                        && self.pending_local_rpc_guids.remove(guid);
                    if matches!(op, DecEditOp::Delete { .. }) {
                        self.purge_queued_ops_for_guids(location_id, &cascade_guids, g.is_some());
                    }
                    if *author_peer != self.local_peer_id {
                        self.apply_undo_guard(g, &cascade_guids);
                    }
                    if location_id == &self.local_zone {
                        if is_self_author && !allow_self_rpc_replay {
                            // Author's own edit echoed back by Host: mirror into `local_applied`
                            // ONLY (matching Host's `mirror_local_applied_only`). Never replay
                            // UE5 spawn/particle/adjustment/destroy ops or echo-suppression onto
                            // Guest's own simulating actor.
                            self.mirror_local_applied_only(location_id, *guid, op);
                        } else {
                            let throw_origin = self.consume_remote_tether_for_throw(
                                g,
                                *author_peer,
                                location_id,
                                op,
                                author_hand_origin,
                            );
                            if g.is_some() {
                                self.enqueue_commit_for_paced_ue_with_origin(
                                    location_id,
                                    *guid,
                                    op,
                                    throw_origin,
                                );
                            } else {
                                self.replay_commit_to_local(g, location_id, *guid, op, throw_origin);
                            }
                        }
                    }
                } else {
                    self.commits_rejected = self.commits_rejected.saturating_add(1);
                }
                true
            }
            NetMessage::ZoneSnapshotBegin {
                transfer_id,
                location_id,
                zone_rev,
                total_records,
                total_chunks,
            } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                if !self.incoming_snapshots.contains_key(transfer_id)
                    && self.incoming_snapshots.len() >= MAX_INCOMING_SNAPSHOTS
                {
                    if let Some((&oldest_id, _)) = self.incoming_snapshots.iter().max_by(|a, b| {
                        a.1.age_secs
                            .total_cmp(&b.1.age_secs)
                            .then_with(|| b.0.cmp(a.0))
                    }) {
                        self.incoming_snapshots.remove(&oldest_id);
                    }
                }
                self.incoming_snapshots.insert(
                    *transfer_id,
                    IncomingZoneSnapshot {
                        location_id: location_id.clone(),
                        zone_rev: *zone_rev,
                        total_records: *total_records,
                        total_chunks: *total_chunks,
                        chunks: BTreeMap::new(),
                        age_secs: 0.0,
                    },
                );
                true
            }
            NetMessage::ZoneSnapshotChunk {
                transfer_id,
                chunk_index,
                data,
            } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                let current_total = self.incoming_snapshot_buffered_bytes();
                if let Some(xfer) = self.incoming_snapshots.get_mut(transfer_id) {
                    if *chunk_index < xfer.total_chunks {
                        let replaced = xfer.chunks.get(chunk_index).map(Vec::len).unwrap_or(0);
                        let next_total = current_total
                            .saturating_sub(replaced)
                            .saturating_add(data.len());
                        if next_total > MAX_INCOMING_SNAPSHOT_TOTAL_BYTES {
                            logger::warn(
                                "DEC_SNAP_CAP",
                                &format!(
                                    "transfer={transfer_id} rejected_bytes={} cap={}",
                                    next_total, MAX_INCOMING_SNAPSHOT_TOTAL_BYTES
                                ),
                            );
                            return true;
                        }
                        xfer.chunks.insert(*chunk_index, data.clone());
                        xfer.age_secs = 0.0;
                    }
                }
                true
            }
            NetMessage::ZoneSnapshotEnd {
                transfer_id,
                location_id,
                zone_rev,
            } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                if let Some(xfer) = self.incoming_snapshots.remove(transfer_id) {
                    if xfer.location_id == *location_id && xfer.zone_rev == *zone_rev {
                        self.finish_incoming_snapshot(g, xfer);
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// Host builds and streams a zstd-compressed, parent-depth-sorted `ZoneSnapshot` for
    /// `location_id` to `target_peer` (automatically seeding from co-op `Save_Level_C` on disk if uncached).
    pub fn send_zone_snapshot_to_peer(
        &mut self,
        g: Option<&EngineGlobals>,
        target_peer: PeerId,
        location_id: &str,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        self.emit_zone_snapshot(g, Some(target_peer), location_id, out_msgs);
    }

    pub fn tick(
        &mut self,
        g: Option<&EngineGlobals>,
        dt: f32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        self.tick_with_peer_hand_lookup(g, dt, out_msgs, |_, _| None);
    }

    /// Game-thread decoration tick with an optional live peer hand-origin lookup for active
    /// remote live Verlet throw flights and held tethers (fast empty early-out when idle).
    pub fn tick_with_peer_hand_lookup<F>(
        &mut self,
        g: Option<&EngineGlobals>,
        dt: f32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        peer_hand_lookup: F,
    ) where
        F: FnMut(PeerId, &str) -> Option<[f32; 3]>,
    {
        self.tick_with_peer_hand_lookup_and_pause(g, dt, false, out_msgs, peer_hand_lookup);
    }

    /// Game-thread decoration tick with explicit `physics_paused` gating (freezes all remote
    /// throw-flight, post-landing swing, convergence blend, and held-tether clocks while the
    /// UE5 world is paused or in a loading screen).
    pub fn tick_with_peer_hand_lookup_and_pause<F>(
        &mut self,
        g: Option<&EngineGlobals>,
        dt: f32,
        physics_paused: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        mut peer_hand_lookup: F,
    ) where
        F: FnMut(PeerId, &str) -> Option<[f32; 3]>,
    {
        let dt = crate::sync::sanitize_dt(dt, 0.25);
        self.actor_scan_done_this_tick = false;

        // Drain outbound messages queued inside ProcessEvent hooks.
        if !self.pending_out_msgs.is_empty() {
            out_msgs.append(&mut self.pending_out_msgs);
        }

        // Fast empty early-out: tick active live Verlet throw flights BEFORE draining newly
        // queued spawns so freshly staged cables start cleanly at their launch origin on spawn frame.
        if !self.active_throw_flights.is_empty() && !physics_paused && dt > 0.0 {
            self.tick_active_throw_flights(g, dt, &mut peer_hand_lookup);
        }
        if !self.active_prop_flights.is_empty() && !physics_paused && dt > 0.0 {
            self.tick_active_prop_flights(g, dt);
        }

        // Bounded per-tick drain of remote UE5 decoration spawns/destroys/edits (Scenario 7 pacing).
        if !self.pending_ue_ops.is_empty() {
            let _ = self.drain_paced_ue_ops_with_lookup(
                g,
                MAX_REMOTE_UE_SPAWNS_PER_TICK,
                MAX_REMOTE_UE_OPS_PER_TICK,
                MAX_REMOTE_UE_REPLAY_BUDGET_MS,
                &mut peer_hand_lookup,
            );
        }

        // Decay 2.0s per-GUID echo suppression windows & 5.0s delete tombstones.
        self.echo_suppression.retain(|_, rem| {
            *rem -= dt;
            *rem > 0.0
        });
        self.recently_deleted_guids.retain(|_, rem| {
            *rem -= dt;
            *rem > 0.0
        });

        // Expire abandoned incoming snapshot transfers.
        self.incoming_snapshots.retain(|_, xfer| {
            xfer.age_secs += dt;
            xfer.age_secs < SNAPSHOT_TRANSFER_TTL_SECS
        });

        if let Some(g_ref) = g {
            if !self.pending_cosmetic_destroys.is_empty() {
                self.flush_pending_cosmetic_destroys(g_ref);
            }
        }

        if !self.in_session {
            if !self.remote_held_tethers.is_empty() {
                self.destroy_all_remote_tethers(g);
            }
            self.recently_cleared_tethers.clear();
            return;
        }

        let dt_f64 = dt as f64;
        if !self.recently_cleared_tethers.is_empty() {
            let cur_epoch = self.zone_epoch;
            let cur_zone = self.local_zone.as_str();
            self.recently_cleared_tethers.retain(|_, entry| {
                entry.elapsed_secs += dt_f64;
                entry.elapsed_secs < RECENTLY_CLEARED_TETHER_TTL_SECS
                    && entry.zone_epoch == cur_epoch
                    && !cur_zone.is_empty()
                    && entry.zone_id == cur_zone
            });
        }
        if let Some(g_ref) = g {
            self.tick_local_held_tether_ue(g_ref, dt_f64, out_msgs);
        }
        if !self.remote_held_tethers.is_empty() && !physics_paused && dt_f64 > 0.0 {
            self.tick_remote_held_tethers(g, dt_f64, &mut peer_hand_lookup);
        }

        // Track local pawn CurrentHeldDecoration transitions to filter in-hand previews.
        if let Some(g_ref) = g {
            let mut current_held = unsafe { read_local_held_decoration_guid(g_ref) };
            if let Some(hg) = current_held {
                if let Some(actor) = self.resolve_actor_for_guid(g_ref, hg) {
                    let finalized = unsafe { read_actor_attachment_finalized(g_ref, actor) };
                    let attached_to_pawn = unsafe { is_actor_attached_to_local_pawn(g_ref, actor) };
                    if should_clear_stuck_held_guid(finalized, attached_to_pawn) {
                        current_held = None;
                    }
                }
            }
            if current_held != self.local_held_guid {
                let prev = self.local_held_guid;
                self.local_held_guid = current_held;
                let zone = self.active_zone();
                out_msgs.push((
                    if self.is_host { None } else { Some(HOST_PEER_ID) },
                    NetMessage::DecHeldLock {
                        peer_id: self.local_peer_id,
                        location_id: zone.clone(),
                        held_guid: current_held,
                    },
                ));
                if let Some(new_held) = current_held {
                    if let Some(pawn) = unsafe { read_local_pawn_pos(g_ref) } {
                        let pawn_f64 = [pawn[0] as f64, pawn[1] as f64, pawn[2] as f64];
                        if is_finite_vec3_f64(pawn_f64) && !is_origin(pawn_f64) {
                            self.held_preview_ends.entry(new_held).or_insert(pawn_f64);
                        }
                    }
                }
                if let Some(released) = prev {
                    let local_pawn_pos = unsafe { read_local_pawn_pos(g_ref) };
                    let live_actor = self.resolve_actor_for_guid(g_ref, released);
                    let mut preview_end = self.held_preview_ends.remove(&released);
                    let deferred_is_cable = self
                        .deferred_held
                        .get(&released)
                        .is_some_and(is_cable_record);
                    let deferred_is_prop = self
                        .deferred_held
                        .get(&released)
                        .is_some_and(is_prop_or_ornament_record);
                    if deferred_is_cable {
                        if let Some(prev_rec) = self.deferred_held.remove(&released) {
                            if preview_end.is_none()
                                && is_finite_vec3_f64(prev_rec.end_location)
                                && !is_origin(prev_rec.end_location)
                            {
                                preview_end = Some(prev_rec.end_location);
                            }
                        }
                        // Live cables released via LMB #2 still have End #2 in flight: always wait
                        // for post-impact endpoint stability via `PendingLocalActorRead` instead of
                        // flushing a stale `t_lmb1` `EndLocation` on the release frame.
                        if !self.is_recently_deleted(released) {
                            if let Some(actor) = live_actor {
                                self.enqueue_local_actor_read_with_options(
                                    g_ref,
                                    &zone,
                                    actor,
                                    Some(released),
                                    0.15,
                                    preview_end,
                                    true,
                                );
                            }
                        }
                    } else if deferred_is_prop {
                        // Live props released via LMB are still flying in mid-air (`IsSimulatingPhysics=true`,
                        // `CanSleep1=false`, `scale=0.20..0.50`): always settle through `pending_prop_finalizes`
                        // until impact + wiggle/scale stability instead of snapshotting mid-flight!
                        if let Some(base_prop) = self.deferred_held.remove(&released) {
                            if !self.is_recently_deleted(released) && live_actor.is_some() {
                                self.enqueue_prop_finalize(&zone, base_prop);
                            }
                        }
                    } else if self.deferred_held.contains_key(&released) {
                        let actor_alive = Some(live_actor.is_some());
                        let actor_finalized = live_actor.and_then(|actor| unsafe {
                            read_actor_attachment_finalized(g_ref, actor)
                        });
                        if let Some(actor) = live_actor {
                            if let Some(fresh) = unsafe { read_actor_save_info(g_ref, actor) } {
                                if fresh.guid == released {
                                    self.deferred_held.insert(released, fresh);
                                }
                            }
                        }
                        let flushed = self.flush_deferred_held_release(
                            &zone,
                            released,
                            actor_alive,
                            actor_finalized,
                            local_pawn_pos,
                            out_msgs,
                        );
                        if !flushed && !self.is_recently_deleted(released) {
                            if let Some(actor) = live_actor {
                                self.enqueue_local_actor_read_with_options(
                                    g_ref,
                                    &zone,
                                    actor,
                                    Some(released),
                                    0.15,
                                    preview_end,
                                    true,
                                );
                            }
                        }
                    } else if !self.is_recently_deleted(released) {
                        if let Some(actor) = live_actor {
                            let maybe_prop = unsafe { read_actor_save_info(g_ref, actor) }
                                .filter(|r| r.guid == released && is_prop_or_ornament_record(r));
                            if let Some(prop_rec) = maybe_prop {
                                self.enqueue_prop_finalize(&zone, prop_rec);
                            } else {
                                self.enqueue_local_actor_read_with_options(
                                    g_ref,
                                    &zone,
                                    actor,
                                    Some(released),
                                    0.15,
                                    preview_end,
                                    true,
                                );
                            }
                        }
                    }
                }
            }
        }

        // Pump deferred post-attach actor `GetSaveInfo` reads for native player throws/edits.
        if !self.pending_local_actor_reads.is_empty() {
            let ready_reads = self.take_ready_local_actor_reads(dt);
            if let Some(g_ref) = g {
                for rd in ready_reads {
                    if rd.zone_epoch != self.zone_epoch
                        || (!self.local_zone.is_empty() && rd.location_id != self.local_zone)
                        || rd.known_guid.is_some_and(|kg| {
                            self.is_recently_deleted(kg)
                                || self.active_prop_flights.contains_key(&kg)
                        })
                    {
                        continue;
                    }
                    let Some(actor) = (unsafe { ue_ui::resolve_weak(g_ref, rd.actor_weak) }) else {
                        continue;
                    };
                    let mut rec_opt = unsafe { read_actor_save_info(g_ref, actor) };
                    let finalized = unsafe { actor_attachment_finalized(g_ref, actor) };
                    let attached_to_pawn = unsafe { is_actor_attached_to_local_pawn(g_ref, actor) };
                    if let Some(ref mut rec) = rec_opt {
                        if is_prop_or_ornament_record(rec) {
                            let already_committed = self
                                .local_applied
                                .get(&rd.location_id)
                                .and_then(|m| m.get(&rec.guid))
                                .is_some();
                            let pending_settle = self
                                .pending_prop_finalizes
                                .iter()
                                .any(|p| p.record.guid == rec.guid);
                            // Route all uncommitted or in-progress props through `pending_prop_finalizes`
                            // so mid-air `SetAttachmentFinalized` / `UpdateDecorationInfoInManager`
                            // callbacks NEVER commit a flying prop before impact + scale settlement.
                            if !already_committed || pending_settle {
                                if !self.is_echo_suppressed(rec.guid)
                                    && !self.active_prop_flights.contains_key(&rec.guid)
                                    && !self.is_recently_deleted(rec.guid)
                                {
                                    self.actor_weaks.insert(rec.guid, rd.actor_weak);
                                    self.enqueue_prop_finalize(&rd.location_id, rec.clone());
                                }
                                continue;
                            }
                            let probe =
                                unsafe { read_prop_live_settle_probe_ue(g_ref, actor, rec) };
                            if !is_prop_actor_landed(probe, PROP_IMPACT_FALLBACK_SECS) {
                                continue;
                            }
                            if let Some(enriched) =
                                unsafe { refresh_settled_prop_record_from_actor(g_ref, actor, rec) }
                            {
                                *rec = enriched;
                            }
                        }
                    }
                    let live_pts = unsafe {
                        resolve_cable_component(g_ref, actor)
                            .and_then(|cable| read_cable_component_particles(g_ref, cable))
                    };
                    let _ = self.process_ready_local_actor_read_with_live_particles(
                        g,
                        rd,
                        rec_opt,
                        finalized && !attached_to_pawn,
                        live_pts.as_deref(),
                        out_msgs,
                    );
                }
            }
        }

        // Poll pending unfinalized BP_Decoration_Prop_C / DS_Prop_* throws, waiting for ACTUAL
        // surface impact (`!IsSimulatingPhysics && (CanSleep1 || PlaceLocation!=0)`) plus
        // `PROP_TRANSFORM_STABLE_SECS` resting stability (location + rotation + scale) before
        // committing to peers so zero mid-flight tumbling/miniature props ever replicate!
        let cur_epoch = self.zone_epoch;
        let mut ready_props = Vec::new();
        let mut kept_props = Vec::new();
        for mut pf in std::mem::take(&mut self.pending_prop_finalizes) {
            if pf.zone_epoch != cur_epoch
                || (!self.local_zone.is_empty() && pf.location_id != self.local_zone)
                || self.is_recently_deleted(pf.record.guid)
                || self.is_echo_suppressed(pf.record.guid)
                || self.active_prop_flights.contains_key(&pf.record.guid)
            {
                continue;
            }
            pf.elapsed_secs += dt;
            let settled_rec = if let Some(g_ref) = g {
                if let Some(actor) = self.resolve_actor_for_guid(g_ref, pf.record.guid) {
                    let probe =
                        unsafe { read_prop_live_settle_probe_ue(g_ref, actor, &pf.record) };
                    if is_prop_actor_landed(probe, pf.elapsed_secs) {
                        let fresh = unsafe {
                            refresh_settled_prop_record_from_actor(g_ref, actor, &pf.record)
                        };
                        if let Some(candidate) = evaluate_pending_prop_finalize(
                            &pf.record,
                            fresh,
                            probe.attachment_finalized,
                            probe.attached_to_local_pawn,
                        ) {
                            if advance_prop_transform_stability(
                                &mut pf.prev_transform,
                                &mut pf.stable_secs,
                                candidate.start_translation,
                                candidate.start_rotation_quat,
                                candidate.start_scale,
                                dt,
                                pf.elapsed_secs,
                            ) {
                                Some(candidate)
                            } else {
                                None
                            }
                        } else {
                            pf.prev_transform = None;
                            pf.stable_secs = 0.0;
                            None
                        }
                    } else {
                        pf.prev_transform = None;
                        pf.stable_secs = 0.0;
                        None
                    }
                } else {
                    None
                }
            } else {
                evaluate_pending_prop_finalize(&pf.record, None, true, false)
            };
            if let Some(final_rec) = settled_rec {
                pf.record = final_rec;
                if self.local_held_guid == Some(pf.record.guid) {
                    self.local_held_guid = None;
                    let z = self.active_zone();
                    out_msgs.push((
                        if self.is_host { None } else { Some(HOST_PEER_ID) },
                        NetMessage::DecHeldLock {
                            peer_id: self.local_peer_id,
                            location_id: z,
                            held_guid: None,
                        },
                    ));
                }
                ready_props.push(pf);
            } else if pf.elapsed_secs < PROP_FINALIZE_TIMEOUT_SECS {
                kept_props.push(pf);
            }
        }
        self.pending_prop_finalizes = kept_props;
        for pf in ready_props {
            let _ = self.submit_local_upsert(g, &pf.location_id, pf.record, true, false, out_msgs);
        }

        // Fire queued ApplyUserAdjustment calls (150-300ms post-spawn, bounded per tick when live).
        let mut ready_adj = Vec::new();
        let mut kept_adj = Vec::new();
        for mut pa in std::mem::take(&mut self.pending_adjustments) {
            if pa.zone_epoch != cur_epoch
                || (!self.local_zone.is_empty() && pa.location_id != self.local_zone)
            {
                continue;
            }
            pa.delay_secs -= dt;
            if pa.delay_secs <= 0.0 {
                if g.is_none() || ready_adj.len() < MAX_POST_SPAWN_UE_PASSES_PER_TICK {
                    ready_adj.push(pa);
                } else {
                    pa.delay_secs = 0.0;
                    kept_adj.push(pa);
                }
            } else {
                kept_adj.push(pa);
            }
        }
        self.pending_adjustments = kept_adj;
        for pa in ready_adj {
            if pa.zone_epoch != self.zone_epoch
                || (!self.local_zone.is_empty() && pa.location_id != self.local_zone)
            {
                continue;
            }
            if self
                .zones
                .get(&pa.location_id)
                .and_then(|dag| dag.get(&pa.guid))
                .is_none()
            {
                continue;
            }
            if let Some(g_ref) = g {
                self.apply_ue_adjustment_and_scale(
                    g_ref,
                    pa.guid,
                    pa.kind,
                    &pa.data,
                    pa.rendered_mesh_scale,
                );
            }
        }

        // Fire +0.4s and +1.2s local cable curve refinement passes (`DecRefineCurve`, bounded when live).
        let mut ready_refines = Vec::new();
        let mut kept_refines = Vec::new();
        for mut pr in std::mem::take(&mut self.pending_curve_refines) {
            if pr.zone_epoch != cur_epoch
                || (!self.local_zone.is_empty() && pr.location_id != self.local_zone)
            {
                continue;
            }
            pr.delay_secs -= dt;
            if pr.delay_secs <= 0.0 {
                if g.is_none() || ready_refines.len() < MAX_POST_SPAWN_UE_PASSES_PER_TICK {
                    ready_refines.push(pr);
                } else {
                    pr.delay_secs = 0.0;
                    kept_refines.push(pr);
                }
            } else {
                kept_refines.push(pr);
            }
        }
        self.pending_curve_refines = kept_refines;
        for pr in ready_refines {
            if pr.zone_epoch != self.zone_epoch
                || (!self.local_zone.is_empty() && pr.location_id != self.local_zone)
            {
                continue;
            }
            if self
                .zones
                .get(&pr.location_id)
                .and_then(|dag| dag.get(&pr.guid))
                .is_none()
            {
                continue;
            }
            let (fresh_save_info, pts_opt) = if let Some(g_ref) = g {
                let actor = self.resolve_actor_for_guid(g_ref, pr.guid);
                let fresh = actor.and_then(|a| unsafe { read_actor_save_info(g_ref, a) });
                let live_pts = self.read_live_cable_particles(g_ref, pr.guid);
                (fresh, live_pts)
            } else {
                let pts = self
                    .zones
                    .get(&pr.location_id)
                    .and_then(|dag| dag.get(&pr.guid))
                    .map(|r| ensure_valid_cable_curve(r, r.particle_positions.len()));
                (None, pts)
            };
            self.process_ready_curve_refine(
                &pr.location_id,
                pr.guid,
                fresh_save_info,
                pts_opt,
                out_msgs,
            );
        }

        // Fire 1.1s cable throw swing-settle pass (`ForceSetAsleep` if drifted, bounded when live).
        // Defer any cable that currently has an active parabolic throw flight so drift-settle never
        // fights mid-flight.
        let mut ready_settles = Vec::new();
        let mut kept_settles = Vec::new();
        for mut ps in std::mem::take(&mut self.pending_swing_settles) {
            if ps.zone_epoch != cur_epoch
                || (!self.local_zone.is_empty() && ps.location_id != self.local_zone)
            {
                continue;
            }
            if self.active_throw_flights.contains_key(&ps.guid) {
                kept_settles.push(ps);
                continue;
            }
            ps.delay_secs -= dt;
            if ps.delay_secs <= 0.0 {
                if g.is_none() || ready_settles.len() < MAX_POST_SPAWN_UE_PASSES_PER_TICK {
                    ready_settles.push(ps);
                } else {
                    ps.delay_secs = 0.0;
                    kept_settles.push(ps);
                }
            } else {
                kept_settles.push(ps);
            }
        }
        self.pending_swing_settles = kept_settles;
        if let Some(g_ref) = g {
            for ps in ready_settles {
                if ps.zone_epoch != self.zone_epoch
                    || (!self.local_zone.is_empty() && ps.location_id != self.local_zone)
                {
                    continue;
                }
                if let Some(rec) = self
                    .zones
                    .get(&ps.location_id)
                    .and_then(|dag| dag.get(&ps.guid))
                    .cloned()
                {
                    self.settle_replayed_cable_if_drifted(g_ref, &rec);
                }
            }
        }
    }

    pub fn force_resync_zone(
        &mut self,
        g: Option<&EngineGlobals>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let zone = self.active_zone();
        if self.is_host {
            self.emit_zone_snapshot(g, None, &zone, out_msgs);
        } else if let Some(auth) = self.zones.get(&zone).cloned() {
            self.reconcile_local_zone(g, &zone, &auth);
        }
    }

    pub fn rpc_place_decoration(
        &mut self,
        g: Option<&EngineGlobals>,
        record: DecorationRecord,
        is_throw: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        let zone = self.active_zone();
        let guid = record.guid;
        let zone_rev = self.submit_local_upsert(g, &zone, record.clone(), is_throw, true, out_msgs)?;
        Ok(serde_json::json!({
            "ok": true,
            "location_id": zone,
            "guid": guid.to_hex(),
            "style_path": record.style_path,
            "class_path": record.class_path,
            "zone_rev": zone_rev,
            "is_throw": is_throw,
        }))
    }

    pub fn rpc_adjust_decoration(
        &mut self,
        g: Option<&EngineGlobals>,
        guid: Guid,
        kind: UserAdjustmentType,
        data: AdjustmentRawData,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        if guid.is_zero() {
            return Err("decoration GUID cannot be zero".to_string());
        }
        let zone = self.active_zone();
        let zone_rev = self.submit_local_edit(
            g,
            &zone,
            guid,
            DecEditOp::ApplyAdjustment { kind, data },
            true,
            out_msgs,
        )?;
        Ok(serde_json::json!({
            "ok": true,
            "location_id": zone,
            "guid": guid.to_hex(),
            "adjustment": kind.ue_enum_name(),
            "zone_rev": zone_rev,
        }))
    }

    pub fn rpc_swap_decoration(
        &mut self,
        g: Option<&EngineGlobals>,
        guid: Guid,
        new_style: String,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        if guid.is_zero() {
            return Err("decoration GUID cannot be zero".to_string());
        }
        if !is_valid_decoration_style_path(&new_style) {
            return Err(format!("unwhitelisted decoration style path: {new_style}"));
        }
        let zone = self.active_zone();
        let mut rec = self
            .zones
            .get(&zone)
            .and_then(|dag| dag.get(&guid))
            .or_else(|| self.local_applied.get(&zone).and_then(|m| m.get(&guid)))
            .cloned()
            .ok_or_else(|| format!("decoration {guid} not found in zone {zone}"))?;
        rec.style_path = new_style.clone();
        let zone_rev = self.submit_local_upsert(g, &zone, rec, false, true, out_msgs)?;
        Ok(serde_json::json!({
            "ok": true,
            "location_id": zone,
            "guid": guid.to_hex(),
            "new_style": new_style,
            "zone_rev": zone_rev,
        }))
    }

    pub fn rpc_remove_decoration(
        &mut self,
        g: Option<&EngineGlobals>,
        guid: Guid,
        cascade: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        if guid.is_zero() {
            return Err("decoration GUID cannot be zero".to_string());
        }
        let zone = self.active_zone();
        let zone_rev = self.submit_local_edit(
            g,
            &zone,
            guid,
            DecEditOp::Delete {
                cascade_children: cascade,
            },
            true,
            out_msgs,
        )?;
        Ok(serde_json::json!({
            "ok": true,
            "location_id": zone,
            "guid": guid.to_hex(),
            "cascade": cascade,
            "zone_rev": zone_rev,
        }))
    }

    pub fn rpc_test_undo_guard(
        &mut self,
        g: Option<&EngineGlobals>,
        target_guid: Guid,
    ) -> Result<serde_json::Value, String> {
        if target_guid.is_zero() {
            return Err("target_guid cannot be zero".to_string());
        }
        if !self.local_undo_stack.contains(&target_guid) {
            self.push_local_undo_guid(target_guid);
        }
        let stack_before = self.local_undo_stack.len();
        let (pruned, cleared_cache) = self.apply_undo_guard(g, &[target_guid]);
        let stack_after = self.local_undo_stack.len();
        Ok(serde_json::json!({
            "ok": true,
            "target_guid": target_guid.to_hex(),
            "conflict_detected": pruned,
            "cleared_cache": cleared_cache,
            "stack_before": stack_before,
            "stack_after": stack_after,
            "undo_guard_prunes": self.undo_guard_prunes,
            "undo_guard_clears": self.undo_guard_clears,
        }))
    }

    pub fn snapshot(&self) -> DecorationSyncSnapshot {
        let active_dag = self.zones.get(&self.local_zone);
        let active_zone_rev = active_dag.map(|d| d.zone_rev()).unwrap_or(0);
        let active_zone_count = active_dag.map(|d| d.len()).unwrap_or(0);
        let total_cached_decorations: usize = self.zones.values().map(|d| d.len()).sum();
        let records = active_dag
            .map(|dag| {
                dag.topological_create_order()
                    .into_iter()
                    .filter_map(|g| dag.get(&g))
                    .map(|r| DecorationRecordSummary {
                        guid: r.guid.to_hex(),
                        class_path: r.class_path.clone(),
                        style_path: r.style_path.clone(),
                        parent_guid: (!r.parent_guid.is_zero()).then(|| r.parent_guid.to_hex()),
                        adjustments_count: r.adjustments.len(),
                        particles_count: r.particle_positions.len(),
                        icicle_variant: r.icicle_variant,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let pending_ue_spawns = self
            .pending_ue_ops
            .iter()
            .filter(|op| matches!(op, PendingUeDecOp::Spawn { .. }))
            .count();

        DecorationSyncSnapshot {
            in_session: self.in_session,
            is_host: self.is_host,
            local_peer_id: self.local_peer_id,
            local_zone: self.local_zone.clone(),
            active_zone_rev,
            active_zone_count,
            cached_zones: self.zones.len(),
            total_cached_decorations,
            pending_adjustments: self.pending_adjustments.len(),
            pending_curve_refines: self.pending_curve_refines.len(),
            pending_prop_finalizes: self.pending_prop_finalizes.len(),
            pending_ue_spawns,
            pending_ue_ops: self.pending_ue_ops.len(),
            ue_spawns_paced_total: self.ue_spawns_paced_total,
            actor_scans_total: self.actor_scans_total,
            active_throw_flights: self.active_throw_flights.len(),
            throw_flights_started: self.throw_flights_started,
            throw_flights_completed: self.throw_flights_completed,
            active_remote_held_tethers: self.remote_held_tethers.len(),
            local_held_tether_active: self.local_held_tether.is_some(),
            remote_tether_phase2_handoffs: self.remote_tether_phase2_handoffs,
            active_snapshot_transfers: self.incoming_snapshots.len(),
            held_guid: self.local_held_guid.map(|g| g.to_hex()),
            local_undo_stack_len: self.local_undo_stack.len(),
            undo_guard_prunes: self.undo_guard_prunes,
            undo_guard_clears: self.undo_guard_clears,
            commits_applied: self.commits_applied,
            commits_rejected: self.commits_rejected,
            echo_suppressed: self.echo_suppressed,
            zero_twins_deduped: self.zero_twins_deduped,
            neon_fixes_applied: self.neon_fixes_applied,
            icicle_variants_applied: self.icicle_variants_applied,
            snapshots_sent: self.snapshots_sent,
            snapshots_applied: self.snapshots_applied,
            disk_zones_seeded: self.disk_zones_seeded,
            verified_style_count: ALL_DECORATION_STYLES.len(),
            records,
        }
    }
}

// ---------------------------------------------------------------------------
// Internal Pipeline: Local Submission, Authoritative Replay, Snapshots & Undo
// ---------------------------------------------------------------------------

impl DecorationSyncManager {
    fn active_zone(&self) -> String {
        if self.local_zone.is_empty() {
            "TutHome".to_string()
        } else {
            self.local_zone.clone()
        }
    }

    fn take_ready_local_actor_reads(&mut self, dt: f32) -> Vec<PendingLocalActorRead> {
        let cur_epoch = self.zone_epoch;
        let mut ready = Vec::new();
        let mut kept = Vec::new();
        for mut rd in std::mem::take(&mut self.pending_local_actor_reads) {
            if rd.zone_epoch != cur_epoch
                || (!self.local_zone.is_empty() && rd.location_id != self.local_zone)
            {
                continue;
            }
            rd.elapsed_secs += dt;
            rd.delay_secs -= dt;
            if rd.delay_secs <= 0.0 {
                ready.push(rd);
            } else {
                kept.push(rd);
            }
        }
        self.pending_local_actor_reads = kept;
        ready
    }

    fn requeue_local_actor_read(&mut self, mut rd: PendingLocalActorRead) -> LocalActorReadOutcome {
        if rd.elapsed_secs < LOCAL_ACTOR_READ_TIMEOUT_SECS
            && self.pending_local_actor_reads.len() < 64
            && !self
                .pending_local_actor_reads
                .iter()
                .any(|r| r.actor_weak == rd.actor_weak)
        {
            rd.delay_secs = LOCAL_ACTOR_READ_RETRY_DELAY_SECS;
            self.pending_local_actor_reads.push(rd);
            LocalActorReadOutcome::Requeued
        } else {
            LocalActorReadOutcome::Dropped
        }
    }

    /// Evaluates one ready `PendingLocalActorRead` against its sampled `GetSaveInfo` record
    /// and `AttachmentFinalized` state, re-queueing midair/unfinalized/held/unsettled actors every
    /// `LOCAL_ACTOR_READ_RETRY_DELAY_SECS` (0.25s) until `LOCAL_ACTOR_READ_TIMEOUT_SECS` (10.0s).
    #[allow(dead_code)]
    fn process_ready_local_actor_read(
        &mut self,
        g: Option<&EngineGlobals>,
        rd: PendingLocalActorRead,
        rec_opt: Option<DecorationRecord>,
        attachment_finalized: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> LocalActorReadOutcome {
        self.process_ready_local_actor_read_with_live_particles(
            g,
            rd,
            rec_opt,
            attachment_finalized,
            None,
            out_msgs,
        )
    }

    fn process_ready_local_actor_read_with_live_particles(
        &mut self,
        g: Option<&EngineGlobals>,
        mut rd: PendingLocalActorRead,
        rec_opt: Option<DecorationRecord>,
        attachment_finalized: bool,
        live_particles: Option<&[[f64; 3]]>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> LocalActorReadOutcome {
        if rd.zone_epoch != self.zone_epoch
            || (!self.local_zone.is_empty() && rd.location_id != self.local_zone)
        {
            return LocalActorReadOutcome::Dropped;
        }
        let Some(mut rec) = rec_opt else {
            return self.requeue_local_actor_read(rd);
        };
        if rec.guid.is_zero() {
            return self.requeue_local_actor_read(rd);
        }
        if self.is_echo_suppressed(rec.guid) || self.active_prop_flights.contains_key(&rec.guid) {
            return LocalActorReadOutcome::Dropped;
        }
        if self.is_recently_deleted(rec.guid) {
            return LocalActorReadOutcome::Dropped;
        }
        if self.local_held_guid == Some(rec.guid) || !attachment_finalized {
            return self.requeue_local_actor_read(rd);
        }
        if is_prop_record(&rec) && is_origin(rec.start_translation) {
            return self.requeue_local_actor_read(rd);
        }
        let local_pawn_pos = g.and_then(|g_ref| unsafe { read_local_pawn_pos(g_ref) });
        if is_cable_record(&rec) {
            if is_unready_or_invalid_cable_record(&rec, Some(attachment_finalized), local_pawn_pos)
                || dist3(rec.start_translation, rec.end_location) < CABLE_ENDPOINT_TOL_CM
            {
                return self.requeue_local_actor_read(rd);
            }
            if let Some(live_pts) = live_particles.filter(|p| p.len() >= 2) {
                let endpoints_match_live = endpoints_within_tolerance(
                    live_pts,
                    rec.start_translation,
                    rec.end_location,
                    CABLE_ENDPOINT_DELTA_TOL_CM,
                );
                if !endpoints_match_live && rd.elapsed_secs < CABLE_LIVE_PARTICLE_SYNC_GRACE_SECS {
                    rd.prev_cable_endpoints = Some((rec.start_translation, rec.end_location));
                    return self.requeue_local_actor_read(rd);
                }
                if endpoints_match_live {
                    rec.particle_positions = live_pts.to_vec();
                }
            }
            if let Some(preview_end) = rd.held_preview_end {
                if dist3(rec.end_location, preview_end) <= CABLE_STABILITY_ENDPOINT_TOL_CM
                    && rd.elapsed_secs < CABLE_HELD_PREVIEW_END_GRACE_SECS
                {
                    rd.prev_cable_endpoints = Some((rec.start_translation, rec.end_location));
                    return self.requeue_local_actor_read(rd);
                }
            }
            if rd.require_cable_stability {
                match rd.prev_cable_endpoints {
                    None => {
                        rd.prev_cable_endpoints = Some((rec.start_translation, rec.end_location));
                        return self.requeue_local_actor_read(rd);
                    }
                    Some((prev_start, prev_end)) => {
                        if dist3(prev_start, rec.start_translation) > CABLE_STABILITY_ENDPOINT_TOL_CM
                            || dist3(prev_end, rec.end_location) > CABLE_STABILITY_ENDPOINT_TOL_CM
                        {
                            rd.prev_cable_endpoints =
                                Some((rec.start_translation, rec.end_location));
                            return self.requeue_local_actor_read(rd);
                        }
                    }
                }
            }
        }
        self.actor_weaks.insert(rec.guid, rd.actor_weak);
        let existing_local = self
            .local_applied
            .get(&rd.location_id)
            .and_then(|m| m.get(&rec.guid));
        let already_same = existing_local.is_some_and(|e| same_synced_decoration_record(e, &rec));
        if already_same {
            return LocalActorReadOutcome::AlreadySynced;
        }
        let is_new_throw = existing_local.is_none();
        if self
            .submit_local_upsert(g, &rd.location_id, rec, is_new_throw, false, out_msgs)
            .is_ok()
        {
            LocalActorReadOutcome::Committed
        } else {
            LocalActorReadOutcome::Dropped
        }
    }

    /// Evaluates a post-commit local cable refine pass (`+0.40s` / `+1.20s` / `+2.00s`).
    /// If freshly read `GetSaveInfo()` shows either endpoint moved `> 5.0 cm` since the initial
    /// commit (e.g. End #2 landed on the house wall after an early commit), upgrades to a full
    /// endpoint-updating `DecEditOp::Upsert { is_throw: false }` with updated `start_transform`,
    /// `end_location`, `length`, and settled `particle_positions`; otherwise emits `RefineCurve`.
    fn process_ready_curve_refine(
        &mut self,
        location_id: &str,
        guid: Guid,
        fresh_save_info: Option<DecorationRecord>,
        live_pts: Option<Vec<[f64; 3]>>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let Some(committed_rec) = self
            .local_applied
            .get(location_id)
            .and_then(|m| m.get(&guid))
            .or_else(|| self.zones.get(location_id).and_then(|dag| dag.get(&guid)))
            .cloned()
        else {
            return;
        };

        if let Some(mut fresh) = fresh_save_info {
            if fresh.guid == guid
                && is_cable_record(&fresh)
                && !is_unready_or_invalid_cable_record(&fresh, Some(true), None)
            {
                let start_shifted = dist3(fresh.start_translation, committed_rec.start_translation)
                    > CABLE_ENDPOINT_SHIFT_UPSERT_CM;
                let end_shifted = dist3(fresh.end_location, committed_rec.end_location)
                    > CABLE_ENDPOINT_SHIFT_UPSERT_CM;
                if start_shifted || end_shifted {
                    if fresh.adjustments.is_empty() && !committed_rec.adjustments.is_empty() {
                        fresh.adjustments = committed_rec.adjustments.clone();
                    }
                    if let Some(pts) = live_pts.as_ref().filter(|p| p.len() >= 2) {
                        fresh.particle_positions = pts.clone();
                    }
                    fresh.particle_positions =
                        ensure_valid_cable_curve(&fresh, fresh.particle_positions.len());
                    let _ = self.submit_local_edit(
                        None,
                        location_id,
                        guid,
                        DecEditOp::Upsert {
                            record: fresh,
                            is_throw: false,
                        },
                        false,
                        out_msgs,
                    );
                    return;
                }
            }
        }

        if let Some(pts) = live_pts {
            if pts.len() >= 2 {
                let _ = self.submit_local_edit(
                    None,
                    location_id,
                    guid,
                    DecEditOp::RefineCurve {
                        particle_positions: pts,
                    },
                    false,
                    out_msgs,
                );
            }
        }
    }

    fn is_echo_suppressed(&self, guid: Guid) -> bool {
        self.echo_suppression
            .get(&guid)
            .is_some_and(|&rem| rem > 0.0)
    }

    fn mark_echo_suppression(&mut self, guid: Guid) {
        if !guid.is_zero() {
            self.echo_suppression.insert(guid, ECHO_SUPPRESSION_SECS);
        }
    }

    fn push_local_undo_guid(&mut self, guid: Guid) {
        if guid.is_zero() {
            return;
        }
        self.local_undo_stack.retain(|&g| g != guid);
        self.local_undo_stack.push(guid);
        if self.local_undo_stack.len() > MAX_UNDO_STACK_ENTRIES {
            let excess = self.local_undo_stack.len() - MAX_UNDO_STACK_ENTRIES;
            self.local_undo_stack.drain(0..excess);
        }
    }

    fn enqueue_prop_finalize(&mut self, zone: &str, record: DecorationRecord) {
        if let Some(existing) = self
            .pending_prop_finalizes
            .iter_mut()
            .find(|p| p.record.guid == record.guid && p.zone_epoch == self.zone_epoch)
        {
            if !record.adjustments.is_empty() {
                for (k, v) in record.adjustments {
                    existing.record.adjustments.insert(k, v);
                }
            }
            if existing.record.icicle_variant.is_none() && record.icicle_variant.is_some() {
                existing.record.icicle_variant = record.icicle_variant;
            }
            if existing.record.class_path.is_empty() && !record.class_path.is_empty() {
                existing.record.class_path = record.class_path;
            }
            if existing.record.style_path.is_empty() && !record.style_path.is_empty() {
                existing.record.style_path = record.style_path;
            }
            return;
        }
        self.pending_prop_finalizes
            .retain(|p| p.record.guid != record.guid);
        self.pending_prop_finalizes.push(PendingPropFinalize {
            zone_epoch: self.zone_epoch,
            location_id: zone.to_string(),
            record,
            elapsed_secs: 0.0,
            prev_transform: None,
            stable_secs: 0.0,
        });
    }

    fn affected_guids_for_op(&self, location_id: &str, guid: Guid, op: &DecEditOp) -> Vec<Guid> {
        if let DecEditOp::Delete {
            cascade_children: true,
        } = op
        {
            if let Some(dag) = self.zones.get(location_id) {
                let mut desc = dag.descendants_destroy_order(guid);
                if desc.is_empty() {
                    desc.push(guid);
                }
                return desc;
            }
        }
        vec![guid]
    }

    fn apply_undo_guard(
        &mut self,
        g: Option<&EngineGlobals>,
        affected_guids: &[Guid],
    ) -> (bool, bool) {
        let mut any_pruned = false;
        let top_before = self.local_undo_stack.last().copied();
        for &ag in affected_guids {
            if prune_undo_conflict(&mut self.local_undo_stack, ag) {
                any_pruned = true;
                self.undo_guard_prunes = self.undo_guard_prunes.saturating_add(1);
            }
        }
        if !any_pruned {
            return (false, false);
        }
        let top_invalidated = top_before.is_some_and(|t| affected_guids.contains(&t));
        let mut cleared_cache = false;
        if top_invalidated || any_pruned {
            if let Some(g_ref) = g {
                cleared_cache = unsafe { clear_local_command_stack_cache(g_ref) };
            } else {
                cleared_cache = true;
            }
            self.undo_guard_clears = self.undo_guard_clears.saturating_add(1);
            logger::info(
                "DEC_UNDO_GUARD",
                &format!(
                    "pruned_guids={} top_invalidated={} cleared_cache={}",
                    affected_guids.len(),
                    top_invalidated,
                    cleared_cache
                ),
            );
        }
        (true, cleared_cache)
    }

    fn submit_local_upsert(
        &mut self,
        g: Option<&EngineGlobals>,
        zone: &str,
        mut record: DecorationRecord,
        is_throw: bool,
        replay_local_ue: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<u64, String> {
        if record.guid.is_zero() {
            return Err("decoration GUID cannot be zero".to_string());
        }
        if self.is_recently_deleted(record.guid) {
            return Err(format!(
                "decoration GUID {} was recently deleted",
                record.guid
            ));
        }
        if !is_valid_decoration_class_path(&record.class_path) {
            return Err(format!("unwhitelisted decoration class path: {}", record.class_path));
        }
        if !is_valid_decoration_style_path(&record.style_path) {
            return Err(format!("unwhitelisted decoration style path: {}", record.style_path));
        }
        if is_prop_record(&record) && is_origin(record.start_translation) {
            return Err("unfinalized prop at origin (0,0,0) filtered".to_string());
        }
        if is_cable_record(&record) {
            let (actor_finalized, local_pawn_pos) = if !replay_local_ue {
                if let Some(g_ref) = g {
                    let finalized = self
                        .actor_weaks
                        .get(&record.guid)
                        .copied()
                        .and_then(|w| unsafe { ue_ui::resolve_weak(g_ref, w) })
                        .and_then(|actor| unsafe { read_actor_attachment_finalized(g_ref, actor) });
                    let pawn_pos = unsafe { read_local_pawn_pos(g_ref) };
                    (finalized, pawn_pos)
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };
            if is_unready_or_invalid_cable_record(&record, actor_finalized, local_pawn_pos) {
                return Err("unready or invalid cable record filtered".to_string());
            }
            record.particle_positions = ensure_valid_cable_curve(&record, record.particle_positions.len());
        }

        // Zero-sized twin deduplication applies strictly to BP_Decoration_Prop_C (skip scan for cables).
        if is_prop_record(&record) {
            let existing_map = self.local_applied.entry(zone.to_string()).or_default();
            if is_zero_size_twin(&record, existing_map) {
                self.zero_twins_deduped = self.zero_twins_deduped.saturating_add(1);
                let rev = self.zones.get(zone).map(|d| d.zone_rev()).unwrap_or(0);
                return Ok(rev);
            }
            let superseded = find_superseded_zero_twins(&record, existing_map);
            for old_twin in superseded {
                self.zero_twins_deduped = self.zero_twins_deduped.saturating_add(1);
                let _ = self.submit_local_edit(
                    g,
                    zone,
                    old_twin,
                    DecEditOp::Delete {
                        cascade_children: false,
                    },
                    replay_local_ue,
                    out_msgs,
                );
            }
        }

        let guid = record.guid;
        let is_cable = is_cable_record(&record);
        let commit_start = record.start_translation;
        let rev = self.submit_local_edit(
            g,
            zone,
            guid,
            DecEditOp::Upsert { record, is_throw },
            replay_local_ue,
            out_msgs,
        )?;

        // Once a finalized cable commit has been emitted, release any matching local held tether
        // after the commit message so receivers hand off into the second throw arc without flicker.
        if is_cable {
            let should_clear_tether = self.local_held_tether.as_ref().is_some_and(|cur| {
                cur.actor_guid == Some(guid)
                    || cur.settling_elapsed_secs.is_some()
                    || (cur.zone_id == zone
                        && dist3(
                            commit_start,
                            [
                                cur.anchor_pos[0] as f64,
                                cur.anchor_pos[1] as f64,
                                cur.anchor_pos[2] as f64,
                            ],
                        ) <= REMOTE_TETHER_PHASE2_HANDOFF_RADIUS_CM)
            });
            if should_clear_tether {
                if let Some(prev) = self.local_held_tether.take() {
                    if self.in_session {
                        let target = if self.is_host {
                            None
                        } else {
                            Some(HOST_PEER_ID)
                        };
                        out_msgs.push((
                            target,
                            NetMessage::PlayerHeldTether {
                                peer_id: self.local_peer_id,
                                active: false,
                                zone_id: prev.zone_id,
                                style_asset_path: String::new(),
                                anchor_pos: [0.0; 3],
                                palette: [0; 6],
                            },
                        ));
                    }
                }
            }
        }

        // Schedule +0.4s and +1.2s settled catenary refinement passes for newly placed local cables
        // (plus a +2.0s late-landing endpoint check for native player throws).
        if is_cable {
            let epoch = self.zone_epoch;
            self.pending_curve_refines.push(PendingCurveRefine {
                zone_epoch: epoch,
                location_id: zone.to_string(),
                guid,
                delay_secs: CURVE_REFINE_FIRST_SECS,
            });
            self.pending_curve_refines.push(PendingCurveRefine {
                zone_epoch: epoch,
                location_id: zone.to_string(),
                guid,
                delay_secs: CURVE_REFINE_SECOND_SECS,
            });
            if !replay_local_ue {
                self.pending_curve_refines.push(PendingCurveRefine {
                    zone_epoch: epoch,
                    location_id: zone.to_string(),
                    guid,
                    delay_secs: CURVE_REFINE_THIRD_SECS,
                });
            }
        }
        Ok(rev)
    }

    fn submit_local_edit(
        &mut self,
        g: Option<&EngineGlobals>,
        zone: &str,
        guid: Guid,
        op: DecEditOp,
        replay_local_ue: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<u64, String> {
        if guid.is_zero() {
            return Err("decoration GUID cannot be zero".to_string());
        }
        if !is_finite_dec_edit_op(&op) {
            return Err("decoration edit contains non-finite or out-of-bounds coordinates".to_string());
        }
        if let DecEditOp::Upsert { ref record, .. } = op {
            if !is_valid_decoration_class_path(&record.class_path) {
                return Err(format!("unwhitelisted decoration class path: {}", record.class_path));
            }
            if !is_valid_decoration_style_path(&record.style_path) {
                return Err(format!("unwhitelisted decoration style path: {}", record.style_path));
            }
        }

        if matches!(
            op,
            DecEditOp::Upsert { .. } | DecEditOp::ApplyAdjustment { .. }
        ) {
            self.push_local_undo_guid(guid);
        }

        let cascade_guids = if matches!(op, DecEditOp::Delete { .. }) {
            self.affected_guids_for_op(zone, guid, &op)
        } else {
            Vec::new()
        };

        if self.is_host || !self.in_session {
            let dag = self
                .zones
                .entry(zone.to_string())
                .or_insert_with(|| ZoneDecDag::new(zone));
            let zone_rev = dag
                .apply_edit(self.local_peer_id, guid, &op)
                .map_err(|e| e.to_string())?;
            self.commits_applied = self.commits_applied.saturating_add(1);
            if !cascade_guids.is_empty() {
                self.purge_queued_ops_for_guids(zone, &cascade_guids, false);
            }
            if replay_local_ue {
                self.replay_commit_to_local(g, zone, guid, &op, None);
            } else {
                self.mirror_local_applied_only(zone, guid, &op);
            }
            if self.in_session {
                out_msgs.push((
                    None,
                    NetMessage::DecEditCommit {
                        location_id: zone.to_string(),
                        zone_rev,
                        author_peer: self.local_peer_id,
                        guid,
                        op,
                    },
                ));
            }
            Ok(zone_rev)
        } else {
            // Guest forwards intent to Host; Host validates, orders, and broadcasts DecEditCommit.
            if !cascade_guids.is_empty() {
                self.purge_queued_ops_for_guids(zone, &cascade_guids, false);
            }
            if replay_local_ue {
                if !matches!(op, DecEditOp::RefineCurve { .. }) {
                    self.pending_local_rpc_guids.insert(guid);
                }
            } else {
                self.mirror_local_applied_only(zone, guid, &op);
            }
            out_msgs.push((
                Some(HOST_PEER_ID),
                NetMessage::DecEditReq {
                    location_id: zone.to_string(),
                    guid,
                    op,
                },
            ));
            Ok(self.zones.get(zone).map(|d| d.zone_rev()).unwrap_or(0))
        }
    }

    fn local_applied_insert(&mut self, zone: &str, rec: DecorationRecord) {
        let guid = rec.guid;
        let new_parent = rec.parent_guid;
        let old_parent = self
            .local_applied
            .entry(zone.to_string())
            .or_default()
            .insert(guid, rec)
            .map(|old| old.parent_guid)
            .unwrap_or(Guid::ZERO);
        if old_parent != new_parent {
            let children_map = self.local_children.entry(zone.to_string()).or_default();
            if !old_parent.is_zero() {
                if let Some(set) = children_map.get_mut(&old_parent) {
                    set.remove(&guid);
                    if set.is_empty() {
                        children_map.remove(&old_parent);
                    }
                }
            }
            if !new_parent.is_zero() {
                children_map.entry(new_parent).or_default().insert(guid);
            }
        }
    }

    fn local_applied_remove(&mut self, zone: &str, guid: Guid) -> Option<DecorationRecord> {
        let removed = self.local_applied.get_mut(zone)?.remove(&guid)?;
        if !removed.parent_guid.is_zero() {
            if let Some(children_map) = self.local_children.get_mut(zone) {
                if let Some(set) = children_map.get_mut(&removed.parent_guid) {
                    set.remove(&guid);
                    if set.is_empty() {
                        children_map.remove(&removed.parent_guid);
                    }
                }
            }
        }
        Some(removed)
    }

    /// O(subtree_size) child-before-parent traversal using `local_children` (O(1) for brand-new or
    /// standalone decorations, avoiding O(N^2) full-zone graph clones on each edit).
    fn local_descendants_destroy_order(&self, zone: &str, root: Guid) -> Vec<Guid> {
        let Some(map) = self.local_applied.get(zone) else {
            return Vec::new();
        };
        if !map.contains_key(&root) {
            return Vec::new();
        }
        let Some(children_map) = self.local_children.get(zone) else {
            return vec![root];
        };
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut stack = vec![(root, false)];
        while let Some((node, expanded)) = stack.pop() {
            if expanded {
                out.push(node);
                continue;
            }
            if !visited.insert(node) {
                continue;
            }
            stack.push((node, true));
            if let Some(kids) = children_map.get(&node) {
                let mut sorted_kids: Vec<Guid> = kids.iter().copied().collect();
                sorted_kids.sort_unstable();
                for k in sorted_kids {
                    if !visited.contains(&k) && map.contains_key(&k) {
                        stack.push((k, false));
                    }
                }
            }
        }
        out
    }

    #[cfg(test)]
    fn enqueue_commit_for_paced_ue(&mut self, zone: &str, guid: Guid, op: &DecEditOp) {
        self.enqueue_commit_for_paced_ue_with_origin(zone, guid, op, None);
    }

    fn enqueue_commit_for_paced_ue_with_origin(
        &mut self,
        zone: &str,
        guid: Guid,
        op: &DecEditOp,
        throw_origin: Option<ThrowFlightOrigin>,
    ) {
        let epoch = self.zone_epoch;
        match op {
            DecEditOp::Upsert { record, is_throw } => {
                self.pending_ue_ops.push_back(PendingUeDecOp::Spawn {
                    zone_epoch: epoch,
                    zone: zone.to_string(),
                    record: record.clone(),
                    is_throw: *is_throw,
                    throw_origin,
                });
            }
            DecEditOp::Delete { cascade_children } => {
                self.pending_ue_ops.push_back(PendingUeDecOp::Destroy {
                    zone_epoch: epoch,
                    zone: zone.to_string(),
                    guid,
                    cascade_children: *cascade_children,
                });
            }
            DecEditOp::RefineCurve { particle_positions } => {
                self.pending_ue_ops.push_back(PendingUeDecOp::RefineCurve {
                    zone_epoch: epoch,
                    zone: zone.to_string(),
                    guid,
                    particle_positions: particle_positions.clone(),
                });
            }
            DecEditOp::ApplyAdjustment { kind, data } => {
                self.pending_ue_ops
                    .push_back(PendingUeDecOp::ApplyAdjustment {
                        zone_epoch: epoch,
                        zone: zone.to_string(),
                        guid,
                        kind: *kind,
                        data: data.clone(),
                    });
            }
        }
    }

    /// Enforces `MAX_LIVE_REMOTE_CABLES` (`12`) across all live remote cables (active throw
    /// flights + cosmetic remote held tethers), evicting oldest settling/converging flights first
    /// to exact converged sleep before ever evicting held tethers.
    fn enforce_live_remote_cable_cap(
        &mut self,
        g: Option<&EngineGlobals>,
        reserve_slots: usize,
    ) {
        while self.live_remote_cables_len().saturating_add(reserve_slots) > MAX_LIVE_REMOTE_CABLES {
            let evict_flight_guid = self
                .active_throw_flights
                .iter()
                .max_by(|(ga, fa), (gb, fb)| {
                    fa.stage
                        .eviction_priority()
                        .cmp(&fb.stage.eviction_priority())
                        .then_with(|| fa.elapsed_secs.total_cmp(&fb.elapsed_secs))
                        .then_with(|| gb.cmp(ga))
                })
                .map(|(&g_id, _)| g_id);
            if let Some(evict_guid) = evict_flight_guid {
                if let Some(evicted) = self.active_throw_flights.remove(&evict_guid) {
                    self.finish_and_sleep_throw_flight(g, evict_guid, evicted, true);
                    continue;
                }
            }
            let evict_tether_peer = self
                .remote_held_tethers
                .iter()
                .max_by(|(pa, ta), (pb, tb)| {
                    ta.last_rx_elapsed
                        .total_cmp(&tb.last_rx_elapsed)
                        .then_with(|| pb.cmp(pa))
                })
                .map(|(&pid, _)| pid);
            if let Some(peer_id) = evict_tether_peer {
                if let Some(evicted) = self.remote_held_tethers.remove(&peer_id) {
                    self.queue_or_destroy_cosmetic_actor(g, evicted.actor_weak);
                    continue;
                }
            }
            break;
        }
    }

    fn finish_and_sleep_throw_flight(
        &mut self,
        g: Option<&EngineGlobals>,
        guid: Guid,
        mut flight: ActiveThrowFlight,
        count_completed: bool,
    ) {
        if let Some(g_ref) = g {
            if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                unsafe {
                    if let Some(&start_pt) = flight.target_pts.first() {
                        ue_set_actor_world_location(g_ref, actor, start_pt);
                    }
                    if let Some(&end_pt) = flight.target_pts.last() {
                        move_cosmetic_end_sphere_ue(g_ref, actor, end_pt);
                    }
                    if let Some(cable) =
                        resolve_cached_cable_ue(g_ref, actor, Some(&mut flight.cable_weak))
                    {
                        if (flight.current_cable_len - flight.final_cable_len).abs() > 2.0
                            && flight.final_cable_len >= 60.0
                        {
                            let start_pt = flight.target_pts.first().copied().unwrap_or([0.0; 3]);
                            let end_pt = flight.target_pts.last().copied().unwrap_or(start_pt);
                            ue_resize_registered_cable_length_and_bulbs(
                                g_ref,
                                actor,
                                cable,
                                start_pt,
                                end_pt,
                                &flight.style_path,
                                flight.final_cable_len,
                                false,
                            );
                            flight.current_cable_len = flight.final_cable_len;
                        }
                        ue_set_cable_tick_enabled(g_ref, cable, false);
                    }
                }
                self.ue_apply_cable_particle_points_f32(
                    g_ref,
                    guid,
                    &flight.target_pts,
                    true,
                    Some(&mut flight.cable_weak),
                );
                unsafe {
                    ue_sleep_remote_cable_actor(g_ref, actor, Some(&mut flight.cable_weak));
                }
            }
        }
        if count_completed {
            self.throw_flights_completed = self.throw_flights_completed.saturating_add(1);
        }
    }

    fn settle_and_clear_all_throw_flights(
        &mut self,
        g: Option<&EngineGlobals>,
        count_completed: bool,
    ) {
        let flights = std::mem::take(&mut self.active_throw_flights);
        for (guid, flight) in flights {
            self.finish_and_sleep_throw_flight(g, guid, flight, count_completed);
        }
    }

    /// Registers a bounded live remote Verlet throw flight, enforcing `MAX_LIVE_REMOTE_CABLES`.
    fn register_active_throw_flight(
        &mut self,
        g: Option<&EngineGlobals>,
        flight: ActiveThrowFlight,
    ) {
        if !self.active_throw_flights.contains_key(&flight.guid) {
            self.enforce_live_remote_cable_cap(g, 1);
        }
        self.active_throw_flights.insert(flight.guid, flight);
        self.throw_flights_started = self.throw_flights_started.saturating_add(1);
    }

    /// Advances active remote live UE5 Verlet throw flights across:
    /// `[Throw1Flight ->] Throw2Flight -> PostLandingSwing (0.75..1.30s) -> ConvergeBlend (0.25s) -> Sleep`.
    /// Native `UCableComponent::TickComponent` runs live during flight and gravity swing while Rust
    /// drives only the kinematic moving endpoint (`Actor` / `EndSphere`) and smoothstep convergence.
    fn tick_active_throw_flights<F>(
        &mut self,
        g: Option<&EngineGlobals>,
        dt: f32,
        peer_hand_lookup: &mut F,
    ) where
        F: FnMut(PeerId, &str) -> Option<[f32; 3]>,
    {
        if self.active_throw_flights.is_empty() || dt <= 0.0 {
            return;
        }
        if !self.in_session {
            self.settle_and_clear_all_throw_flights(g, false);
            return;
        }
        let cur_epoch = self.zone_epoch;
        let dt_f64 = dt as f64;
        let flights = std::mem::take(&mut self.active_throw_flights);
        let mut kept = BTreeMap::new();

        for (guid, mut flight) in flights {
            if flight.zone_epoch != cur_epoch
                || (!self.local_zone.is_empty() && flight.location_id != self.local_zone)
            {
                continue;
            }
            if self
                .zones
                .get(&flight.location_id)
                .and_then(|dag| dag.get(&guid))
                .is_none()
            {
                continue;
            }
            if flight.target_pts.len() < 2 {
                self.finish_and_sleep_throw_flight(g, guid, flight, true);
                continue;
            }

            flight.elapsed_secs += dt_f64;
            flight.stage_elapsed_secs += dt_f64;

            let start_target = flight.target_pts[0];
            let end_target = *flight.target_pts.last().unwrap();

            match flight.stage {
                ThrowFlightStage::Throw1Flight => {
                    if let Some(live_hand) =
                        peer_hand_lookup(flight.author_peer, &flight.location_id)
                    {
                        if is_valid_throw_origin(live_hand, start_target) {
                            let jump = dist3_f32(live_hand, flight.last_driven_hand_pos);
                            flight.hand_pos = live_hand;
                            flight.last_driven_hand_pos = live_hand;
                            if jump > CABLE_TELEPORT_RESET_DIST_CM {
                                if let Some(g_ref) = g {
                                    if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                                        unsafe {
                                            if let Some(cable) = resolve_cached_cable_ue(
                                                g_ref,
                                                actor,
                                                Some(&mut flight.cable_weak),
                                            ) {
                                                ue_reset_cable_particle_velocities(g_ref, cable);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let dur = flight.stage_duration_secs.max(THROW1_FLIGHT_MIN_SECS) as f64;
                    if flight.stage_elapsed_secs < dur - 1e-6 {
                        let arc_pos = eval_vanilla_ballistic_arc(
                            flight.throw1_start_pos,
                            start_target,
                            dur as f32,
                            flight.stage_elapsed_secs as f32,
                        );
                        if let Some(g_ref) = g {
                            if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                                unsafe {
                                    // Move the actor root first since EndSphere is attached to it.
                                    ue_set_actor_world_location(g_ref, actor, arc_pos);
                                    move_cosmetic_end_sphere_ue(g_ref, actor, flight.hand_pos);
                                }
                            }
                        }
                        kept.insert(guid, flight);
                    } else {
                        let carry = (flight.stage_elapsed_secs - dur).clamp(0.0, 0.05);
                        let (t2_start_len, t2_final_len) = compute_throw2_cable_lengths(
                            start_target,
                            end_target,
                            flight.hand_pos,
                            flight.final_cable_len as f64,
                            true,
                        );
                        flight.throw2_start_cable_len = t2_start_len;
                        flight.final_cable_len = t2_final_len;
                        if let Some(g_ref) = g {
                            if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                                unsafe {
                                    ue_set_actor_world_location(g_ref, actor, start_target);
                                    move_cosmetic_end_sphere_ue(g_ref, actor, flight.hand_pos);
                                    if (t2_start_len - flight.current_cable_len).abs() > 25.0 {
                                        if let Some(cable) = resolve_cached_cable_ue(
                                            g_ref,
                                            actor,
                                            Some(&mut flight.cable_weak),
                                        ) {
                                            ue_resize_registered_cable_length_and_bulbs(
                                                g_ref,
                                                actor,
                                                cable,
                                                start_target,
                                                flight.hand_pos,
                                                &flight.style_path,
                                                t2_start_len,
                                                true,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        flight.current_cable_len = t2_start_len;
                        flight.stage = ThrowFlightStage::Throw2Flight;
                        flight.throw2_start_pos = flight.hand_pos;
                        flight.stage_elapsed_secs = carry;
                        flight.stage_duration_secs =
                            vanilla_throw_flight_duration_secs(flight.hand_pos, end_target, true);
                        kept.insert(guid, flight);
                    }
                }
                ThrowFlightStage::Throw2Flight => {
                    let dur = flight.stage_duration_secs.max(THROW2_FLIGHT_MIN_SECS) as f64;
                    if flight.stage_elapsed_secs < dur - 1e-6 {
                        let arc_pos = eval_vanilla_ballistic_arc(
                            flight.throw2_start_pos,
                            end_target,
                            dur as f32,
                            flight.stage_elapsed_secs as f32,
                        );
                        let progress = (flight.stage_elapsed_secs / dur).clamp(0.0, 1.0) as f32;
                        let desired_len = eval_throw2_cable_length(
                            flight.throw2_start_cable_len,
                            flight.final_cable_len,
                            progress,
                        );
                        let step_len = should_step_throw2_cable_length(
                            flight.current_cable_len,
                            desired_len,
                        );
                        if let Some(g_ref) = g {
                            if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                                unsafe {
                                    move_cosmetic_end_sphere_ue(g_ref, actor, arc_pos);
                                    if step_len {
                                        if let Some(cable) = resolve_cached_cable_ue(
                                            g_ref,
                                            actor,
                                            Some(&mut flight.cable_weak),
                                        ) {
                                            ue_resize_registered_cable_length_and_bulbs(
                                                g_ref,
                                                actor,
                                                cable,
                                                start_target,
                                                arc_pos,
                                                &flight.style_path,
                                                desired_len,
                                                true,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        if step_len {
                            flight.current_cable_len = desired_len;
                        }
                        kept.insert(guid, flight);
                    } else {
                        let carry = (flight.stage_elapsed_secs - dur).clamp(0.0, 0.05);
                        let restore_final =
                            (flight.current_cable_len - flight.final_cable_len).abs() > 2.0;
                        if let Some(g_ref) = g {
                            if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                                unsafe {
                                    move_cosmetic_end_sphere_ue(g_ref, actor, end_target);
                                    if restore_final {
                                        if let Some(cable) = resolve_cached_cable_ue(
                                            g_ref,
                                            actor,
                                            Some(&mut flight.cable_weak),
                                        ) {
                                            ue_resize_registered_cable_length_and_bulbs(
                                                g_ref,
                                                actor,
                                                cable,
                                                start_target,
                                                end_target,
                                                &flight.style_path,
                                                flight.final_cable_len,
                                                true,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        flight.current_cable_len = flight.final_cable_len;
                        flight.stage = ThrowFlightStage::PostLandingSwing;
                        flight.stage_elapsed_secs = carry;
                        flight.stage_duration_secs = POST_LANDING_SWING_MAX_SECS;
                        flight.swing_sample_accum_secs = 0.0;
                        flight.prev_swing_particles = None;
                        kept.insert(guid, flight);
                    }
                }
                ThrowFlightStage::PostLandingSwing => {
                    let mut settled_early = false;
                    flight.swing_sample_accum_secs += dt_f64;
                    if let Some(g_ref) = g {
                        if flight.swing_sample_accum_secs >= SWING_SETTLE_SAMPLE_INTERVAL_SECS {
                            flight.swing_sample_accum_secs = 0.0;
                            if let Some(cur_pts) = self
                                .resolve_actor_for_guid(g_ref, guid)
                                .and_then(|actor| unsafe {
                                    resolve_cached_cable_ue(
                                        g_ref,
                                        actor,
                                        Some(&mut flight.cable_weak),
                                    )
                                    .and_then(|c| read_cable_component_particles_f32(g_ref, c))
                                })
                            {
                                if flight.stage_elapsed_secs >= POST_LANDING_SWING_MIN_SECS as f64 {
                                    if let Some(prev_pts) = flight.prev_swing_particles.as_deref() {
                                        let disp = max_polyline_point_drift_cm(&cur_pts, prev_pts);
                                        if disp.is_finite() && disp < SWING_SETTLE_DISP_THRESHOLD_CM
                                        {
                                            settled_early = true;
                                        }
                                    }
                                }
                                flight.prev_swing_particles = Some(cur_pts);
                            }
                        }
                    }

                    let max_swing = POST_LANDING_SWING_MAX_SECS as f64;
                    if settled_early || flight.stage_elapsed_secs >= max_swing - 1e-6 {
                        let carry = if settled_early {
                            0.0
                        } else {
                            (flight.stage_elapsed_secs - max_swing).clamp(0.0, 0.05)
                        };
                        let mut blend_start = flight
                            .prev_swing_particles
                            .take()
                            .unwrap_or_else(|| flight.target_pts.clone());
                        if let Some(g_ref) = g {
                            if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                                unsafe {
                                    if let Some(cable) = resolve_cached_cable_ue(
                                        g_ref,
                                        actor,
                                        Some(&mut flight.cable_weak),
                                    ) {
                                        if let Some(live_now) =
                                            read_cable_component_particles_f32(g_ref, cable)
                                        {
                                            blend_start = live_now;
                                        }
                                        ue_set_cable_tick_enabled(g_ref, cable, false);
                                    }
                                }
                            }
                        }
                        flight.stage = ThrowFlightStage::ConvergeBlend;
                        flight.blend_start_pts = blend_start;
                        flight.stage_elapsed_secs = carry;
                        flight.stage_duration_secs = CONVERGE_BLEND_DURATION_SECS;
                        flight.ue_push_accum_secs = THROW_FLIGHT_MIN_UE_PUSH_INTERVAL_SECS;
                        kept.insert(guid, flight);
                    } else {
                        kept.insert(guid, flight);
                    }
                }
                ThrowFlightStage::ConvergeBlend => {
                    let dur = CONVERGE_BLEND_DURATION_SECS as f64;
                    flight.ue_push_accum_secs += dt_f64;
                    if flight.stage_elapsed_secs >= dur - 1e-6 {
                        self.finish_and_sleep_throw_flight(g, guid, flight, true);
                    } else {
                        if let Some(g_ref) = g {
                            if flight.ue_push_accum_secs >= THROW_FLIGHT_MIN_UE_PUSH_INTERVAL_SECS {
                                flight.ue_push_accum_secs = 0.0;
                                let alpha = (flight.stage_elapsed_secs / dur).clamp(0.0, 1.0) as f32;
                                let blended = blend_cable_particles(
                                    &flight.blend_start_pts,
                                    &flight.target_pts,
                                    alpha,
                                );
                                self.ue_apply_cable_particle_points_f32(
                                    g_ref,
                                    guid,
                                    &blended,
                                    true,
                                    Some(&mut flight.cable_weak),
                                );
                            }
                        }
                        kept.insert(guid, flight);
                    }
                }
            }
        }

        self.active_throw_flights = kept;
    }

    fn finish_prop_flight(
        &mut self,
        g: Option<&EngineGlobals>,
        guid: Guid,
        flight: ActivePropThrowFlight,
    ) {
        if let Some(g_ref) = g {
            if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                unsafe {
                    ue_set_actor_world_location(g_ref, actor, flight.target_pos);
                }
                self.mark_echo_suppression(guid);
            }
        } else {
            self.mark_echo_suppression(guid);
        }
    }

    fn settle_and_clear_all_prop_flights(&mut self, g: Option<&EngineGlobals>) {
        let flights = std::mem::take(&mut self.active_prop_flights);
        for (guid, flight) in flights {
            self.finish_prop_flight(g, guid, flight);
        }
    }

    /// Registers a bounded visual-only remote prop/ornament throw flight, enforcing `MAX_ACTIVE_PROP_FLIGHTS`.
    fn register_active_prop_flight(
        &mut self,
        g: Option<&EngineGlobals>,
        flight: ActivePropThrowFlight,
    ) {
        if !self.active_prop_flights.contains_key(&flight.guid) {
            while self.active_prop_flights.len() >= MAX_ACTIVE_PROP_FLIGHTS {
                let evict_guid = self
                    .active_prop_flights
                    .iter()
                    .max_by(|(ga, fa), (gb, fb)| {
                        fa.elapsed_secs
                            .total_cmp(&fb.elapsed_secs)
                            .then_with(|| gb.cmp(ga))
                    })
                    .map(|(&g_id, _)| g_id);
                let Some(eg) = evict_guid else {
                    break;
                };
                if let Some(evicted) = self.active_prop_flights.remove(&eg) {
                    self.finish_prop_flight(g, eg, evicted);
                }
            }
        }
        self.active_prop_flights.insert(flight.guid, flight);
    }

    /// Advances active remote prop/ornament ballistic throw flights and snaps exact `target_pos` on completion.
    fn tick_active_prop_flights(&mut self, g: Option<&EngineGlobals>, dt: f32) {
        if self.active_prop_flights.is_empty() || dt <= 0.0 {
            return;
        }
        if !self.in_session {
            self.settle_and_clear_all_prop_flights(g);
            return;
        }
        let cur_epoch = self.zone_epoch;
        let dt_f64 = dt as f64;
        let flights = std::mem::take(&mut self.active_prop_flights);
        let mut kept = BTreeMap::new();

        for (guid, mut flight) in flights {
            if flight.zone_epoch != cur_epoch
                || (!self.local_zone.is_empty() && flight.location_id != self.local_zone)
            {
                continue;
            }
            if self
                .zones
                .get(&flight.location_id)
                .and_then(|dag| dag.get(&guid))
                .is_none()
            {
                continue;
            }
            flight.elapsed_secs += dt_f64;
            let dur = flight.duration_secs.max(THROW1_FLIGHT_MIN_SECS) as f64;
            if flight.elapsed_secs < dur - 1e-6 {
                let arc_pos = eval_vanilla_ballistic_arc(
                    flight.start_pos,
                    flight.target_pos,
                    dur as f32,
                    flight.elapsed_secs as f32,
                );
                if let Some(g_ref) = g {
                    if let Some(actor) = self.resolve_actor_for_guid(g_ref, guid) {
                        unsafe {
                            ue_set_actor_world_location(g_ref, actor, arc_pos);
                        }
                    }
                }
                kept.insert(guid, flight);
            } else {
                self.finish_prop_flight(g, guid, flight);
            }
        }

        self.active_prop_flights = kept;
    }

    #[cfg(test)]
    fn drain_paced_ue_ops(
        &mut self,
        g: Option<&EngineGlobals>,
        max_spawns: usize,
        max_ops: usize,
        budget_ms: f64,
    ) -> (usize, usize) {
        self.drain_paced_ue_ops_with_lookup(g, max_spawns, max_ops, budget_ms, &mut |_, _| None)
    }

    /// Drains up to `max_spawns` heavy UE5 spawns and `max_ops` total queued ops within
    /// `budget_ms` wall-clock time (after the first op). Returns `(spawns_executed, ops_executed)`.
    fn drain_paced_ue_ops_with_lookup<F>(
        &mut self,
        g: Option<&EngineGlobals>,
        max_spawns: usize,
        max_ops: usize,
        budget_ms: f64,
        peer_hand_lookup: &mut F,
    ) -> (usize, usize)
    where
        F: FnMut(PeerId, &str) -> Option<[f32; 3]>,
    {
        let start = Instant::now();
        let mut spawns_done = 0usize;
        let mut ops_done = 0usize;
        while ops_done < max_ops {
            if ops_done > 0 && start.elapsed().as_secs_f64() * 1000.0 >= budget_ms {
                break;
            }
            let next_is_spawn = matches!(self.pending_ue_ops.front(), Some(PendingUeDecOp::Spawn { .. }));
            if next_is_spawn && spawns_done >= max_spawns {
                break;
            }
            let Some(op) = self.pending_ue_ops.pop_front() else {
                break;
            };
            match op {
                PendingUeDecOp::Spawn {
                    zone_epoch,
                    zone,
                    record,
                    is_throw,
                    throw_origin,
                } => {
                    if zone_epoch != self.zone_epoch
                        || (zone != self.local_zone && !self.local_zone.is_empty())
                    {
                        continue;
                    }
                    // Skip spawns that were deleted from the authoritative graph while queued.
                    let latest = self
                        .zones
                        .get(&zone)
                        .and_then(|dag| dag.get(&record.guid))
                        .cloned();
                    let Some(live_rec) = latest else {
                        continue;
                    };
                    let already_equiv = self
                        .local_applied
                        .get(&zone)
                        .and_then(|m| m.get(&live_rec.guid))
                        .is_some_and(|cur| records_equivalent(cur, &live_rec));
                    if already_equiv {
                        continue;
                    }
                    let live_throw_origin = throw_origin.map(|origin| {
                        let refined_hand = peer_hand_lookup(origin.author_peer, &zone)
                            .filter(|h| {
                                is_finite_vec3_f32(*h)
                                    && !is_origin_f32(*h)
                                    && dist3_f32(*h, origin.hand_pos) <= CABLE_TELEPORT_RESET_DIST_CM
                            })
                            .unwrap_or(origin.hand_pos);
                        ThrowFlightOrigin {
                            author_peer: origin.author_peer,
                            hand_pos: refined_hand,
                            start_at_phase2: origin.start_at_phase2,
                            seeded_particles: origin.seeded_particles,
                        }
                    });
                    let guid = live_rec.guid;
                    self.replay_commit_to_local(
                        g,
                        &zone,
                        guid,
                        &DecEditOp::Upsert {
                            record: live_rec,
                            is_throw,
                        },
                        live_throw_origin,
                    );
                    spawns_done += 1;
                    ops_done += 1;
                    self.ue_spawns_paced_total = self.ue_spawns_paced_total.saturating_add(1);
                }
                PendingUeDecOp::Destroy {
                    zone_epoch,
                    zone,
                    guid,
                    cascade_children,
                } => {
                    if zone_epoch != self.zone_epoch
                        || (zone != self.local_zone && !self.local_zone.is_empty())
                    {
                        continue;
                    }
                    self.replay_commit_to_local(
                        g,
                        &zone,
                        guid,
                        &DecEditOp::Delete { cascade_children },
                        None,
                    );
                    ops_done += 1;
                }
                PendingUeDecOp::RefineCurve {
                    zone_epoch,
                    zone,
                    guid,
                    particle_positions,
                } => {
                    if zone_epoch != self.zone_epoch
                        || (zone != self.local_zone && !self.local_zone.is_empty())
                    {
                        continue;
                    }
                    // Skip stale RefineCurve ops queued before a concurrent delete.
                    if self
                        .zones
                        .get(&zone)
                        .and_then(|dag| dag.get(&guid))
                        .is_none()
                    {
                        continue;
                    }
                    self.replay_commit_to_local(
                        g,
                        &zone,
                        guid,
                        &DecEditOp::RefineCurve { particle_positions },
                        None,
                    );
                    ops_done += 1;
                }
                PendingUeDecOp::ApplyAdjustment {
                    zone_epoch,
                    zone,
                    guid,
                    kind,
                    data,
                } => {
                    if zone_epoch != self.zone_epoch
                        || (zone != self.local_zone && !self.local_zone.is_empty())
                    {
                        continue;
                    }
                    // Skip stale ApplyAdjustment ops queued before a concurrent delete.
                    if self
                        .zones
                        .get(&zone)
                        .and_then(|dag| dag.get(&guid))
                        .is_none()
                    {
                        continue;
                    }
                    self.replay_commit_to_local(
                        g,
                        &zone,
                        guid,
                        &DecEditOp::ApplyAdjustment { kind, data },
                        None,
                    );
                    ops_done += 1;
                }
            }
        }
        (spawns_done, ops_done)
    }

    fn mirror_local_applied_only(&mut self, zone: &str, guid: Guid, op: &DecEditOp) {
        match op {
            DecEditOp::Upsert { record, .. } => {
                self.local_applied_insert(zone, record.clone());
            }
            DecEditOp::Delete { cascade_children } => {
                if *cascade_children {
                    for g in self.local_descendants_destroy_order(zone, guid) {
                        let _ = self.local_applied_remove(zone, g);
                    }
                } else {
                    let _ = self.local_applied_remove(zone, guid);
                }
            }
            DecEditOp::RefineCurve { particle_positions } => {
                if let Some(rec) = self
                    .local_applied
                    .entry(zone.to_string())
                    .or_default()
                    .get_mut(&guid)
                {
                    rec.particle_positions = particle_positions.clone();
                }
            }
            DecEditOp::ApplyAdjustment { kind, data } => {
                if let Some(rec) = self
                    .local_applied
                    .entry(zone.to_string())
                    .or_default()
                    .get_mut(&guid)
                {
                    rec.adjustments.insert(*kind, data.clone());
                }
            }
        }
    }

    fn replay_commit_to_local(
        &mut self,
        g: Option<&EngineGlobals>,
        zone: &str,
        guid: Guid,
        op: &DecEditOp,
        throw_origin: Option<ThrowFlightOrigin>,
    ) {
        self.is_replaying = true;
        match op {
            DecEditOp::Upsert { record, is_throw } => {
                // Skip recreate if local already holds an equivalent record (prevents infinite loops).
                let existed_locally = self
                    .local_applied
                    .get(zone)
                    .is_some_and(|m| m.contains_key(&guid));
                let already_equiv = self
                    .local_applied
                    .get(zone)
                    .and_then(|m| m.get(&guid))
                    .is_some_and(|cur| records_equivalent(cur, record));
                if !already_equiv {
                    // O(subtree) child-first destroy (O(1) for brand-new records not in `local_applied`).
                    let local_descendants = self.local_descendants_destroy_order(zone, guid);
                    let mut to_recreate_children = Vec::new();
                    for dg in &local_descendants {
                        self.mark_echo_suppression(*dg);
                        self.active_throw_flights.remove(dg);
                        self.active_prop_flights.remove(dg);
                        let tracked_weak = self.actor_weaks.remove(dg);
                        if let Some(g_ref) = g {
                            self.ue_destroy_decoration(g_ref, *dg, tracked_weak);
                        }
                        if let Some(old_child) = self.local_applied_remove(zone, *dg) {
                            if *dg != guid {
                                to_recreate_children.push(old_child);
                            }
                        }
                    }

                    // Recreate target record first (animate parabolic throw flight only for newly
                    // placed remote cables, props, or ornaments; never style swaps or updates).
                    let effective_throw_origin = if !existed_locally
                        && *is_throw
                        && (is_cable_record(record) || is_prop_or_ornament_record(record))
                    {
                        throw_origin
                    } else {
                        None
                    };
                    self.spawn_and_track_local(g, zone, record, *is_throw, effective_throw_origin);

                    // Recreate surviving children top-down (parent-before-child).
                    if !to_recreate_children.is_empty() {
                        let mut child_dag = ZoneDecDag::new(zone);
                        let mut child_map = BTreeMap::new();
                        child_map.insert(record.guid, record.clone());
                        for c in to_recreate_children {
                            child_map.insert(c.guid, c);
                        }
                        child_dag.seed_from_records(child_map.values().cloned());
                        for cg in child_dag.topological_create_order() {
                            if cg != guid {
                                if let Some(crec) = child_dag.get(&cg) {
                                    self.spawn_and_track_local(g, zone, crec, false, None);
                                }
                            }
                        }
                    }
                }
            }
            DecEditOp::Delete { cascade_children } => {
                let destroy_list: Vec<Guid> = if *cascade_children {
                    let mut v = self.local_descendants_destroy_order(zone, guid);
                    if v.is_empty() {
                        v.push(guid);
                    }
                    v
                } else {
                    vec![guid]
                };
                // Purge any queued paced UE spawns/refines/adjusts/dup-destroys BEFORE destroying
                // live actors so an older queued spawn cannot fire after a delete.
                self.purge_queued_ops_for_guids(zone, &destroy_list, false);
                for dg in destroy_list {
                    self.mark_echo_suppression(dg);
                    self.mark_recently_deleted(dg);
                    // Evict active flight & pending settle timers BEFORE destroying the UE actor so
                    // no tick can touch a dying actor reference.
                    self.active_throw_flights.remove(&dg);
                    self.active_prop_flights.remove(&dg);
                    self.pending_adjustments.retain(|p| p.guid != dg);
                    self.pending_curve_refines.retain(|p| p.guid != dg);
                    self.pending_swing_settles.retain(|p| p.guid != dg);
                    self.pending_prop_finalizes.retain(|p| p.record.guid != dg);
                    let existed_local = self.local_applied_remove(zone, dg).is_some();
                    let removed_weak = self.actor_weaks.remove(&dg);
                    let had_weak = removed_weak.is_some();
                    if let Some(g_ref) = g {
                        if existed_local || had_weak || dg == guid {
                            self.ue_destroy_decoration(g_ref, dg, removed_weak);
                        }
                    }
                    self.pending_local_actor_reads.retain(|r| {
                        if r.known_guid == Some(dg) {
                            return false;
                        }
                        if let Some(w) = removed_weak {
                            if !w.is_explicitly_null() && r.actor_weak == w {
                                return false;
                            }
                        }
                        true
                    });
                }
            }
            DecEditOp::RefineCurve { particle_positions } => {
                // Refine the cable curve in place without destroying or recreating the actor.
                self.mark_echo_suppression(guid);
                let updated_rec = self
                    .local_applied
                    .entry(zone.to_string())
                    .or_default()
                    .get_mut(&guid)
                    .map(|rec| {
                        rec.particle_positions = particle_positions.clone();
                        rec.clone()
                    });
                if let Some(rec) = updated_rec {
                    if let Some(flight) = self.active_throw_flights.get_mut(&guid) {
                        // Fold late curve refinement into the landing target without
                        // cutting short an active throw-flight animation.
                        let refined: Vec<[f32; 3]> =
                            ensure_valid_cable_curve(&rec, flight.target_pts.len())
                                .into_iter()
                                .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
                                .collect();
                        if refined.len() >= 2 && refined.iter().all(|p| is_finite_vec3_f32(*p)) {
                            flight.target_pts = refined;
                        }
                    } else if let Some(g_ref) = g {
                        self.ue_apply_cable_particles(g_ref, &rec, false);
                        self.ue_force_cable_asleep(g_ref, guid);
                    }
                }
            }
            DecEditOp::ApplyAdjustment { kind, data } => {
                self.mark_echo_suppression(guid);
                let mesh_scale = self
                    .local_applied
                    .entry(zone.to_string())
                    .or_default()
                    .get_mut(&guid)
                    .map(|rec| {
                        rec.adjustments.insert(*kind, data.clone());
                        rec.rendered_mesh_scale
                    });
                if let Some(g_ref) = g {
                    self.apply_ue_adjustment_and_scale(g_ref, guid, *kind, data, mesh_scale);
                }
            }
        }
        self.is_replaying = false;
    }

    fn spawn_and_track_local(
        &mut self,
        g: Option<&EngineGlobals>,
        zone: &str,
        record: &DecorationRecord,
        is_throw: bool,
        throw_origin: Option<ThrowFlightOrigin>,
    ) {
        self.mark_echo_suppression(record.guid);
        self.clear_recently_deleted(record.guid);
        self.local_applied_insert(zone, record.clone());

        let valid_cable_flight_origin = throw_origin
            .as_ref()
            .filter(|origin| {
                is_cable_record(record)
                    && origin.author_peer != self.local_peer_id
                    && is_finite_vec3_f32(origin.hand_pos)
                    && !is_origin_f32(origin.hand_pos)
            })
            .cloned();
        let valid_prop_flight_origin = throw_origin.filter(|origin| {
            is_throw
                && is_prop_or_ornament_record(record)
                && !is_cable_record(record)
                && origin.author_peer != self.local_peer_id
                && is_finite_vec3_f32(origin.hand_pos)
                && !is_origin_f32(origin.hand_pos)
        });

        if let Some(g_ref) = g {
            let flight_started =
                self.ue_create_decoration(g_ref, record, valid_cable_flight_origin.as_ref());
            if is_cable_record(record) {
                if let (
                    Some(origin),
                    Some((target_pts, cable_weak, initial_cable_len, final_cable_len)),
                ) = (valid_cable_flight_origin, flight_started)
                {
                    let start_target = target_pts[0];
                    let end_target = *target_pts.last().unwrap();
                    let (stage, stage_duration_secs) = if origin.start_at_phase2 {
                        (
                            ThrowFlightStage::Throw2Flight,
                            vanilla_throw_flight_duration_secs(origin.hand_pos, end_target, true),
                        )
                    } else {
                        (
                            ThrowFlightStage::Throw1Flight,
                            vanilla_throw_flight_duration_secs(
                                origin.hand_pos,
                                start_target,
                                false,
                            ),
                        )
                    };
                    self.register_active_throw_flight(
                        Some(g_ref),
                        ActiveThrowFlight {
                            zone_epoch: self.zone_epoch,
                            location_id: zone.to_string(),
                            guid: record.guid,
                            author_peer: origin.author_peer,
                            stage,
                            hand_pos: origin.hand_pos,
                            throw1_start_pos: origin.hand_pos,
                            throw2_start_pos: origin.hand_pos,
                            target_pts,
                            blend_start_pts: Vec::new(),
                            prev_swing_particles: None,
                            swing_sample_accum_secs: 0.0,
                            stage_elapsed_secs: 0.0,
                            stage_duration_secs,
                            elapsed_secs: 0.0,
                            ue_push_accum_secs: 0.0,
                            last_driven_hand_pos: origin.hand_pos,
                            throw2_start_cable_len: initial_cable_len,
                            current_cable_len: initial_cable_len,
                            final_cable_len,
                            style_path: record.style_path.clone(),
                            cable_weak,
                        },
                    );
                    if origin.start_at_phase2 {
                        self.remote_tether_phase2_handoffs =
                            self.remote_tether_phase2_handoffs.saturating_add(1);
                    }
                } else {
                    self.ue_apply_cable_particles(g_ref, record, is_throw);
                    // Late-join / ZoneSnapshot (`is_throw == false`) or non-animated cables MUST
                    // stay cleanly asleep instead of waking live physics simultaneously.
                    self.ue_force_cable_asleep(g_ref, record.guid);
                }
                if is_neon_style(&record.style_path) && self.ue_fix_neon_material(g_ref, record.guid) {
                    self.neon_fixes_applied = self.neon_fixes_applied.saturating_add(1);
                }
            }
            if is_prop_or_ornament_record(record) {
                if let Some(variant) = record.icicle_variant {
                    if is_icicle_style(&record.style_path) {
                        if self.ue_apply_icicle_variant(g_ref, record.guid, variant) {
                            self.icicle_variants_applied =
                                self.icicle_variants_applied.saturating_add(1);
                        }
                    } else {
                        let _ = self.ue_apply_prop_mesh_variant(
                            g_ref,
                            record.guid,
                            &record.style_path,
                            variant,
                        );
                    }
                }
                if record.adjustments.is_empty()
                    && should_apply_prop_mesh_scale(record.rendered_mesh_scale)
                {
                    self.ue_apply_prop_scale(g_ref, record.guid, record.rendered_mesh_scale);
                }
                if let Some(origin) = valid_prop_flight_origin {
                    if let Some(actor) = self.resolve_actor_for_guid(g_ref, record.guid) {
                        let target_pos = unsafe { read_actor_world_location_ue(g_ref, actor) }
                            .filter(|p| is_finite_vec3_f32(*p) && !is_origin_f32(*p))
                            .unwrap_or([
                                record.start_translation[0] as f32,
                                record.start_translation[1] as f32,
                                record.start_translation[2] as f32,
                            ]);
                        if is_valid_throw_origin(origin.hand_pos, target_pos) {
                            let duration_secs = vanilla_throw_flight_duration_secs(
                                origin.hand_pos,
                                target_pos,
                                false,
                            );
                            unsafe {
                                ue_set_actor_world_location(g_ref, actor, origin.hand_pos);
                            }
                            self.mark_echo_suppression(record.guid);
                            self.register_active_prop_flight(
                                Some(g_ref),
                                ActivePropThrowFlight {
                                    zone_epoch: self.zone_epoch,
                                    location_id: zone.to_string(),
                                    guid: record.guid,
                                    author_peer: origin.author_peer,
                                    start_pos: origin.hand_pos,
                                    target_pos,
                                    elapsed_secs: 0.0,
                                    duration_secs,
                                },
                            );
                        }
                    }
                }
            }
        } else {
            // Headless telemetry for Neon/Icicle & remote throw-flight rules so unit tests
            // exercise identical gating, distance, concurrency cap, and purge invariants.
            if let Some(origin) = valid_cable_flight_origin {
                let target_pts: Vec<[f32; 3]> =
                    ensure_valid_cable_curve(record, record.particle_positions.len())
                        .into_iter()
                        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
                        .collect();
                if target_pts.len() >= 2
                    && target_pts.iter().all(|p| is_finite_vec3_f32(*p))
                    && is_valid_throw_origin(origin.hand_pos, target_pts[0])
                    && is_valid_throw_origin(origin.hand_pos, *target_pts.last().unwrap())
                {
                    let start_target = target_pts[0];
                    let end_target = *target_pts.last().unwrap();
                    let (initial_cable_len, final_cable_len) = compute_throw2_cable_lengths(
                        start_target,
                        end_target,
                        origin.hand_pos,
                        record.length,
                        origin.start_at_phase2,
                    );
                    let (stage, stage_duration_secs) = if origin.start_at_phase2 {
                        (
                            ThrowFlightStage::Throw2Flight,
                            vanilla_throw_flight_duration_secs(origin.hand_pos, end_target, true),
                        )
                    } else {
                        (
                            ThrowFlightStage::Throw1Flight,
                            vanilla_throw_flight_duration_secs(
                                origin.hand_pos,
                                start_target,
                                false,
                            ),
                        )
                    };
                    self.register_active_throw_flight(
                        None,
                        ActiveThrowFlight {
                            zone_epoch: self.zone_epoch,
                            location_id: zone.to_string(),
                            guid: record.guid,
                            author_peer: origin.author_peer,
                            stage,
                            hand_pos: origin.hand_pos,
                            throw1_start_pos: origin.hand_pos,
                            throw2_start_pos: origin.hand_pos,
                            target_pts,
                            blend_start_pts: Vec::new(),
                            prev_swing_particles: None,
                            swing_sample_accum_secs: 0.0,
                            stage_elapsed_secs: 0.0,
                            stage_duration_secs,
                            elapsed_secs: 0.0,
                            ue_push_accum_secs: 0.0,
                            last_driven_hand_pos: origin.hand_pos,
                            throw2_start_cable_len: initial_cable_len,
                            current_cable_len: initial_cable_len,
                            final_cable_len,
                            style_path: record.style_path.clone(),
                            cable_weak: FWeakObjectPtr::INVALID,
                        },
                    );
                    if origin.start_at_phase2 {
                        self.remote_tether_phase2_handoffs =
                            self.remote_tether_phase2_handoffs.saturating_add(1);
                    }
                }
            }
            if let Some(origin) = valid_prop_flight_origin {
                let target_pos = [
                    record.start_translation[0] as f32,
                    record.start_translation[1] as f32,
                    record.start_translation[2] as f32,
                ];
                if is_valid_throw_origin(origin.hand_pos, target_pos) {
                    let duration_secs =
                        vanilla_throw_flight_duration_secs(origin.hand_pos, target_pos, false);
                    self.register_active_prop_flight(
                        None,
                        ActivePropThrowFlight {
                            zone_epoch: self.zone_epoch,
                            location_id: zone.to_string(),
                            guid: record.guid,
                            author_peer: origin.author_peer,
                            start_pos: origin.hand_pos,
                            target_pos,
                            elapsed_secs: 0.0,
                            duration_secs,
                        },
                    );
                }
            }
            if is_neon_style(&record.style_path) {
                self.neon_fixes_applied = self.neon_fixes_applied.saturating_add(1);
            }
            if is_icicle_style(&record.style_path) && record.icicle_variant.is_some() {
                self.icicle_variants_applied = self.icicle_variants_applied.saturating_add(1);
            }
        }

        // Queue ForceSetAsleep cable swing-settle pass (450ms post-throw) & ApplyUserAdjustment
        // (200ms post-spawn) regardless of headless/live mode so zone-epoch & Delete purges
        // behave identically offline and in-engine.
        if is_cable_record(record) && is_throw {
            self.pending_swing_settles.push(PendingSwingSettle {
                zone_epoch: self.zone_epoch,
                location_id: zone.to_string(),
                guid: record.guid,
                delay_secs: CABLE_SWING_SETTLE_SECS,
            });
        }
        let epoch = self.zone_epoch;
        for (&kind, data) in &record.adjustments {
            self.pending_adjustments.push(PendingAdjustment {
                zone_epoch: epoch,
                location_id: zone.to_string(),
                guid: record.guid,
                kind,
                data: data.clone(),
                rendered_mesh_scale: is_prop_record(record).then_some(record.rendered_mesh_scale),
                delay_secs: APPLY_ADJUSTMENT_DELAY_SECS,
            });
        }
    }

    fn emit_zone_snapshot(
        &mut self,
        _g: Option<&EngineGlobals>,
        target: Option<PeerId>,
        location_id: &str,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if location_id.is_empty() {
            return;
        }
        if self.is_host {
            self.seed_zone_from_disk(location_id);
        }
        let (zone_rev, ordered_records): (u64, Vec<DecorationRecord>) =
            if let Some(dag) = self.zones.get(location_id) {
                let order = dag.topological_create_order();
                let recs = order
                    .into_iter()
                    .filter_map(|g| dag.get(&g).cloned())
                    .collect();
                (dag.zone_rev(), recs)
            } else {
                (0, Vec::new())
            };

        let Ok(json_bytes) = serde_json::to_vec(&ordered_records) else {
            return;
        };
        let Ok(compressed) = zstd::bulk::compress(&json_bytes, ZSTD_SNAPSHOT_LEVEL) else {
            return;
        };

        self.next_transfer_id = self.next_transfer_id.wrapping_add(1).max(1);
        let transfer_id = self.next_transfer_id;
        let chunks: Vec<Vec<u8>> = if compressed.is_empty() {
            Vec::new()
        } else {
            compressed
                .chunks(SNAPSHOT_CHUNK_BYTES)
                .map(|c| c.to_vec())
                .collect()
        };
        let total_chunks = chunks.len() as u16;
        let total_records = ordered_records.len() as u32;

        out_msgs.push((
            target,
            NetMessage::ZoneSnapshotBegin {
                transfer_id,
                location_id: location_id.to_string(),
                zone_rev,
                total_records,
                total_chunks,
            },
        ));
        for (idx, data) in chunks.into_iter().enumerate() {
            out_msgs.push((
                target,
                NetMessage::ZoneSnapshotChunk {
                    transfer_id,
                    chunk_index: idx as u16,
                    data,
                },
            ));
        }
        out_msgs.push((
            target,
            NetMessage::ZoneSnapshotEnd {
                transfer_id,
                location_id: location_id.to_string(),
                zone_rev,
            },
        ));
        self.snapshots_sent = self.snapshots_sent.saturating_add(1);
    }

    fn finish_incoming_snapshot(
        &mut self,
        g: Option<&EngineGlobals>,
        xfer: IncomingZoneSnapshot,
    ) {
        if xfer.chunks.len() != xfer.total_chunks as usize {
            logger::warn(
                "DEC_SNAP_INCOMPLETE",
                &format!(
                    "zone={} got_chunks={} expected={}",
                    xfer.location_id,
                    xfer.chunks.len(),
                    xfer.total_chunks
                ),
            );
            return;
        }
        let mut compressed = Vec::new();
        for idx in 0..xfer.total_chunks {
            let Some(chunk) = xfer.chunks.get(&idx) else {
                return;
            };
            compressed.extend_from_slice(chunk);
        }

        let decompressed = if compressed.is_empty() {
            Vec::new()
        } else {
            match decompress_zstd_bounded(&compressed, MAX_SNAPSHOT_DECOMPRESSED_BYTES) {
                Ok(b) => b,
                Err(err) => {
                    logger::warn("DEC_SNAP_ZSTD", &format!("zone={} err=\"{err}\"", xfer.location_id));
                    return;
                }
            }
        };

        let records: Vec<DecorationRecord> = if decompressed.is_empty() {
            Vec::new()
        } else {
            match serde_json::from_slice(&decompressed) {
                Ok(r) => r,
                Err(err) => {
                    logger::warn("DEC_SNAP_JSON", &format!("zone={} err=\"{err}\"", xfer.location_id));
                    return;
                }
            }
        };

        let mut auth_dag = ZoneDecDag::new(xfer.location_id.as_str());
        let valid_records: Vec<DecorationRecord> = records
            .into_iter()
            .filter(|r| {
                !r.guid.is_zero()
                    && is_valid_decoration_class_path(&r.class_path)
                    && is_valid_decoration_style_path(&r.style_path)
                    && is_finite_decoration_record(r)
            })
            .collect();
        if !valid_records.is_empty() {
            auth_dag.seed_from_records(valid_records);
        }

        let loc = xfer.location_id.clone();
        self.zones.insert(loc.clone(), auth_dag.clone());
        self.snapshots_applied = self.snapshots_applied.saturating_add(1);

        if loc == self.local_zone || self.local_zone.is_empty() {
            self.reconcile_local_zone(g, &loc, &auth_dag);
        }
        let _ = xfer.total_records;
    }

    fn reconcile_local_zone(
        &mut self,
        g: Option<&EngineGlobals>,
        zone: &str,
        auth_dag: &ZoneDecDag,
    ) {
        let local_map = self.local_applied.entry(zone.to_string()).or_default().clone();
        let plan = auth_dag.reconcile_against_local(&local_map);

        if g.is_some() {
            // Purge any pre-snapshot queued spawns/edits for obsolete or replaced GUIDs so stale
            // paced spawns do not race snapshot deletions.
            self.purge_queued_ops_for_guids(zone, &plan.destroy_order, false);
            if !plan.create_order.is_empty() {
                self.pending_ue_ops.retain(|op| match op {
                    PendingUeDecOp::Spawn {
                        zone: z, record, ..
                    } => !(z == zone && plan.create_order.contains(&record.guid)),
                    _ => true,
                });
            }
            // Queue snapshot reconciliation onto the bounded per-tick FIFO queue so catching up
            // 160+ lights never freezes the game thread on a single frame (preserves child-before-parent
            // destroys and parent-before-child creates).
            let epoch = self.zone_epoch;
            for dg in &plan.destroy_order {
                self.pending_ue_ops.push_back(PendingUeDecOp::Destroy {
                    zone_epoch: epoch,
                    zone: zone.to_string(),
                    guid: *dg,
                    cascade_children: false,
                });
            }
            for cg in &plan.create_order {
                if let Some(rec) = auth_dag.get(cg) {
                    self.pending_ue_ops.push_back(PendingUeDecOp::Spawn {
                        zone_epoch: epoch,
                        zone: zone.to_string(),
                        record: rec.clone(),
                        is_throw: false,
                        throw_origin: None,
                    });
                }
            }
            return;
        }

        self.purge_queued_ops_for_guids(zone, &plan.destroy_order, false);
        self.is_replaying = true;
        // 1. Destroy obsolete / divergent items in strict child-before-parent order.
        for dg in &plan.destroy_order {
            self.mark_echo_suppression(*dg);
            self.active_throw_flights.remove(dg);
            self.active_prop_flights.remove(dg);
            let _ = self.local_applied_remove(zone, *dg);
            self.actor_weaks.remove(dg);
        }
        // 2. Create missing / updated items in strict parent-before-child order.
        for cg in &plan.create_order {
            if let Some(rec) = auth_dag.get(cg) {
                self.spawn_and_track_local(None, zone, rec, false, None);
            }
        }
        self.is_replaying = false;
    }
}

fn decompress_zstd_bounded(compressed: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut decoder =
        zstd::stream::Decoder::new(compressed).map_err(|e| format!("zstd init: {e}"))?;
    let mut out = Vec::new();
    let mut limited = (&mut decoder).take((max_bytes + 1) as u64);
    limited
        .read_to_end(&mut out)
        .map_err(|e| format!("zstd decode: {e}"))?;
    if out.len() > max_bytes {
        return Err(format!("zstd payload exceeds cap ({max_bytes} bytes)"));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// UE5 Runtime Bridge (strictly Game-Thread, FWeakObjectPtr + with_mod_call_guard)
// ---------------------------------------------------------------------------

impl DecorationSyncManager {
    fn resolve_manager(&mut self, g: &EngineGlobals) -> Option<*mut UObject> {
        unsafe {
            if let Some(ptr) = ue_ui::resolve_weak(g, self.manager_weak) {
                return Some(ptr);
            }
            let found = ue_ui::find_live_objects_by_class(g, "BP_DecorationManager_C")
                .into_iter()
                .next()?;
            self.manager_weak = ue_ui::make_weak(g, found);
            Some(found)
        }
    }

    fn resolve_actor_for_guid(&mut self, g: &EngineGlobals, guid: Guid) -> Option<*mut UObject> {
        unsafe {
            if let Some(&weak) = self.actor_weaks.get(&guid) {
                if let Some(ptr) = ue_ui::resolve_weak(g, weak) {
                    return Some(ptr);
                }
            }
            // At most ONE single-pass GUObjectArray scan per game tick; caches ALL live decoration
            // actors encountered in that pass so burst spawns never repeat O(N) scans.
            if self.actor_scan_done_this_tick {
                return None;
            }
            self.actor_scan_done_this_tick = true;
            self.actor_scans_total = self.actor_scans_total.saturating_add(1);
            let mut found = None;
            for actor in ue_ui::find_live_objects_by_classes(g, DECORATION_ACTOR_CLASSES) {
                if self.is_cosmetic_tether_actor(g, actor) {
                    continue;
                }
                if let Some(ag) = read_actor_dec_guid(g, actor) {
                    if !ag.is_zero() {
                        self.actor_weaks.insert(ag, ue_ui::make_weak(g, actor));
                        if ag == guid {
                            found = Some(actor);
                        }
                    }
                }
            }
            found
        }
    }

    fn ue_create_decoration(
        &mut self,
        g: &EngineGlobals,
        rec: &DecorationRecord,
        flight_origin: Option<&ThrowFlightOrigin>,
    ) -> Option<(Vec<[f32; 3]>, FWeakObjectPtr, f32, f32)> {
        let Some(mgr) = self.resolve_manager(g) else {
            return None;
        };
        let mut spawned = false;
        unsafe {
            if crate::sync::proxies::should_repair_null_style_mesh(&rec.style_path).is_some() {
                let _ = crate::sync::proxies::ensure_prop_star_style_mesh_populated(
                    g,
                    None,
                    &rec.style_path,
                    None,
                );
            }
            let Some(func) = ue_ui::find_fn_on_obj(g, mgr, "CreateDecorationFromSaveInfo") else {
                return None;
            };
            let Some(pool) = global_name_pool(g) else {
                return None;
            };
            let psize = (*func).parms_size as usize;
            if psize == 0 || psize > 2048 {
                return None;
            }
            let mut buf = vec![0u8; psize.max(64)];
            let mut field = (*func).base.child_properties;
            let mut wrote_guid = false;
            let mut wrote_info = false;
            let mut out_actor_off: Option<usize> = None;
            while !field.is_null() {
                let prop = field as *const FProperty;
                let off = (*prop).offset_internal.max(0) as usize;
                let cls = if !(*field).class_private.is_null() {
                    pool.resolve_name((*(*field).class_private).name)
                } else {
                    None
                };
                if cls.as_deref() == Some("ObjectProperty")
                    && out_actor_off.is_none()
                    && off + size_of::<*mut UObject>() <= buf.len()
                {
                    // Capture return/out actor slot (e.g. `ReturnValue` / `SpawnedDecoration`) to
                    // populate `actor_weaks` directly in O(1) without scanning `GUObjectArray`.
                    out_actor_off = Some(off);
                } else if cls.as_deref() == Some("StructProperty") {
                    let sp = prop as *const FStructProperty;
                    let sname = if !(*sp).struct_type.is_null() {
                        pool.resolve_name((*(*sp).struct_type).base.base.base.name_private)
                    } else {
                        None
                    };
                    if sname.as_deref() == Some("Guid") && !wrote_guid && off + 16 <= buf.len() {
                        core::ptr::write_unaligned(
                            buf.as_mut_ptr().add(off) as *mut FGuid,
                            guid_to_fguid(rec.guid),
                        );
                        wrote_guid = true;
                    } else if !(*sp).struct_type.is_null() && !wrote_info {
                        let sstruct = &(*(*sp).struct_type).base;
                        if write_decoration_save_info_struct(
                            g,
                            sstruct,
                            pool,
                            buf.as_mut_ptr().add(off),
                            buf.len() - off,
                            rec,
                        ) {
                            wrote_info = true;
                        }
                    }
                }
                field = (*field).next;
            }
            if wrote_guid || wrote_info {
                let want_big_orn_cls = expected_big_ornament_class_name(&rec.class_path);
                let max_attempts = if want_big_orn_cls.is_some() { 16 } else { 1 };
                let mut cached_actor = false;
                for attempt in 0..max_attempts {
                    if let Some(off) = out_actor_off {
                        core::ptr::write_unaligned(
                            buf.as_mut_ptr().add(off) as *mut *mut UObject,
                            core::ptr::null_mut(),
                        );
                    }
                    with_mod_call_guard(|| {
                        let _ = invoke_process_event(
                            g,
                            mgr as *mut c_void,
                            func as *mut c_void,
                            buf.as_mut_ptr() as *mut c_void,
                        );
                    });
                    spawned = true;
                    let mut actor_ptr: *mut UObject = core::ptr::null_mut();
                    if let Some(off) = out_actor_off {
                        actor_ptr =
                            core::ptr::read_unaligned(buf.as_ptr().add(off) as *const *mut UObject);
                    }
                    if actor_ptr.is_null() {
                        self.actor_scan_done_this_tick = false;
                        if let Some(found) = self.resolve_actor_for_guid(g, rec.guid) {
                            actor_ptr = found;
                        }
                    }
                    let got_cls = if !actor_ptr.is_null()
                        && is_readable_range(actor_ptr as usize, size_of::<UObject>())
                        && !(*actor_ptr).class_private.is_null()
                    {
                        pool.resolve_name((*(*actor_ptr).class_private).base.base.base.name_private)
                    } else {
                        None
                    };
                    if let Some(want_cls) = want_big_orn_cls {
                        if got_cls.as_deref() != Some(want_cls) && attempt + 1 < max_attempts {
                            with_mod_call_guard(|| {
                                if let Some(df) = ue_ui::find_fn_on_obj(g, mgr, "DestroyDecoration") {
                                    let mut dp = ue_ui::DynParams::new();
                                    if !dp.write_prop(g, df, "GUID", guid_to_fguid(rec.guid)) {
                                        let _ = dp.write_prop(g, df, "Guid", guid_to_fguid(rec.guid));
                                    }
                                    let _ = dp.call(g, mgr, df);
                                }
                                if !actor_ptr.is_null()
                                    && is_readable_range(actor_ptr as usize, size_of::<UObject>())
                                    && !(*actor_ptr).is_being_destroyed()
                                {
                                    if let Some(kf) = ue_ui::find_fn_on_obj(g, actor_ptr, "K2_DestroyActor") {
                                        let mut kp = ue_ui::DynParams::new();
                                        let _ = kp.call(g, actor_ptr, kf);
                                    }
                                }
                            });
                            self.actor_weaks.remove(&rec.guid);
                            self.actor_scan_done_this_tick = false;
                            continue;
                        }
                        if attempt > 0 {
                            logger::info(
                                "BIG_ORN_SUBCLASS_FIX",
                                &format!(
                                    "guid={} want={want_cls} got={} attempts={}",
                                    rec.guid.to_hex(),
                                    got_cls.as_deref().unwrap_or("?"),
                                    attempt + 1
                                ),
                            );
                        }
                    }
                    if !actor_ptr.is_null()
                        && is_readable_range(actor_ptr as usize, size_of::<UObject>())
                    {
                        self.actor_weaks
                            .insert(rec.guid, ue_ui::make_weak(g, actor_ptr));
                        cached_actor = true;
                    }
                    break;
                }
                if !cached_actor {
                    // Allow one single-pass lookup on cache miss if needed by post-spawn cable/neon fix.
                    self.actor_scan_done_this_tick = false;
                }
            }
        }
        // Sync `FCableSceneProxy` render state by calling
        // `Cable->SetCableWidth(current_width)` right after `CreateDecorationFromSaveInfo` so
        // `bRenderStateDirty` forces proxy recreation for the exact post-spawn `NumSegments`.
        if spawned && is_cable_record(rec) {
            if let Some(actor) = self.resolve_actor_for_guid(g, rec.guid) {
                let cable_opt = unsafe { resolve_cable_component(g, actor) };
                if let Some(cable) = cable_opt {
                    unsafe {
                        let _ = ue_sync_cable_render_state_via_width(g, cable);
                    }
                    if let Some(origin) = flight_origin {
                        if is_finite_vec3_f32(origin.hand_pos) && !is_origin_f32(origin.hand_pos) {
                            let mut live_count =
                                unsafe { read_cable_component_particle_count(g, cable) }
                                    .unwrap_or(0);
                            if live_count >= 2 {
                                let cur_segs = (live_count - 1) as i32;
                                let clamped_segs = cur_segs
                                    .clamp(REMOTE_LIVE_CABLE_MIN_SEGMENTS, REMOTE_LIVE_CABLE_MAX_SEGMENTS);
                                if clamped_segs != cur_segs {
                                    unsafe {
                                        if ue_set_cable_num_segments(g, cable, clamped_segs, false) {
                                            let _ = ue_sync_cable_render_state_via_width(g, cable);
                                            if let Some(updated) =
                                                read_cable_component_particle_count(g, cable)
                                            {
                                                live_count = updated;
                                            }
                                        }
                                    }
                                }
                            }
                            let target_pts: Vec<[f32; 3]> =
                                ensure_valid_cable_curve(rec, live_count)
                                    .into_iter()
                                    .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
                                    .collect();
                            if target_pts.len() == live_count
                                && target_pts.len() >= 2
                                && target_pts.iter().all(|p| is_finite_vec3_f32(*p))
                                && is_valid_throw_origin(origin.hand_pos, target_pts[0])
                                && is_valid_throw_origin(
                                    origin.hand_pos,
                                    *target_pts.last().unwrap(),
                                )
                            {
                                let mut cable_weak = unsafe { ue_ui::make_weak(g, cable) };
                                let end_target = *target_pts.last().unwrap();
                                let (initial_cable_len, final_cable_len) =
                                    compute_throw2_cable_lengths(
                                        target_pts[0],
                                        end_target,
                                        origin.hand_pos,
                                        rec.length,
                                        origin.start_at_phase2,
                                    );
                                unsafe {
                                    if read_cable_length_ue(g, cable).unwrap_or(0.0) < 1.0 {
                                        write_cable_length_ue(g, cable, final_cable_len);
                                    }
                                    configure_remote_cable_live_verlet_ue(
                                        g,
                                        actor,
                                        cable,
                                        false,
                                        false,
                                    );
                                    if origin.start_at_phase2 {
                                        // Smooth stage-2 handoff: pin Actor at End #1, place
                                        // EndSphere at live hand, seed particles from validated
                                        // landed held tether (or full catenary), and match
                                        // `CableLength` + ISM bulbs to the live hand-to-roof span
                                        // so the cable whips cleanly instead of bunching at roof #1.
                                        ue_set_actor_world_location(g, actor, target_pts[0]);
                                        move_cosmetic_end_sphere_ue(g, actor, origin.hand_pos);
                                        let seed_pts = origin
                                            .seeded_particles
                                            .as_deref()
                                            .filter(|p| {
                                                is_valid_phase2_seed_particles(
                                                    p,
                                                    target_pts[0],
                                                    origin.hand_pos,
                                                )
                                            })
                                            .map(|p| p.to_vec())
                                            .unwrap_or_else(|| {
                                                compute_held_tether_catenary(
                                                    target_pts[0],
                                                    origin.hand_pos,
                                                    live_count,
                                                )
                                            });
                                        if seed_pts.len() >= 2 {
                                            ue_apply_cable_particle_points_for_actor(
                                                g,
                                                actor,
                                                seed_pts.len(),
                                                |i| FVector {
                                                    x: seed_pts[i][0] as f64,
                                                    y: seed_pts[i][1] as f64,
                                                    z: seed_pts[i][2] as f64,
                                                },
                                                false,
                                                Some(&mut cable_weak),
                                            );
                                        }
                                        if (initial_cable_len - final_cable_len).abs() > 25.0 {
                                            ue_resize_registered_cable_length_and_bulbs(
                                                g,
                                                actor,
                                                cable,
                                                target_pts[0],
                                                origin.hand_pos,
                                                &rec.style_path,
                                                initial_cable_len,
                                                false,
                                            );
                                        }
                                    } else {
                                        // Cold throw: collapse Actor, EndSphere & particles cleanly
                                        // at hand_pos (zero roof pop) before launching Throw #1.
                                        ue_set_actor_world_location(g, actor, origin.hand_pos);
                                        move_cosmetic_end_sphere_ue(g, actor, origin.hand_pos);
                                        let collapsed = vec![origin.hand_pos; live_count];
                                        ue_apply_cable_particle_points_for_actor(
                                            g,
                                            actor,
                                            collapsed.len(),
                                            |i| FVector {
                                                x: collapsed[i][0] as f64,
                                                y: collapsed[i][1] as f64,
                                                z: collapsed[i][2] as f64,
                                            },
                                            false,
                                            Some(&mut cable_weak),
                                        );
                                    }
                                    ue_reset_cable_particle_velocities(g, cable);
                                    ue_set_cable_tick_enabled(g, cable, true);
                                }
                                return Some((
                                    target_pts,
                                    cable_weak,
                                    initial_cable_len,
                                    final_cable_len,
                                ));
                            }
                        }
                    }
                }
            }
        }
        None
    }

    fn ue_destroy_decoration(
        &mut self,
        g: &EngineGlobals,
        guid: Guid,
        tracked_weak: Option<FWeakObjectPtr>,
    ) {
        let mut destroyed_via_mgr = false;
        if let Some(mgr) = self.resolve_manager(g) {
            unsafe {
                if let Some(func) = ue_ui::find_fn_on_obj(g, mgr, "DestroyDecoration") {
                    let mut params = ue_ui::DynParams::new();
                    let fguid = guid_to_fguid(guid);
                    // Try common Blueprint parameter names or fall back to first Guid property.
                    if !params.write_prop(g, func, "GUID", fguid)
                        && !params.write_prop(g, func, "DecorationGUID", fguid)
                        && !params.write_prop(g, func, "Guid", fguid)
                    {
                        let _ = write_first_guid_param(g, func, &mut params, fguid);
                    }
                    // Always remove the entry from `MasterDecorationList` (`RemoveGUID@16 = true`).
                    let _ = params.write_bool(g, func, "RemoveGUID", true);
                    with_mod_call_guard(|| {
                        let _ = params.call(g, mgr, func);
                    });
                    destroyed_via_mgr = true;
                }
            }
        }
        // Fallback: if the tracked actor weak ref (or a live actor matching `guid` in GUObjectArray)
        // is still alive after `DestroyDecoration`, explicitly invoke `K2_DestroyActor` so zero
        // orphaned UE5 decoration actors are left behind.
        let survivor = tracked_weak
            .filter(|w| !w.is_explicitly_null())
            .and_then(|w| unsafe { ue_ui::resolve_weak(g, w) })
            .or_else(|| {
                if tracked_weak.is_none() || !destroyed_via_mgr {
                    self.actor_scan_done_this_tick = false;
                    self.resolve_actor_for_guid(g, guid)
                } else {
                    None
                }
            });
        if let Some(actor) = survivor {
            unsafe {
                if !actor.is_null()
                    && is_readable_range(actor as usize, size_of::<UObject>())
                    && !(*actor).is_being_destroyed()
                {
                    with_mod_call_guard(|| {
                        if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_DestroyActor") {
                            let mut p = ue_ui::DynParams::new();
                            let _ = p.call(g, actor, f);
                        }
                    });
                }
            }
            self.actor_weaks.remove(&guid);
        }
    }

    fn apply_ue_adjustment_and_scale(
        &mut self,
        g: &EngineGlobals,
        guid: Guid,
        kind: UserAdjustmentType,
        data: &AdjustmentRawData,
        rendered_mesh_scale: Option<[f32; 3]>,
    ) {
        let Some(actor) = self.resolve_actor_for_guid(g, guid) else {
            return;
        };
        unsafe {
            if let Some(func) = ue_ui::find_fn_on_obj(g, actor, "ApplyUserAdjustment") {
                if let Some(pool) = global_name_pool(g) {
                    let psize = (*func).parms_size as usize;
                    if psize > 0 && psize <= 1024 {
                        let mut buf = vec![0u8; psize];
                        let mem = FMemory::from_globals(g);
                        let _owned_str = if mem.is_valid() {
                            UeFString::from_str(mem, &data.string_val).ok()
                        } else {
                            None
                        };
                        let mut field = (*func).base.child_properties;
                        while !field.is_null() {
                            let prop = field as *const FProperty;
                            let off = (*prop).offset_internal.max(0) as usize;
                            let cls = if !(*field).class_private.is_null() {
                                pool.resolve_name((*(*field).class_private).name)
                            } else {
                                None
                            };
                            match cls.as_deref() {
                                Some("ByteProperty") | Some("EnumProperty") if off < buf.len() => {
                                    buf[off] = kind as u8;
                                }
                                Some("BoolProperty") if off < buf.len() => {
                                    // OverrideValue = true
                                    buf[off] = 1;
                                }
                                Some("StructProperty") => {
                                    let sp = prop as *const FStructProperty;
                                    if !(*sp).struct_type.is_null() {
                                        write_adjustment_raw_data_struct(
                                            &(*(*sp).struct_type).base,
                                            pool,
                                            buf.as_mut_ptr().add(off),
                                            buf.len() - off,
                                            data,
                                            _owned_str.as_ref().map(|s| *s.as_raw()),
                                        );
                                    }
                                }
                                _ => {}
                            }
                            field = (*field).next;
                        }
                        with_mod_call_guard(|| {
                            let _ = invoke_process_event(
                                g,
                                actor as *mut c_void,
                                func as *mut c_void,
                                buf.as_mut_ptr() as *mut c_void,
                            );
                        });
                    }
                }
            }
        }
        if let Some(scale) = rendered_mesh_scale {
            if should_apply_prop_mesh_scale(scale) {
                self.ue_apply_prop_scale(g, guid, scale);
            }
        }
    }

    fn read_live_cable_particles(&mut self, g: &EngineGlobals, guid: Guid) -> Option<Vec<[f64; 3]>> {
        let actor = self.resolve_actor_for_guid(g, guid)?;
        unsafe {
            let cable = resolve_cable_component(g, actor)?;
            read_cable_component_particles(g, cable)
        }
    }

    fn ue_apply_cable_particle_points<F>(
        &mut self,
        g: &EngineGlobals,
        guid: Guid,
        count: usize,
        get_pt: F,
        preserve_fixed_ends: bool,
        cached_cable_weak: Option<&mut FWeakObjectPtr>,
    ) where
        F: Fn(usize) -> FVector,
    {
        if count < 2 {
            return;
        }
        let Some(actor) = self.resolve_actor_for_guid(g, guid) else {
            return;
        };
        unsafe {
            ue_apply_cable_particle_points_for_actor(
                g,
                actor,
                count,
                get_pt,
                preserve_fixed_ends,
                cached_cable_weak,
            );
        }
    }

    fn ue_apply_cable_particle_points_f32(
        &mut self,
        g: &EngineGlobals,
        guid: Guid,
        pts: &[[f32; 3]],
        preserve_fixed_ends: bool,
        cached_cable_weak: Option<&mut FWeakObjectPtr>,
    ) {
        self.ue_apply_cable_particle_points(
            g,
            guid,
            pts.len(),
            |i| FVector {
                x: pts[i][0] as f64,
                y: pts[i][1] as f64,
                z: pts[i][2] as f64,
            },
            preserve_fixed_ends,
            cached_cable_weak,
        );
    }

    fn ue_force_cable_asleep(&mut self, g: &EngineGlobals, guid: Guid) {
        if let Some(actor) = self.resolve_actor_for_guid(g, guid) {
            unsafe {
                ue_sleep_remote_cable_actor(g, actor, None);
            }
        }
    }

    fn ue_apply_cable_particles(
        &mut self,
        g: &EngineGlobals,
        rec: &DecorationRecord,
        _is_throw: bool,
    ) {
        let Some(live_pts) = self.read_live_cable_particles(g, rec.guid) else {
            return;
        };
        let curve = ensure_valid_cable_curve(rec, live_pts.len());
        if curve.len() < 2 {
            return;
        }
        self.ue_apply_cable_particle_points(
            g,
            rec.guid,
            curve.len(),
            |i| FVector {
                x: curve[i][0],
                y: curve[i][1],
                z: curve[i][2],
            },
            true,
            None,
        );
    }

    fn settle_replayed_cable_if_drifted(&mut self, g: &EngineGlobals, rec: &DecorationRecord) {
        if self.active_throw_flights.contains_key(&rec.guid) {
            return;
        }
        let drifted = match self.read_live_cable_particles(g, rec.guid) {
            Some(live) => cable_needs_drift_settle(&live, rec),
            None => false,
        };
        if !drifted {
            return;
        }
        self.ue_apply_cable_particles(g, rec, false);
        self.ue_force_cable_asleep(g, rec.guid);
    }

    fn ue_fix_neon_material(&mut self, g: &EngineGlobals, guid: Guid) -> bool {
        let Some(actor) = self.resolve_actor_for_guid(g, guid) else {
            return false;
        };
        unsafe { ue_apply_neon_material_to_actor(g, actor) }
    }

    fn ue_apply_prop_scale(&mut self, g: &EngineGlobals, guid: Guid, scale: [f32; 3]) {
        if !should_apply_prop_mesh_scale(scale) {
            return;
        }
        let Some(actor) = self.resolve_actor_for_guid(g, guid) else {
            return;
        };
        unsafe {
            let Some(mesh) = resolve_prop_variant_mesh_comp_ue(g, actor) else {
                return;
            };
            if ue_ui::read_obj_prop(g, mesh, "StaticMesh")
                .and_then(|m| get_object_path_name(g, m))
                .is_some_and(|p| is_ornament_attach_sphere_mesh(&p))
            {
                return;
            }
            if let Some(func) = ue_ui::find_fn_on_obj(g, mesh, "SetWorldScale3D") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_prop(
                    g,
                    func,
                    "NewScale",
                    FVector {
                        x: scale[0] as f64,
                        y: scale[1] as f64,
                        z: scale[2] as f64,
                    },
                );
                with_mod_call_guard(|| {
                    let _ = p.call(g, mesh, func);
                });
            }
        }
    }

    fn ue_apply_icicle_variant(&mut self, g: &EngineGlobals, guid: Guid, variant: u8) -> bool {
        let Some(&mesh_path) = ICICLE_VARIANT_MESHES.get(variant as usize) else {
            return false;
        };
        let Some(actor) = self.resolve_actor_for_guid(g, guid) else {
            return false;
        };
        unsafe {
            let Some(mesh_comp) = ue_ui::read_obj_prop(g, actor, "DecStaticMesh") else {
                return false;
            };
            let asset = load_asset_object(g, mesh_path);
            if asset.is_null() {
                return false;
            }
            let Some(func) = ue_ui::find_fn_on_obj(g, mesh_comp, "SetStaticMesh") else {
                return false;
            };
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_prop::<*mut UObject>(g, func, "NewMesh", asset);
            with_mod_call_guard(|| {
                let _ = p.call(g, mesh_comp, func);
            });
            true
        }
    }

    fn ue_apply_prop_mesh_variant(
        &mut self,
        g: &EngineGlobals,
        guid: Guid,
        style_path: &str,
        variant: u8,
    ) -> bool {
        let Some(actor) = self.resolve_actor_for_guid(g, guid) else {
            return false;
        };
        unsafe {
            let Some(mesh_comp) = resolve_prop_variant_mesh_comp_ue(g, actor) else {
                return false;
            };
            let style_obj = load_asset_object(g, style_path);
            let Some(target_mesh) = read_style_spawned_mesh_at(g, style_obj, variant as usize) else {
                return false;
            };
            let Some(func) = ue_ui::find_fn_on_obj(g, mesh_comp, "SetStaticMesh") else {
                return false;
            };
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_prop::<*mut UObject>(g, func, "NewMesh", target_mesh);
            with_mod_call_guard(|| {
                let _ = p.call(g, mesh_comp, func);
            });
            true
        }
    }

    fn is_cosmetic_tether_actor(&self, g: &EngineGlobals, obj: *mut UObject) -> bool {
        if obj.is_null() || self.cosmetic_tether_actors.is_empty() {
            return false;
        }
        unsafe {
            self.cosmetic_tether_actors
                .iter()
                .any(|w| !w.is_explicitly_null() && ue_ui::resolve_weak(g, *w) == Some(obj))
        }
    }

    fn queue_or_destroy_cosmetic_actor(
        &mut self,
        g: Option<&EngineGlobals>,
        actor_weak: FWeakObjectPtr,
    ) {
        if actor_weak.is_explicitly_null() {
            return;
        }
        if let Some(g_ref) = g {
            unsafe {
                if let Some(actor) = ue_ui::resolve_weak(g_ref, actor_weak) {
                    destroy_cosmetic_actor_ue(g_ref, actor);
                }
            }
            self.cosmetic_tether_actors.retain(|w| *w != actor_weak);
            self.pending_cosmetic_destroys.retain(|w| *w != actor_weak);
        } else if !self.pending_cosmetic_destroys.contains(&actor_weak) {
            self.pending_cosmetic_destroys.push(actor_weak);
        }
    }

    fn flush_pending_cosmetic_destroys(&mut self, g: &EngineGlobals) {
        let pending = core::mem::take(&mut self.pending_cosmetic_destroys);
        for w in pending {
            if !w.is_explicitly_null() {
                unsafe {
                    if let Some(actor) = ue_ui::resolve_weak(g, w) {
                        destroy_cosmetic_actor_ue(g, actor);
                    }
                }
                self.cosmetic_tether_actors.retain(|x| *x != w);
            }
        }
        let active_weaks: Vec<FWeakObjectPtr> = self
            .remote_held_tethers
            .values()
            .filter(|t| !t.actor_weak.is_explicitly_null())
            .map(|t| t.actor_weak)
            .collect();
        self.cosmetic_tether_actors.retain(|w| {
            if w.is_explicitly_null() {
                return false;
            }
            if active_weaks.contains(w) {
                return true;
            }
            unsafe {
                if let Some(actor) = ue_ui::resolve_weak(g, *w) {
                    destroy_cosmetic_actor_ue(g, actor);
                }
            }
            false
        });
    }

    fn destroy_all_remote_tethers(&mut self, g: Option<&EngineGlobals>) {
        let entries = core::mem::take(&mut self.remote_held_tethers);
        for (_, old) in entries {
            self.queue_or_destroy_cosmetic_actor(g, old.actor_weak);
        }
        if let Some(g_ref) = g {
            self.flush_pending_cosmetic_destroys(g_ref);
            let leftovers = core::mem::take(&mut self.cosmetic_tether_actors);
            for w in leftovers {
                if !w.is_explicitly_null() {
                    unsafe {
                        if let Some(actor) = ue_ui::resolve_weak(g_ref, w) {
                            destroy_cosmetic_actor_ue(g_ref, actor);
                        }
                    }
                }
            }
        } else {
            let leftovers: Vec<FWeakObjectPtr> = self.cosmetic_tether_actors.clone();
            for w in leftovers {
                if !w.is_explicitly_null() && !self.pending_cosmetic_destroys.contains(&w) {
                    self.pending_cosmetic_destroys.push(w);
                }
            }
        }
    }

    fn consume_remote_tether_for_throw(
        &mut self,
        g: Option<&EngineGlobals>,
        author_peer: PeerId,
        location_id: &str,
        op: &DecEditOp,
        author_hand_origin: Option<(PeerId, [f32; 3])>,
    ) -> Option<ThrowFlightOrigin> {
        if author_peer == self.local_peer_id {
            return None;
        }
        let DecEditOp::Upsert {
            record,
            is_throw: true,
        } = op
        else {
            return None;
        };
        if !is_cable_record(record) {
            if let Some(old) = self.remote_held_tethers.remove(&author_peer) {
                self.queue_or_destroy_cosmetic_actor(g, old.actor_weak);
            }
            if is_prop_or_ornament_record(record) {
                let target_pos = [
                    record.start_translation[0] as f32,
                    record.start_translation[1] as f32,
                    record.start_translation[2] as f32,
                ];
                let hand_pos = author_hand_origin
                    .filter(|(peer, pos)| {
                        *peer == author_peer && is_valid_throw_origin(*pos, target_pos)
                    })
                    .map(|(_, pos)| pos)?;
                return Some(ThrowFlightOrigin {
                    author_peer,
                    hand_pos,
                    start_at_phase2: false,
                    seeded_particles: None,
                });
            }
            return None;
        }
        let live_match = self.remote_held_tethers.get(&author_peer).is_some_and(|t| {
            t.zone_id == location_id
                && dist3(
                    record.start_translation,
                    [
                        t.anchor_pos[0] as f64,
                        t.anchor_pos[1] as f64,
                        t.anchor_pos[2] as f64,
                    ],
                ) <= REMOTE_TETHER_PHASE2_HANDOFF_RADIUS_CM
        });
        let cleared_match = if !live_match {
            let matches_recent = self
                .recently_cleared_tethers
                .get(&author_peer)
                .is_some_and(|rc| {
                    rc.zone_epoch == self.zone_epoch
                        && rc.zone_id == location_id
                        && rc.elapsed_secs < RECENTLY_CLEARED_TETHER_TTL_SECS
                        && dist3(
                            record.start_translation,
                            [
                                rc.anchor_pos[0] as f64,
                                rc.anchor_pos[1] as f64,
                                rc.anchor_pos[2] as f64,
                            ],
                        ) <= REMOTE_TETHER_PHASE2_HANDOFF_RADIUS_CM
                });
            if matches_recent {
                self.recently_cleared_tethers.remove(&author_peer)
            } else {
                None
            }
        } else {
            self.recently_cleared_tethers.remove(&author_peer);
            None
        };
        // Preserve an already-active chained held tether (`anchor2`) when the delayed commit
        // matches `recently_cleared_tethers` (`anchor1`) so chained throws never blink/respawn.
        let preserve_chained_tether = !live_match && cleared_match.is_some();
        let (existing_tether_hand, live_tether_particles) = if preserve_chained_tether {
            (
                self.remote_held_tethers
                    .get(&author_peer)
                    .and_then(|t| t.last_hand_pos),
                None,
            )
        } else if let Some(old) = self.remote_held_tethers.remove(&author_peer) {
            let snap = g.and_then(|g_ref| snapshot_weak_cable_particles_f32_ue(g_ref, old.cable_weak));
            self.queue_or_destroy_cosmetic_actor(g, old.actor_weak);
            (old.last_hand_pos, snap)
        } else {
            (None, None)
        };
        let hand_pos = author_hand_origin
            .filter(|(peer, pos)| {
                *peer == author_peer && is_finite_vec3_f32(*pos) && !is_origin_f32(*pos)
            })
            .map(|(_, pos)| pos)
            .or(existing_tether_hand)
            .or_else(|| cleared_match.as_ref().and_then(|rc| rc.last_hand_pos))
            .filter(|pos| is_finite_vec3_f32(*pos) && !is_origin_f32(*pos))?;
        let start_at_phase2 = live_match || cleared_match.is_some();
        let seeded_particles = if live_match {
            live_tether_particles
        } else {
            cleared_match.and_then(|rc| rc.last_live_particles)
        };
        Some(ThrowFlightOrigin {
            author_peer,
            hand_pos,
            start_at_phase2,
            seeded_particles,
        })
    }

    #[cfg(test)]
    fn update_local_held_tether_sample(
        &mut self,
        sample: Option<(FWeakObjectPtr, LocalHeldTetherSample)>,
        dt_f64: f64,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        self.update_local_held_tether_with_finalize_state(
            sample.map(|(w, s)| (w, None, s)),
            false,
            dt_f64,
            out_msgs,
        );
    }

    fn update_local_held_tether_with_finalize_state(
        &mut self,
        sample: Option<(FWeakObjectPtr, Option<Guid>, LocalHeldTetherSample)>,
        tracked_actor_finalized_settling: bool,
        dt_f64: f64,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let target = if self.is_host {
            None
        } else {
            Some(HOST_PEER_ID)
        };
        if !self.in_session || self.local_zone.is_empty() {
            if let Some(prev) = self.local_held_tether.take() {
                if self.in_session {
                    out_msgs.push((
                        target,
                        NetMessage::PlayerHeldTether {
                            peer_id: self.local_peer_id,
                            active: false,
                            zone_id: prev.zone_id,
                            style_asset_path: String::new(),
                            anchor_pos: [0.0; 3],
                            palette: [0; 6],
                        },
                    ));
                }
            }
            return;
        }

        let clean_dt = if dt_f64.is_finite() {
            dt_f64.max(0.0)
        } else {
            0.0
        };

        match sample {
            Some((actor_weak, actor_guid, mut s)) => {
                if !is_finite_vec3_f32(s.anchor_pos)
                    || (s.anchor_pos[0] as f64).abs() > MAX_DECORATION_COORD_CM
                    || (s.anchor_pos[1] as f64).abs() > MAX_DECORATION_COORD_CM
                    || (s.anchor_pos[2] as f64).abs() > MAX_DECORATION_COORD_CM
                {
                    return;
                }
                if !is_valid_decoration_style_path(&s.style_asset_path) {
                    s.style_asset_path = DEFAULT_HELD_TETHER_STYLE_PATH.to_string();
                }
                if let Some(ref mut cur) = self.local_held_tether {
                    let actor_switched = (!actor_weak.is_explicitly_null()
                        && !cur.actor_weak.is_explicitly_null()
                        && cur.actor_weak != actor_weak)
                        || (actor_guid.is_some()
                            && cur.actor_guid.is_some()
                            && cur.actor_guid != actor_guid)
                        || cur.settling_elapsed_secs.is_some();
                    cur.emit_accum_secs += clean_dt;
                    cur.actor_weak = actor_weak;
                    if actor_guid.is_some() {
                        cur.actor_guid = actor_guid;
                    }
                    cur.settling_elapsed_secs = None;
                    let significant_change = actor_switched
                        || cur.zone_id != self.local_zone
                        || cur.style_asset_path != s.style_asset_path
                        || cur.palette != s.palette
                        || dist3_f32(cur.anchor_pos, s.anchor_pos)
                            > LOCAL_HELD_TETHER_ANCHOR_SHIFT_CM;
                    if significant_change
                        || cur.emit_accum_secs >= LOCAL_HELD_TETHER_EMIT_INTERVAL_SECS
                    {
                        cur.zone_id = self.local_zone.clone();
                        cur.style_asset_path = s.style_asset_path.clone();
                        cur.anchor_pos = s.anchor_pos;
                        cur.palette = s.palette;
                        cur.emit_accum_secs = 0.0;
                        out_msgs.push((
                            target,
                            NetMessage::PlayerHeldTether {
                                peer_id: self.local_peer_id,
                                active: true,
                                zone_id: cur.zone_id.clone(),
                                style_asset_path: cur.style_asset_path.clone(),
                                anchor_pos: cur.anchor_pos,
                                palette: cur.palette,
                            },
                        ));
                    }
                } else {
                    self.local_held_tether = Some(LocalHeldTetherState {
                        zone_id: self.local_zone.clone(),
                        style_asset_path: s.style_asset_path.clone(),
                        anchor_pos: s.anchor_pos,
                        palette: s.palette,
                        emit_accum_secs: 0.0,
                        actor_weak,
                        actor_guid,
                        settling_elapsed_secs: None,
                    });
                    out_msgs.push((
                        target,
                        NetMessage::PlayerHeldTether {
                            peer_id: self.local_peer_id,
                            active: true,
                            zone_id: self.local_zone.clone(),
                            style_asset_path: s.style_asset_path,
                            anchor_pos: s.anchor_pos,
                            palette: s.palette,
                        },
                    ));
                }
            }
            None => {
                // On LMB #2, UE5 flips `AttachmentFinalized = true` ~350ms before the 2-sample
                // cable settle gate emits `DecEditCommit`. Hold the active tether across that brief
                // settle window (up to 0.85s) so receivers transition smoothly into the landing arc
                // without blinking out, while still clearing right away on cancel (`X`), actor destroy,
                // tool swap, zone change, or session exit.
                if tracked_actor_finalized_settling {
                    if let Some(ref mut cur) = self.local_held_tether {
                        let elapsed = cur.settling_elapsed_secs.unwrap_or(0.0) + clean_dt;
                        if elapsed < LOCAL_HELD_TETHER_FINALIZE_GRACE_SECS {
                            cur.settling_elapsed_secs = Some(elapsed);
                            cur.emit_accum_secs += clean_dt;
                            if cur.emit_accum_secs >= LOCAL_HELD_TETHER_EMIT_INTERVAL_SECS {
                                cur.emit_accum_secs = 0.0;
                                out_msgs.push((
                                    target,
                                    NetMessage::PlayerHeldTether {
                                        peer_id: self.local_peer_id,
                                        active: true,
                                        zone_id: cur.zone_id.clone(),
                                        style_asset_path: cur.style_asset_path.clone(),
                                        anchor_pos: cur.anchor_pos,
                                        palette: cur.palette,
                                    },
                                ));
                            }
                            return;
                        }
                    }
                }
                if let Some(prev) = self.local_held_tether.take() {
                    out_msgs.push((
                        target,
                        NetMessage::PlayerHeldTether {
                            peer_id: self.local_peer_id,
                            active: false,
                            zone_id: prev.zone_id,
                            style_asset_path: String::new(),
                            anchor_pos: [0.0; 3],
                            palette: [0; 6],
                        },
                    ));
                }
            }
        }
    }

    fn tick_local_held_tether_ue(
        &mut self,
        g: &EngineGlobals,
        dt_f64: f64,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if !self.in_session || self.local_zone.is_empty() {
            self.update_local_held_tether_with_finalize_state(None, false, dt_f64, out_msgs);
            return;
        }
        let Some(local_pawn) = (unsafe { read_local_pawn_ptr_ue(g) }) else {
            self.update_local_held_tether_with_finalize_state(None, false, dt_f64, out_msgs);
            return;
        };
        let local_pawn_pos = unsafe { read_actor_world_location_ue(g, local_pawn) };
        let (is_holding_cable_decoration, pawn_guids) =
            unsafe { read_local_pawn_cable_hold_context_ue(g, local_pawn) };

        let actor_is_finalized_in_sync = |mgr: &Self, guid: Option<Guid>| -> bool {
            guid.is_some_and(|ag| {
                mgr.is_recently_deleted(ag)
                    || mgr
                        .local_applied
                        .get(&mgr.local_zone)
                        .is_some_and(|m| m.contains_key(&ag))
                    || mgr
                        .zones
                        .get(&mgr.local_zone)
                        .is_some_and(|dag| dag.get(&ag).is_some())
            })
        };

        // Fast O(1) check on already-tracked active (non-settling) local tether actor before
        // touching GUObjectArray. When in settling-grace we scan for any newly anchored chained
        // tether first so back-to-back throws switch instantaneously.
        if is_holding_cable_decoration {
            if let Some(ref cur) = self.local_held_tether {
                if cur.settling_elapsed_secs.is_none() && !cur.actor_weak.is_explicitly_null() {
                    if let Some(actor) = unsafe { ue_ui::resolve_weak(g, cur.actor_weak) } {
                        if !self.is_cosmetic_tether_actor(g, actor) {
                            let ag = cur
                                .actor_guid
                                .or_else(|| unsafe { read_actor_dec_guid(g, actor) });
                            let finalized_in_sync = actor_is_finalized_in_sync(self, ag);
                            if let Some(sample) = unsafe {
                                read_local_held_tether_from_actor_ue(
                                    g,
                                    actor,
                                    local_pawn,
                                    local_pawn_pos,
                                    is_holding_cable_decoration,
                                    &pawn_guids,
                                    ag,
                                    finalized_in_sync,
                                )
                            } {
                                let w = cur.actor_weak;
                                self.update_local_held_tether_with_finalize_state(
                                    Some((w, ag, sample)),
                                    false,
                                    dt_f64,
                                    out_msgs,
                                );
                                return;
                            }
                        }
                    }
                }
            } else {
                self.local_held_tether_scan_accum_secs += dt_f64.max(0.0);
                if self.local_held_tether_scan_accum_secs < LOCAL_HELD_TETHER_SCAN_INTERVAL_SECS {
                    return;
                }
                self.local_held_tether_scan_accum_secs = 0.0;
            }

            let mut found: Option<(FWeakObjectPtr, Option<Guid>, LocalHeldTetherSample)> = None;
            for actor in
                unsafe { ue_ui::find_live_objects_by_classes(g, &["BP_Decoration_Cable_C"]) }
            {
                if self.is_cosmetic_tether_actor(g, actor) {
                    continue;
                }
                let ag = unsafe { read_actor_dec_guid(g, actor) };
                let finalized_in_sync = actor_is_finalized_in_sync(self, ag);
                if let Some(sample) = unsafe {
                    read_local_held_tether_from_actor_ue(
                        g,
                        actor,
                        local_pawn,
                        local_pawn_pos,
                        is_holding_cable_decoration,
                        &pawn_guids,
                        ag,
                        finalized_in_sync,
                    )
                } {
                    let weak = unsafe { ue_ui::make_weak(g, actor) };
                    found = Some((weak, ag, sample));
                    break;
                }
            }
            if found.is_some() {
                self.update_local_held_tether_with_finalize_state(found, false, dt_f64, out_msgs);
                return;
            }
        }

        // Check whether the previously tracked tether actor just transitioned
        // `AttachmentFinalized: false -> true` (still alive and settling in UE5, NOT cancelled/destroyed).
        let tracked_actor_finalized_settling = self.local_held_tether.as_ref().is_some_and(|cur| {
            if cur.actor_weak.is_explicitly_null() || cur.zone_id != self.local_zone {
                return false;
            }
            let Some(actor) = (unsafe { ue_ui::resolve_weak(g, cur.actor_weak) }) else {
                return false;
            };
            if self.is_cosmetic_tether_actor(g, actor) || unsafe { is_actor_hidden_ue(g, actor) } {
                return false;
            }
            let owner_match = unsafe {
                ue_ui::read_obj_prop(g, actor, "PlayerRef") == Some(local_pawn)
                    || ue_ui::read_obj_prop(g, actor, "PlayerRef_0") == Some(local_pawn)
            };
            if !owner_match {
                return false;
            }
            if unsafe { read_actor_attachment_finalized(g, actor) } != Some(true) {
                return false;
            }
            let ag = cur
                .actor_guid
                .or_else(|| unsafe { read_actor_dec_guid(g, actor) });
            if actor_is_finalized_in_sync(self, ag) {
                return false;
            }
            true
        });

        self.update_local_held_tether_with_finalize_state(
            None,
            tracked_actor_finalized_settling,
            dt_f64,
            out_msgs,
        );
    }

    fn tick_remote_held_tethers<F>(
        &mut self,
        g: Option<&EngineGlobals>,
        dt_f64: f64,
        peer_hand_lookup: &mut F,
    ) where
        F: FnMut(PeerId, &str) -> Option<[f32; 3]>,
    {
        let clean_dt = if dt_f64.is_finite() {
            dt_f64.max(0.0)
        } else {
            0.0
        };
        let mut expired = Vec::new();
        for (&peer_id, tether) in self.remote_held_tethers.iter_mut() {
            tether.last_rx_elapsed += clean_dt;
            tether.span_rebuild_cooldown_secs =
                (tether.span_rebuild_cooldown_secs - clean_dt).max(0.0);
            if tether.last_rx_elapsed > REMOTE_HELD_TETHER_STALE_SECS
                || tether.zone_id != self.local_zone
                || tether.zone_epoch != self.zone_epoch
            {
                expired.push(peer_id);
            }
        }
        for peer_id in expired {
            if let Some(old) = self.remote_held_tethers.remove(&peer_id) {
                self.queue_or_destroy_cosmetic_actor(g, old.actor_weak);
            }
        }

        let needs_spawn = g.is_some()
            && self
                .remote_held_tethers
                .values()
                .any(|t| t.actor_weak.is_explicitly_null());
        let resolved_mgr = if needs_spawn {
            g.and_then(|g_ref| self.resolve_manager(g_ref))
        } else {
            None
        };

        let mut to_destroy_actors: Vec<FWeakObjectPtr> = Vec::new();
        let active_zone = self.local_zone.clone();
        for (&peer_id, tether) in self.remote_held_tethers.iter_mut() {
            let hand_opt = peer_hand_lookup(peer_id, &active_zone)
                .filter(|h| is_valid_throw_origin(*h, tether.anchor_pos));
            let Some(hand_pos) = hand_opt else {
                tether.last_hand_pos = None;
                tether.last_driven_end_pos = None;
                if !tether.actor_weak.is_explicitly_null() {
                    to_destroy_actors.push(tether.actor_weak);
                    tether.actor_weak = FWeakObjectPtr::INVALID;
                    tether.cable_weak = FWeakObjectPtr::INVALID;
                    tether.spawned_span_cm = 0.0;
                    tether.relaunch_throw1_pending = false;
                }
                continue;
            };
            tether.last_hand_pos = Some(hand_pos);
            let span_cm = dist3_f32(tether.anchor_pos, hand_pos);

            // Lazily lock Throw #1 launch origin & duration on first valid hand sample.
            if tether.phase == HeldTetherPhase::Throw1Flight && tether.throw1_duration_secs <= 0.0 {
                tether.throw1_start_pos = hand_pos;
                tether.throw1_elapsed_secs = 0.0;
                tether.throw1_duration_secs =
                    vanilla_throw_flight_duration_secs(hand_pos, tether.anchor_pos, false);
            }

            let Some(g_ref) = g else {
                // Headless phase advancement (mirrors live UE timing for unit verification).
                if tether.phase == HeldTetherPhase::Throw1Flight {
                    tether.throw1_elapsed_secs += clean_dt;
                    let dur = tether.throw1_duration_secs.max(THROW1_FLIGHT_MIN_SECS) as f64;
                    if tether.throw1_elapsed_secs >= dur - 1e-6 {
                        tether.phase = HeldTetherPhase::HeldLive;
                    }
                }
                if tether.spawned_span_cm <= 1.0 {
                    tether.spawned_span_cm = span_cm;
                } else if tether.phase == HeldTetherPhase::HeldLive
                    && should_rebuild_tether_span(
                        span_cm,
                        tether.spawned_span_cm,
                        tether.span_rebuild_cooldown_secs,
                    )
                {
                    tether.spawned_span_cm = span_cm;
                    tether.span_rebuild_cooldown_secs = REMOTE_HELD_TETHER_SPAN_REBUILD_COOLDOWN_SECS;
                }
                tether.last_driven_end_pos = Some(hand_pos);
                continue;
            };

            if span_cm < 10.0 {
                continue;
            }
            let live_actor = if !tether.actor_weak.is_explicitly_null() {
                unsafe { ue_ui::resolve_weak(g_ref, tether.actor_weak) }
            } else {
                None
            };

            if let Some(actor) = live_actor {
                if tether.relaunch_throw1_pending {
                    tether.relaunch_throw1_pending = false;
                    tether.phase = HeldTetherPhase::Throw1Flight;
                    tether.throw1_start_pos = hand_pos;
                    tether.throw1_elapsed_secs = 0.0;
                    tether.throw1_duration_secs =
                        vanilla_throw_flight_duration_secs(hand_pos, tether.anchor_pos, false);
                    unsafe {
                        if let Some(cable) =
                            resolve_cached_cable_ue(g_ref, actor, Some(&mut tether.cable_weak))
                        {
                            ue_set_cable_tick_enabled(g_ref, cable, false);
                            if should_rebuild_tether_span(span_cm, tether.spawned_span_cm, 0.0) {
                                let new_len = held_tether_cable_length_for_span(span_cm);
                                rebuild_cosmetic_tether_bulbs_in_place_ue(
                                    g_ref,
                                    actor,
                                    cable,
                                    tether.anchor_pos,
                                    hand_pos,
                                    &tether.style_asset_path,
                                    tether.palette,
                                    new_len,
                                    false,
                                );
                                tether.spawned_span_cm = span_cm;
                                tether.span_rebuild_cooldown_secs =
                                    REMOTE_HELD_TETHER_SPAN_REBUILD_COOLDOWN_SECS;
                            }
                            configure_remote_cable_live_verlet_ue(g_ref, actor, cable, true, false);
                            if is_neon_style(&tether.style_asset_path) {
                                let _ = ue_apply_neon_material_to_actor(g_ref, actor);
                            }
                            ue_set_actor_world_location(g_ref, actor, hand_pos);
                            move_cosmetic_end_sphere_ue(g_ref, actor, hand_pos);
                            let n = read_cable_component_particle_count(g_ref, cable)
                                .unwrap_or((COSMETIC_TETHER_NUM_SEGMENTS + 1) as usize);
                            let collapsed = vec![hand_pos; n];
                            ue_apply_cable_particle_points_for_actor(
                                g_ref,
                                actor,
                                collapsed.len(),
                                |i| FVector {
                                    x: collapsed[i][0] as f64,
                                    y: collapsed[i][1] as f64,
                                    z: collapsed[i][2] as f64,
                                },
                                false,
                                Some(&mut tether.cable_weak),
                            );
                            ue_reset_cable_particle_velocities(g_ref, cable);
                            ue_set_cable_tick_enabled(g_ref, cable, true);
                        }
                    }
                    tether.last_driven_end_pos = Some(hand_pos);
                    continue;
                }

                let hand_teleported = tether
                    .last_driven_end_pos
                    .is_some_and(|prev| dist3_f32(prev, hand_pos) > CABLE_TELEPORT_RESET_DIST_CM);

                if tether.phase == HeldTetherPhase::Throw1Flight {
                    tether.throw1_elapsed_secs += clean_dt;
                    let dur = tether.throw1_duration_secs.max(THROW1_FLIGHT_MIN_SECS) as f64;
                    let mut just_landed = false;
                    let start_world = if tether.throw1_elapsed_secs < dur - 1e-6 {
                        eval_vanilla_ballistic_arc(
                            tether.throw1_start_pos,
                            tether.anchor_pos,
                            dur as f32,
                            tether.throw1_elapsed_secs as f32,
                        )
                    } else {
                        tether.phase = HeldTetherPhase::HeldLive;
                        just_landed = true;
                        tether.anchor_pos
                    };
                    unsafe {
                        // Move Actor (Start) first, then EndSphere (child) to the live hand.
                        ue_set_actor_world_location(g_ref, actor, start_world);
                        move_cosmetic_end_sphere_ue(g_ref, actor, hand_pos);
                        if hand_teleported {
                            if let Some(cable) =
                                resolve_cached_cable_ue(g_ref, actor, Some(&mut tether.cable_weak))
                            {
                                let n = read_cable_component_particle_count(g_ref, cable)
                                    .unwrap_or((COSMETIC_TETHER_NUM_SEGMENTS + 1) as usize);
                                let reseed = compute_held_tether_catenary(start_world, hand_pos, n);
                                if reseed.len() >= 2 {
                                    ue_apply_cable_particle_points_for_actor(
                                        g_ref,
                                        actor,
                                        reseed.len(),
                                        |i| FVector {
                                            x: reseed[i][0] as f64,
                                            y: reseed[i][1] as f64,
                                            z: reseed[i][2] as f64,
                                        },
                                        false,
                                        Some(&mut tether.cable_weak),
                                    );
                                }
                                ue_reset_cable_particle_velocities(g_ref, cable);
                            }
                        }
                        if just_landed {
                            if is_neon_style(&tether.style_asset_path) {
                                let _ = ue_apply_neon_material_to_actor(g_ref, actor);
                            }
                            if let Some(cable) =
                                resolve_cached_cable_ue(g_ref, actor, Some(&mut tether.cable_weak))
                            {
                                // Enable vanilla-matched world collision (`bEnableCollision=true`)
                                // now that Throw #1 has landed in `HeldLive`.
                                configure_remote_cable_live_verlet_ue(
                                    g_ref, actor, cable, true, true,
                                );
                                if should_rebuild_tether_span(span_cm, tether.spawned_span_cm, 0.0)
                                {
                                    let new_len = held_tether_cable_length_for_span(span_cm);
                                    rebuild_cosmetic_tether_bulbs_in_place_ue(
                                        g_ref,
                                        actor,
                                        cable,
                                        tether.anchor_pos,
                                        hand_pos,
                                        &tether.style_asset_path,
                                        tether.palette,
                                        new_len,
                                        true,
                                    );
                                    tether.spawned_span_cm = span_cm;
                                    tether.span_rebuild_cooldown_secs =
                                        REMOTE_HELD_TETHER_SPAN_REBUILD_COOLDOWN_SECS;
                                }
                            }
                        }
                    }
                } else {
                    // HeldLive: pin Actor at anchor_pos, move EndSphere to live hand while native
                    // UCableComponent Verlet simulates sway and OnCableTick updates bulbs automatically.
                    unsafe {
                        ue_set_actor_world_location(g_ref, actor, tether.anchor_pos);
                        move_cosmetic_end_sphere_ue(g_ref, actor, hand_pos);
                        if hand_teleported {
                            if let Some(cable) =
                                resolve_cached_cable_ue(g_ref, actor, Some(&mut tether.cable_weak))
                            {
                                let n = read_cable_component_particle_count(g_ref, cable)
                                    .unwrap_or((COSMETIC_TETHER_NUM_SEGMENTS + 1) as usize);
                                let reseed =
                                    compute_held_tether_catenary(tether.anchor_pos, hand_pos, n);
                                if reseed.len() >= 2 {
                                    ue_apply_cable_particle_points_for_actor(
                                        g_ref,
                                        actor,
                                        reseed.len(),
                                        |i| FVector {
                                            x: reseed[i][0] as f64,
                                            y: reseed[i][1] as f64,
                                            z: reseed[i][2] as f64,
                                        },
                                        false,
                                        Some(&mut tether.cable_weak),
                                    );
                                }
                                ue_reset_cable_particle_velocities(g_ref, cable);
                            }
                        }
                        // Hysteretic in-place CableLength + ISM bulb rebuild (zero actor churn, fixed NumSegments).
                        if should_rebuild_tether_span(
                            span_cm,
                            tether.spawned_span_cm,
                            tether.span_rebuild_cooldown_secs,
                        ) {
                            if let Some(cable) =
                                resolve_cached_cable_ue(g_ref, actor, Some(&mut tether.cable_weak))
                            {
                                let new_len = held_tether_cable_length_for_span(span_cm);
                                rebuild_cosmetic_tether_bulbs_in_place_ue(
                                    g_ref,
                                    actor,
                                    cable,
                                    tether.anchor_pos,
                                    hand_pos,
                                    &tether.style_asset_path,
                                    tether.palette,
                                    new_len,
                                    true,
                                );
                                tether.spawned_span_cm = span_cm;
                                tether.span_rebuild_cooldown_secs =
                                    REMOTE_HELD_TETHER_SPAN_REBUILD_COOLDOWN_SECS;
                            }
                        } else if let Some(cable) =
                            resolve_cached_cable_ue(g_ref, actor, Some(&mut tether.cable_weak))
                        {
                            // Keep `Cable->CableLength` smoothly synchronized with live walking
                            // span (4-byte float write, zero actor/ISM churn) so walking further
                            // from the anchor never stretches the tether ruler-straight.
                            let target_len = held_tether_cable_length_for_span(span_cm);
                            let cur_len = read_cable_length_ue(g_ref, cable).unwrap_or(0.0);
                            if (target_len - cur_len).abs() > HELD_TETHER_LIVE_LENGTH_UPDATE_DELTA_CM
                            {
                                write_cable_length_ue(g_ref, cable, target_len);
                            }
                        }
                    }
                }
                tether.last_driven_end_pos = Some(hand_pos);
            } else {
                let mgr_opt = resolved_mgr.or_else(|| unsafe {
                    ue_ui::resolve_weak(g_ref, self.manager_weak).or_else(|| {
                        ue_ui::find_live_objects_by_class(g_ref, "BP_DecorationManager_C")
                            .into_iter()
                            .next()
                    })
                });
                let start_throw1 = tether.phase == HeldTetherPhase::Throw1Flight;
                if let Some((actor_weak, cable_weak)) = unsafe {
                    spawn_cosmetic_tether_actor_ue(
                        g_ref,
                        mgr_opt,
                        &mut self.cosmetic_tether_actors,
                        peer_id,
                        tether.anchor_pos,
                        hand_pos,
                        &tether.style_asset_path,
                        tether.palette,
                        start_throw1,
                    )
                } {
                    tether.actor_weak = actor_weak;
                    tether.cable_weak = cable_weak;
                    tether.spawned_span_cm = span_cm;
                    tether.relaunch_throw1_pending = false;
                    tether.last_driven_end_pos = Some(hand_pos);
                    tether.span_rebuild_cooldown_secs =
                        REMOTE_HELD_TETHER_SPAN_REBUILD_COOLDOWN_SECS;
                }
            }
        }

        for w in to_destroy_actors {
            self.queue_or_destroy_cosmetic_actor(g, w);
        }
    }
}

// ---------------------------------------------------------------------------
// Shared Cable Particle, Neon Material & Cosmetic Tether UE5 Helpers
// ---------------------------------------------------------------------------

unsafe fn ue_apply_cable_particle_points_for_actor<F>(
    g: &EngineGlobals,
    actor: *mut UObject,
    count: usize,
    get_pt: F,
    preserve_fixed_ends: bool,
    mut cached_cable_weak: Option<&mut FWeakObjectPtr>,
) where
    F: Fn(usize) -> FVector,
{
    if count < 2 || actor.is_null() {
        return;
    }
    let cable = if let Some(cw) = cached_cable_weak.as_deref_mut() {
        if !cw.is_explicitly_null() {
            ue_ui::resolve_weak(g, *cw)
        } else {
            None
        }
        .or_else(|| {
            let resolved = resolve_cable_component(g, actor)?;
            *cw = ue_ui::make_weak(g, resolved);
            Some(resolved)
        })
    } else {
        resolve_cable_component(g, actor)
    };
    let Some(cable) = cable else {
        return;
    };
    // Always match `Cable->Particles.Num()` so `SetCableParticleLocations` takes its fast
    // in-place copy branch and never resizes `Particles` / `NumSegments` while
    // `FCableSceneProxy` keeps fixed-size RenderThread vertex buffers.
    let Some(live_count) = read_cable_component_particle_count(g, cable) else {
        return;
    };
    let raw_pts: Vec<[f64; 3]> = (0..count)
        .map(|i| {
            let v = get_pt(i);
            [v.x, v.y, v.z]
        })
        .collect();
    let Some(aligned) = align_cable_particles_to_live_count(&raw_pts, live_count) else {
        return;
    };
    if let Some(func) = ue_ui::find_fn_on_obj(g, cable, "SetCableParticleLocations") {
        let mem = FMemory::from_globals(g);
        if mem.is_valid() {
            let bytes = aligned.len() * size_of::<FVector>();
            let raw_ptr = mem.malloc(bytes, 8) as *mut FVector;
            if !raw_ptr.is_null() {
                for (i, pt) in aligned.iter().enumerate() {
                    core::ptr::write(
                        raw_ptr.add(i),
                        FVector {
                            x: pt[0],
                            y: pt[1],
                            z: pt[2],
                        },
                    );
                }
                let arr = TArray {
                    data: raw_ptr,
                    num: aligned.len() as i32,
                    max: aligned.len() as i32,
                };
                let mut params = ue_ui::DynParams::new();
                if write_first_array_param(g, func, &mut params, arr) {
                    let _ = params.write_bool(g, func, "bResetVelocities", true);
                    let _ = params.write_bool(
                        g,
                        func,
                        "bPreserveFixedEnds",
                        preserve_fixed_ends,
                    );
                    with_mod_call_guard(|| {
                        let _ = params.call(g, cable, func);
                    });
                }
                mem.free(raw_ptr as *mut c_void);
            }
        }
    }
    // Required for StringLights & DS_Cable_Tinsel so asleep cables update instanced bulbs/tinsel.
    if let Some(upd) = ue_ui::find_fn_on_obj(g, actor, "UpdateMeshTransforms") {
        let mut params = ue_ui::DynParams::new();
        with_mod_call_guard(|| {
            let _ = params.call(g, actor, upd);
        });
    }
}

unsafe fn ue_apply_neon_material_to_actor(g: &EngineGlobals, actor: *mut UObject) -> bool {
    let Some(cable) = resolve_cable_component(g, actor) else {
        return false;
    };
    let read_slot0_mat_path = |comp: *mut UObject| -> Option<String> {
        let get_mat = ue_ui::find_fn_on_obj(g, comp, "GetMaterial")?;
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop::<i32>(g, get_mat, "ElementIndex", 0);
        with_mod_call_guard(|| {
            let _ = p.call(g, comp, get_mat);
        });
        let mat_ptr = p.read_prop::<*mut UObject>(g, get_mat, "ReturnValue")?;
        if mat_ptr.is_null() {
            return None;
        }
        get_object_path_name(g, mat_ptr)
    };
    let cable_cur_mat = read_slot0_mat_path(cable);
    let cable_needs_fix =
        should_apply_neon_cable_material("DS_StringLight_Neon", cable_cur_mat.as_deref());
    let end_mesh = ue_ui::read_obj_prop(g, actor, "LightEndMesh");
    let end_needs_fix = end_mesh.is_some_and(|em| {
        let em_mat = read_slot0_mat_path(em);
        should_apply_neon_cable_material("DS_StringLight_Neon", em_mat.as_deref())
    });
    if cable_needs_fix || end_needs_fix {
        let mat = load_asset_object(g, NEON_CABLE_MATERIAL_PATH);
        if !mat.is_null() {
            if cable_needs_fix {
                if let Some(set_mat) = ue_ui::find_fn_on_obj(g, cable, "SetMaterial") {
                    let mut p = ue_ui::DynParams::new();
                    let _ = p.write_prop::<i32>(g, set_mat, "ElementIndex", 0);
                    let _ = p.write_prop::<*mut UObject>(g, set_mat, "Material", mat);
                    with_mod_call_guard(|| {
                        let _ = p.call(g, cable, set_mat);
                    });
                }
                let _ = ue_sync_cable_render_state_via_width(g, cable);
            }
            if end_needs_fix {
                if let Some(em) = end_mesh {
                    if let Some(set_mat) = ue_ui::find_fn_on_obj(g, em, "SetMaterial") {
                        let mut p = ue_ui::DynParams::new();
                        let _ = p.write_prop::<i32>(g, set_mat, "ElementIndex", 0);
                        let _ = p.write_prop::<*mut UObject>(g, set_mat, "Material", mat);
                        with_mod_call_guard(|| {
                            let _ = p.call(g, em, set_mat);
                        });
                    }
                }
            }
        }
    }
    if let Some(hide_fn) = ue_ui::find_fn_on_obj(g, cable, "SetHiddenInGame") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, hide_fn, "NewHidden", false);
        let _ = p.write_bool(g, hide_fn, "bPropagateToChildren", false);
        with_mod_call_guard(|| {
            let _ = p.call(g, cable, hide_fn);
        });
    }
    if let Some(vis_fn) = ue_ui::find_fn_on_obj(g, cable, "SetVisibility") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, vis_fn, "bNewVisibility", true);
        let _ = p.write_bool(g, vis_fn, "bPropagateToChildren", false);
        with_mod_call_guard(|| {
            let _ = p.call(g, cable, vis_fn);
        });
    }
    true
}

unsafe fn read_local_pawn_ptr_ue(g: &EngineGlobals) -> Option<*mut UObject> {
    let world = ue_ui::get_live_gworld(g)?;
    let pc = ue_ui::get_primary_player_controller(g, world)?;
    ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn").or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))
}

unsafe fn read_actor_world_location_ue(g: &EngineGlobals, actor: *mut UObject) -> Option<[f32; 3]> {
    if actor.is_null() {
        return None;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_GetActorLocation") {
        let mut p = ue_ui::DynParams::new();
        if with_mod_call_guard(|| p.call(g, actor, f).is_ok()) {
            if let Some(v) = p.read_prop::<FVector>(g, f, "ReturnValue") {
                if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() {
                    return Some([v.x as f32, v.y as f32, v.z as f32]);
                }
            }
        }
    }
    if !(*actor).class_private.is_null() {
        if let Some(pool) = global_name_pool(g) {
            if let Some(info) =
                resolve_property_offset(&(*(*actor).class_private).base, pool, "PlaceLocation")
            {
                let addr = (actor as usize).saturating_add(info.offset);
                if is_readable_range(addr, size_of::<FVector>()) {
                    let v = core::ptr::read_unaligned(addr as *const FVector);
                    if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() {
                        return Some([v.x as f32, v.y as f32, v.z as f32]);
                    }
                }
            }
        }
    }
    None
}

unsafe fn read_actor_bool_prop_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    prop_name: &str,
) -> Option<bool> {
    if actor.is_null() || (*actor).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*actor).class_private).base, pool, prop_name)?;
    read_bool_property(actor as *const u8, &info)
}

unsafe fn read_cable_length_ue(g: &EngineGlobals, cable: *mut UObject) -> Option<f32> {
    if cable.is_null() || (*cable).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*cable).class_private).base, pool, "CableLength")?;
    let addr = (cable as usize).saturating_add(info.offset);
    if info.element_size == 4 && is_readable_range(addr, 4) {
        let v = core::ptr::read_unaligned(addr as *const f32);
        return v.is_finite().then_some(v);
    }
    if info.element_size == 8 && is_readable_range(addr, 8) {
        let v = core::ptr::read_unaligned(addr as *const f64) as f32;
        return v.is_finite().then_some(v);
    }
    None
}

unsafe fn read_actor_style_obj_ue(g: &EngineGlobals, actor: *mut UObject) -> Option<*mut UObject> {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "GetDecStyle") {
        let mut p = ue_ui::DynParams::new();
        if with_mod_call_guard(|| p.call(g, actor, f).is_ok()) {
            for ret_name in ["ReturnValue", "Style", "DecStyle", "DecorationStyle"] {
                if let Some(obj) = p.read_prop::<*mut UObject>(g, f, ret_name) {
                    if !obj.is_null() && is_readable_range(obj as usize, size_of::<UObject>()) {
                        return Some(obj);
                    }
                }
            }
        }
    }
    for prop in ["DecStyleInfo", "DecorationStyle", "Style", "StyleData"] {
        if let Some(obj) = ue_ui::read_obj_prop(g, actor, prop) {
            return Some(obj);
        }
    }
    None
}

unsafe fn read_linear_color_palette_prop_ue(g: &EngineGlobals, obj: *mut UObject) -> Option<[u32; 6]> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, "Colors")?;
    let addr = (obj as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<TArray<FLinearColor>>()) {
        return None;
    }
    let arr = core::ptr::read_unaligned(addr as *const TArray<FLinearColor>);
    if arr.data.is_null() || arr.num <= 0 || arr.num > 64 {
        return None;
    }
    let count = arr.num as usize;
    if !is_readable_range(arr.data as usize, count * size_of::<FLinearColor>()) {
        return None;
    }
    let slice = arr.as_slice();
    if !has_non_black_linear_colors(slice) {
        return None;
    }
    let mut packed = [0u32; 6];
    for (i, slot) in packed.iter_mut().enumerate() {
        let c = slice[i % count];
        *slot = pack_linear_rgb_to_u32([c.r, c.g, c.b]);
    }
    Some(packed)
}

#[derive(Debug, Clone, Copy)]
struct LocalHeldTetherCandidateMeta {
    is_holding_cable_decoration: bool,
    actor_hidden: bool,
    cable_hidden: bool,
    throw_click_released: bool,
    attachment_finalized: bool,
    owner_matches: bool,
    cable_attach_start: bool,
    cable_attach_end: bool,
    cable_len_cm: f32,
    anchor_dist_cm: f32,
    end_sphere_to_pawn_cm: Option<f32>,
    end_sphere_to_anchor_cm: Option<f32>,
    already_finalized_in_sync: bool,
    matches_pawn_held_or_thrown_guid: bool,
}

fn is_valid_local_held_tether_candidate(meta: &LocalHeldTetherCandidateMeta) -> bool {
    if !meta.is_holding_cable_decoration
        || meta.actor_hidden
        || meta.cable_hidden
        || !meta.throw_click_released
        || meta.attachment_finalized
        || !meta.owner_matches
        || !meta.cable_attach_start
        || !meta.cable_attach_end
        || meta.already_finalized_in_sync
        || !meta.matches_pawn_held_or_thrown_guid
    {
        return false;
    }
    if !meta.cable_len_cm.is_finite()
        || !meta.anchor_dist_cm.is_finite()
        || meta.cable_len_cm <= LOCAL_HELD_TETHER_MIN_SPAN_CM
        || meta.anchor_dist_cm <= LOCAL_HELD_TETHER_MIN_SPAN_CM
    {
        return false;
    }
    if let Some(d_hand) = meta.end_sphere_to_pawn_cm {
        if !d_hand.is_finite() || d_hand > LOCAL_HELD_TETHER_MAX_HAND_DIST_CM {
            return false;
        }
    }
    if let Some(d_span) = meta.end_sphere_to_anchor_cm {
        if !d_span.is_finite() || d_span <= LOCAL_HELD_TETHER_MIN_SPAN_CM {
            return false;
        }
    }
    true
}

fn is_light_bulb_cable_style(style_path: &str) -> bool {
    let lower = style_path.to_ascii_lowercase();
    if lower.contains("garland") || lower.contains("tinsel") || lower.contains("neon") {
        return false;
    }
    lower.contains("stringlight")
        || lower.contains("string_light")
        || lower.contains("bigbulb")
        || lower.contains("lantern")
        || lower.contains("stars")
        || lower.contains("heart")
        || lower.contains("icicle")
}

unsafe fn is_actor_hidden_ue(g: &EngineGlobals, actor: *mut UObject) -> bool {
    if actor.is_null()
        || !is_readable_range(actor as usize, size_of::<UObject>())
        || (*actor).is_being_destroyed()
    {
        return true;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "IsHidden") {
        let mut p = ue_ui::DynParams::new();
        if with_mod_call_guard(|| p.call(g, actor, f).is_ok()) {
            if let Some(hidden) = p.read_bool(g, f, "ReturnValue") {
                if hidden {
                    return true;
                }
            }
        }
    }
    read_actor_bool_prop_ue(g, actor, "bHidden") == Some(true)
}

unsafe fn is_component_hidden_ue(g: &EngineGlobals, comp: *mut UObject) -> bool {
    if comp.is_null()
        || !is_readable_range(comp as usize, size_of::<UObject>())
        || (*comp).is_being_destroyed()
    {
        return true;
    }
    if read_actor_bool_prop_ue(g, comp, "bHiddenInGame") == Some(true) {
        return true;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "IsVisible") {
        let mut p = ue_ui::DynParams::new();
        if with_mod_call_guard(|| p.call(g, comp, f).is_ok()) {
            if p.read_bool(g, f, "ReturnValue") == Some(false) {
                return true;
            }
        }
    }
    false
}

unsafe fn read_component_world_location_ue(
    g: &EngineGlobals,
    comp: *mut UObject,
) -> Option<[f32; 3]> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let f = ue_ui::find_fn_on_obj(g, comp, "K2_GetComponentLocation")?;
    let mut p = ue_ui::DynParams::new();
    with_mod_call_guard(|| p.call(g, comp, f).ok())?;
    let v = p.read_prop::<FVector>(g, f, "ReturnValue")?;
    if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() {
        Some([v.x as f32, v.y as f32, v.z as f32])
    } else {
        None
    }
}

unsafe fn read_obj_guid_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
) -> Option<Guid> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)?;
    let addr = (obj as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<FGuid>()) {
        return None;
    }
    let guid = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
    (!guid.is_zero()).then_some(guid)
}

/// Checks whether `local_pawn` currently has a cable decoration item equipped and collects the
/// pawn's active decoration GUID slots (`CurrentHeldDecoration`, `LastThrownDecoration`,
/// `CurrentDecorationASS`, `PreviousDecorationASS`).
/// Note: `BP_DecorationManager_C::IsPlayerHoldingDecoration(Guid)` checks
/// `Actor->GetAttachParentActor() == PlayerRef`, which becomes false for a tethered cable once
/// LMB #1 anchors its start to a wall, so active-tether gating combines pawn hold state,
/// visibility, cable attachment/length, and `EndSphere` hand proximity.
unsafe fn read_local_pawn_cable_hold_context_ue(
    g: &EngineGlobals,
    local_pawn: *mut UObject,
) -> (bool, Vec<Guid>) {
    let mut guids = Vec::with_capacity(4);
    let mut saw_hold_prop = false;
    if !local_pawn.is_null() && !(*local_pawn).class_private.is_null() {
        if let Some(pool) = global_name_pool(g) {
            let cls = &(*(*local_pawn).class_private).base;
            for prop in [
                "CurrentHeldDecoration",
                "LastThrownDecoration",
                "CurrentDecorationASS",
                "PreviousDecorationASS",
            ] {
                if resolve_property_offset(cls, pool, prop).is_some() {
                    saw_hold_prop = true;
                    if let Some(gv) = read_obj_guid_prop_ue(g, local_pawn, prop) {
                        if !guids.contains(&gv) {
                            guids.push(gv);
                        }
                    }
                }
            }
        }
    }
    let Some(eq) = ue_ui::read_obj_prop(g, local_pawn, "EquippedItem") else {
        return (false, guids);
    };
    if eq.is_null()
        || !is_readable_range(eq as usize, size_of::<UObject>())
        || (*eq).is_being_destroyed()
    {
        return (false, guids);
    }
    if let Some(pool) = global_name_pool(g) {
        let eq_cls = (*eq).class_private;
        if !eq_cls.is_null() && is_readable_range(eq_cls as usize, size_of::<UObject>()) {
            if let Some(cname) = pool.resolve_name((*eq_cls).base.base.base.name_private) {
                let lower = cname.to_ascii_lowercase();
                if lower.contains("scissor")
                    || lower.contains("prop")
                    || lower.contains("ornament")
                    || lower.contains("bike")
                {
                    return (false, guids);
                }
            }
        }
    }
    if saw_hold_prop && guids.is_empty() {
        return (false, guids);
    }
    (true, guids)
}

unsafe fn read_local_held_tether_from_actor_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    local_pawn: *mut UObject,
    local_pawn_pos: Option<[f32; 3]>,
    is_holding_cable_decoration: bool,
    pawn_guids: &[Guid],
    actor_guid: Option<Guid>,
    already_finalized_in_sync: bool,
) -> Option<LocalHeldTetherSample> {
    if !is_holding_cable_decoration || already_finalized_in_sync {
        return None;
    }
    let actor_hidden = is_actor_hidden_ue(g, actor);
    if actor_hidden {
        return None;
    }
    let throw_click_released = read_actor_bool_prop_ue(g, actor, "ThrowClickReleased") == Some(true);
    let attachment_finalized = read_actor_attachment_finalized(g, actor) != Some(false);
    let owner_matches = ue_ui::read_obj_prop(g, actor, "PlayerRef") == Some(local_pawn)
        || ue_ui::read_obj_prop(g, actor, "PlayerRef_0") == Some(local_pawn);
    if !throw_click_released || attachment_finalized || !owner_matches {
        return None;
    }
    let matches_pawn_held_or_thrown_guid = match actor_guid {
        Some(ag) if !pawn_guids.is_empty() => pawn_guids.contains(&ag),
        _ => true,
    };
    if !matches_pawn_held_or_thrown_guid {
        return None;
    }
    let actor_loc = read_actor_world_location_ue(g, actor)?;
    let dec_mesh_simulating = ue_ui::read_obj_prop(g, actor, "DecStaticMesh")
        .and_then(|m| is_component_simulating_physics_ue(g, m))
        .unwrap_or(false);
    let intended_impact = if dec_mesh_simulating {
        read_intended_hit_impact_point_ue(g, actor)
    } else {
        None
    };
    let anchor_pos = resolve_local_tether_anchor_pos(
        actor_loc,
        dec_mesh_simulating,
        intended_impact,
        local_pawn_pos,
    )?;
    let cable = resolve_cable_component(g, actor)?;
    let cable_hidden = is_component_hidden_ue(g, cable);
    let cable_attach_start = read_actor_bool_prop_ue(g, cable, "bAttachStart") != Some(false);
    let cable_attach_end = read_actor_bool_prop_ue(g, cable, "bAttachEnd") != Some(false);
    let cable_len_cm = read_cable_length_ue(g, cable).unwrap_or(0.0);
    let anchor_dist_cm = local_pawn_pos
        .map(|p| dist3_f32(anchor_pos, p))
        .unwrap_or(0.0);

    // The loose end of an active held tether (`EndSphere`) must physically sit at the local
    // player's hand (not anchored on a house wall post-LMB#2 or collapsed at `anchor_pos`).
    let end_pos = ue_ui::read_obj_prop(g, actor, "EndSphere")
        .and_then(|es| read_component_world_location_ue(g, es))
        .or_else(|| {
            read_cable_component_particles(g, cable).and_then(|pts| {
                pts.last()
                    .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
            })
        });
    let end_sphere_to_pawn_cm = match (end_pos, local_pawn_pos) {
        (Some(ep), Some(pp)) => Some(dist3_f32(ep, pp)),
        _ => None,
    };
    let end_sphere_to_anchor_cm = end_pos.map(|ep| dist3_f32(ep, anchor_pos));

    let meta = LocalHeldTetherCandidateMeta {
        is_holding_cable_decoration,
        actor_hidden,
        cable_hidden,
        throw_click_released,
        attachment_finalized,
        owner_matches,
        cable_attach_start,
        cable_attach_end,
        cable_len_cm,
        anchor_dist_cm,
        end_sphere_to_pawn_cm,
        end_sphere_to_anchor_cm,
        already_finalized_in_sync,
        matches_pawn_held_or_thrown_guid,
    };
    if !is_valid_local_held_tether_candidate(&meta) {
        return None;
    }

    let style_obj = read_actor_style_obj_ue(g, actor);
    let style_asset_path = style_obj
        .and_then(|so| get_object_path_name(g, so))
        .filter(|p| is_valid_decoration_style_path(p))
        .unwrap_or_else(|| DEFAULT_HELD_TETHER_STYLE_PATH.to_string());
    let palette = read_linear_color_palette_prop_ue(g, actor)
        .or_else(|| style_obj.and_then(|so| read_linear_color_palette_prop_ue(g, so)))
        .unwrap_or(DEFAULT_HELD_TETHER_PALETTE);
    Some(LocalHeldTetherSample {
        style_asset_path,
        anchor_pos,
        palette,
    })
}

unsafe fn ue_set_component_hidden_ue(g: &EngineGlobals, comp: *mut UObject, hidden: bool) {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetHiddenInGame") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "NewHidden", hidden);
        let _ = p.write_bool(g, f, "bPropagateToChildren", false);
        let _ = p.call(g, comp, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetVisibility") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bNewVisibility", !hidden);
        let _ = p.write_bool(g, f, "bPropagateToChildren", false);
        let _ = p.call(g, comp, f);
    }
}

unsafe fn disable_cosmetic_component_collision_ue(g: &EngineGlobals, comp: *mut UObject) {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetCollisionEnabled") {
        let mut p = ue_ui::DynParams::new();
        for name in ["NewType", "NewCollisionEnabled"] {
            if p.write_prop::<u8>(g, f, name, 0u8) {
                break;
            }
        }
        let _ = p.call(g, comp, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetGenerateOverlapEvents") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bInGenerateOverlapEvents", false);
        let _ = p.call(g, comp, f);
    }
}

unsafe fn neutralize_cosmetic_tether_actor_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    disable_scene_lighting: bool,
) {
    let _ = ue_ui::write_bool_prop(g, actor, "EverRegisterWithManager", false);
    let _ = ue_ui::write_obj_prop(g, actor, "ParentManager", core::ptr::null_mut());
    let _ = ue_ui::write_obj_prop(g, actor, "PlayerRef", core::ptr::null_mut());
    let _ = ue_ui::write_obj_prop(g, actor, "PlayerRef_0", core::ptr::null_mut());
    if disable_scene_lighting {
        let _ = ue_ui::write_bool_prop(g, actor, "AffectSceneLighting", false);
    }
    let _ = ue_ui::write_bool_prop(g, actor, "DisableMeshes", false);
    let _ = ue_ui::write_bool_prop(g, actor, "AutoResizeCable", false);
    let _ = ue_ui::write_bool_prop(g, actor, "CanSleep1", false);
    let _ = ue_ui::write_bool_prop(g, actor, "ThrowClickReleased", false);
    let _ = ue_ui::write_bool_prop(g, actor, "AttachmentFinalized", false);
    if !(*actor).class_private.is_null() {
        if let Some(pool) = global_name_pool(g) {
            if let Some(info) =
                resolve_property_offset(&(*(*actor).class_private).base, pool, "Self GUID")
            {
                let addr = (actor as usize).saturating_add(info.offset);
                if is_readable_range(addr, size_of::<FGuid>()) {
                    core::ptr::write_unaligned(addr as *mut FGuid, FGuid::default());
                }
            }
        }
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorEnableCollision") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bNewActorEnableCollision", false);
        let _ = p.call(g, actor, f);
    }
    for comp_name in ["DecStaticMesh", "LightEndMesh", "EndSphere", "Cable"] {
        if let Some(c) = ue_ui::read_obj_prop(g, actor, comp_name) {
            disable_cosmetic_component_collision_ue(g, c);
            if comp_name == "DecStaticMesh" || comp_name == "EndSphere" {
                ue_set_component_simulate_physics(g, c, false);
            }
            if comp_name == "LightEndMesh" {
                // Hide the cosmetic hand end-cap sphere so the remote tether plugs cleanly into
                // the peer's live hand / glowing held coil without a protruding floating dot.
                ue_set_component_hidden_ue(g, c, true);
            }
            if comp_name == "Cable" {
                let _ = ue_ui::write_bool_prop(g, c, "bEnableCollision", false);
            }
        }
    }
}

unsafe fn write_obj_number_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
    val: f32,
) {
    if obj.is_null()
        || !is_readable_range(obj as usize, size_of::<UObject>())
        || (*obj).is_being_destroyed()
        || (*obj).class_private.is_null()
        || !val.is_finite()
    {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name) else {
        return;
    };
    let addr = (obj as usize).saturating_add(info.offset);
    if info.element_size == 4 && is_readable_range(addr, 4) {
        core::ptr::write_unaligned(addr as *mut f32, val);
    } else if info.element_size == 8 && is_readable_range(addr, 8) {
        core::ptr::write_unaligned(addr as *mut f64, val as f64);
    }
}

unsafe fn write_obj_vector_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
    val: FVector,
) {
    if obj.is_null()
        || !is_readable_range(obj as usize, size_of::<UObject>())
        || (*obj).is_being_destroyed()
        || (*obj).class_private.is_null()
    {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name) else {
        return;
    };
    let addr = (obj as usize).saturating_add(info.offset);
    if info.element_size as usize >= size_of::<FVector>()
        && is_readable_range(addr, size_of::<FVector>())
    {
        core::ptr::write_unaligned(addr as *mut FVector, val);
    }
}

unsafe fn resolve_cached_cable_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    cached_cable_weak: Option<&mut FWeakObjectPtr>,
) -> Option<*mut UObject> {
    if actor.is_null()
        || !is_readable_range(actor as usize, size_of::<UObject>())
        || (*actor).is_being_destroyed()
    {
        return None;
    }
    if let Some(cw) = cached_cable_weak {
        if !cw.is_explicitly_null() {
            if let Some(c) = ue_ui::resolve_weak(g, *cw) {
                return Some(c);
            }
        }
        let resolved = resolve_cable_component(g, actor)?;
        *cw = ue_ui::make_weak(g, resolved);
        Some(resolved)
    } else {
        resolve_cable_component(g, actor)
    }
}

unsafe fn read_cable_component_particles_f32(
    g: &EngineGlobals,
    cable: *mut UObject,
) -> Option<Vec<[f32; 3]>> {
    let pts = read_cable_component_particles(g, cable)?;
    let out: Vec<[f32; 3]> = pts
        .into_iter()
        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
        .collect();
    if out.len() >= 2 && out.iter().all(|p| is_finite_vec3_f32(*p)) {
        Some(out)
    } else {
        None
    }
}

fn snapshot_weak_cable_particles_f32_ue(
    g: &EngineGlobals,
    cable_weak: FWeakObjectPtr,
) -> Option<Vec<[f32; 3]>> {
    if cable_weak.is_explicitly_null() {
        return None;
    }
    unsafe {
        let cable = ue_ui::resolve_weak(g, cable_weak)?;
        read_cable_component_particles_f32(g, cable)
    }
}

unsafe fn ue_set_actor_world_location(g: &EngineGlobals, actor: *mut UObject, pos: [f32; 3]) {
    if actor.is_null()
        || !is_readable_range(actor as usize, size_of::<UObject>())
        || (*actor).is_being_destroyed()
        || !is_finite_vec3_f32(pos)
    {
        return;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_SetActorLocation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewLocation",
            FVector {
                x: pos[0] as f64,
                y: pos[1] as f64,
                z: pos[2] as f64,
            },
        );
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", true);
        with_mod_call_guard(|| {
            let _ = p.call(g, actor, f);
        });
    }
}

unsafe fn ue_set_actor_tick_enabled(g: &EngineGlobals, actor: *mut UObject, enabled: bool) {
    if actor.is_null()
        || !is_readable_range(actor as usize, size_of::<UObject>())
        || (*actor).is_being_destroyed()
    {
        return;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorTickEnabled") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bEnabled", enabled);
        with_mod_call_guard(|| {
            let _ = p.call(g, actor, f);
        });
    }
}

unsafe fn ue_set_cable_tick_enabled(g: &EngineGlobals, cable: *mut UObject, enabled: bool) {
    if cable.is_null()
        || !is_readable_range(cable as usize, size_of::<UObject>())
        || (*cable).is_being_destroyed()
    {
        return;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, cable, "SetComponentTickEnabled") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bEnabled", enabled);
        with_mod_call_guard(|| {
            let _ = p.call(g, cable, f);
        });
    }
}

unsafe fn ue_set_component_simulate_physics(g: &EngineGlobals, comp: *mut UObject, simulate: bool) {
    if comp.is_null()
        || !is_readable_range(comp as usize, size_of::<UObject>())
        || (*comp).is_being_destroyed()
    {
        return;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetSimulatePhysics") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bSimulate", simulate);
        with_mod_call_guard(|| {
            let _ = p.call(g, comp, f);
        });
    }
}

unsafe fn ue_reset_cable_particle_velocities(g: &EngineGlobals, cable: *mut UObject) {
    if cable.is_null()
        || !is_readable_range(cable as usize, size_of::<UObject>())
        || (*cable).is_being_destroyed()
    {
        return;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, cable, "ResetParticleVelocities") {
        let mut p = ue_ui::DynParams::new();
        with_mod_call_guard(|| {
            let _ = p.call(g, cable, f);
        });
    }
}

/// Refreshes `FCableSceneProxy` by calling `UCableComponent::SetCableWidth(current_width)`, which
/// unconditionally calls `UActorComponent::MarkRenderStateDirty()` (with no equality early-out),
/// forcing `DoDeferredRenderUpdates_Concurrent` to recreate `FCableSceneProxy` with matching
/// `NumSegments` before any `SendRenderDynamicData_Concurrent` upload reaches RenderThread.
unsafe fn ue_sync_cable_render_state_via_width(g: &EngineGlobals, cable: *mut UObject) -> bool {
    if cable.is_null()
        || !is_readable_range(cable as usize, size_of::<UObject>())
        || (*cable).is_being_destroyed()
    {
        return false;
    }
    let width = read_obj_number_prop_ue(g, cable, "CableWidth")
        .filter(|w| w.is_finite() && *w > 0.05)
        .unwrap_or(10.0)
        .clamp(0.1, 100.0);
    let Some(func) = ue_ui::find_fn_on_obj(g, cable, "SetCableWidth") else {
        return false;
    };
    let mut p = ue_ui::DynParams::new();
    let mut wrote = false;
    for name in ["NewCableWidth", "CableWidth", "Width", "NewWidth", "InWidth"] {
        if p.write_prop::<f32>(g, func, name, width) {
            wrote = true;
            break;
        }
    }
    if !wrote {
        if let Some(pool) = global_name_pool(g) {
            let mut field = (*func).base.child_properties;
            while !field.is_null() && is_readable_range(field as usize, size_of::<FProperty>()) {
                let cls = if !(*field).class_private.is_null() {
                    pool.resolve_name((*(*field).class_private).name)
                } else {
                    None
                };
                if let Some(pname) = pool.resolve_name((*field).name_private) {
                    if cls.as_deref() == Some("FloatProperty")
                        && p.write_prop::<f32>(g, func, &pname, width)
                    {
                        wrote = true;
                        break;
                    } else if cls.as_deref() == Some("DoubleProperty")
                        && p.write_prop::<f64>(g, func, &pname, width as f64)
                    {
                        wrote = true;
                        break;
                    }
                }
                field = (*field).next;
            }
        }
    }
    if !wrote {
        return false;
    }
    with_mod_call_guard(|| p.call(g, cable, func).is_ok())
}

/// Safely resizes `UCableComponent::NumSegments` & `Particles` via `SetNumSegments(NewNumSegments, bPreserveShape)`
/// (which calls `MarkRenderStateDirty()` so `FCableSceneProxy` matches the new segment count).
unsafe fn ue_set_cable_num_segments(
    g: &EngineGlobals,
    cable: *mut UObject,
    num_segments: i32,
    preserve_shape: bool,
) -> bool {
    if cable.is_null()
        || !is_readable_range(cable as usize, size_of::<UObject>())
        || (*cable).is_being_destroyed()
    {
        return false;
    }
    let clamped = num_segments.clamp(2, REMOTE_LIVE_CABLE_MAX_SEGMENTS);
    let Some(func) = ue_ui::find_fn_on_obj(g, cable, "SetNumSegments") else {
        return false;
    };
    let mut p = ue_ui::DynParams::new();
    let wrote = p.write_prop::<i32>(g, func, "NewNumSegments", clamped)
        || p.write_prop::<i32>(g, func, "NumSegments", clamped);
    if !wrote {
        return false;
    }
    let _ = p.write_bool(g, func, "bPreserveShape", preserve_shape);
    with_mod_call_guard(|| p.call(g, cable, func).is_ok())
}

/// Attaches `Cable` end directly to `EndSphere` with `SocketName = None` and explicitly zeros
/// `Cable->EndLocation = (0, 0, 0)` so `GetEndPositions` never doubles `EndSphere`'s displacement.
unsafe fn ue_attach_cable_end_to_end_sphere(
    g: &EngineGlobals,
    actor: *mut UObject,
    cable: *mut UObject,
) {
    if actor.is_null() || cable.is_null() {
        return;
    }
    let _ = ue_ui::write_bool_prop(g, cable, "bAttachStart", true);
    let _ = ue_ui::write_bool_prop(g, cable, "bAttachEnd", true);
    if let Some(end_sphere) = ue_ui::read_obj_prop(g, actor, "EndSphere") {
        if let Some(func) = ue_ui::find_fn_on_obj(g, cable, "SetAttachEndToComponent") {
            let mut p = ue_ui::DynParams::new();
            let mut wrote_comp = p.write_prop::<*mut UObject>(g, func, "Component", end_sphere);
            let mut wrote_sock = p.write_prop::<FName>(g, func, "SocketName", FName::NONE);
            if !wrote_comp || !wrote_sock {
                if let Some(pool) = global_name_pool(g) {
                    let mut field = (*func).base.child_properties;
                    while !field.is_null()
                        && is_readable_range(field as usize, size_of::<FProperty>())
                    {
                        let cls = if !(*field).class_private.is_null() {
                            pool.resolve_name((*(*field).class_private).name)
                        } else {
                            None
                        };
                        if let Some(pname) = pool.resolve_name((*field).name_private) {
                            if !wrote_comp && cls.as_deref() == Some("ObjectProperty") {
                                wrote_comp =
                                    p.write_prop::<*mut UObject>(g, func, &pname, end_sphere);
                            } else if !wrote_sock && cls.as_deref() == Some("NameProperty") {
                                wrote_sock = p.write_prop::<FName>(g, func, &pname, FName::NONE);
                            }
                        }
                        field = (*field).next;
                    }
                }
            }
            if wrote_comp {
                with_mod_call_guard(|| {
                    let _ = p.call(g, cable, func);
                });
            }
        }
    }
    write_obj_vector_prop_ue(
        g,
        cable,
        "EndLocation",
        FVector {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
    );
}

/// Applies all mandatory live-Verlet invariants on a remote `BP_Decoration_Cable_C`:
/// - `SetActorTickEnabled(false)` & `AutoResizeCable=false` (prevents color wipe & overshoot teleport)
/// - `CanSleep1=false` (defeats 0.5s `CheckCableVelocity` auto-sleep timer while active)
/// - `bEnableCollision`: `true` (`CollisionFriction=0.2`, `CableGravityScale=1.0`, matching live
///   vanilla) ONLY during cosmetic `HeldLive` so tethers drape cleanly over ramps/railings, and
///   `false` during fast flights (`Throw1Flight`/`Throw2Flight`) & `PostLandingSwing`
/// - `bUseSubstepping=true`, `SubstepTime=0.01f`, `SolverIterations=2`, `CustomTimeDilation=1.0f`
/// - `bSkipCableUpdateWhenNotVisible=false`, `bSkipCableUpdateWhenNotOwnerRecentlyRendered=false`
/// - Kinematic `DecStaticMesh` & `EndSphere` (`SetSimulatePhysics(false)`)
/// - `SetAttachEndToComponent(EndSphere, None)` + `Cable->EndLocation = (0,0,0)`.
unsafe fn configure_remote_cable_live_verlet_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    cable: *mut UObject,
    is_cosmetic: bool,
    enable_held_collision: bool,
) {
    if actor.is_null()
        || cable.is_null()
        || !is_readable_range(actor as usize, size_of::<UObject>())
        || !is_readable_range(cable as usize, size_of::<UObject>())
        || (*actor).is_being_destroyed()
        || (*cable).is_being_destroyed()
    {
        return;
    }
    let cfg = remote_cable_verlet_config(is_cosmetic, enable_held_collision);
    ue_set_actor_tick_enabled(g, actor, false);
    let _ = ue_ui::write_bool_prop(g, actor, "AutoResizeCable", false);
    let _ = ue_ui::write_bool_prop(g, actor, "CanSleep1", false);
    write_obj_number_prop_ue(g, actor, "CustomTimeDilation", 1.0);
    let _ = ue_ui::write_bool_prop(g, cable, "bEnableCollision", cfg.enable_collision);
    write_obj_number_prop_ue(g, cable, "CollisionFriction", cfg.collision_friction);
    write_obj_number_prop_ue(g, cable, "CableGravityScale", cfg.gravity_scale);
    let _ = ue_ui::write_bool_prop(g, cable, "bUseSubstepping", true);
    write_obj_number_prop_ue(g, cable, "SubstepTime", cfg.substep_time);
    write_obj_i32_prop_ue(g, cable, "SolverIterations", cfg.solver_iterations);
    let _ = ue_ui::write_bool_prop(g, cable, "bSkipCableUpdateWhenNotVisible", false);
    let _ = ue_ui::write_bool_prop(g, cable, "bSkipCableUpdateWhenNotOwnerRecentlyRendered", false);
    for comp_name in ["DecStaticMesh", "EndSphere"] {
        if let Some(c) = ue_ui::read_obj_prop(g, actor, comp_name) {
            ue_set_component_simulate_physics(g, c, false);
            if is_cosmetic {
                disable_cosmetic_component_collision_ue(g, c);
            }
        }
    }
    ue_attach_cable_end_to_end_sphere(g, actor, cable);
}

/// Cleanly puts a remote `BP_Decoration_Cable_C` back to sleep: disables `Cable` tick, restores
/// `CanSleep1 = true`, calls `ForceSetAsleep()`, and keeps `SetActorTickEnabled(false)`.
unsafe fn ue_sleep_remote_cable_actor(
    g: &EngineGlobals,
    actor: *mut UObject,
    cached_cable_weak: Option<&mut FWeakObjectPtr>,
) {
    if actor.is_null()
        || !is_readable_range(actor as usize, size_of::<UObject>())
        || (*actor).is_being_destroyed()
    {
        return;
    }
    if let Some(cable) = resolve_cached_cable_ue(g, actor, cached_cable_weak) {
        ue_set_cable_tick_enabled(g, cable, false);
    }
    let _ = ue_ui::write_bool_prop(g, actor, "CanSleep1", true);
    if let Some(sleep_fn) = ue_ui::find_fn_on_obj(g, actor, "ForceSetAsleep") {
        let mut params = ue_ui::DynParams::new();
        with_mod_call_guard(|| {
            let _ = params.call(g, actor, sleep_fn);
        });
    }
    ue_set_actor_tick_enabled(g, actor, false);
}

unsafe fn is_component_simulating_physics_ue(
    g: &EngineGlobals,
    comp: *mut UObject,
) -> Option<bool> {
    if comp.is_null()
        || !is_readable_range(comp as usize, size_of::<UObject>())
        || (*comp).is_being_destroyed()
    {
        return None;
    }
    let f = ue_ui::find_fn_on_obj(g, comp, "IsSimulatingPhysics")?;
    let mut p = ue_ui::DynParams::new();
    let _ = p.write_prop::<FName>(g, f, "BoneName", FName::NONE);
    if with_mod_call_guard(|| p.call(g, comp, f).is_ok()) {
        return p.read_bool(g, f, "ReturnValue");
    }
    None
}

unsafe fn read_intended_hit_impact_point_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
) -> Option<[f32; 3]> {
    if actor.is_null()
        || !is_readable_range(actor as usize, size_of::<UObject>())
        || (*actor).class_private.is_null()
    {
        return None;
    }
    let pool = global_name_pool(g)?;
    let mut cur: *const UStruct = &(*(*actor).class_private).base;
    while !cur.is_null() && is_readable_range(cur as usize, size_of::<UStruct>()) {
        let mut field = (*cur).child_properties;
        while !field.is_null() && is_readable_range(field as usize, size_of::<FProperty>()) {
            if pool.resolve_name((*field).name_private).as_deref() == Some("IntendedMouseWorldHit")
            {
                let cls_name = if !(*field).class_private.is_null() {
                    pool.resolve_name((*(*field).class_private).name)
                } else {
                    None
                };
                if cls_name.as_deref() != Some("StructProperty")
                    || !is_readable_range(field as usize, size_of::<FStructProperty>())
                {
                    return None;
                }
                let sp = &*(field as *const FStructProperty);
                if sp.struct_type.is_null()
                    || !is_readable_range(sp.struct_type as usize, size_of::<UStruct>())
                {
                    return None;
                }
                let outer_off = sp.base.offset_internal.max(0) as usize;
                let inner_struct = &(*sp.struct_type).base;
                for sub_name in ["ImpactPoint", "Location"] {
                    if let Some(sub_info) = resolve_property_offset(inner_struct, pool, sub_name) {
                        if sub_info.element_size as usize == size_of::<FVector>() {
                            let addr = (actor as usize)
                                .saturating_add(outer_off)
                                .saturating_add(sub_info.offset);
                            if is_readable_range(addr, size_of::<FVector>()) {
                                let v = core::ptr::read_unaligned(addr as *const FVector);
                                let pt = [v.x as f32, v.y as f32, v.z as f32];
                                if is_finite_vec3_f32(pt) && !is_origin_f32(pt) {
                                    return Some(pt);
                                }
                            }
                        }
                    }
                }
                return None;
            }
            field = (*field).next;
        }
        cur = (*cur).super_struct;
    }
    None
}

unsafe fn ue_call_set_cable_length_and_spawn_lights(
    g: &EngineGlobals,
    actor: *mut UObject,
    start_pos: [f32; 3],
    end_pos: [f32; 3],
    target_cable_len: f32,
) -> bool {
    let Some(set_len_fn) = ue_ui::find_fn_on_obj(g, actor, "Set Cable Length and Spawn Lights")
    else {
        return false;
    };
    let mut lp = ue_ui::DynParams::new();
    let _ = lp.write_prop(
        g,
        set_len_fn,
        "Start",
        FVector {
            x: start_pos[0] as f64,
            y: start_pos[1] as f64,
            z: start_pos[2] as f64,
        },
    );
    let _ = lp.write_prop(
        g,
        set_len_fn,
        "End",
        FVector {
            x: end_pos[0] as f64,
            y: end_pos[1] as f64,
            z: end_pos[2] as f64,
        },
    );
    let _ = lp.write_prop::<f64>(g, set_len_fn, "Multiplier", 1.0);
    let _ = lp.write_bool(g, set_len_fn, "Auto-set length (ignore start/end)", false);
    let _ = lp.write_prop::<f64>(g, set_len_fn, "ForcedLength", target_cable_len as f64);
    // Keep `ResetNumSegments = false` so `FCableSceneProxy`'s fixed segment count never changes.
    let _ = lp.write_bool(g, set_len_fn, "ResetNumSegments", false);
    let _ = lp.write_prop::<f64>(g, set_len_fn, "SegmentLengthMultiplier", 1.0);
    with_mod_call_guard(|| lp.call(g, actor, set_len_fn).is_ok())
}

unsafe fn ue_clear_actor_isms_and_zero_count(g: &EngineGlobals, actor: *mut UObject) {
    write_obj_i32_prop_ue(g, actor, "NumInstances", 0);
    let existing_isms = collect_actor_ism_components_ue(g, actor);
    for &ism in &existing_isms {
        if let Some(clear_fn) = ue_ui::find_fn_on_obj(g, ism, "ClearInstances") {
            let mut cp = ue_ui::DynParams::new();
            with_mod_call_guard(|| {
                let _ = cp.call(g, ism, clear_fn);
            });
        }
    }
}

unsafe fn ue_invoke_update_mesh_transforms(g: &EngineGlobals, actor: *mut UObject) {
    if let Some(upd_fn) = ue_ui::find_fn_on_obj(g, actor, "UpdateMeshTransforms") {
        let mut up = ue_ui::DynParams::new();
        with_mod_call_guard(|| {
            let _ = up.call(g, actor, upd_fn);
        });
    }
}

/// Resizes a registered `BP_Decoration_Cable_C`'s `CableLength` and ISM bulb instances in-place
/// (keeping `NumSegments` fixed so RenderThread vertex buffers stay valid) during `Throw2Flight` handoffs and
/// restores the final authoritative length before `PostLandingSwing` / sleep.
#[allow(clippy::too_many_arguments)]
unsafe fn ue_resize_registered_cable_length_and_bulbs(
    g: &EngineGlobals,
    actor: *mut UObject,
    cable: *mut UObject,
    start_pos: [f32; 3],
    end_pos: [f32; 3],
    style_path: &str,
    target_cable_len: f32,
    keep_tick_enabled: bool,
) {
    if actor.is_null()
        || cable.is_null()
        || (*actor).is_being_destroyed()
        || (*cable).is_being_destroyed()
        || !target_cable_len.is_finite()
        || target_cable_len < 1.0
    {
        return;
    }
    let neon = is_neon_style(style_path);
    if neon {
        write_cable_length_ue(g, cable, target_cable_len);
        configure_remote_cable_live_verlet_ue(g, actor, cable, false, false);
        let _ = ue_apply_neon_material_to_actor(g, actor);
        ue_set_cable_tick_enabled(g, cable, keep_tick_enabled);
        return;
    }
    ue_clear_actor_isms_and_zero_count(g, actor);
    let _ = ue_call_set_cable_length_and_spawn_lights(g, actor, start_pos, end_pos, target_cable_len);
    let actual_len = read_cable_length_ue(g, cable).unwrap_or(0.0);
    let len_tol = (target_cable_len * 0.15).max(25.0);
    let live_instances: usize = collect_actor_ism_components_ue(g, actor)
        .iter()
        .map(|&c| ism_instance_count_ue(g, c))
        .sum();
    if (actual_len - target_cable_len).abs() > len_tol || live_instances == 0 {
        write_cable_length_ue(g, cable, target_cable_len);
        ue_clear_actor_isms_and_zero_count(g, actor);
        with_mod_call_guard(|| {
            if let Some(spawn_meshes) = ue_ui::find_fn_on_obj(g, actor, "SpawnMeshes") {
                let mut sm = ue_ui::DynParams::new();
                let _ = sm.call(g, actor, spawn_meshes);
            }
        });
    }
    let style_obj = read_actor_style_obj_ue(g, actor)
        .filter(|p| !p.is_null())
        .unwrap_or_else(|| load_asset_object(g, style_path));
    let palette = read_linear_color_palette_prop_ue(g, actor)
        .or_else(|| {
            (!style_obj.is_null())
                .then(|| read_linear_color_palette_prop_ue(g, style_obj))
                .flatten()
        })
        .unwrap_or(DEFAULT_HELD_TETHER_PALETTE);
    let _ = ensure_cable_bulbs_and_colors_ue(
        g,
        actor,
        style_obj,
        style_path,
        palette,
        false,
        false,
    );
    with_mod_call_guard(|| {
        configure_remote_cable_live_verlet_ue(g, actor, cable, false, false);
    });
    ue_invoke_update_mesh_transforms(g, actor);
    ue_set_cable_tick_enabled(g, cable, keep_tick_enabled);
}

/// Rebuilds a persistent cosmetic tether's `CableLength` and ISM bulb instances in-place on large
/// hysteretic span shifts without destroying the actor or mutating `NumSegments`.
#[allow(clippy::too_many_arguments)]
unsafe fn rebuild_cosmetic_tether_bulbs_in_place_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    cable: *mut UObject,
    anchor_pos: [f32; 3],
    hand_pos: [f32; 3],
    style_asset_path: &str,
    palette: [u32; 6],
    new_cable_len: f32,
    enable_held_collision: bool,
) {
    if actor.is_null()
        || cable.is_null()
        || (*actor).is_being_destroyed()
        || (*cable).is_being_destroyed()
    {
        return;
    }
    let mut style_obj = load_asset_object(g, style_asset_path);
    if style_obj.is_null() && style_asset_path != DEFAULT_HELD_TETHER_STYLE_PATH {
        style_obj = load_asset_object(g, DEFAULT_HELD_TETHER_STYLE_PATH);
    }
    let neon = is_neon_style(style_asset_path);
    if neon {
        write_cable_length_ue(g, cable, new_cable_len);
        let mut neon_mat_ok = false;
        with_mod_call_guard(|| {
            neutralize_cosmetic_tether_actor_ue(g, actor, true);
            configure_remote_cable_live_verlet_ue(g, actor, cable, true, enable_held_collision);
            neon_mat_ok = ue_apply_neon_material_to_actor(g, actor);
        });
        ue_set_cable_tick_enabled(g, cable, true);
        let final_cable_len = read_cable_length_ue(g, cable).unwrap_or(0.0);
        logger::info(
            "tether",
            &format!(
                "cosmetic_rebuilt actor={actor:p} span_cm={:.1} target_len={new_cable_len:.1} cable_len={final_cable_len:.1} neon=true neon_mat_ok={neon_mat_ok}",
                dist3_f32(anchor_pos, hand_pos),
            ),
        );
        return;
    }

    // Clear stale ISM instances & zero `actor.NumInstances` before rebuilding so instance count
    // strictly matches the new `CableLength` and stale counts can never mask an empty rebuild.
    ue_clear_actor_isms_and_zero_count(g, actor);
    let _ = ue_call_set_cable_length_and_spawn_lights(g, actor, anchor_pos, hand_pos, new_cable_len);

    let actual_len = read_cable_length_ue(g, cable).unwrap_or(0.0);
    let len_tol = (new_cable_len * 0.15).max(25.0);
    let post_set_instances: usize = collect_actor_ism_components_ue(g, actor)
        .iter()
        .map(|&c| ism_instance_count_ue(g, c))
        .sum();
    if (actual_len - new_cable_len).abs() > len_tol || post_set_instances == 0 {
        write_cable_length_ue(g, cable, new_cable_len);
        ue_clear_actor_isms_and_zero_count(g, actor);
        with_mod_call_guard(|| {
            if let Some(spawn_meshes) = ue_ui::find_fn_on_obj(g, actor, "SpawnMeshes") {
                let mut sm = ue_ui::DynParams::new();
                let _ = sm.call(g, actor, spawn_meshes);
            }
        });
    }

    let mut stats = ensure_cosmetic_tether_bulbs_and_colors_ue(
        g,
        actor,
        style_obj,
        style_asset_path,
        palette,
        false,
    );
    if stats.num_instances == 0 {
        stats = ensure_cosmetic_tether_bulbs_and_colors_ue(
            g,
            actor,
            style_obj,
            style_asset_path,
            palette,
            true,
        );
    }

    with_mod_call_guard(|| {
        neutralize_cosmetic_tether_actor_ue(g, actor, true);
        configure_remote_cable_live_verlet_ue(g, actor, cable, true, enable_held_collision);
    });
    ue_invoke_update_mesh_transforms(g, actor);
    ue_set_cable_tick_enabled(g, cable, true);

    let final_cable_len = read_cable_length_ue(g, cable).unwrap_or(0.0);
    let apply_status = format_cosmetic_ism_log_status(stats.ism_count, stats.apply_ok);
    logger::info(
        "tether",
        &format!(
            "cosmetic_rebuilt actor={actor:p} span_cm={:.1} target_len={new_cable_len:.1} cable_len={final_cable_len:.1} num_instances={} ism_count={} apply_ok={apply_status}",
            dist3_f32(anchor_pos, hand_pos),
            stats.num_instances,
            stats.ism_count,
        ),
    );
}

unsafe fn write_cable_length_ue(g: &EngineGlobals, cable: *mut UObject, length_cm: f32) {
    if cable.is_null() || (*cable).class_private.is_null() || !length_cm.is_finite() {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let Some(info) = resolve_property_offset(&(*(*cable).class_private).base, pool, "CableLength")
    else {
        return;
    };
    let addr = (cable as usize).saturating_add(info.offset);
    if info.element_size == 4 && is_readable_range(addr, 4) {
        core::ptr::write_unaligned(addr as *mut f32, length_cm);
    } else if info.element_size == 8 && is_readable_range(addr, 8) {
        core::ptr::write_unaligned(addr as *mut f64, length_cm as f64);
    }
}

unsafe fn read_obj_number_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
) -> Option<f32> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)?;
    let addr = (obj as usize).saturating_add(info.offset);
    if info.element_size == 4 && is_readable_range(addr, 4) {
        let v = core::ptr::read_unaligned(addr as *const f32);
        return v.is_finite().then_some(v);
    }
    if info.element_size == 8 && is_readable_range(addr, 8) {
        let v = core::ptr::read_unaligned(addr as *const f64) as f32;
        return v.is_finite().then_some(v);
    }
    None
}

unsafe fn read_obj_i32_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
) -> Option<i32> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)?;
    let addr = (obj as usize).saturating_add(info.offset);
    if info.element_size == 4 && is_readable_range(addr, 4) {
        return Some(core::ptr::read_unaligned(addr as *const i32));
    }
    None
}

unsafe fn write_obj_i32_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
    val: i32,
) {
    if obj.is_null() || (*obj).class_private.is_null() {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name) else {
        return;
    };
    let addr = (obj as usize).saturating_add(info.offset);
    if info.element_size == 4 && is_readable_range(addr, 4) {
        core::ptr::write_unaligned(addr as *mut i32, val);
    }
}

unsafe fn read_obj_u8_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
) -> Option<u8> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)?;
    let addr = (obj as usize).saturating_add(info.offset);
    if info.element_size == 1 && is_readable_range(addr, 1) {
        return Some(core::ptr::read_unaligned(addr as *const u8));
    }
    None
}

unsafe fn read_linear_color_vec_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
) -> Option<Vec<FLinearColor>> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)?;
    let addr = (obj as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<TArray<FLinearColor>>()) {
        return None;
    }
    let arr = core::ptr::read_unaligned(addr as *const TArray<FLinearColor>);
    if arr.data.is_null() || arr.num <= 0 || arr.num > 64 {
        return None;
    }
    let count = arr.num as usize;
    if !is_readable_range(arr.data as usize, count * size_of::<FLinearColor>()) {
        return None;
    }
    Some(arr.as_slice().to_vec())
}

unsafe fn collect_actor_ism_components_ue(g: &EngineGlobals, actor: *mut UObject) -> Vec<*mut UObject> {
    let mut out = Vec::new();
    if actor.is_null() || !is_readable_range(actor as usize, size_of::<UObject>()) {
        return out;
    }
    let ism_cls = ue_ui::find_or_load_class(g, PATH_ISM_COMPONENT_CLASS);
    if ism_cls.is_null() {
        return out;
    }
    let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_GetComponentsByClass") else {
        return out;
    };
    let mut p = ue_ui::DynParams::new();
    if !p.write_prop::<*mut UObject>(g, f, "ComponentClass", ism_cls as *mut UObject) {
        return out;
    }
    if with_mod_call_guard(|| p.call(g, actor, f).is_ok()) {
        if let Some(arr) = p.read_prop::<TArray<*mut UObject>>(g, f, "ReturnValue") {
            if !arr.data.is_null()
                && arr.num > 0
                && arr.num <= 64
                && is_readable_range(arr.data as usize, (arr.num as usize) * size_of::<*mut UObject>())
            {
                for &c in arr.as_slice().iter().take(16) {
                    if !c.is_null()
                        && is_readable_range(c as usize, size_of::<UObject>())
                        && !(*c).is_being_destroyed()
                        && !out.contains(&c)
                    {
                        out.push(c);
                    }
                }
            }
            if !arr.data.is_null() {
                let mem = FMemory::from_globals(g);
                if mem.is_valid() {
                    mem.free(arr.data as *mut c_void);
                }
            }
        }
    }
    out
}

unsafe fn ism_instance_count_ue(g: &EngineGlobals, ism: *mut UObject) -> usize {
    if ism.is_null() || !is_readable_range(ism as usize, size_of::<UObject>()) {
        return 0;
    }
    let Some(f) = ue_ui::find_fn_on_obj(g, ism, "GetInstanceCount") else {
        return 0;
    };
    let mut p = ue_ui::DynParams::new();
    if with_mod_call_guard(|| p.call(g, ism, f).is_ok()) {
        if let Some(n) = p.read_prop::<i32>(g, f, "ReturnValue") {
            return n.max(0) as usize;
        }
    }
    0
}

unsafe fn is_struct_pod_safe_ue(
    sstruct: &UStruct,
    pool: &lutt_ue5::FNamePool,
    depth: u8,
) -> bool {
    if depth > 3 {
        return false;
    }
    let mut field = sstruct.child_properties;
    let mut count = 0usize;
    while !field.is_null() && count < 64 {
        if !is_readable_range(field as usize, size_of::<FProperty>()) {
            return false;
        }
        let cls_name = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        match cls_name.as_deref() {
            Some(
                "ObjectProperty"
                | "ClassProperty"
                | "BoolProperty"
                | "ByteProperty"
                | "EnumProperty"
                | "Int8Property"
                | "Int16Property"
                | "IntProperty"
                | "Int64Property"
                | "UInt16Property"
                | "UInt32Property"
                | "UInt64Property"
                | "FloatProperty"
                | "DoubleProperty"
                | "NameProperty"
                | "WeakObjectProperty",
            ) => {}
            Some("StructProperty") => {
                let sp = field as *const FStructProperty;
                if (*sp).struct_type.is_null()
                    || !is_readable_range((*sp).struct_type as usize, size_of::<UStruct>())
                {
                    return false;
                }
                if !is_struct_pod_safe_ue(&(*(*sp).struct_type).base, pool, depth + 1) {
                    return false;
                }
            }
            _ => return false,
        }
        field = (*field).next;
        count += 1;
    }
    true
}

unsafe fn read_raw_array_prop_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
) -> Option<(*const u8, usize, usize)> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let mut cur: *const UStruct = &(*(*obj).class_private).base;
    while !cur.is_null() && is_readable_range(cur as usize, size_of::<UStruct>()) {
        let mut field = (*cur).child_properties;
        while !field.is_null() && is_readable_range(field as usize, size_of::<FProperty>()) {
            if pool.resolve_name((*field).name_private).as_deref() == Some(prop_name) {
                let cls_name = if !(*field).class_private.is_null() {
                    pool.resolve_name((*(*field).class_private).name)
                } else {
                    None
                };
                if cls_name.as_deref() != Some("ArrayProperty") {
                    return None;
                }
                if !is_readable_range(field as usize, size_of::<FArrayProperty>()) {
                    return None;
                }
                let arr_prop = &*(field as *const FArrayProperty);
                if arr_prop.inner.is_null()
                    || !is_readable_range(arr_prop.inner as usize, size_of::<FProperty>())
                {
                    return None;
                }
                let elem_size = (*arr_prop.inner).element_size.max(0) as usize;
                let off = arr_prop.base.offset_internal.max(0) as usize;
                let addr = (obj as usize).saturating_add(off);
                if elem_size == 0 || !is_readable_range(addr, size_of::<TArray<u8>>()) {
                    return None;
                }
                let arr = core::ptr::read_unaligned(addr as *const TArray<u8>);
                if arr.data.is_null() || arr.num <= 0 || arr.num > 16 {
                    return None;
                }
                let count = arr.num as usize;
                let total_bytes = count.checked_mul(elem_size)?;
                if !is_readable_range(arr.data as usize, total_bytes) {
                    return None;
                }
                return Some((arr.data as *const u8, count, elem_size));
            }
            field = (*field).next;
        }
        cur = (*cur).super_struct;
    }
    None
}

/// Fallback bulb ISM spawner when `BP_Decoration_Cable_C::SpawnMeshes` skips unregistered
/// cosmetic actors (`GetDecStyle() == null` when `Register == false`): invokes
/// `SpawnMeshesFromConfig(Config, UpdateTransforms=true)` directly for every config in
/// `actor.CableMeshConfigs` (or `style_obj["Cable Mesh Configs"]`).
unsafe fn spawn_cosmetic_isms_from_configs_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    style_obj: *mut UObject,
    out_isms: &mut Vec<*mut UObject>,
) {
    let Some(spawn_fn) = ue_ui::find_fn_on_obj(g, actor, "SpawnMeshesFromConfig") else {
        return;
    };
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let psize = (*spawn_fn).parms_size as usize;
    if psize == 0 || psize > 512 {
        return;
    }
    // Locate `Config` (StructProperty), `UpdateTransforms` (BoolProperty), and `Out ISM Component` (ObjectProperty).
    let mut config_off: Option<usize> = None;
    let mut config_size = 0usize;
    let mut config_pod_safe = false;
    let mut upd_info = None;
    let mut out_ism_off: Option<usize> = None;
    let mut field = (*spawn_fn).base.child_properties;
    while !field.is_null() && is_readable_range(field as usize, size_of::<FProperty>()) {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        if off < psize {
            let fname = pool.resolve_name((*field).name_private).unwrap_or_default();
            let cls = if !(*field).class_private.is_null() {
                pool.resolve_name((*(*field).class_private).name)
            } else {
                None
            };
            if fname == "Config" && cls.as_deref() == Some("StructProperty") {
                let sp = prop as *const FStructProperty;
                if !(*sp).struct_type.is_null()
                    && is_readable_range((*sp).struct_type as usize, size_of::<UStruct>())
                {
                    config_off = Some(off);
                    config_size = (*prop).element_size.max(0) as usize;
                    config_pod_safe = is_struct_pod_safe_ue(&(*(*sp).struct_type).base, pool, 0);
                }
            } else if fname == "UpdateTransforms" {
                upd_info = resolve_property_offset(&(*spawn_fn).base, pool, "UpdateTransforms");
            } else if cls.as_deref() == Some("ObjectProperty")
                && off + size_of::<*mut UObject>() <= psize
            {
                out_ism_off = Some(off);
            }
        }
        field = (*field).next;
    }
    let (Some(cfg_off), Some(ism_off)) = (config_off, out_ism_off) else {
        return;
    };
    if !config_pod_safe || config_size == 0 || cfg_off + config_size > psize {
        return;
    }
    let Some((data_ptr, count, elem_size)) = read_raw_array_prop_ue(g, actor, "CableMeshConfigs")
        .or_else(|| {
            (!style_obj.is_null())
                .then(|| read_raw_array_prop_ue(g, style_obj, "Cable Mesh Configs"))
                .flatten()
        })
    else {
        return;
    };
    if elem_size != config_size {
        return;
    }
    for i in 0..count.min(8) {
        let mut buf = vec![0u8; psize];
        core::ptr::copy_nonoverlapping(
            data_ptr.add(i * elem_size),
            buf.as_mut_ptr().add(cfg_off),
            elem_size,
        );
        if let Some(ref uinfo) = upd_info {
            let _ = lutt_ue5::write_bool_property(buf.as_mut_ptr(), uinfo, true);
        }
        let ok = with_mod_call_guard(|| {
            invoke_process_event(
                g,
                actor as *mut c_void,
                spawn_fn as *mut c_void,
                buf.as_mut_ptr() as *mut c_void,
            )
            .is_ok()
        });
        if ok {
            let ism = core::ptr::read_unaligned(buf.as_ptr().add(ism_off) as *const *mut UObject);
            if !ism.is_null()
                && is_readable_range(ism as usize, size_of::<UObject>())
                && !(*ism).is_being_destroyed()
                && !out_isms.contains(&ism)
            {
                out_isms.push(ism);
            }
        }
    }
}

const COSMETIC_BULB_CUSTOM_DATA_FLOATS: i32 = 5;
const COSMETIC_BULB_COLOR_MIN_LUMA_SUM: f32 = 0.01;

#[derive(Debug, Clone, Copy, Default)]
struct CosmeticBulbApplyStats {
    ism_count: usize,
    num_instances: usize,
    set_num_custom_data_ok: bool,
    apply_ok: bool,
    colors_len: usize,
    intensity: f32,
}

fn is_non_black_linear_color(c: &FLinearColor) -> bool {
    c.r.is_finite()
        && c.g.is_finite()
        && c.b.is_finite()
        && (c.r.max(0.0) + c.g.max(0.0) + c.b.max(0.0)) >= COSMETIC_BULB_COLOR_MIN_LUMA_SUM
}

fn has_non_black_linear_colors(colors: &[FLinearColor]) -> bool {
    !colors.is_empty() && colors.iter().any(is_non_black_linear_color)
}

fn unpack_palette_to_linear_colors(palette: [u32; 6]) -> Vec<FLinearColor> {
    palette
        .iter()
        .map(|&packed| {
            let rgb = unpack_u32_to_linear_rgb(packed);
            FLinearColor {
                r: rgb[0],
                g: rgb[1],
                b: rgb[2],
                a: 1.0,
            }
        })
        .collect()
}

fn resolve_cosmetic_bulb_colors(
    actor_colors: Option<Vec<FLinearColor>>,
    style_colors: Option<Vec<FLinearColor>>,
    palette: [u32; 6],
) -> Vec<FLinearColor> {
    if let Some(c) = actor_colors.filter(|v| has_non_black_linear_colors(v)) {
        return c;
    }
    if let Some(c) = style_colors.filter(|v| has_non_black_linear_colors(v)) {
        return c;
    }
    let from_wire = unpack_palette_to_linear_colors(palette);
    if has_non_black_linear_colors(&from_wire) {
        return from_wire;
    }
    unpack_palette_to_linear_colors(DEFAULT_HELD_TETHER_PALETTE)
}

fn resolve_cosmetic_bulb_intensity(
    actor_intensity: Option<f32>,
    style_intensity: Option<f32>,
    style_asset_path: &str,
) -> f32 {
    let raw = actor_intensity
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| style_intensity.filter(|v| v.is_finite() && *v > 0.0))
        .unwrap_or(DEFAULT_COSMETIC_BULB_LIGHT_INTENSITY);
    if is_light_bulb_cable_style(style_asset_path) {
        raw.max(DEFAULT_COSMETIC_BULB_LIGHT_INTENSITY)
    } else if raw <= 0.0 || !raw.is_finite() {
        DEFAULT_COSMETIC_BULB_LIGHT_INTENSITY
    } else {
        raw
    }
}

unsafe fn read_ism_custom_data_state_ue(
    g: &EngineGlobals,
    ism: *mut UObject,
) -> (Option<i32>, Option<(usize, bool)>) {
    let num_floats = read_obj_i32_prop_ue(g, ism, "NumCustomDataFloats");
    let buf_state = (|| {
        if ism.is_null() || (*ism).class_private.is_null() {
            return None;
        }
        let pool = global_name_pool(g)?;
        let info =
            resolve_property_offset(&(*(*ism).class_private).base, pool, "PerInstanceSMCustomData")?;
        let addr = (ism as usize).saturating_add(info.offset);
        if !is_readable_range(addr, size_of::<TArray<f32>>()) {
            return None;
        }
        let arr = core::ptr::read_unaligned(addr as *const TArray<f32>);
        let len = arr.num.max(0) as usize;
        Some((len, !arr.data.is_null()))
    })();
    (num_floats, buf_state)
}

unsafe fn call_ism_set_num_custom_data_floats_ue(
    g: &EngineGlobals,
    ism: *mut UObject,
    num_floats: i32,
) -> bool {
    let Some(set_fn) = ue_ui::find_fn_on_obj(g, ism, "SetNumCustomDataFloats") else {
        return false;
    };
    let mut p = ue_ui::DynParams::new();
    let wrote = p.write_prop::<i32>(g, set_fn, "InNumCustomDataFloats", num_floats)
        || p.write_prop::<i32>(g, set_fn, "NumCustomDataFloats", num_floats);
    if !wrote {
        return false;
    }
    with_mod_call_guard(|| p.call(g, ism, set_fn).is_ok())
}

/// Ensures `UInstancedStaticMeshComponent::PerInstanceSMCustomData` is allocated to at least
/// `instance_count * required_floats` via `SetNumCustomDataFloats(InNumCustomDataFloats)`.
/// Handles the early-out when `NumCustomDataFloats` was written directly without resizing
/// `PerInstanceSMCustomData` by bouncing `0 -> required_floats`.
unsafe fn ensure_ism_custom_data_allocated_ue(
    g: &EngineGlobals,
    ism: *mut UObject,
    required_floats: i32,
    instance_count: usize,
) -> bool {
    if ism.is_null() || instance_count == 0 || required_floats <= 0 {
        return false;
    }
    let needed_len = instance_count.saturating_mul(required_floats as usize);
    let (pre_floats, pre_buf) = read_ism_custom_data_state_ue(g, ism);
    let already_allocated = pre_floats.is_some_and(|n| n >= required_floats)
        && pre_buf.is_some_and(|(len, non_null)| len >= needed_len && non_null);
    if already_allocated {
        return true;
    }

    // If `NumCustomDataFloats` already equals `required_floats` while `PerInstanceSMCustomData`
    // is still under-allocated, `SetNumCustomDataFloats(required_floats)` early-outs unless we
    // bounce through 0 first.
    if pre_floats == Some(required_floats) {
        let _ = call_ism_set_num_custom_data_floats_ue(g, ism, 0);
    }
    if !call_ism_set_num_custom_data_floats_ue(g, ism, required_floats) {
        return false;
    }

    let (post_floats, post_buf) = read_ism_custom_data_state_ue(g, ism);
    let mut ready = match (post_floats, post_buf) {
        (Some(n), Some((len, non_null))) => n >= required_floats && len >= needed_len && non_null,
        (Some(n), None) => n >= required_floats,
        (None, Some((len, non_null))) => len >= needed_len && non_null,
        (None, None) => true,
    };
    if !ready {
        let _ = call_ism_set_num_custom_data_floats_ue(g, ism, 0);
        if call_ism_set_num_custom_data_floats_ue(g, ism, required_floats) {
            let (retry_floats, retry_buf) = read_ism_custom_data_state_ue(g, ism);
            ready = match (retry_floats, retry_buf) {
                (Some(n), Some((len, non_null))) => {
                    n >= required_floats && len >= needed_len && non_null
                }
                (Some(n), None) => n >= required_floats,
                (None, Some((len, non_null))) => len >= needed_len && non_null,
                (None, None) => true,
            };
        }
    }
    ready
}

unsafe fn apply_cosmetic_ism_custom_data_direct_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    ism: *mut UObject,
    instance_count: usize,
    colors: &[FLinearColor],
    intensity: f32,
    start_index_offset: i32,
) -> bool {
    if ism.is_null() || instance_count == 0 || colors.is_empty() {
        return false;
    }
    let Some(set_val_fn) = ue_ui::find_fn_on_obj(g, ism, "SetCustomDataValue") else {
        return false;
    };
    let color_len = colors.len() as i32;
    let mut any_written = false;
    let mut all_ok = true;
    for i in 0..instance_count {
        let idx = ((i as i32).wrapping_add(start_index_offset)).rem_euclid(color_len) as usize;
        let c = colors[idx];
        let vals = [c.r * intensity, c.g * intensity, c.b * intensity, 1.0f32, 0.0f32];
        for (slot, &val) in vals.iter().enumerate() {
            let mark_dirty = i + 1 == instance_count && slot + 1 == vals.len();
            let mut p = ue_ui::DynParams::new();
            let wrote = p.write_prop::<i32>(g, set_val_fn, "InstanceIndex", i as i32)
                && p.write_prop::<i32>(g, set_val_fn, "CustomDataIndex", slot as i32)
                && p.write_prop::<f32>(g, set_val_fn, "CustomDataValue", val)
                && p.write_bool(g, set_val_fn, "bMarkRenderStateDirty", mark_dirty);
            if !wrote || !with_mod_call_guard(|| p.call(g, ism, set_val_fn).is_ok()) {
                all_ok = false;
                continue;
            }
            if p.read_bool(g, set_val_fn, "ReturnValue") == Some(true) {
                any_written = true;
            } else {
                all_ok = false;
            }
        }
    }
    if any_written {
        if let Some(upd_fn) = ue_ui::find_fn_on_obj(g, actor, "UpdateMeshTransforms") {
            let mut up = ue_ui::DynParams::new();
            with_mod_call_guard(|| {
                let _ = up.call(g, actor, upd_fn);
            });
        }
    }
    any_written && all_ok
}

unsafe fn apply_cosmetic_ism_colors_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    style_obj: *mut UObject,
    style_asset_path: &str,
    ism: *mut UObject,
    instance_count: usize,
    palette: [u32; 6],
) -> (bool, usize, f32) {
    let actor_colors = read_linear_color_vec_prop_ue(g, actor, "Colors");
    let style_colors = (!style_obj.is_null())
        .then(|| read_linear_color_vec_prop_ue(g, style_obj, "Colors"))
        .flatten();
    let colors = resolve_cosmetic_bulb_colors(actor_colors, style_colors, palette);
    let actor_intensity = read_obj_number_prop_ue(g, actor, "LightIntensity");
    let style_intensity = (!style_obj.is_null())
        .then(|| read_obj_number_prop_ue(g, style_obj, "LightIntensity"))
        .flatten();
    let intensity = resolve_cosmetic_bulb_intensity(actor_intensity, style_intensity, style_asset_path);
    let color_behavior = read_obj_u8_prop_ue(g, actor, "ColorBehavior").unwrap_or(0);
    let start_index_offset = read_obj_i32_prop_ue(g, actor, "StartingLightIndex").unwrap_or(1);
    let seed = read_obj_i32_prop_ue(g, actor, "UniqueInt").unwrap_or(32);

    let mut apply_ok = false;
    let lib_cdo = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        PATH_BP_LIB_CPP_CDO,
        false,
    );
    if !lib_cdo.is_null() {
        if let Some(apply_fn) = ue_ui::find_fn_on_obj(g, lib_cdo, "ApplyInstanceColors") {
            let mem = FMemory::from_globals(g);
            if mem.is_valid() {
                let bytes = colors.len() * size_of::<FLinearColor>();
                let raw_ptr = mem.malloc(bytes, 8) as *mut FLinearColor;
                if !raw_ptr.is_null() {
                    for (i, c) in colors.iter().enumerate() {
                        core::ptr::write(raw_ptr.add(i), *c);
                    }
                    let arr = TArray {
                        data: raw_ptr,
                        num: colors.len() as i32,
                        max: colors.len() as i32,
                    };
                    let mut p = ue_ui::DynParams::new();
                    let wrote = p.write_prop::<*mut UObject>(g, apply_fn, "ISM", ism)
                        && p.write_prop::<TArray<FLinearColor>>(g, apply_fn, "Colors", arr)
                        && p.write_prop::<u8>(g, apply_fn, "ColorBehavior", color_behavior)
                        && p.write_prop::<f32>(g, apply_fn, "Intensity", intensity)
                        && p.write_bool(g, apply_fn, "bLightsOn", true)
                        && p.write_bool(g, apply_fn, "bSelected", false)
                        && p.write_prop::<i32>(g, apply_fn, "StartIndexOffset", start_index_offset)
                        && p.write_prop::<i32>(g, apply_fn, "DeterministicRandomSeed", seed)
                        && p.write_bool(g, apply_fn, "bUseDeterministicRandom", true);
                    if wrote && with_mod_call_guard(|| p.call(g, lib_cdo, apply_fn).is_ok()) {
                        apply_ok = p
                            .read_prop::<*mut UObject>(g, apply_fn, "ReturnValue")
                            .is_some_and(|rv| !rv.is_null());
                    }
                    mem.free(raw_ptr as *mut c_void);
                }
            }
        }
    }

    if !apply_ok {
        apply_ok = apply_cosmetic_ism_custom_data_direct_ue(
            g,
            actor,
            ism,
            instance_count,
            &colors,
            intensity,
            start_index_offset,
        );
    }

    (apply_ok, colors.len(), intensity)
}

unsafe fn ensure_cosmetic_tether_bulbs_and_colors_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    style_obj: *mut UObject,
    style_asset_path: &str,
    palette: [u32; 6],
    force_spawn_from_configs: bool,
) -> CosmeticBulbApplyStats {
    ensure_cable_bulbs_and_colors_ue(
        g,
        actor,
        style_obj,
        style_asset_path,
        palette,
        force_spawn_from_configs,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe fn ensure_cable_bulbs_and_colors_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    style_obj: *mut UObject,
    style_asset_path: &str,
    palette: [u32; 6],
    force_spawn_from_configs: bool,
    disable_ism_collision: bool,
) -> CosmeticBulbApplyStats {
    let mut isms = collect_actor_ism_components_ue(g, actor);
    let existing_instances: usize = isms.iter().map(|&c| ism_instance_count_ue(g, c)).sum();
    if force_spawn_from_configs || isms.is_empty() || existing_instances == 0 {
        spawn_cosmetic_isms_from_configs_ue(g, actor, style_obj, &mut isms);
        for extra in collect_actor_ism_components_ue(g, actor) {
            if !isms.contains(&extra) {
                isms.push(extra);
            }
        }
    }
    let mut total_instances = 0usize;
    let mut saw_populated_ism = false;
    let mut all_custom_data_ok = true;
    let mut all_apply_ok = true;
    let mut last_colors_len = 0usize;
    let mut last_intensity = DEFAULT_COSMETIC_BULB_LIGHT_INTENSITY;

    for &ism in &isms {
        if disable_ism_collision {
            disable_cosmetic_component_collision_ue(g, ism);
        }
        if let Some(hide_fn) = ue_ui::find_fn_on_obj(g, ism, "SetHiddenInGame") {
            let mut hp = ue_ui::DynParams::new();
            let _ = hp.write_bool(g, hide_fn, "NewHidden", false);
            let _ = hp.write_bool(g, hide_fn, "bPropagateToChildren", false);
            with_mod_call_guard(|| {
                let _ = hp.call(g, ism, hide_fn);
            });
        }
        if let Some(vis_fn) = ue_ui::find_fn_on_obj(g, ism, "SetVisibility") {
            let mut vp = ue_ui::DynParams::new();
            let _ = vp.write_bool(g, vis_fn, "bNewVisibility", true);
            let _ = vp.write_bool(g, vis_fn, "bPropagateToChildren", false);
            with_mod_call_guard(|| {
                let _ = vp.call(g, ism, vis_fn);
            });
        }
        let ism_instances = ism_instance_count_ue(g, ism);
        total_instances = total_instances.saturating_add(ism_instances);
        if ism_instances > 0 {
            saw_populated_ism = true;
            let custom_data_ok = ensure_ism_custom_data_allocated_ue(
                g,
                ism,
                COSMETIC_BULB_CUSTOM_DATA_FLOATS,
                ism_instances,
            );
            all_custom_data_ok &= custom_data_ok;
            if custom_data_ok {
                let (applied, colors_len, intensity) = apply_cosmetic_ism_colors_ue(
                    g,
                    actor,
                    style_obj,
                    style_asset_path,
                    ism,
                    ism_instances,
                    palette,
                );
                all_apply_ok &= applied;
                last_colors_len = colors_len;
                last_intensity = intensity;
            } else {
                all_apply_ok = false;
            }
        }
    }
    write_obj_i32_prop_ue(g, actor, "NumInstances", total_instances as i32);
    let reported_instances = resolve_reported_cosmetic_instances(
        total_instances,
        read_obj_i32_prop_ue(g, actor, "NumInstances"),
    );
    CosmeticBulbApplyStats {
        ism_count: isms.len(),
        num_instances: reported_instances,
        set_num_custom_data_ok: saw_populated_ism && all_custom_data_ok,
        apply_ok: saw_populated_ism && all_apply_ok,
        colors_len: last_colors_len,
        intensity: last_intensity,
    }
}

unsafe fn move_cosmetic_end_sphere_ue(g: &EngineGlobals, actor: *mut UObject, hand_pos: [f32; 3]) {
    if actor.is_null() || !is_readable_range(actor as usize, size_of::<UObject>()) {
        return;
    }
    let Some(end_sphere) = ue_ui::read_obj_prop(g, actor, "EndSphere") else {
        return;
    };
    if let Some(set_loc) = ue_ui::find_fn_on_obj(g, end_sphere, "K2_SetWorldLocation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            set_loc,
            "NewLocation",
            FVector {
                x: hand_pos[0] as f64,
                y: hand_pos[1] as f64,
                z: hand_pos[2] as f64,
            },
        );
        let _ = p.write_bool(g, set_loc, "bSweep", false);
        let _ = p.write_bool(g, set_loc, "bTeleport", true);
        with_mod_call_guard(|| {
            let _ = p.call(g, end_sphere, set_loc);
        });
    }
}

unsafe fn destroy_cosmetic_actor_ue(g: &EngineGlobals, actor: *mut UObject) {
    if actor.is_null() || !is_readable_range(actor as usize, size_of::<UObject>()) {
        return;
    }
    with_mod_call_guard(|| {
        if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorHiddenInGame") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_bool(g, f, "bNewHidden", true);
            let _ = p.call(g, actor, f);
        }
        if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorEnableCollision") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_bool(g, f, "bNewActorEnableCollision", false);
            let _ = p.call(g, actor, f);
        }
        if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_DestroyActor") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.call(g, actor, f);
        }
    });
    logger::info("tether", &format!("cosmetic_destroyed actor={actor:p}"));
}

unsafe fn spawn_unregistered_cable_via_manager_ue(
    g: &EngineGlobals,
    mgr: *mut UObject,
    spawn_xf: FTransform,
    style_obj: *mut UObject,
) -> Option<*mut UObject> {
    if mgr.is_null() || style_obj.is_null() {
        return None;
    }
    let spawn_fn = ue_ui::find_fn_on_obj(g, mgr, "SpawnAndRegisterDecorationV2")?;
    let pool = global_name_pool(g)?;
    let psize = (*spawn_fn).parms_size as usize;
    if psize == 0 || psize > 2048 {
        return None;
    }
    let mut buf = vec![0u8; psize.max(456)];

    let mut write_at = |name: &str, bytes: &[u8]| -> bool {
        if let Some(info) = resolve_property_offset(&(*spawn_fn).base, pool, name) {
            if info.offset + bytes.len() <= buf.len() {
                core::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    buf.as_mut_ptr().add(info.offset),
                    bytes.len(),
                );
                return true;
            }
        }
        false
    };

    let xf_bytes =
        core::slice::from_raw_parts(&spawn_xf as *const FTransform as *const u8, size_of::<FTransform>());
    let _ = write_at("Transform", xf_bytes);
    let zero_guid = FGuid::default();
    let guid_bytes =
        core::slice::from_raw_parts(&zero_guid as *const FGuid as *const u8, size_of::<FGuid>());
    let _ = write_at("Parent", guid_bytes);
    let style_bytes = core::slice::from_raw_parts(
        &style_obj as *const *mut UObject as *const u8,
        size_of::<*mut UObject>(),
    );
    let wrote_style = write_at("NewStyle Data", style_bytes)
        || write_at("NewStyleData", style_bytes)
        || write_at("StyleData", style_bytes);
    if !wrote_style {
        return None;
    }
    // `Register = false` spawns an unregistered cosmetic actor cleanly without touching
    // `MasterDecorationList`, `LightCatchers`, or level saves.
    let _ = write_at("Register", &[0u8]);
    let null_ptr: *mut UObject = core::ptr::null_mut();
    let null_bytes = core::slice::from_raw_parts(
        &null_ptr as *const *mut UObject as *const u8,
        size_of::<*mut UObject>(),
    );
    let _ = write_at("Player", null_bytes);
    let _ = write_at("Force GUID (optional)", guid_bytes);

    let out_off = resolve_property_offset(&(*spawn_fn).base, pool, "NewDecoration")
        .map(|i| i.offset)
        .or_else(|| {
            let mut last_obj: Option<usize> = None;
            let mut field = (*spawn_fn).base.child_properties;
            while !field.is_null() {
                let prop = field as *const FProperty;
                let off = (*prop).offset_internal.max(0) as usize;
                let cls = if !(*field).class_private.is_null() {
                    pool.resolve_name((*(*field).class_private).name)
                } else {
                    None
                };
                if cls.as_deref() == Some("ObjectProperty") && off + size_of::<*mut UObject>() <= psize {
                    last_obj = Some(off);
                }
                field = (*field).next;
            }
            last_obj
        })?;
    if out_off + size_of::<*mut UObject>() > buf.len() {
        return None;
    }

    let ok = with_mod_call_guard(|| {
        invoke_process_event(
            g,
            mgr as *mut c_void,
            spawn_fn as *mut c_void,
            buf.as_mut_ptr() as *mut c_void,
        )
        .is_ok()
    });
    if !ok {
        return None;
    }
    let actor = core::ptr::read_unaligned(buf.as_ptr().add(out_off) as *const *mut UObject);
    if actor.is_null()
        || !is_readable_range(actor as usize, size_of::<UObject>())
        || (*actor).is_being_destroyed()
    {
        return None;
    }
    Some(actor)
}

#[allow(clippy::too_many_arguments)]
unsafe fn spawn_cosmetic_tether_actor_ue(
    g: &EngineGlobals,
    mgr: Option<*mut UObject>,
    tracked_cosmetic_actors: &mut Vec<FWeakObjectPtr>,
    peer_id: PeerId,
    anchor_pos: [f32; 3],
    hand_pos: [f32; 3],
    style_asset_path: &str,
    palette: [u32; 6],
    start_throw1_flight: bool,
) -> Option<(FWeakObjectPtr, FWeakObjectPtr)> {
    let world = ue_ui::get_live_gworld(g)?;
    let mut style_obj = load_asset_object(g, style_asset_path);
    if style_obj.is_null() && style_asset_path != DEFAULT_HELD_TETHER_STYLE_PATH {
        style_obj = load_asset_object(g, DEFAULT_HELD_TETHER_STYLE_PATH);
    }

    let initial_start_pos = if start_throw1_flight {
        hand_pos
    } else {
        anchor_pos
    };
    let spawn_xf = FTransform {
        rotation: FQuat {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
        translation: FVector {
            x: initial_start_pos[0] as f64,
            y: initial_start_pos[1] as f64,
            z: initial_start_pos[2] as f64,
        },
        _pad0: 0.0,
        scale3d: FVector {
            x: 1.0,
            y: 1.0,
            z: 1.0,
        },
        _pad1: 0.0,
    };

    // Primary path: `BP_DecorationManager_C::SpawnAndRegisterDecorationV2(..., Register = false)`
    // so UE5 constructs the native `BP_Decoration_Cable_C` with its style & ISM components without
    // registering into `MasterDecorationList`, `LightCatchers`, or level saves.
    let mut method = "SpawnAndRegisterDecorationV2";
    let mut actor = mgr.and_then(|m| spawn_unregistered_cable_via_manager_ue(g, m, spawn_xf, style_obj));

    let actor_weak;
    if let Some(a) = actor {
        actor_weak = ue_ui::make_weak(g, a);
        if !tracked_cosmetic_actors.contains(&actor_weak) {
            tracked_cosmetic_actors.push(actor_weak);
        }
    } else {
        // Fallback path: deferred spawn via `BP_Lib_CPP`.
        method = "BeginDeferredSpawn";
        let cable_cls = ue_ui::find_or_load_class(g, BP_DECORATION_CABLE_CLASS_PATH);
        if cable_cls.is_null() {
            logger::warn(
                "tether",
                &format!("cosmetic_spawn_failed peer={peer_id} reason=cable_class_null"),
            );
            return None;
        }
        let lib_cdo = static_find_object(
            g,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            PATH_BP_LIB_CPP_CDO,
            false,
        );
        if lib_cdo.is_null() {
            logger::warn(
                "tether",
                &format!("cosmetic_spawn_failed peer={peer_id} reason=bp_lib_cdo_null"),
            );
            return None;
        }
        let Some(begin_fn) = ue_ui::find_fn_on_obj(g, lib_cdo, "BeginDeferredSpawn") else {
            logger::warn(
                "tether",
                &format!("cosmetic_spawn_failed peer={peer_id} reason=begin_fn_missing"),
            );
            return None;
        };
        let Some(finish_fn) = ue_ui::find_fn_on_obj(g, lib_cdo, "FinishDeferredSpawn") else {
            logger::warn(
                "tether",
                &format!("cosmetic_spawn_failed peer={peer_id} reason=finish_fn_missing"),
            );
            return None;
        };

        let mut bp = ue_ui::DynParams::new();
        for name in ["WorldContextObject", "WorldContext", "World"] {
            if bp.write_prop(g, begin_fn, name, world) {
                break;
            }
        }
        for name in ["ActorClass", "Class", "SpawnClass"] {
            if bp.write_prop(g, begin_fn, name, cable_cls as *mut UObject) {
                break;
            }
        }
        for name in ["SpawnTransform", "Transform"] {
            if bp.write_prop(g, begin_fn, name, spawn_xf) {
                break;
            }
        }
        for name in ["CollisionHandlingOverride", "CollisionHandling"] {
            if bp.write_prop::<u8>(g, begin_fn, name, 1u8) {
                break;
            }
        }
        let _ = bp.write_prop::<*mut UObject>(g, begin_fn, "Owner", core::ptr::null_mut());

        if !with_mod_call_guard(|| bp.call(g, lib_cdo, begin_fn).is_ok()) {
            logger::warn(
                "tether",
                &format!("cosmetic_spawn_failed peer={peer_id} reason=begin_call_err"),
            );
            return None;
        }
        let mut spawned_ptr: *mut UObject = core::ptr::null_mut();
        for name in ["ReturnValue", "Actor", "SpawnedActor"] {
            if let Some(a) = bp.read_prop::<*mut UObject>(g, begin_fn, name) {
                if !a.is_null() {
                    spawned_ptr = a;
                    break;
                }
            }
        }
        if spawned_ptr.is_null() || !is_readable_range(spawned_ptr as usize, size_of::<UObject>()) {
            logger::warn(
                "tether",
                &format!("cosmetic_spawn_failed peer={peer_id} reason=begin_returned_null"),
            );
            return None;
        }
        actor_weak = ue_ui::make_weak(g, spawned_ptr);
        if !tracked_cosmetic_actors.contains(&actor_weak) {
            tracked_cosmetic_actors.push(actor_weak);
        }
        with_mod_call_guard(|| {
            neutralize_cosmetic_tether_actor_ue(g, spawned_ptr, false);
        });
        let mut fp = ue_ui::DynParams::new();
        for name in ["Actor", "Target", "SpawnedActor"] {
            if fp.write_prop(g, finish_fn, name, spawned_ptr) {
                break;
            }
        }
        for name in ["SpawnTransform", "Transform"] {
            if fp.write_prop(g, finish_fn, name, spawn_xf) {
                break;
            }
        }
        if !with_mod_call_guard(|| fp.call(g, lib_cdo, finish_fn).is_ok()) {
            tracked_cosmetic_actors.retain(|w| *w != actor_weak);
            logger::warn(
                "tether",
                &format!("cosmetic_spawn_failed peer={peer_id} reason=finish_call_err"),
            );
            return None;
        }
        actor = Some(spawned_ptr);
    }

    let actor = actor?;
    let span_cm = dist3_f32(anchor_pos, hand_pos).max(60.0);
    let target_cable_len = held_tether_cable_length_for_span(span_cm);
    let spacing_pts = compute_held_tether_catenary(
        anchor_pos,
        hand_pos,
        (COSMETIC_TETHER_NUM_SEGMENTS + 1) as usize,
    );
    let mut cable_weak = FWeakObjectPtr::INVALID;

    // Configure cosmetic style, fixed 18-segment Verlet topology (`SetNumSegments` + `SetCableWidth`
    // for safe `FCableSceneProxy` creation), real-slack `CableLength`, and glowing multicolor ISM
    // bulbs strictly inside `with_mod_call_guard` without touching `MasterDecorationList` or `LightCatchers`.
    with_mod_call_guard(|| {
        neutralize_cosmetic_tether_actor_ue(g, actor, false);
        if !style_obj.is_null() {
            if let Some(apply_fn) = ue_ui::find_fn_on_obj(g, actor, "ApplyDecorationStyle") {
                let mut sp = ue_ui::DynParams::new();
                for name in [
                    "StyleData",
                    "DecStyle",
                    "Style",
                    "DecorationStyle",
                    "NewStyle",
                    "StyleInfo",
                ] {
                    if sp.write_prop(g, apply_fn, name, style_obj) {
                        break;
                    }
                }
                let _ = sp.call(g, actor, apply_fn);
            }
        }
        if let Some(cable) = resolve_cable_component(g, actor) {
            cable_weak = ue_ui::make_weak(g, cable);
            let _ = ue_set_cable_num_segments(g, cable, COSMETIC_TETHER_NUM_SEGMENTS, false);
            let _ = ue_sync_cable_render_state_via_width(g, cable);
            ue_set_cable_tick_enabled(g, cable, false);
        }
        move_cosmetic_end_sphere_ue(g, actor, hand_pos);
    });

    // Populate span particles briefly before `Set Cable Length and Spawn Lights` / `SpawnMeshes`
    // so bulb spacing initializes cleanly along the full hanging span with real catenary slack.
    if spacing_pts.len() >= 2 {
        ue_apply_cable_particle_points_for_actor(
            g,
            actor,
            spacing_pts.len(),
            |i| FVector {
                x: spacing_pts[i][0] as f64,
                y: spacing_pts[i][1] as f64,
                z: spacing_pts[i][2] as f64,
            },
            false,
            Some(&mut cable_weak),
        );
    }

    let _ = ue_call_set_cable_length_and_spawn_lights(
        g,
        actor,
        anchor_pos,
        hand_pos,
        target_cable_len,
    );
    let actual_cable_len = resolve_cached_cable_ue(g, actor, Some(&mut cable_weak))
        .and_then(|c| read_cable_length_ue(g, c))
        .unwrap_or(0.0);
    let len_tol = (target_cable_len * 0.15).max(25.0);
    let pre_instances: usize = collect_actor_ism_components_ue(g, actor)
        .iter()
        .map(|&c| ism_instance_count_ue(g, c))
        .sum();
    if !is_neon_style(style_asset_path)
        && ((actual_cable_len - target_cable_len).abs() > len_tol || pre_instances == 0)
    {
        if let Some(cable) = resolve_cached_cable_ue(g, actor, Some(&mut cable_weak)) {
            write_cable_length_ue(g, cable, target_cable_len);
        }
        ue_clear_actor_isms_and_zero_count(g, actor);
        with_mod_call_guard(|| {
            if let Some(spawn_meshes) = ue_ui::find_fn_on_obj(g, actor, "SpawnMeshes") {
                let mut sm = ue_ui::DynParams::new();
                let _ = sm.call(g, actor, spawn_meshes);
            }
        });
    }

    let bulb_stats = ensure_cosmetic_tether_bulbs_and_colors_ue(
        g,
        actor,
        style_obj,
        style_asset_path,
        palette,
        false,
    );

    with_mod_call_guard(|| {
        if let Some(upd_mat) = ue_ui::find_fn_on_obj(g, actor, "UpdateCableMaterial") {
            let mut um = ue_ui::DynParams::new();
            let _ = um.call(g, actor, upd_mat);
        }
        if is_neon_style(style_asset_path) {
            let _ = ue_apply_neon_material_to_actor(g, actor);
        }
        if let Some(hide_fn) = ue_ui::find_fn_on_obj(g, actor, "SetActorHiddenInGame") {
            let mut hp = ue_ui::DynParams::new();
            let _ = hp.write_bool(g, hide_fn, "bNewHidden", false);
            let _ = hp.call(g, actor, hide_fn);
        }
        neutralize_cosmetic_tether_actor_ue(g, actor, true);
        if let Some(cable) = resolve_cached_cable_ue(g, actor, Some(&mut cable_weak)) {
            configure_remote_cable_live_verlet_ue(g, actor, cable, true, !start_throw1_flight);
        }
        // Stage Actor + EndSphere cleanly at launch hand_pos (zero roof pop during Throw #1).
        ue_set_actor_world_location(g, actor, initial_start_pos);
        move_cosmetic_end_sphere_ue(g, actor, hand_pos);
    });

    // Seed initial particle positions (collapsed at `hand_pos` for Throw #1 fly-out, or catenary
    // for direct HeldLive), reset particle velocities, and wake native live `UCableComponent` Verlet!
    let live_particles = ue_ui::resolve_weak(g, cable_weak)
        .and_then(|c| read_cable_component_particle_count(g, c))
        .unwrap_or((COSMETIC_TETHER_NUM_SEGMENTS + 1) as usize);
    let stage_pts: Vec<[f32; 3]> = if start_throw1_flight {
        vec![hand_pos; live_particles.max(2)]
    } else {
        compute_held_tether_catenary(anchor_pos, hand_pos, live_particles.max(2))
    };
    if stage_pts.len() >= 2 {
        ue_apply_cable_particle_points_for_actor(
            g,
            actor,
            stage_pts.len(),
            |i| FVector {
                x: stage_pts[i][0] as f64,
                y: stage_pts[i][1] as f64,
                z: stage_pts[i][2] as f64,
            },
            false,
            Some(&mut cable_weak),
        );
    }
    if let Some(cable) = resolve_cached_cable_ue(g, actor, Some(&mut cable_weak)) {
        ue_reset_cable_particle_velocities(g, cable);
        ue_set_cable_tick_enabled(g, cable, true);
    }
    let logged_cable_len = resolve_cached_cable_ue(g, actor, Some(&mut cable_weak))
        .and_then(|c| read_cable_length_ue(g, c))
        .unwrap_or(0.0);
    let custom_data_status =
        format_cosmetic_ism_log_status(bulb_stats.ism_count, bulb_stats.set_num_custom_data_ok);
    let apply_status = format_cosmetic_ism_log_status(bulb_stats.ism_count, bulb_stats.apply_ok);
    logger::info(
        "tether",
        &format!(
            "cosmetic_spawned peer={peer_id} method={method} actor={actor:p} span_cm={span_cm:.1} target_len={target_cable_len:.1} cable_len={logged_cable_len:.1} live_particles={live_particles} throw1={start_throw1_flight} num_instances={} ism_count={} set_num_custom_data_ok={custom_data_status} apply_ok={apply_status} colors_len={} intensity={:.1} style={style_asset_path}",
            bulb_stats.num_instances,
            bulb_stats.ism_count,
            bulb_stats.colors_len,
            bulb_stats.intensity,
        ),
    );
    Some((actor_weak, cable_weak))
}

// ---------------------------------------------------------------------------
// Low-Level UE5 Reflection & Parameter Helpers
// ---------------------------------------------------------------------------

unsafe fn is_decoration_manager_obj(g: &EngineGlobals, obj: *mut UObject) -> bool {
    if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
        return false;
    }
    let cls = (*obj).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    pool.resolve_name((*cls).base.base.base.name_private)
        .is_some_and(|n| n.contains("BP_DecorationManager"))
}

unsafe fn get_object_path_name(g: &EngineGlobals, obj: *mut UObject) -> Option<String> {
    if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let mut parts = Vec::new();
    let mut cur = obj;
    for _ in 0..16 {
        if cur.is_null() || !is_readable_range(cur as usize, size_of::<UObject>()) {
            break;
        }
        let name = pool.resolve_name((*cur).name_private)?;
        parts.push(name);
        cur = (*cur).outer_private;
    }
    if parts.is_empty() {
        return None;
    }
    parts.reverse();
    if parts.len() == 1 {
        return Some(parts.remove(0));
    }
    let mut out = parts[0].clone();
    out.push('.');
    out.push_str(&parts[1]);
    for sub in &parts[2..] {
        out.push(':');
        out.push_str(sub);
    }
    Some(out)
}

unsafe fn load_asset_object(g: &EngineGlobals, path: &str) -> *mut UObject {
    let found = static_find_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path, false);
    if !found.is_null() {
        return found;
    }
    static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path)
}

unsafe fn read_local_held_decoration_guid(g: &EngineGlobals) -> Option<Guid> {
    let world = ue_ui::get_live_gworld(g)?;
    let pc = ue_ui::get_primary_player_controller(g, world)?;
    let pawn = ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
        .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))?;
    let pool = global_name_pool(g)?;
    let cls = (*pawn).class_private;
    if cls.is_null() {
        return None;
    }
    let info = resolve_property_offset(&(*cls).base, pool, "CurrentHeldDecoration")?;
    let addr = (pawn as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<FGuid>()) {
        return None;
    }
    let guid = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
    (!guid.is_zero()).then_some(guid)
}

unsafe fn clear_local_command_stack_cache(g: &EngineGlobals) -> bool {
    let Some(world) = ue_ui::get_live_gworld(g) else {
        return false;
    };
    let Some(pc) = ue_ui::get_primary_player_controller(g, world) else {
        return false;
    };
    let Some(pawn) = ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
        .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))
    else {
        return false;
    };
    let Some(cmd_stack) = ue_ui::read_obj_prop(g, pawn, "CommandStack") else {
        return false;
    };
    let Some(clear_fn) = ue_ui::find_fn_on_obj(g, cmd_stack, "ClearCache") else {
        return false;
    };
    let mut p = ue_ui::DynParams::new();
    with_mod_call_guard(|| p.call(g, cmd_stack, clear_fn).is_ok())
}

unsafe fn read_actor_dec_guid(g: &EngineGlobals, actor: *mut UObject) -> Option<Guid> {
    if actor.is_null() || (*actor).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let cls = &(*(*actor).class_private).base;
    for prop_name in ["Self GUID", "GUID", "DecorationGUID", "MyGUID"] {
        if let Some(info) = resolve_property_offset(cls, pool, prop_name) {
            let addr = (actor as usize).saturating_add(info.offset);
            if is_readable_range(addr, size_of::<FGuid>()) {
                let gval = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
                if !gval.is_zero() {
                    return Some(gval);
                }
            }
        }
    }
    None
}

unsafe fn read_local_pawn_pos(g: &EngineGlobals) -> Option<[f32; 3]> {
    let world = ue_ui::get_live_gworld(g)?;
    let pc = ue_ui::get_primary_player_controller(g, world)?;
    let pawn = ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
        .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))?;
    let f = ue_ui::find_fn_on_obj(g, pawn, "K2_GetActorLocation")?;
    let mut p = ue_ui::DynParams::new();
    with_mod_call_guard(|| p.call(g, pawn, f).ok())?;
    let v = p.read_prop::<FVector>(g, f, "ReturnValue")?;
    if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() {
        Some([v.x as f32, v.y as f32, v.z as f32])
    } else {
        None
    }
}

unsafe fn read_actor_attachment_finalized(g: &EngineGlobals, actor: *mut UObject) -> Option<bool> {
    if actor.is_null() || (*actor).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let cls = &(*(*actor).class_private).base;
    let info = resolve_property_offset(cls, pool, "AttachmentFinalized")?;
    read_bool_property(actor as *const u8, &info)
}

unsafe fn actor_attachment_finalized(g: &EngineGlobals, actor: *mut UObject) -> bool {
    read_actor_attachment_finalized(g, actor).unwrap_or(true)
}

unsafe fn is_actor_attached_to_local_pawn(g: &EngineGlobals, actor: *mut UObject) -> bool {
    if actor.is_null() || !is_readable_range(actor as usize, size_of::<UObject>()) {
        return false;
    }
    let Some(world) = ue_ui::get_live_gworld(g) else {
        return false;
    };
    let Some(pc) = ue_ui::get_primary_player_controller(g, world) else {
        return false;
    };
    let Some(pawn) = ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
        .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))
    else {
        return false;
    };
    let Some(f) = ue_ui::find_fn_on_obj(g, actor, "GetAttachParentActor") else {
        return false;
    };
    let parent = with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        p.call(g, actor, f).ok()?;
        p.read_prop::<*mut UObject>(g, f, "ReturnValue")
    });
    parent == Some(pawn)
}

unsafe fn read_actor_live_transform_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
) -> Option<([f64; 3], [f64; 4], [f64; 3])> {
    if actor.is_null() || !is_readable_range(actor as usize, size_of::<UObject>()) {
        return None;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "GetTransform") {
        let tf_opt = with_mod_call_guard(|| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, actor, f).ok()?;
            p.read_prop::<FTransform>(g, f, "ReturnValue")
        });
        if let Some(tf) = tf_opt {
            let loc = [tf.translation.x, tf.translation.y, tf.translation.z];
            let rot = [tf.rotation.x, tf.rotation.y, tf.rotation.z, tf.rotation.w];
            let scl = [tf.scale3d.x, tf.scale3d.y, tf.scale3d.z];
            if is_finite_vec3_f64(loc)
                && !is_origin(loc)
                && loc.iter().all(|c| c.abs() <= MAX_DECORATION_COORD_CM)
                && rot.iter().all(|c| c.is_finite())
                && scl.iter().all(|c| c.is_finite() && *c > 0.001 && *c <= 100.0)
            {
                return Some((loc, rot, scl));
            }
        }
    }
    let loc_f = ue_ui::find_fn_on_obj(g, actor, "K2_GetActorLocation")?;
    let loc_v = with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        p.call(g, actor, loc_f).ok()?;
        p.read_prop::<FVector>(g, loc_f, "ReturnValue")
    })?;
    let loc = [loc_v.x, loc_v.y, loc_v.z];
    if !is_finite_vec3_f64(loc)
        || is_origin(loc)
        || loc.iter().any(|c| c.abs() > MAX_DECORATION_COORD_CM)
    {
        return None;
    }
    let rot = ue_ui::find_fn_on_obj(g, actor, "K2_GetActorRotation")
        .and_then(|rf| {
            with_mod_call_guard(|| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, actor, rf).ok()?;
                p.read_prop::<FRotator>(g, rf, "ReturnValue")
            })
        })
        .filter(|r| r.pitch.is_finite() && r.yaw.is_finite() && r.roll.is_finite())
        .map(|r| ue_rotator_to_quat_f64(r.pitch, r.yaw, r.roll))
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    Some((loc, rot, [1.0, 1.0, 1.0]))
}

unsafe fn is_prop_simulating_physics_ue(g: &EngineGlobals, actor: *mut UObject) -> bool {
    if actor.is_null() || !is_readable_range(actor as usize, size_of::<UObject>()) {
        return false;
    }
    let comp = ue_ui::read_obj_prop(g, actor, "DecStaticMesh")
        .or_else(|| ue_ui::read_obj_prop(g, actor, "RootComponent"));
    let Some(comp) = comp else {
        return false;
    };
    let Some(f) = ue_ui::find_fn_on_obj(g, comp, "IsSimulatingPhysics") else {
        return false;
    };
    with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        p.call(g, comp, f).ok()?;
        p.read_prop::<u8>(g, f, "ReturnValue").map(|b| b != 0)
    })
    .unwrap_or(false)
}

unsafe fn read_actor_vec_prop_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    prop_name: &str,
) -> Option<[f64; 3]> {
    if actor.is_null() || (*actor).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*actor).class_private).base, pool, prop_name)?;
    let addr = (actor as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<FVector>()) {
        return None;
    }
    let v = core::ptr::read_unaligned(addr as *const FVector);
    (v.x.is_finite() && v.y.is_finite() && v.z.is_finite()).then_some([v.x, v.y, v.z])
}

unsafe fn read_prop_live_settle_probe_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    rec: &DecorationRecord,
) -> PropLiveSettleProbe {
    let attachment_finalized = actor_attachment_finalized(g, actor);
    let attached_to_local_pawn = is_actor_attached_to_local_pawn(g, actor);
    let is_prop_class = rec.class_path.contains("BP_Decoration_Prop")
        || (!actor.is_null()
            && !(*actor).class_private.is_null()
            && global_name_pool(g)
                .and_then(|pool| pool.resolve_name((*(*actor).class_private).base.base.base.name_private))
                .is_some_and(|cn| cn.contains("BP_Decoration_Prop")));
    let simulating_physics = is_prop_simulating_physics_ue(g, actor);
    let can_sleep = read_actor_bool_prop_ue(g, actor, "CanSleep1");
    let place_location_set = read_actor_vec_prop_ue(g, actor, "PlaceLocation")
        .is_some_and(|v| is_finite_vec3_f64(v) && !is_origin(v));
    PropLiveSettleProbe {
        attachment_finalized,
        attached_to_local_pawn,
        is_prop_class,
        simulating_physics,
        can_sleep,
        place_location_set,
    }
}

unsafe fn read_style_spawned_meshes_ue(
    g: &EngineGlobals,
    style_obj: *mut UObject,
) -> Vec<*mut UObject> {
    if style_obj.is_null() || !is_readable_range(style_obj as usize, size_of::<UObject>()) {
        return Vec::new();
    }
    let cls = (*style_obj).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UStruct>()) {
        return Vec::new();
    }
    let Some(pool) = global_name_pool(g) else {
        return Vec::new();
    };
    let Some(fp) = lutt_ue5::find_property(&(*cls).base, pool, "Spawned Mesh(s)") else {
        return Vec::new();
    };
    let ap = &*(fp as *const FArrayProperty);
    let inner_ok = !ap.inner.is_null()
        && is_readable_range(ap.inner as usize, size_of::<FProperty>())
        && (*ap.inner).element_size as usize == size_of::<*mut UObject>();
    if !inner_ok {
        return Vec::new();
    }
    let addr = (style_obj as usize).saturating_add((*fp).offset_internal.max(0) as usize);
    if !is_readable_range(addr, size_of::<TArray<*mut UObject>>()) {
        return Vec::new();
    }
    let arr = &*(addr as *const TArray<*mut UObject>);
    let len = arr.len().min(64);
    if len == 0
        || arr.data.is_null()
        || !is_readable_range(arr.data as usize, len * size_of::<*mut UObject>())
    {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(core::ptr::read_unaligned(arr.data.add(i)));
    }
    out
}

unsafe fn read_style_spawned_mesh_at(
    g: &EngineGlobals,
    style_obj: *mut UObject,
    idx: usize,
) -> Option<*mut UObject> {
    let meshes = read_style_spawned_meshes_ue(g, style_obj);
    let ptr = *meshes.get(idx)?;
    (!ptr.is_null() && is_readable_range(ptr as usize, size_of::<UObject>())).then_some(ptr)
}

unsafe fn resolve_prop_variant_mesh_comp_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
) -> Option<*mut UObject> {
    if let Some(dec_comp) = ue_ui::read_obj_prop(g, actor, "DecStaticMesh") {
        let is_attach_sphere = ue_ui::read_obj_prop(g, dec_comp, "StaticMesh")
            .and_then(|m| get_object_path_name(g, m))
            .is_some_and(|p| is_ornament_attach_sphere_mesh(&p));
        if !is_attach_sphere {
            return Some(dec_comp);
        }
        if let Some(orn_comp) = ue_ui::read_obj_prop(g, actor, "OrnamentMesh") {
            return Some(orn_comp);
        }
        return Some(dec_comp);
    }
    ue_ui::read_obj_prop(g, actor, "OrnamentMesh")
}

unsafe fn detect_prop_mesh_variant_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
    style_path: &str,
) -> Option<u8> {
    let mesh_comp = resolve_prop_variant_mesh_comp_ue(g, actor)?;
    let live_mesh = ue_ui::read_obj_prop(g, mesh_comp, "StaticMesh")?;
    if is_icicle_style(style_path) {
        if let Some(live_path) = get_object_path_name(g, live_mesh) {
            let live_leaf = live_path.rsplit('.').next().unwrap_or(&live_path);
            for (idx, &cand) in ICICLE_VARIANT_MESHES.iter().enumerate() {
                let cand_leaf = cand.rsplit('.').next().unwrap_or(cand);
                if live_path == cand || live_leaf == cand_leaf {
                    return Some(idx as u8);
                }
            }
        }
    }
    let style_obj = load_asset_object(g, style_path);
    let meshes = read_style_spawned_meshes_ue(g, style_obj);
    if meshes.len() <= 1 {
        return None;
    }
    if let Some(idx) = meshes.iter().position(|&m| m == live_mesh) {
        return u8::try_from(idx).ok();
    }
    let live_path = get_object_path_name(g, live_mesh)?;
    for (idx, &m) in meshes.iter().enumerate() {
        if !m.is_null() && get_object_path_name(g, m).as_deref() == Some(live_path.as_str()) {
            return u8::try_from(idx).ok();
        }
    }
    None
}

unsafe fn read_dec_static_mesh_world_scale_ue(
    g: &EngineGlobals,
    actor: *mut UObject,
) -> Option<[f64; 3]> {
    let comp = resolve_prop_variant_mesh_comp_ue(g, actor)?;
    let f = ue_ui::find_fn_on_obj(g, comp, "K2_GetComponentScale")?;
    let v = with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        p.call(g, comp, f).ok()?;
        p.read_prop::<FVector>(g, f, "ReturnValue")
    })?;
    let scl = [v.x, v.y, v.z];
    scl.iter()
        .all(|c| c.is_finite() && *c > 0.001 && *c <= 100.0)
        .then_some(scl)
}

unsafe fn enrich_settled_prop_from_live_transform(
    g: &EngineGlobals,
    actor: *mut UObject,
    base: &DecorationRecord,
) -> Option<DecorationRecord> {
    let (loc, rot, actor_scl) = read_actor_live_transform_ue(g, actor)?;
    let live_mesh_scl = read_dec_static_mesh_world_scale_ue(g, actor);
    let start_scl = choose_settled_prop_scale(base, actor_scl, live_mesh_scl);
    let rendered_scl = live_mesh_scl.unwrap_or(start_scl);
    let mut rec = base.clone();
    rec.start_translation = loc;
    rec.start_rotation_quat = rot;
    if start_scl.iter().all(|c| c.is_finite() && *c > 0.001 && *c <= 100.0) {
        rec.start_scale = start_scl;
    }
    if rendered_scl.iter().all(|c| c.is_finite() && *c > 0.001 && *c <= 100.0) {
        rec.rendered_mesh_scale = [
            rendered_scl[0] as f32,
            rendered_scl[1] as f32,
            rendered_scl[2] as f32,
        ];
    }
    if rec.icicle_variant.is_none() {
        rec.icicle_variant = detect_prop_mesh_variant_ue(g, actor, &rec.style_path);
    }
    Some(rec)
}

unsafe fn refresh_settled_prop_record_from_actor(
    g: &EngineGlobals,
    actor: *mut UObject,
    base: &DecorationRecord,
) -> Option<DecorationRecord> {
    let mut seed = if let Some(mut fresh) = read_actor_save_info(g, actor) {
        if fresh.guid == base.guid || !fresh.guid.is_zero() {
            if fresh.guid.is_zero() {
                fresh.guid = base.guid;
            }
            if fresh.adjustments.is_empty() && !base.adjustments.is_empty() {
                fresh.adjustments = base.adjustments.clone();
            }
            if fresh.icicle_variant.is_none() && base.icicle_variant.is_some() {
                fresh.icicle_variant = base.icicle_variant;
            }
            fresh
        } else {
            base.clone()
        }
    } else {
        base.clone()
    };

    let is_prop_or_orn_class = seed.class_path.contains("BP_Decoration_Prop")
        || seed.class_path.contains("BP_Dec_Ornament");
    if is_prop_or_orn_class || is_origin(seed.start_translation) {
        if let Some(enriched) = enrich_settled_prop_from_live_transform(g, actor, &seed) {
            return Some(enriched);
        }
    }
    if seed.icicle_variant.is_none() {
        seed.icicle_variant = detect_prop_mesh_variant_ue(g, actor, &seed.style_path);
    }
    if !is_origin(seed.start_translation) {
        return Some(seed);
    }
    enrich_settled_prop_from_live_transform(g, actor, base)
}

unsafe fn resolve_cable_component(g: &EngineGlobals, actor: *mut UObject) -> Option<*mut UObject> {
    for prop in ["Cable", "CableComponent", "CustomCable", "CustomCableComponent"] {
        if let Some(c) = ue_ui::read_obj_prop(g, actor, prop) {
            return Some(c);
        }
    }
    None
}

unsafe fn read_cable_component_particles(
    g: &EngineGlobals,
    cable: *mut UObject,
) -> Option<Vec<[f64; 3]>> {
    if cable.is_null() {
        return None;
    }
    let func = ue_ui::find_fn_on_obj(g, cable, "GetCableParticleLocations")?;
    let psize = (*func).parms_size as usize;
    if psize == 0 || psize > 256 {
        return None;
    }
    let mut buf = vec![0u8; psize];
    with_mod_call_guard(|| {
        let _ = invoke_process_event(
            g,
            cable as *mut c_void,
            func as *mut c_void,
            buf.as_mut_ptr() as *mut c_void,
        );
    });
    let pool = global_name_pool(g)?;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        if cls.as_deref() == Some("ArrayProperty") {
            let off = (*prop).offset_internal.max(0) as usize;
            if off + size_of::<TArray<FVector>>() <= buf.len() {
                let arr =
                    core::ptr::read_unaligned(buf.as_ptr().add(off) as *const TArray<FVector>);
                let pts: Vec<[f64; 3]> = if !arr.data.is_null()
                    && arr.num > 0
                    && arr.num <= 512
                    && is_readable_range(
                        arr.data as usize,
                        (arr.num as usize) * size_of::<FVector>(),
                    ) {
                    arr.as_slice().iter().map(|v| [v.x, v.y, v.z]).collect()
                } else {
                    Vec::new()
                };
                if !arr.data.is_null() {
                    let mem = FMemory::from_globals(g);
                    if mem.is_valid() {
                        mem.free(arr.data as *mut c_void);
                    }
                }
                if pts.len() >= 2 {
                    return Some(pts);
                }
            }
        }
        field = (*field).next;
    }
    None
}

unsafe fn read_cable_component_particle_count(
    g: &EngineGlobals,
    cable: *mut UObject,
) -> Option<usize> {
    if cable.is_null() {
        return None;
    }
    let func = ue_ui::find_fn_on_obj(g, cable, "GetCableParticleLocations")?;
    let psize = (*func).parms_size as usize;
    if psize == 0 || psize > 256 {
        return None;
    }
    let mut buf = vec![0u8; psize];
    with_mod_call_guard(|| {
        let _ = invoke_process_event(
            g,
            cable as *mut c_void,
            func as *mut c_void,
            buf.as_mut_ptr() as *mut c_void,
        );
    });
    let pool = global_name_pool(g)?;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        if cls.as_deref() == Some("ArrayProperty") {
            let off = (*prop).offset_internal.max(0) as usize;
            if off + size_of::<TArray<FVector>>() <= buf.len() {
                let arr =
                    core::ptr::read_unaligned(buf.as_ptr().add(off) as *const TArray<FVector>);
                let count = if arr.num >= 2 && arr.num <= 512 {
                    Some(arr.num as usize)
                } else {
                    None
                };
                if !arr.data.is_null() {
                    let mem = FMemory::from_globals(g);
                    if mem.is_valid() {
                        mem.free(arr.data as *mut c_void);
                    }
                }
                return count;
            }
        }
        field = (*field).next;
    }
    None
}

unsafe fn write_first_guid_param(
    g: &EngineGlobals,
    func: *mut UFunction,
    params: &mut ue_ui::DynParams,
    fguid: FGuid,
) -> bool {
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        if (*prop).element_size == 16 {
            if let Some(name) = pool.resolve_name((*field).name_private) {
                if params.write_prop(g, func, &name, fguid) {
                    return true;
                }
            }
        }
        field = (*field).next;
    }
    false
}

unsafe fn write_first_array_param(
    g: &EngineGlobals,
    func: *mut UFunction,
    params: &mut ue_ui::DynParams,
    arr: TArray<FVector>,
) -> bool {
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        if cls.as_deref() == Some("ArrayProperty") {
            if let Some(name) = pool.resolve_name((*field).name_private) {
                if params.write_prop(g, func, &name, arr) {
                    return true;
                }
            }
        }
        field = (*field).next;
    }
    false
}

unsafe fn write_decoration_save_info_struct(
    g: &EngineGlobals,
    sstruct: &UStruct,
    pool: &lutt_ue5::FNamePool,
    dst: *mut u8,
    cap: usize,
    rec: &DecorationRecord,
) -> bool {
    let mut matched = 0usize;
    let mut field = sstruct.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let fname = pool.resolve_name((*field).name_private).unwrap_or_default();
        if fname.starts_with("GUID_") && off + size_of::<FGuid>() <= cap {
            core::ptr::write_unaligned(dst.add(off) as *mut FGuid, guid_to_fguid(rec.guid));
            matched += 1;
        } else if fname.starts_with("Class_") && off + size_of::<*mut UClass>() <= cap {
            let cls = ue_ui::find_or_load_class(g, &rec.class_path);
            core::ptr::write_unaligned(dst.add(off) as *mut *mut UClass, cls);
            matched += 1;
        } else if fname.starts_with("StartTransform_") && off + size_of::<FTransform>() <= cap {
            let tf = FTransform {
                rotation: FQuat {
                    x: rec.start_rotation_quat[0],
                    y: rec.start_rotation_quat[1],
                    z: rec.start_rotation_quat[2],
                    w: rec.start_rotation_quat[3],
                },
                translation: FVector {
                    x: rec.start_translation[0],
                    y: rec.start_translation[1],
                    z: rec.start_translation[2],
                },
                _pad0: 0.0,
                scale3d: FVector {
                    x: rec.start_scale[0],
                    y: rec.start_scale[1],
                    z: rec.start_scale[2],
                },
                _pad1: 0.0,
            };
            core::ptr::write_unaligned(dst.add(off) as *mut FTransform, tf);
            matched += 1;
        } else if fname.starts_with("EndLocation_") && off + size_of::<FVector>() <= cap {
            core::ptr::write_unaligned(
                dst.add(off) as *mut FVector,
                FVector {
                    x: rec.end_location[0],
                    y: rec.end_location[1],
                    z: rec.end_location[2],
                },
            );
            matched += 1;
        } else if fname.starts_with("Length_") && off + 8 <= cap {
            if (*prop).element_size == 8 {
                core::ptr::write_unaligned(dst.add(off) as *mut f64, rec.length);
            } else if (*prop).element_size == 4 {
                core::ptr::write_unaligned(dst.add(off) as *mut f32, rec.length as f32);
            }
            matched += 1;
        } else if fname.starts_with("ParentDecoration_") && off + size_of::<FGuid>() <= cap {
            core::ptr::write_unaligned(dst.add(off) as *mut FGuid, guid_to_fguid(rec.parent_guid));
            matched += 1;
        } else if fname.starts_with("DecStyleInfo_") && off + size_of::<*mut UObject>() <= cap {
            let style_obj = load_asset_object(g, &rec.style_path);
            core::ptr::write_unaligned(dst.add(off) as *mut *mut UObject, style_obj);
            matched += 1;
        }
        field = (*field).next;
    }
    matched >= 3
}

unsafe fn write_adjustment_raw_data_struct(
    sstruct: &UStruct,
    pool: &lutt_ue5::FNamePool,
    dst: *mut u8,
    cap: usize,
    data: &AdjustmentRawData,
    raw_fstr: Option<FString>,
) {
    let mut field = sstruct.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let fname = pool.resolve_name((*field).name_private).unwrap_or_default();
        if fname.starts_with("Float_") && off + 8 <= cap {
            if (*prop).element_size == 8 {
                core::ptr::write_unaligned(dst.add(off) as *mut f64, data.float_val);
            } else if (*prop).element_size == 4 {
                core::ptr::write_unaligned(dst.add(off) as *mut f32, data.float_val as f32);
            }
        } else if fname.starts_with("Bool_") && off < cap {
            *dst.add(off) = u8::from(data.bool_val);
        } else if fname.starts_with("Int_") && off + 4 <= cap {
            core::ptr::write_unaligned(dst.add(off) as *mut i32, data.int_val);
        } else if fname.starts_with("String_") && off + size_of::<FString>() <= cap {
            if let Some(fs) = raw_fstr {
                core::ptr::write_unaligned(dst.add(off) as *mut FString, fs);
            }
        } else if fname.starts_with("Vector_") && off + size_of::<FVector>() <= cap {
            core::ptr::write_unaligned(
                dst.add(off) as *mut FVector,
                FVector {
                    x: data.vector_val[0],
                    y: data.vector_val[1],
                    z: data.vector_val[2],
                },
            );
        } else if fname.starts_with("Validated_") && off < cap {
            *dst.add(off) = u8::from(data.validated);
        }
        field = (*field).next;
    }
}

unsafe fn extract_first_guid_from_parms(
    g: &EngineGlobals,
    mgr: *mut UObject,
    func_name: &str,
    parms: *mut c_void,
) -> Option<Guid> {
    let func = ue_ui::find_fn_on_obj(g, mgr, func_name)?;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        if (*prop).element_size == 16 {
            let addr = (parms as usize).saturating_add((*prop).offset_internal.max(0) as usize);
            if is_readable_range(addr, size_of::<FGuid>()) {
                let gval = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
                if !gval.is_zero() {
                    return Some(gval);
                }
            }
        }
        field = (*field).next;
    }
    None
}

unsafe fn extract_adjustment_from_parms(
    g: &EngineGlobals,
    mgr: *mut UObject,
    func_name: &str,
    parms: *mut c_void,
) -> Option<(Guid, UserAdjustmentType, AdjustmentRawData)> {
    let func = ue_ui::find_fn_on_obj(g, mgr, func_name)?;
    let pool = global_name_pool(g)?;
    let mut guid: Option<Guid> = None;
    let mut kind: Option<UserAdjustmentType> = None;
    let mut data: Option<AdjustmentRawData> = None;

    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let addr = (parms as usize).saturating_add(off);
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        match cls.as_deref() {
            Some("ByteProperty") | Some("EnumProperty") if kind.is_none() => {
                if is_readable_range(addr, 1) {
                    kind = UserAdjustmentType::from_ue_byte(*(addr as *const u8));
                }
            }
            Some("StructProperty") => {
                let sp = prop as *const FStructProperty;
                if !(*sp).struct_type.is_null() {
                    let sname = pool.resolve_name((*(*sp).struct_type).base.base.base.name_private);
                    if sname.as_deref() == Some("Guid") && guid.is_none() {
                        if is_readable_range(addr, size_of::<FGuid>()) {
                            let gval = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
                            if !gval.is_zero() {
                                guid = Some(gval);
                            }
                        }
                    } else if data.is_none() {
                        data = read_adjustment_raw_data_struct(
                            &(*(*sp).struct_type).base,
                            pool,
                            addr as *const u8,
                        );
                    }
                }
            }
            _ => {}
        }
        field = (*field).next;
    }
    Some((guid?, kind?, data?))
}

unsafe fn read_adjustment_raw_data_struct(
    sstruct: &UStruct,
    pool: &lutt_ue5::FNamePool,
    base: *const u8,
) -> Option<AdjustmentRawData> {
    let mut out = AdjustmentRawData {
        float_val: 0.0,
        bool_val: false,
        int_val: 0,
        string_val: String::new(),
        vector_val: [0.0; 3],
        validated: false,
    };
    let mut matched = 0usize;
    let mut field = sstruct.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let addr = (base as usize).saturating_add(off);
        let fname = pool.resolve_name((*field).name_private).unwrap_or_default();
        if fname.starts_with("Float_") {
            if (*prop).element_size == 8 && is_readable_range(addr, 8) {
                out.float_val = *(addr as *const f64);
                matched += 1;
            } else if (*prop).element_size == 4 && is_readable_range(addr, 4) {
                out.float_val = *(addr as *const f32) as f64;
                matched += 1;
            }
        } else if fname.starts_with("Bool_") && is_readable_range(addr, 1) {
            out.bool_val = *(addr as *const u8) != 0;
            matched += 1;
        } else if fname.starts_with("Int_") && is_readable_range(addr, 4) {
            out.int_val = *(addr as *const i32);
            matched += 1;
        } else if fname.starts_with("String_") && is_readable_range(addr, size_of::<FString>()) {
            out.string_val = (*(addr as *const FString)).to_rust_string();
            matched += 1;
        } else if fname.starts_with("Vector_") && is_readable_range(addr, size_of::<FVector>()) {
            let v = core::ptr::read_unaligned(addr as *const FVector);
            out.vector_val = [v.x, v.y, v.z];
            matched += 1;
        } else if fname.starts_with("Validated_") && is_readable_range(addr, 1) {
            out.validated = *(addr as *const u8) != 0;
            matched += 1;
        }
        field = (*field).next;
    }
    (matched > 0).then_some(out)
}

unsafe fn extract_decoration_record_from_parms(
    g: &EngineGlobals,
    mgr: *mut UObject,
    func_name: &str,
    parms: *mut c_void,
) -> Option<(DecorationRecord, *mut UObject)> {
    let func = ue_ui::find_fn_on_obj(g, mgr, func_name)?;
    let pool = global_name_pool(g)?;
    let mut fallback_guid = Guid::ZERO;
    let mut rec_opt: Option<(DecorationRecord, *mut UObject)> = None;

    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let addr = (parms as usize).saturating_add(off);
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        if cls.as_deref() == Some("StructProperty") {
            let sp = prop as *const FStructProperty;
            if !(*sp).struct_type.is_null() {
                let sname = pool.resolve_name((*(*sp).struct_type).base.base.base.name_private);
                if sname.as_deref() == Some("Guid") && fallback_guid.is_zero() {
                    if is_readable_range(addr, size_of::<FGuid>()) {
                        fallback_guid = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
                    }
                } else if rec_opt.is_none()
                    && sname
                        .as_deref()
                        .is_some_and(|s| s.contains("DecorationSaveInfo"))
                {
                    rec_opt = read_decoration_save_info_struct(
                        g,
                        &(*(*sp).struct_type).base,
                        pool,
                        addr as *const u8,
                    );
                }
            }
        }
        field = (*field).next;
    }

    let (mut rec, actor_ptr) = rec_opt?;
    if rec.guid.is_zero() {
        rec.guid = fallback_guid;
    }
    if rec.guid.is_zero()
        || !is_valid_decoration_class_path(&rec.class_path)
        || !is_valid_decoration_style_path(&rec.style_path)
    {
        return None;
    }
    Some((rec, actor_ptr))
}

unsafe fn read_decoration_save_info_struct(
    g: &EngineGlobals,
    sstruct: &UStruct,
    pool: &lutt_ue5::FNamePool,
    base: *const u8,
) -> Option<(DecorationRecord, *mut UObject)> {
    let mut rec = DecorationRecord {
        guid: Guid::ZERO,
        class_path: String::new(),
        start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
        start_translation: [0.0; 3],
        start_scale: [1.0, 1.0, 1.0],
        end_location: [0.0; 3],
        length: 0.0,
        parent_guid: Guid::ZERO,
        style_path: String::new(),
        adjustments: BTreeMap::new(),
        particle_positions: Vec::new(),
        rendered_mesh_scale: [1.0, 1.0, 1.0],
        icicle_variant: None,
    };
    let mut actor_ptr: *mut UObject = core::ptr::null_mut();
    let mut matched = 0usize;

    let mut field = sstruct.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let addr = (base as usize).saturating_add(off);
        let fname = pool.resolve_name((*field).name_private).unwrap_or_default();
        if fname.starts_with("GUID_") && is_readable_range(addr, size_of::<FGuid>()) {
            rec.guid = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
            matched += 1;
        } else if fname.starts_with("Class_") && is_readable_range(addr, size_of::<*mut UObject>()) {
            let ptr = core::ptr::read_unaligned(addr as *const *mut UObject);
            if let Some(p) = get_object_path_name(g, ptr) {
                rec.class_path = p;
                matched += 1;
            }
        } else if fname.starts_with("StartTransform_") && is_readable_range(addr, size_of::<FTransform>()) {
            let tf = core::ptr::read_unaligned(addr as *const FTransform);
            rec.start_rotation_quat = [tf.rotation.x, tf.rotation.y, tf.rotation.z, tf.rotation.w];
            rec.start_translation = [tf.translation.x, tf.translation.y, tf.translation.z];
            rec.start_scale = [tf.scale3d.x, tf.scale3d.y, tf.scale3d.z];
            matched += 1;
        } else if fname.starts_with("EndLocation_") && is_readable_range(addr, size_of::<FVector>()) {
            let v = core::ptr::read_unaligned(addr as *const FVector);
            rec.end_location = [v.x, v.y, v.z];
            matched += 1;
        } else if fname.starts_with("Length_") {
            if (*prop).element_size == 8 && is_readable_range(addr, 8) {
                rec.length = *(addr as *const f64);
                matched += 1;
            } else if (*prop).element_size == 4 && is_readable_range(addr, 4) {
                rec.length = *(addr as *const f32) as f64;
                matched += 1;
            }
        } else if fname.starts_with("ActorRef_") && is_readable_range(addr, size_of::<*mut UObject>()) {
            actor_ptr = core::ptr::read_unaligned(addr as *const *mut UObject);
        } else if fname.starts_with("ParentDecoration_") && is_readable_range(addr, size_of::<FGuid>()) {
            rec.parent_guid = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
        } else if fname.starts_with("DecStyleInfo_") && is_readable_range(addr, size_of::<*mut UObject>()) {
            let ptr = core::ptr::read_unaligned(addr as *const *mut UObject);
            if let Some(p) = get_object_path_name(g, ptr) {
                rec.style_path = p;
                matched += 1;
            }
        } else if fname.starts_with("ParticlePositions_")
            && is_readable_range(addr, size_of::<TArray<FVector>>())
        {
            let arr = core::ptr::read_unaligned(addr as *const TArray<FVector>);
            if !arr.data.is_null()
                && arr.num > 0
                && arr.num <= 512
                && is_readable_range(
                    arr.data as usize,
                    (arr.num as usize) * size_of::<FVector>(),
                )
            {
                rec.particle_positions = arr.as_slice().iter().map(|v| [v.x, v.y, v.z]).collect();
            }
        }
        field = (*field).next;
    }

    let sc = [
        rec.start_scale[0] as f32,
        rec.start_scale[1] as f32,
        rec.start_scale[2] as f32,
    ];
    rec.rendered_mesh_scale = if sc[0] > 0.001 && sc[1] > 0.001 && sc[2] > 0.001 {
        sc
    } else {
        [1.0, 1.0, 1.0]
    };
    (matched >= 3).then_some((rec, actor_ptr))
}

fn same_synced_decoration_record(a: &DecorationRecord, b: &DecorationRecord) -> bool {
    a.guid == b.guid
        && a.class_path == b.class_path
        && a.style_path == b.style_path
        && a.parent_guid == b.parent_guid
        && a.icicle_variant == b.icicle_variant
        && dist3(a.start_translation, b.start_translation) < 1.0
        && dist3(a.end_location, b.end_location) < 1.0
        && quat_abs_dot(a.start_rotation_quat, b.start_rotation_quat) >= 0.999
        && (0..3).all(|i| (a.start_scale[i] - b.start_scale[i]).abs() <= 0.01)
        && (0..3).all(|i| (a.rendered_mesh_scale[i] - b.rendered_mesh_scale[i]).abs() <= 0.01)
        && a.adjustments == b.adjustments
}

unsafe fn read_actor_save_info(
    g: &EngineGlobals,
    actor: *mut UObject,
) -> Option<DecorationRecord> {
    let func = ue_ui::find_fn_on_obj(g, actor, "GetSaveInfo")?;
    let pool = global_name_pool(g)?;
    let psize = (*func).parms_size as usize;
    if psize == 0 || psize > 1024 {
        return None;
    }
    let mut buf = vec![0u8; psize];
    let ok = with_mod_call_guard(|| {
        invoke_process_event(
            g,
            actor as *mut c_void,
            func as *mut c_void,
            buf.as_mut_ptr() as *mut c_void,
        )
        .is_ok()
    });
    if !ok {
        return None;
    }

    let mut info_struct: Option<(*const UStruct, usize)> = None;
    let mut ret_val = true;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        if cls.as_deref() == Some("BoolProperty") && off < buf.len() {
            ret_val = buf[off] != 0;
        } else if cls.as_deref() == Some("StructProperty") && info_struct.is_none() {
            let sp = prop as *const FStructProperty;
            if !(*sp).struct_type.is_null() && off < buf.len() {
                info_struct = Some((&(*(*sp).struct_type).base, off));
            }
        }
        field = (*field).next;
    }
    if !ret_val {
        return None;
    }
    let (sstruct, off) = info_struct?;
    let (mut rec, _) = read_decoration_save_info_struct(g, &*sstruct, pool, buf.as_ptr().add(off))?;
    if rec.guid.is_zero() {
        if let Some(ag) = read_actor_dec_guid(g, actor) {
            rec.guid = ag;
        }
    }
    if rec.guid.is_zero()
        || !is_valid_decoration_class_path(&rec.class_path)
        || !is_valid_decoration_style_path(&rec.style_path)
    {
        return None;
    }
    Some(rec)
}

impl DecorationSyncManager {
    /// Read-only live UE5 actor + `ZoneDecDag` parity snapshot for forensic debugging and
    /// programmatic 65/65 visual parity assertions across Host and Guest.
    pub(crate) unsafe fn inspect_live_decorations_parity(
        &self,
        g: &EngineGlobals,
    ) -> serde_json::Value {
        use lutt_ue5::{field_cast_flags, read_bool_property, FName, UClass};

        unsafe fn obj_label_short(g: &EngineGlobals, obj: *mut UObject) -> String {
            if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
                return "null".to_string();
            }
            let Some(pool) = global_name_pool(g) else {
                return "no_pool".to_string();
            };
            let nm = pool.resolve_name((*obj).name_private).unwrap_or_default();
            let cn = if !(*obj).class_private.is_null()
                && is_readable_range((*obj).class_private as usize, size_of::<UObject>())
            {
                pool.resolve_name((*(*obj).class_private).base.base.base.name_private)
                    .unwrap_or_default()
            } else {
                "?".to_string()
            };
            format!("{cn}:{nm}")
        }

        unsafe fn read_fvec_prop(
            g: &EngineGlobals,
            obj: *mut UObject,
            prop: &str,
        ) -> Option<[f64; 3]> {
            if obj.is_null() || (*obj).class_private.is_null() {
                return None;
            }
            let pool = global_name_pool(g)?;
            let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
            let addr = (obj as usize).saturating_add(info.offset);
            if !is_readable_range(addr, size_of::<FVector>()) {
                return None;
            }
            let v = core::ptr::read_unaligned(addr as *const FVector);
            Some([v.x, v.y, v.z])
        }

        unsafe fn read_frot_prop(
            g: &EngineGlobals,
            obj: *mut UObject,
            prop: &str,
        ) -> Option<[f64; 3]> {
            if obj.is_null() || (*obj).class_private.is_null() {
                return None;
            }
            let pool = global_name_pool(g)?;
            let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
            let addr = (obj as usize).saturating_add(info.offset);
            if !is_readable_range(addr, size_of::<FRotator>()) {
                return None;
            }
            let r = core::ptr::read_unaligned(addr as *const FRotator);
            Some([r.pitch, r.yaw, r.roll])
        }

        unsafe fn call_ret_fvec(
            g: &EngineGlobals,
            obj: *mut UObject,
            fn_name: &str,
        ) -> Option<[f64; 3]> {
            let f = ue_ui::find_fn_on_obj(g, obj, fn_name)?;
            with_mod_call_guard(|| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, obj, f).ok()?;
                let v = p.read_prop::<FVector>(g, f, "ReturnValue")?;
                Some([v.x, v.y, v.z])
            })
        }

        unsafe fn call_ret_frot(
            g: &EngineGlobals,
            obj: *mut UObject,
            fn_name: &str,
        ) -> Option<[f64; 3]> {
            let f = ue_ui::find_fn_on_obj(g, obj, fn_name)?;
            with_mod_call_guard(|| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, obj, f).ok()?;
                let r = p.read_prop::<FRotator>(g, f, "ReturnValue")?;
                Some([r.pitch, r.yaw, r.roll])
            })
        }

        unsafe fn call_ret_bool(
            g: &EngineGlobals,
            obj: *mut UObject,
            fn_name: &str,
        ) -> Option<bool> {
            let f = ue_ui::find_fn_on_obj(g, obj, fn_name)?;
            with_mod_call_guard(|| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, obj, f).ok()?;
                p.read_prop::<u8>(g, f, "ReturnValue").map(|b| b != 0)
            })
        }

        unsafe fn dump_bp_props(
            g: &EngineGlobals,
            obj: *mut UObject,
            max_depth: usize,
        ) -> serde_json::Map<String, serde_json::Value> {
            let mut map = serde_json::Map::new();
            let Some(pool) = global_name_pool(g) else {
                return map;
            };
            if obj.is_null() || (*obj).class_private.is_null() {
                return map;
            }
            let cls: *const UClass = (*obj).class_private;
            let mut cur: *const UStruct = &(*cls).base;
            let mut depth = 0usize;
            while !cur.is_null() && depth < max_depth {
                let sname = pool
                    .resolve_name((*cur).base.base.name_private)
                    .unwrap_or_default();
                if matches!(sname.as_str(), "Object" | "Actor" | "ActorComponent" | "SceneComponent")
                    && depth > 0
                {
                    break;
                }
                let mut fld = (*cur).child_properties;
                while !fld.is_null() && is_readable_range(fld as usize, size_of::<FProperty>()) {
                    let is_p = (*fld).class_private.is_null()
                        || ((*(*fld).class_private).cast_flags
                            & field_cast_flags::CASTCLASS_FPROPERTY)
                            != 0;
                    if is_p {
                        let p = &*(fld as *const FProperty);
                        let pname = pool.resolve_name(p.base.name_private).unwrap_or_default();
                        let ptype = if !p.base.class_private.is_null()
                            && is_readable_range(p.base.class_private as usize, 40)
                        {
                            pool.resolve_name((*p.base.class_private).name)
                                .unwrap_or_default()
                        } else {
                            String::new()
                        };
                        let off = p.offset_internal.max(0) as usize;
                        let addr = (obj as usize).saturating_add(off);
                        let val = match ptype.as_str() {
                            "ObjectProperty" | "ClassProperty" | "ObjectPropertyBase" => {
                                if is_readable_range(addr, 8) {
                                    let ptr = core::ptr::read_unaligned(addr as *const *mut UObject);
                                    if ptr.is_null() {
                                        serde_json::json!(null)
                                    } else {
                                        serde_json::json!(
                                            get_object_path_name(g, ptr)
                                                .unwrap_or_else(|| obj_label_short(g, ptr))
                                        )
                                    }
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "BoolProperty" => resolve_property_offset(&(*cls).base, pool, &pname)
                                .and_then(|info| read_bool_property(obj as *const u8, &info))
                                .map(|b| serde_json::json!(b))
                                .unwrap_or(serde_json::json!(null)),
                            "ByteProperty" | "EnumProperty" => {
                                if is_readable_range(addr, 1) {
                                    serde_json::json!(*(addr as *const u8))
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "IntProperty" => {
                                if is_readable_range(addr, 4) {
                                    serde_json::json!(core::ptr::read_unaligned(addr as *const i32))
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "FloatProperty" => {
                                if is_readable_range(addr, 4) {
                                    let v = core::ptr::read_unaligned(addr as *const f32);
                                    if v.is_finite() { serde_json::json!(v) } else { serde_json::json!(null) }
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "DoubleProperty" => {
                                if is_readable_range(addr, 8) {
                                    let v = core::ptr::read_unaligned(addr as *const f64);
                                    if v.is_finite() { serde_json::json!(v) } else { serde_json::json!(null) }
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "NameProperty" => {
                                if is_readable_range(addr, size_of::<FName>()) {
                                    serde_json::json!(pool.resolve_name(core::ptr::read_unaligned(
                                        addr as *const FName
                                    )))
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "StructProperty" => {
                                let sp = p as *const FProperty as *const FStructProperty;
                                let stn = if !(*sp).struct_type.is_null() {
                                    pool.resolve_name((*(*sp).struct_type).base.base.base.name_private)
                                        .unwrap_or_default()
                                } else {
                                    String::new()
                                };
                                if stn == "Vector" && is_readable_range(addr, size_of::<FVector>()) {
                                    let v = core::ptr::read_unaligned(addr as *const FVector);
                                    serde_json::json!([v.x, v.y, v.z])
                                } else if stn == "Rotator" && is_readable_range(addr, size_of::<FRotator>()) {
                                    let r = core::ptr::read_unaligned(addr as *const FRotator);
                                    serde_json::json!([r.pitch, r.yaw, r.roll])
                                } else if stn == "Guid" && is_readable_range(addr, size_of::<FGuid>()) {
                                    let fg = core::ptr::read_unaligned(addr as *const FGuid);
                                    serde_json::json!(fguid_to_guid(fg).to_hex())
                                } else {
                                    serde_json::json!(format!("struct:{stn}"))
                                }
                            }
                            "ArrayProperty" => {
                                if is_readable_range(addr, size_of::<TArray<u8>>()) {
                                    let arr = &*(addr as *const TArray<u8>);
                                    serde_json::json!(format!("len={}", arr.len()))
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            _ => serde_json::json!(null),
                        };
                        if !val.is_null() && !map.contains_key(&pname) {
                            map.insert(pname, val);
                        }
                    }
                    fld = (*fld).next;
                }
                cur = (*cur).super_struct;
                depth += 1;
            }
            map
        }

        let mut dag_records = serde_json::Map::new();
        if let Some(dag) = self.zones.get(&self.local_zone) {
            for guid in dag.topological_create_order() {
                if let Some(r) = dag.get(&guid) {
                    let adjs: serde_json::Map<String, serde_json::Value> = r
                        .adjustments
                        .iter()
                        .map(|(k, v)| {
                            (
                                format!("{k:?}"),
                                serde_json::json!({
                                    "float": v.float_val,
                                    "bool": v.bool_val,
                                    "int": v.int_val,
                                    "string": v.string_val,
                                    "vector": v.vector_val,
                                    "validated": v.validated,
                                }),
                            )
                        })
                        .collect();
                    dag_records.insert(
                        r.guid.to_hex(),
                        serde_json::json!({
                            "guid": r.guid.to_hex(),
                            "class_path": r.class_path,
                            "style_path": r.style_path,
                            "parent_guid": r.parent_guid.to_hex(),
                            "start_translation": r.start_translation,
                            "start_rotation_quat": r.start_rotation_quat,
                            "start_scale": r.start_scale,
                            "end_location": r.end_location,
                            "length": r.length,
                            "rendered_mesh_scale": r.rendered_mesh_scale,
                            "icicle_variant": r.icicle_variant,
                            "adjustments": adjs,
                        }),
                    );
                }
            }
        }

        let sc_cls = ue_ui::find_or_load_class(g, "/Script/Engine.SceneComponent");
        let classes = [
            "BP_Decoration_Prop_C",
            "BP_Dec_Ornament_BASE_C",
            "BP_Dec_Ornament_LunarLantern_C",
            "BP_Dec_Ornament_BigRed_C",
            "BP_Dec_Ornament_BigBlue_C",
            "BP_Decoration_Cable_C",
        ];
        let mut live_actors = Vec::new();
        for cls_name in classes {
            let actors = ue_ui::find_live_objects_by_class(g, cls_name);
            for actor in actors {
                if actor.is_null() || !is_readable_range(actor as usize, size_of::<UObject>()) {
                    continue;
                }
                let lbl = obj_label_short(g, actor);
                if lbl.contains("Default__") {
                    continue;
                }
                let guid_prop = read_actor_dec_guid(g, actor).map(|x| x.to_hex());
                let save_rec = read_actor_save_info(g, actor);
                let attached_to_pawn = is_actor_attached_to_local_pawn(g, actor);
                let attach_parent = ue_ui::find_fn_on_obj(g, actor, "GetAttachParentActor")
                    .and_then(|f| {
                        with_mod_call_guard(|| {
                            let mut p = ue_ui::DynParams::new();
                            p.call(g, actor, f).ok()?;
                            let par = p.read_prop::<*mut UObject>(g, f, "ReturnValue")?;
                            (!par.is_null()).then(|| obj_label_short(g, par))
                        })
                    });
                let actor_loc = call_ret_fvec(g, actor, "K2_GetActorLocation");
                let actor_rot = call_ret_frot(g, actor, "K2_GetActorRotation");
                let actor_scale = call_ret_fvec(g, actor, "GetActorScale3D");
                let b_hidden = call_ret_bool(g, actor, "IsHidden")
                    .or_else(|| read_actor_bool_prop_ue(g, actor, "bHidden"));
                let att_fin = read_actor_attachment_finalized(g, actor);
                let bp_props = dump_bp_props(g, actor, 5);

                let mut components = Vec::new();
                if !sc_cls.is_null() {
                    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_GetComponentsByClass") {
                        let arr_opt = with_mod_call_guard(|| {
                            let mut p = ue_ui::DynParams::new();
                            p.write_prop::<*mut UObject>(
                                g,
                                f,
                                "ComponentClass",
                                sc_cls as *mut UObject,
                            );
                            p.call(g, actor, f).ok()?;
                            p.read_prop::<TArray<*mut UObject>>(g, f, "ReturnValue")
                        });
                        if let Some(arr) = arr_opt {
                            for &c in arr.as_slice().iter().take(32) {
                                if c.is_null()
                                    || !is_readable_range(c as usize, size_of::<UObject>())
                                {
                                    continue;
                                }
                                let clbl = obj_label_short(g, c);
                                let rel_loc = read_fvec_prop(g, c, "RelativeLocation");
                                let rel_rot = read_frot_prop(g, c, "RelativeRotation");
                                let rel_scl = read_fvec_prop(g, c, "RelativeScale3D");
                                let world_loc = call_ret_fvec(g, c, "K2_GetComponentLocation");
                                let world_rot = call_ret_frot(g, c, "K2_GetComponentRotation");
                                let world_scl = call_ret_fvec(g, c, "K2_GetComponentScale");
                                let is_vis = call_ret_bool(g, c, "IsVisible");
                                let b_vis = read_actor_bool_prop_ue(g, c, "bVisible");
                                let b_hid = read_actor_bool_prop_ue(g, c, "bHiddenInGame");
                                let sm_path = ue_ui::read_obj_prop(g, c, "StaticMesh")
                                    .and_then(|m| get_object_path_name(g, m));
                                let mut mats = Vec::new();
                                if let Some(get_mat) = ue_ui::find_fn_on_obj(g, c, "GetMaterial") {
                                    for slot in 0i32..3 {
                                        let m_opt = with_mod_call_guard(|| {
                                            let mut mp = ue_ui::DynParams::new();
                                            let _ = mp.write_prop::<i32>(g, get_mat, "ElementIndex", slot);
                                            mp.call(g, c, get_mat).ok()?;
                                            mp.read_prop::<*mut UObject>(g, get_mat, "ReturnValue")
                                        });
                                        if let Some(mptr) = m_opt {
                                            if !mptr.is_null()
                                                && is_readable_range(
                                                    mptr as usize,
                                                    size_of::<UObject>(),
                                                )
                                            {
                                                let mpath = get_object_path_name(g, mptr)
                                                    .unwrap_or_else(|| obj_label_short(g, mptr));
                                                let parent_path = ue_ui::read_obj_prop(g, mptr, "Parent")
                                                    .and_then(|pm| get_object_path_name(g, pm));
                                                mats.push(serde_json::json!({
                                                    "slot": slot,
                                                    "mat": mpath,
                                                    "parent": parent_path,
                                                }));
                                            }
                                        }
                                    }
                                }
                                let ism_inst = if clbl.contains("InstancedStaticMesh") {
                                    Some(ism_instance_count_ue(g, c))
                                } else {
                                    None
                                };
                                let cable_len = if clbl.contains("Cable") {
                                    read_cable_length_ue(g, c)
                                } else {
                                    None
                                };
                                let cable_physics = if clbl.contains("CableComponent") {
                                    Some(serde_json::json!({
                                        "bEnableCollision": read_actor_bool_prop_ue(g, c, "bEnableCollision"),
                                        "CollisionFriction": read_obj_number_prop_ue(g, c, "CollisionFriction"),
                                        "CableGravityScale": read_obj_number_prop_ue(g, c, "CableGravityScale"),
                                        "CableWidth": read_obj_number_prop_ue(g, c, "CableWidth"),
                                        "NumSegments": read_obj_i32_prop_ue(g, c, "NumSegments"),
                                        "SolverIterations": read_obj_i32_prop_ue(g, c, "SolverIterations"),
                                        "SubstepTime": read_obj_number_prop_ue(g, c, "SubstepTime"),
                                    }))
                                } else {
                                    None
                                };
                                let light_int = if clbl.contains("LightComponent") {
                                    read_obj_number_prop_ue(g, c, "Intensity")
                                } else {
                                    None
                                };
                                components.push(serde_json::json!({
                                    "label": clbl,
                                    "rel_loc": rel_loc,
                                    "rel_rot": rel_rot,
                                    "rel_scl": rel_scl,
                                    "world_loc": world_loc,
                                    "world_rot": world_rot,
                                    "world_scl": world_scl,
                                    "is_vis": is_vis,
                                    "b_vis": b_vis,
                                    "b_hid": b_hid,
                                    "static_mesh": sm_path,
                                    "mats": mats,
                                    "ism_instances": ism_inst,
                                    "cable_len": cable_len,
                                    "cable_physics": cable_physics,
                                    "light_intensity": light_int,
                                }));
                            }
                            let mem = FMemory::from_globals(g);
                            if mem.is_valid() && !arr.data.is_null() {
                                mem.free(arr.data as *mut c_void);
                            }
                        }
                    }
                }

                live_actors.push(serde_json::json!({
                    "class": cls_name,
                    "label": lbl,
                    "ptr": format!("{actor:p}"),
                    "guid_prop": guid_prop,
                    "attached_to_pawn": attached_to_pawn,
                    "attach_parent": attach_parent,
                    "actor_loc": actor_loc,
                    "actor_rot": actor_rot,
                    "actor_scale": actor_scale,
                    "b_hidden": b_hidden,
                    "attachment_finalized": att_fin,
                    "save_info": save_rec.as_ref().map(|sr| serde_json::json!({
                        "guid": sr.guid.to_hex(),
                        "class_path": sr.class_path,
                        "style_path": sr.style_path,
                        "start_translation": sr.start_translation,
                        "start_rotation_quat": sr.start_rotation_quat,
                        "start_scale": sr.start_scale,
                        "end_location": sr.end_location,
                        "length": sr.length,
                        "rendered_mesh_scale": sr.rendered_mesh_scale,
                    })),
                    "bp_props": bp_props,
                    "components": components,
                }));
            }
        }

        serde_json::json!({
            "zone": self.local_zone,
            "dag_count": dag_records.len(),
            "live_actor_count": live_actors.len(),
            "dag_records": dag_records,
            "live_actors": live_actors,
        })
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_guid(n: u8) -> Guid {
        let mut b = [0u8; 16];
        b[0] = n;
        b[15] = n.wrapping_mul(17).max(1);
        Guid::new(b)
    }

    fn make_cable(guid: Guid, style: &str, parent: Guid) -> DecorationRecord {
        DecorationRecord {
            guid,
            class_path: "/Game/Blueprints/Cables/BP_Decoration_Cable.BP_Decoration_Cable_C"
                .to_string(),
            start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
            start_translation: [100.0, 200.0, 300.0],
            start_scale: [1.0, 1.0, 1.0],
            end_location: [300.0, 200.0, 300.0],
            length: 240.0,
            parent_guid: parent,
            style_path: style.to_string(),
            adjustments: BTreeMap::new(),
            particle_positions: vec![[100.0, 200.0, 300.0], [200.0, 200.0, 260.0], [300.0, 200.0, 300.0]],
            rendered_mesh_scale: [1.0, 1.0, 1.0],
            icicle_variant: None,
        }
    }

    fn make_prop(guid: Guid, style: &str, pos: [f64; 3], size: Option<f64>) -> DecorationRecord {
        let mut adjustments = BTreeMap::new();
        if let Some(sz) = size {
            adjustments.insert(
                UserAdjustmentType::Size,
                AdjustmentRawData {
                    float_val: sz,
                    bool_val: false,
                    int_val: 0,
                    string_val: String::new(),
                    vector_val: [0.0; 3],
                    validated: true,
                },
            );
        }
        DecorationRecord {
            guid,
            class_path: "/Game/Blueprints/Decorations/Props/BP_Decoration_Prop.BP_Decoration_Prop_C"
                .to_string(),
            start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
            start_translation: pos,
            start_scale: [1.0, 1.0, 1.0],
            end_location: [0.0; 3],
            length: 0.0,
            parent_guid: Guid::ZERO,
            style_path: style.to_string(),
            adjustments,
            particle_positions: Vec::new(),
            rendered_mesh_scale: [1.25, 1.25, 1.25],
            icicle_variant: is_icicle_style(style).then_some(3),
        }
    }

    #[test]
    fn all_66_decoration_styles_are_unique_valid_and_include_valentines_lunar() {
        assert_eq!(ALL_DECORATION_STYLES.len(), 66);
        let unique: HashSet<&str> = ALL_DECORATION_STYLES.iter().copied().collect();
        assert_eq!(unique.len(), 66, "duplicate style in ALL_DECORATION_STYLES");
        for &style in ALL_DECORATION_STYLES {
            assert!(
                is_valid_decoration_style_path(style),
                "style failed whitelist: {style}"
            );
        }
        assert!(unique.contains(
            "/Game/Blueprints/DecorationData/Cables/DS_Cable_TinselGold.DS_Cable_TinselGold"
        ));
        assert!(unique.contains(
            "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern"
        ));
        assert!(unique.contains(
            "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_Lollipop_Heart.DS_Prop_Lollipop_Heart"
        ));
        assert!(unique.contains(
            "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart"
        ));
    }

    #[test]
    fn cable_curve_validation_catenary_fallback_and_resample() {
        let start = [0.0, 0.0, 100.0];
        let end = [200.0, 0.0, 100.0];
        let bad = vec![[10.0, 0.0, 100.0], [190.0, 0.0, 100.0]];
        assert!(!endpoints_within_tolerance(&bad, start, end, 2.0));

        let cat = synthesize_catenary_fallback(start, end, 250.0, 11);
        assert_eq!(cat.len(), 11);
        assert!(endpoints_within_tolerance(&cat, start, end, 0.001));
        assert!(cat[5][2] < 100.0, "midpoint should sag downward");

        let resampled = resample_polyline(&cat, 7);
        assert_eq!(resampled.len(), 7);
        assert_eq!(resampled[0], start);
        assert_eq!(*resampled.last().unwrap(), end);
    }

    #[test]
    fn prop_origin_filter_and_zero_twin_dedup() {
        let mut host = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");
        let mut out = Vec::new();

        let origin_prop = make_prop(
            test_guid(1),
            "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
            [0.0, 0.0, 0.0],
            Some(1.0),
        );
        assert!(host.rpc_place_decoration(None, origin_prop, true, &mut out).is_err());

        let sized = make_prop(
            test_guid(2),
            "/Game/Blueprints/Decorations/Props/Icicles/DS_Prop_Icicles.DS_Prop_Icicles",
            [500.0, 120.0, 250.0],
            Some(1.5),
        );
        assert!(host.rpc_place_decoration(None, sized, false, &mut out).is_ok());

        let zero_twin = make_prop(
            test_guid(3),
            "/Game/Blueprints/Decorations/Props/Icicles/DS_Prop_Icicles.DS_Prop_Icicles",
            [500.2, 120.1, 250.0],
            Some(0.0),
        );
        assert!(host.rpc_place_decoration(None, zero_twin, false, &mut out).is_ok());

        let snap = host.snapshot();
        assert_eq!(snap.active_zone_count, 1);
        assert_eq!(snap.zero_twins_deduped, 1);
        assert_eq!(snap.icicle_variants_applied, 1);
    }

    #[test]
    fn host_guest_edit_commit_held_lock_refine_and_undo_guard() {
        let mut host = DecorationSyncManager::default();
        let mut guest = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");
        guest.set_session(true, false, 1);
        guest.set_local_zone("Suburb01");

        let mut h_out = Vec::new();
        let mut g_out = Vec::new();

        // Guest places Neon cable -> DecEditReq -> Host -> DecEditCommit -> Guest
        let g1 = test_guid(10);
        let neon = make_cable(
            g1,
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon",
            Guid::ZERO,
        );
        guest.rpc_place_decoration(None, neon, true, &mut g_out).unwrap();
        assert_eq!(g_out.len(), 1);
        for (_, msg) in g_out.drain(..) {
            assert!(host.on_net_message(None, 1, &msg, &mut h_out));
        }
        assert_eq!(host.snapshot().active_zone_count, 1);
        assert_eq!(host.snapshot().neon_fixes_applied, 1);
        for (_, msg) in h_out.drain(..) {
            assert!(guest.on_net_message(None, HOST_PEER_ID, &msg, &mut g_out));
        }
        assert_eq!(guest.snapshot().active_zone_count, 1);

        // Advance guest timers past +0.4s to trigger DecRefineCurve
        guest.tick(None, 0.25, &mut g_out);
        guest.tick(None, 0.25, &mut g_out);
        assert!(g_out.iter().any(|(_, m)| matches!(
            m,
            NetMessage::DecEditReq { op: DecEditOp::RefineCurve { .. }, .. }
        )));
        g_out.clear();

        // Host places child ornament on g1, then locks g2 in hand -> Guest edit rejected until disconnect
        let g2 = test_guid(11);
        let child = DecorationRecord {
            guid: g2,
            class_path: "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_LunarLantern.BP_Dec_Ornament_LunarLantern_C".to_string(),
            start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
            start_translation: [200.0, 200.0, 260.0],
            start_scale: [1.0, 1.0, 1.0],
            end_location: [0.0; 3],
            length: 0.0,
            parent_guid: g1,
            style_path: "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern".to_string(),
            adjustments: BTreeMap::new(),
            particle_positions: Vec::new(),
            rendered_mesh_scale: [1.0, 1.0, 1.0],
            icicle_variant: None,
        };
        host.rpc_place_decoration(None, child, false, &mut h_out).unwrap();
        for (_, msg) in h_out.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, &msg, &mut g_out);
        }
        assert_eq!(guest.snapshot().active_zone_count, 2);

        // Cross-player Undo Guard: Host deletes parent g1 (cascade) -> Guest's undo stack containing g1 is pruned & cleared!
        assert_eq!(guest.snapshot().local_undo_stack_len, 1);
        host.rpc_remove_decoration(None, g1, true, &mut h_out).unwrap();
        for (_, msg) in h_out.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, &msg, &mut g_out);
        }
        assert_eq!(guest.snapshot().active_zone_count, 0);
        assert_eq!(guest.snapshot().local_undo_stack_len, 0);
        assert!(guest.snapshot().undo_guard_prunes >= 1);
        assert!(guest.snapshot().undo_guard_clears >= 1);

        // Explicit RPC test helper
        let res = guest.rpc_test_undo_guard(None, test_guid(99)).unwrap();
        assert_eq!(res["conflict_detected"], true);
        assert_eq!(res["cleared_cache"], true);
    }

    #[test]
    fn zstd_zone_snapshot_catchup_and_reconcile() {
        let mut host = DecorationSyncManager::default();
        let mut guest = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Midtown");
        guest.set_session(true, false, 2);
        guest.set_local_zone("Midtown");

        let mut h_out = Vec::new();
        let parent_g = test_guid(20);
        let child_g = test_guid(21);
        host.rpc_place_decoration(
            None,
            make_cable(
                parent_g,
                "/Game/Blueprints/DecorationData/Cables/DS_Cable_Tinsel.DS_Cable_Tinsel",
                Guid::ZERO,
            ),
            false,
            &mut h_out,
        )
        .unwrap();
        host.rpc_place_decoration(
            None,
            make_cable(
                child_g,
                "/Game/Blueprints/DecorationData/Cables/DS_Cable_Garland.DS_Cable_Garland",
                parent_g,
            ),
            false,
            &mut h_out,
        )
        .unwrap();
        h_out.clear();

        // Stream compressed ZoneSnapshot to Guest 2
        host.send_zone_snapshot_to_peer(None, 2, "Midtown", &mut h_out);
        assert!(h_out.len() >= 3);
        let mut g_out = Vec::new();
        for (target, msg) in h_out.drain(..) {
            assert_eq!(target, Some(2));
            assert!(guest.on_net_message(None, HOST_PEER_ID, &msg, &mut g_out));
        }
        let gsnap = guest.snapshot();
        assert_eq!(gsnap.snapshots_applied, 1);
        assert_eq!(gsnap.active_zone_count, 2);
        // Parent comes before child in topological order
        assert_eq!(gsnap.records[0].guid, parent_g.to_hex());
        assert_eq!(gsnap.records[1].guid, child_g.to_hex());

        // Swap style on Host & verify
        let swap_res = host
            .rpc_swap_decoration(
                None,
                parent_g,
                "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite".to_string(),
                &mut h_out,
            )
            .unwrap();
        assert_eq!(swap_res["ok"], true);
    }

    #[test]
    fn real_tutorial_home_gvas_disk_seeding_if_present() {
        let Some(local_app) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let sav_dir = PathBuf::from(local_app)
            .join("LightUpTheTown")
            .join("Saved")
            .join("SaveGames");
        if !sav_dir.join("Tutorial_Home_0.sav").exists() {
            return;
        }
        let mut host = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        let seeded = host.seed_zone_from_dir("TutHome", &sav_dir);
        assert!(seeded >= 1, "expected TutHome records seeded from real GVAS save");
        assert_eq!(host.snapshot().disk_zones_seeded, 1);
    }

    #[test]
    fn scenario_7_bounded_per_tick_pacing_160_lights_4_peers_zero_on2() {
        let mut host = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");

        let t0 = Instant::now();
        let mut all_guids = Vec::with_capacity(160);
        for i in 0u32..160 {
            let mut bytes = [0u8; 16];
            bytes[0..4].copy_from_slice(&(i + 1).to_le_bytes());
            bytes[4] = (i % 4) as u8;
            let guid = Guid(bytes);
            // Every 8th decoration attaches as a child ornament on the preceding cable.
            let parent = if i > 0 && i % 8 == 7 {
                all_guids[(i - 1) as usize]
            } else {
                Guid::ZERO
            };
            let style = ALL_DECORATION_STYLES[(i as usize) % 21];
            let rec = make_cable(guid, style, parent);
            let op = DecEditOp::Upsert {
                record: rec.clone(),
                is_throw: true,
            };
            let author = (i % 4) as PeerId;
            host.zones
                .entry("Suburb01".to_string())
                .or_insert_with(|| ZoneDecDag::new("Suburb01"))
                .apply_edit(author, guid, &op)
                .unwrap();
            host.enqueue_commit_for_paced_ue("Suburb01", guid, &op);
            all_guids.push(guid);
        }

        // Delete item #5 while still queued -> paced drain must skip its obsolete spawn in O(1).
        let deleted_guid = all_guids[5];
        host.zones
            .get_mut("Suburb01")
            .unwrap()
            .apply_edit(HOST_PEER_ID, deleted_guid, &DecEditOp::Delete { cascade_children: false })
            .unwrap();

        assert_eq!(host.snapshot().active_zone_count, 159);
        assert_eq!(host.snapshot().pending_ue_spawns, 160);

        let mut ticks = 0usize;
        while host.snapshot().pending_ue_ops > 0 {
            let (spawns, ops) = host.drain_paced_ue_ops(
                None,
                MAX_REMOTE_UE_SPAWNS_PER_TICK,
                MAX_REMOTE_UE_OPS_PER_TICK,
                50.0,
            );
            assert!(
                spawns <= MAX_REMOTE_UE_SPAWNS_PER_TICK,
                "tick {ticks} exceeded spawn budget: {spawns} > {MAX_REMOTE_UE_SPAWNS_PER_TICK}"
            );
            assert!(ops <= MAX_REMOTE_UE_OPS_PER_TICK);
            ticks += 1;
            assert!(ticks < 200, "paced drain failed to converge");
        }

        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let snap = host.snapshot();
        assert_eq!(snap.pending_ue_spawns, 0);
        assert_eq!(snap.ue_spawns_paced_total, 159);
        assert_eq!(host.local_applied.get("Suburb01").unwrap().len(), 159);
        assert!(!host.local_applied.get("Suburb01").unwrap().contains_key(&deleted_guid));
        assert_eq!(ticks, 159usize.div_ceil(MAX_REMOTE_UE_SPAWNS_PER_TICK));
        assert!(
            elapsed_ms < 250.0,
            "160-light paced drain took {elapsed_ms:.2}ms (expected zero-O(N^2) fast path)"
        );
    }

    #[test]
    fn synced_record_dedup_and_pending_actor_read_zone_isolation() {
        let g1 = test_guid(77);
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let a = make_cable(g1, style, Guid::ZERO);
        let mut b = a.clone();
        b.start_translation[0] += 0.25;
        b.end_location[2] -= 0.40;
        assert!(same_synced_decoration_record(&a, &b));

        b.end_location[0] += 5.0;
        assert!(!same_synced_decoration_record(&a, &b));

        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let ep1 = mgr.zone_epoch;
        mgr.pending_local_actor_reads.push(PendingLocalActorRead {
            zone_epoch: ep1,
            location_id: "Suburb01".to_string(),
            actor_weak: FWeakObjectPtr {
                object_index: 42,
                object_serial_number: 7,
            },
            known_guid: None,
            delay_secs: 0.08,
            elapsed_secs: 0.0,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        });
        assert_eq!(mgr.pending_local_actor_reads.len(), 1);
        mgr.set_local_zone("Downtown");
        assert!(mgr.pending_local_actor_reads.is_empty());
    }

    #[test]
    fn pending_local_actor_read_requeues_midair_until_finalized_then_commits() {
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let ep = mgr.zone_epoch;

        let cable_guid = test_guid(88);
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let mut midair_cable = make_cable(cable_guid, style, Guid::ZERO);
        midair_cable.end_location = midair_cable.start_translation; // dist == 0.0 while End 2 is midair
        let final_cable = make_cable(cable_guid, style, Guid::ZERO);

        let weak = FWeakObjectPtr {
            object_index: 101,
            object_serial_number: 9,
        };
        mgr.pending_local_actor_reads.push(PendingLocalActorRead {
            zone_epoch: ep,
            location_id: "Suburb01".to_string(),
            actor_weak: weak,
            known_guid: Some(cable_guid),
            delay_secs: 0.10,
            elapsed_secs: 0.0,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        });

        let mut out = Vec::new();

        // Sub-delay tick does not dequeue yet.
        assert!(mgr.take_ready_local_actor_reads(0.05).is_empty());
        assert_eq!(mgr.pending_local_actor_reads.len(), 1);

        // Poll #1 (t=0.10s): midair cable (dist=0.0) must re-queue with 0.25s retry delay, NOT discard.
        let ready = mgr.take_ready_local_actor_reads(0.05);
        assert_eq!(ready.len(), 1);
        assert_eq!(
            mgr.process_ready_local_actor_read(None, ready[0].clone(), Some(midair_cable.clone()), true, &mut out),
            LocalActorReadOutcome::Requeued
        );
        assert_eq!(mgr.pending_local_actor_reads.len(), 1);
        assert!((mgr.pending_local_actor_reads[0].delay_secs - LOCAL_ACTOR_READ_RETRY_DELAY_SECS).abs() < 1e-5);
        assert_eq!(mgr.snapshot().active_zone_count, 0);
        assert_eq!(mgr.snapshot().commits_applied, 0);

        // Poll #2 (t=0.35s): cable still held in hand -> re-queue.
        mgr.local_held_guid = Some(cable_guid);
        let ready = mgr.take_ready_local_actor_reads(0.25);
        assert_eq!(ready.len(), 1);
        assert_eq!(
            mgr.process_ready_local_actor_read(None, ready[0].clone(), Some(final_cable.clone()), true, &mut out),
            LocalActorReadOutcome::Requeued
        );
        assert_eq!(mgr.pending_local_actor_reads.len(), 1);
        mgr.local_held_guid = None;

        // Poll #3 (t=0.60s): dist > 2.0 but AttachmentFinalized=false -> re-queue.
        let ready = mgr.take_ready_local_actor_reads(0.25);
        assert_eq!(ready.len(), 1);
        assert_eq!(
            mgr.process_ready_local_actor_read(None, ready[0].clone(), Some(final_cable.clone()), false, &mut out),
            LocalActorReadOutcome::Requeued
        );
        assert_eq!(mgr.pending_local_actor_reads.len(), 1);

        // Poll #4 (t=0.85s): End 2 attached (dist > 2.0, AttachmentFinalized=true) -> commits & broadcasts!
        let ready = mgr.take_ready_local_actor_reads(0.25);
        assert_eq!(ready.len(), 1);
        assert_eq!(
            mgr.process_ready_local_actor_read(None, ready[0].clone(), Some(final_cable.clone()), true, &mut out),
            LocalActorReadOutcome::Committed
        );
        assert!(mgr.pending_local_actor_reads.is_empty());
        assert_eq!(mgr.snapshot().active_zone_count, 1);
        assert_eq!(mgr.snapshot().commits_applied, 1);
        assert!(
            out.iter().any(|(_, m)| matches!(m, NetMessage::DecEditCommit { .. })),
            "committed native throw must emit DecEditCommit"
        );

        // Subsequent identical poll dedups cleanly as AlreadySynced.
        let dup_rd = PendingLocalActorRead {
            zone_epoch: ep,
            location_id: "Suburb01".to_string(),
            actor_weak: weak,
            known_guid: Some(cable_guid),
            delay_secs: 0.0,
            elapsed_secs: 0.10,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        };
        assert_eq!(
            mgr.process_ready_local_actor_read(None, dup_rd, Some(final_cable), true, &mut out),
            LocalActorReadOutcome::AlreadySynced
        );
        assert_eq!(mgr.snapshot().commits_applied, 1);

        // Echo-suppressed remote actor drops immediately without re-queueing.
        let remote_guid = test_guid(89);
        mgr.echo_suppression.insert(remote_guid, 2.0);
        let remote_cable = make_cable(remote_guid, style, Guid::ZERO);
        let echo_rd = PendingLocalActorRead {
            zone_epoch: ep,
            location_id: "Suburb01".to_string(),
            actor_weak: FWeakObjectPtr {
                object_index: 102,
                object_serial_number: 3,
            },
            known_guid: Some(remote_guid),
            delay_secs: 0.0,
            elapsed_secs: 0.10,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        };
        assert_eq!(
            mgr.process_ready_local_actor_read(None, echo_rd, Some(remote_cable), false, &mut out),
            LocalActorReadOutcome::Dropped
        );
        assert!(mgr.pending_local_actor_reads.is_empty());
    }

    #[test]
    fn pending_local_actor_read_respects_ten_second_timeout_cap() {
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let ep = mgr.zone_epoch;

        let guid = test_guid(91);
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let mut stuck_cable = make_cable(guid, style, Guid::ZERO);
        stuck_cable.end_location = stuck_cable.start_translation; // never attaches End 2

        mgr.pending_local_actor_reads.push(PendingLocalActorRead {
            zone_epoch: ep,
            location_id: "Suburb01".to_string(),
            actor_weak: FWeakObjectPtr {
                object_index: 205,
                object_serial_number: 11,
            },
            known_guid: Some(guid),
            delay_secs: 0.10,
            elapsed_secs: 0.0,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        });

        let mut out = Vec::new();
        let mut requeues = 0usize;
        let mut drops = 0usize;
        let mut steps = 0usize;
        while !mgr.pending_local_actor_reads.is_empty() && steps < 100 {
            steps += 1;
            let ready = mgr.take_ready_local_actor_reads(0.25);
            for rd in ready {
                match mgr.process_ready_local_actor_read(
                    None,
                    rd,
                    Some(stuck_cable.clone()),
                    false,
                    &mut out,
                ) {
                    LocalActorReadOutcome::Requeued => requeues += 1,
                    LocalActorReadOutcome::Dropped => drops += 1,
                    other => panic!("unexpected outcome for stuck midair cable: {other:?}"),
                }
            }
        }
        assert!(mgr.pending_local_actor_reads.is_empty(), "timed-out read must be evicted");
        assert!(
            (38..=41).contains(&requeues),
            "expected ~39-40 retries over 10s at 0.25s cadence, got {requeues}"
        );
        assert_eq!(drops, 1);
        assert_eq!(mgr.snapshot().active_zone_count, 0);
        assert_eq!(mgr.snapshot().commits_applied, 0);
    }

    #[test]
    fn bug_bs_06_cable_preview_origin_zero_span_unfinalized_and_pawn_drag_rejected() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let valid = make_cable(test_guid(110), style, Guid::ZERO);
        assert!(!is_unready_or_invalid_cable_record(
            &valid,
            Some(true),
            Some([900.0, 900.0, 300.0])
        ));

        // Origin start or end rejected.
        let mut origin_start = valid.clone();
        origin_start.start_translation = [0.0, 0.0, 0.0];
        assert!(is_unready_or_invalid_cable_record(&origin_start, Some(true), None));

        let mut origin_end = valid.clone();
        origin_end.end_location = [0.0, 0.0, 0.0];
        assert!(is_unready_or_invalid_cable_record(&origin_end, Some(true), None));

        // Zero-span (< 1.0 cm) rejected.
        let mut zero_span = valid.clone();
        zero_span.end_location = [
            zero_span.start_translation[0] + 0.4,
            zero_span.start_translation[1],
            zero_span.start_translation[2],
        ];
        assert!(is_unready_or_invalid_cable_record(&zero_span, Some(true), None));

        // Non-finite coord rejected.
        let mut nan_cable = valid.clone();
        nan_cable.end_location[2] = f64::NAN;
        assert!(is_unready_or_invalid_cable_record(&nan_cable, Some(true), None));

        // Explicitly unfinalized cable rejected.
        assert!(is_unready_or_invalid_cable_record(&valid, Some(false), None));

        // Unfinalized / unverified drag preview ending within 65 cm of local pawn rejected.
        let pawn_near_end = [310.0_f32, 200.0, 300.0]; // 10 cm from end_location [300, 200, 300]
        assert!(is_unready_or_invalid_cable_record(&valid, None, Some(pawn_near_end)));
        let mut single_end_preview = valid.clone();
        single_end_preview.particle_positions.clear();
        assert!(is_unready_or_invalid_cable_record(
            &single_end_preview,
            Some(true),
            Some(pawn_near_end)
        ));
        // Finalized multi-point cable near pawn is allowed (e.g. placing on a close porch rail).
        assert!(!is_unready_or_invalid_cable_record(
            &valid,
            Some(true),
            Some(pawn_near_end)
        ));

        // Verify both on_process_event helper and submit_local_upsert reject bad cables.
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let mut out = Vec::new();

        assert!(!mgr.handle_local_upsert_event(
            None,
            "Suburb01",
            origin_start.clone(),
            core::ptr::null_mut(),
            Some(true),
            None,
            true,
        ));
        assert!(!mgr.handle_local_upsert_event(
            None,
            "Suburb01",
            zero_span.clone(),
            core::ptr::null_mut(),
            Some(true),
            None,
            true,
        ));
        assert!(!mgr.handle_local_upsert_event(
            None,
            "Suburb01",
            valid.clone(),
            core::ptr::null_mut(),
            Some(false),
            None,
            true,
        ));
        assert!(!mgr.handle_local_upsert_event(
            None,
            "Suburb01",
            valid.clone(),
            core::ptr::null_mut(),
            None,
            Some(pawn_near_end),
            true,
        ));
        assert!(mgr.submit_local_upsert(None, "Suburb01", origin_end, true, false, &mut out).is_err());
        assert!(mgr.submit_local_upsert(None, "Suburb01", zero_span, true, false, &mut out).is_err());
        assert!(mgr.submit_local_upsert(None, "Suburb01", nan_cable, true, false, &mut out).is_err());
        assert_eq!(mgr.snapshot().active_zone_count, 0);
        assert!(mgr.pending_out_msgs.is_empty());
        assert!(out.is_empty());
    }

    #[test]
    fn bug_bs_06_cancelled_or_unfinalized_deferred_held_cable_dropped_on_release() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let mut out = Vec::new();

        // Case 1: Cancelled placement (actor weak dead / actor_alive == Some(false)) -> dropped.
        let g_dead = test_guid(111);
        mgr.deferred_held
            .insert(g_dead, make_cable(g_dead, style, Guid::ZERO));
        assert!(!mgr.flush_deferred_held_release(
            "Suburb01",
            g_dead,
            Some(false),
            Some(true),
            None,
            &mut out,
        ));
        assert!(!mgr.deferred_held.contains_key(&g_dead));

        // Case 2: Unfinalized on release (actor_finalized == Some(false)) -> dropped.
        let g_unfin = test_guid(112);
        mgr.deferred_held
            .insert(g_unfin, make_cable(g_unfin, style, Guid::ZERO));
        assert!(!mgr.flush_deferred_held_release(
            "Suburb01",
            g_unfin,
            Some(true),
            Some(false),
            None,
            &mut out,
        ));

        // Case 3: Drag preview ending within 65 cm of pawn (unverified finalization) -> dropped.
        let g_drag = test_guid(113);
        mgr.deferred_held
            .insert(g_drag, make_cable(g_drag, style, Guid::ZERO));
        assert!(!mgr.flush_deferred_held_release(
            "Suburb01",
            g_drag,
            Some(true),
            None,
            Some([320.0, 200.0, 300.0]),
            &mut out,
        ));

        assert_eq!(mgr.snapshot().active_zone_count, 0);
        assert!(out.is_empty());

        // Case 4: Valid finalized alive cable commits cleanly on release.
        let g_ok = test_guid(114);
        mgr.deferred_held
            .insert(g_ok, make_cable(g_ok, style, Guid::ZERO));
        assert!(mgr.flush_deferred_held_release(
            "Suburb01",
            g_ok,
            Some(true),
            Some(true),
            Some([900.0, 900.0, 300.0]),
            &mut out,
        ));
        assert_eq!(mgr.snapshot().active_zone_count, 1);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn bug_bs_06_immediate_delete_purges_pending_actor_reads_and_blocks_tombstone_resurrection() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Blue.DS_StringLight_Blue";
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let ep = mgr.zone_epoch;

        let guid = test_guid(115);
        let cable = make_cable(guid, style, Guid::ZERO);
        let weak = FWeakObjectPtr {
            object_index: 512,
            object_serial_number: 19,
        };
        let other_guid = test_guid(116);
        let other_weak = FWeakObjectPtr {
            object_index: 513,
            object_serial_number: 20,
        };

        // Simulate rapid place-then-delete: two pending reads (one matched by actor_weaks,
        // one by known_guid) plus an unrelated survivor read.
        mgr.actor_weaks.insert(guid, weak);
        mgr.pending_local_actor_reads.push(PendingLocalActorRead {
            zone_epoch: ep,
            location_id: "Suburb01".to_string(),
            actor_weak: weak,
            known_guid: None,
            delay_secs: 0.08,
            elapsed_secs: 0.0,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        });
        mgr.pending_local_actor_reads.push(PendingLocalActorRead {
            zone_epoch: ep,
            location_id: "Suburb01".to_string(),
            actor_weak: other_weak,
            known_guid: Some(other_guid),
            delay_secs: 0.08,
            elapsed_secs: 0.0,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        });

        // Immediate local delete must purge matching read, keep unrelated read, and insert 5s tombstone.
        assert!(mgr.handle_local_destroy_event("Suburb01", guid));
        assert_eq!(mgr.pending_local_actor_reads.len(), 1);
        assert_eq!(mgr.pending_local_actor_reads[0].known_guid, Some(other_guid));
        assert!(mgr.is_recently_deleted(guid));

        // Any stale actor read or upsert arriving before 5s TTL expires is dropped/rejected.
        let mut out = Vec::new();
        let stale_rd = PendingLocalActorRead {
            zone_epoch: ep,
            location_id: "Suburb01".to_string(),
            actor_weak: weak,
            known_guid: Some(guid),
            delay_secs: 0.0,
            elapsed_secs: 0.08,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        };
        assert_eq!(
            mgr.process_ready_local_actor_read(None, stale_rd, Some(cable.clone()), true, &mut out),
            LocalActorReadOutcome::Dropped
        );
        assert!(mgr.submit_local_upsert(None, "Suburb01", cable.clone(), true, false, &mut out).is_err());
        assert!(!mgr.handle_local_upsert_event(
            None,
            "Suburb01",
            cable.clone(),
            core::ptr::null_mut(),
            Some(true),
            None,
            true,
        ));
        assert_eq!(mgr.snapshot().active_zone_count, 0);

        // Fresh GUID is unaffected by tombstone.
        let fresh_guid = test_guid(117);
        let fresh_cable = make_cable(fresh_guid, style, Guid::ZERO);
        assert!(mgr
            .submit_local_upsert(None, "Suburb01", fresh_cable, true, false, &mut out)
            .is_ok());
        assert_eq!(mgr.snapshot().active_zone_count, 1);

        // Advance > 5.0s in tick() -> tombstone expires cleanly.
        for _ in 0..25 {
            mgr.tick(None, 0.25, &mut out);
        }
        assert!(!mgr.is_recently_deleted(guid));
    }

    #[test]
    fn bug_bs_07_reversed_cable_order_recovered_and_preserves_interior_bend() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let start = [100.0, 200.0, 300.0];
        let end = [300.0, 200.0, 300.0];
        // Distinct lateral bend (+45 cm in Y) stored in reversed `end -> start` order.
        let reversed_pts = vec![
            end,
            [250.0, 225.0, 285.0],
            [200.0, 245.0, 275.0],
            [150.0, 225.0, 285.0],
            start,
        ];
        assert!(endpoints_within_tolerance(&reversed_pts, start, end, 2.0));

        let mut rec = make_cable(test_guid(120), style, Guid::ZERO);
        rec.start_translation = start;
        rec.end_location = end;
        rec.particle_positions = reversed_pts;

        let curve = ensure_valid_cable_curve(&rec, 5);
        assert_eq!(curve.len(), 5);
        assert_eq!(curve[0], start, "recovered curve must start at start_translation");
        assert_eq!(curve[4], end, "recovered curve must end at end_location");
        assert!(
            (curve[2][1] - 245.0).abs() < 1e-6 && (curve[2][2] - 275.0).abs() < 1e-6,
            "interior lateral bend must be preserved, not flattened to catenary: {:?}",
            curve[2]
        );
        assert!(
            (curve[1][0] - 150.0).abs() < 1e-6 && (curve[3][0] - 250.0).abs() < 1e-6,
            "interior points must be reversed into start->end order: {curve:?}"
        );
    }

    #[test]
    fn bug_bs_07_small_endpoint_delta_smoothly_distributed_with_exact_endpoint_snap() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_CoolWhite.DS_StringLight_CoolWhite";
        let start = [100.0, 200.0, 300.0];
        let end = [300.0, 200.0, 300.0];
        // Start drifted by +4 cm in X, end drifted by -4 cm in Z; midpoint has a +30 cm Y bend.
        let mut rec = make_cable(test_guid(121), style, Guid::ZERO);
        rec.start_translation = start;
        rec.end_location = end;
        rec.particle_positions = vec![
            [104.0, 200.0, 300.0],
            [152.0, 215.0, 285.0],
            [200.0, 230.0, 270.0],
            [250.0, 215.0, 285.0],
            [300.0, 200.0, 296.0],
        ];

        let curve = ensure_valid_cable_curve(&rec, 5);
        assert_eq!(curve[0], start);
        assert_eq!(curve[4], end);
        // At t=0.5: d0 = [-4, 0, 0], d1 = [0, 0, +4] -> midpoint shifts by [-2, 0, +2].
        assert!((curve[2][0] - 198.0).abs() < 1e-6, "mid X={}", curve[2][0]);
        assert!((curve[2][1] - 230.0).abs() < 1e-6, "mid Y={}", curve[2][1]);
        assert!((curve[2][2] - 272.0).abs() < 1e-6, "mid Z={}", curve[2][2]);
        // At t=0.25: d0*0.75 + d1*0.25 = [-3, 0, +1].
        assert!((curve[1][0] - 149.0).abs() < 1e-6, "q1 X={}", curve[1][0]);
        assert!((curve[1][2] - 286.0).abs() < 1e-6, "q1 Z={}", curve[1][2]);
    }

    #[test]
    fn bug_bs_07_max_polyline_point_drift_detects_interior_sag_with_zero_endpoint_error() {
        let target: Vec<[f32; 3]> = vec![
            [100.0, 200.0, 300.0],
            [150.0, 200.0, 285.0],
            [200.0, 200.0, 280.0],
            [250.0, 200.0, 285.0],
            [300.0, 200.0, 300.0],
        ];

        // Exact match -> 0.0 cm drift.
        assert!(max_polyline_point_drift_cm(&target, &target) < 1e-4);

        // Endpoints fixed at 0.0 cm error, but interior midpoint sagged 5.5 cm (> 3.0 cm threshold).
        let mut sagged = target.clone();
        sagged[2][2] -= 5.5;
        let drift = max_polyline_point_drift_cm(&sagged, &target);
        assert!(
            (drift - 5.5).abs() < 1e-3,
            "expected ~5.5 cm interior drift, got {drift}"
        );

        // Different point counts (9 live vs 5 target) resampled cleanly and still catches interior drift.
        let sagged_f64: Vec<[f64; 3]> = sagged
            .iter()
            .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
            .collect();
        let dense_live: Vec<[f32; 3]> = resample_polyline(&sagged_f64, 9)
            .into_iter()
            .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
            .collect();
        let dense_drift = max_polyline_point_drift_cm(&dense_live, &target);
        assert!(
            dense_drift > 5.0,
            "resampled dense polyline must still detect >3 cm interior sag, got {dense_drift}"
        );

        // Verify `cable_needs_drift_settle` triggers on >3cm interior sag even with 0cm endpoint error,
        // and does NOT trigger on tiny <=3cm interior difference.
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let mut rec = make_cable(test_guid(122), style, Guid::ZERO);
        rec.start_translation = [100.0, 200.0, 300.0];
        rec.end_location = [300.0, 200.0, 300.0];
        rec.particle_positions = target
            .iter()
            .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
            .collect();
        assert!(cable_needs_drift_settle(&sagged_f64, &rec));

        let mut tiny_drift = rec.particle_positions.clone();
        tiny_drift[2][2] -= 1.5;
        assert!(!cable_needs_drift_settle(&tiny_drift, &rec));
    }

    #[test]
    fn remote_throw_flight_parabola_phase1_phase2_continuity_and_nan_safety() {
        let hand = [0.0f32, 0.0, 120.0];
        let target: Vec<[f32; 3]> = vec![
            [100.0, 400.0, 320.0],
            [175.0, 415.0, 305.0],
            [250.0, 430.0, 295.0],
            [325.0, 415.0, 305.0],
            [400.0, 400.0, 320.0],
        ];

        // progress == 0.0: every particle starts cleanly at hand_pos (zero roof pop).
        let p0 = compute_throw_flight_particles(hand, &target, 0.0);
        assert_eq!(p0.len(), target.len());
        for pt in &p0 {
            assert!(dist3_f32(*pt, hand) < 1e-4, "expected hand_pos at p=0.0, got {pt:?}");
        }

        // Stage 1 mid-flight (p = 0.26): leading tip rises above the linear chord in a gravity parabola,
        // tail stays anchored at hand_pos, and interior particles sag smoothly below the tip->hand chord.
        let p_mid1 = compute_throw_flight_particles(hand, &target, 0.26);
        let u_mid1 = ease_out_cubic(0.26 / THROW_FLIGHT_PHASE1_SPLIT);
        let linear_tip = lerp_vec3_f32(hand, target[0], u_mid1);
        assert!(
            p_mid1[0][2] > linear_tip[2] + 20.0,
            "stage 1 tip must arc upward above linear chord: tip_z={} linear_z={}",
            p_mid1[0][2],
            linear_tip[2]
        );
        assert!(dist3_f32(p_mid1[4], hand) < 1e-4, "stage 1 tail must stay at hand_pos");
        let chord_mid1 = lerp_vec3_f32(p_mid1[0], hand, 0.5);
        assert!(
            p_mid1[2][2] < chord_mid1[2],
            "stage 1 interior must sag in a catenary below tip->hand chord"
        );

        // Stage 1 -> Stage 2 handoff at progress == 0.52: C0 continuity for every particle.
        let p_split = compute_throw_flight_particles(hand, &target, THROW_FLIGHT_PHASE1_SPLIT);
        let p_before =
            compute_throw_flight_particles(hand, &target, THROW_FLIGHT_PHASE1_SPLIT - 1e-4);
        let p_after =
            compute_throw_flight_particles(hand, &target, THROW_FLIGHT_PHASE1_SPLIT + 1e-4);
        assert!(dist3_f32(p_split[0], target[0]) < 1e-4);
        assert!(dist3_f32(p_split[4], hand) < 1e-4);
        for i in 0..target.len() {
            assert!(
                dist3_f32(p_before[i], p_split[i]) < 1.0,
                "discontinuity entering 0.52 at particle {i}: {:?} vs {:?}",
                p_before[i],
                p_split[i]
            );
            assert!(
                dist3_f32(p_split[i], p_after[i]) < 1.0,
                "discontinuity leaving 0.52 at particle {i}: {:?} vs {:?}",
                p_split[i],
                p_after[i]
            );
        }

        // Stage 2 mid-flight (p = 0.76): pts[0] stays anchored at target[0], trailing end arcs
        // upward from hand -> target[last] above linear chord, and interior stays smoothly ordered.
        let p_mid2 = compute_throw_flight_particles(hand, &target, 0.76);
        let v_mid2 =
            ease_out_cubic((0.76 - THROW_FLIGHT_PHASE1_SPLIT) / (1.0 - THROW_FLIGHT_PHASE1_SPLIT));
        let linear_tail = lerp_vec3_f32(hand, target[4], v_mid2);
        assert_eq!(p_mid2[0], target[0], "stage 2 start must stay anchored at target[0]");
        assert!(
            p_mid2[4][2] > linear_tail[2] + 15.0,
            "stage 2 trailing end must arc upward: tail_z={} linear_z={}",
            p_mid2[4][2],
            linear_tail[2]
        );
        // Verify monotonic horizontal progression (no hook/foldback near the trailing tip).
        assert!(
            dist3_f32(p_mid2[3], p_mid2[4]) < dist3_f32(p_mid2[2], p_mid2[4]),
            "interior particles must smoothly trail without foldback"
        );

        // Stage 2 completion (p = 1.0, >1.0, +inf): exact match to target_pts.
        assert_eq!(compute_throw_flight_particles(hand, &target, 1.0), target);
        assert_eq!(compute_throw_flight_particles(hand, &target, 1.75), target);
        assert_eq!(
            compute_throw_flight_particles(hand, &target, f32::INFINITY),
            target
        );

        // Negative / -inf progress clamps cleanly to 0.0 (hand_pos).
        let p_neg = compute_throw_flight_particles(hand, &target, -0.5);
        let p_neginf = compute_throw_flight_particles(hand, &target, f32::NEG_INFINITY);
        for pt in p_neg.iter().chain(p_neginf.iter()) {
            assert!(is_finite_vec3_f32(*pt) && dist3_f32(*pt, hand) < 1e-4);
        }

        // NaN progress, non-finite hand_pos, and short inputs never panic or emit NaN.
        let p_nan = compute_throw_flight_particles(hand, &target, f32::NAN);
        assert_eq!(p_nan, target);
        assert!(p_nan.iter().all(|pt| is_finite_vec3_f32(*pt)));
        assert_eq!(
            compute_throw_flight_particles([f32::NAN, 0.0, 0.0], &target, 0.3),
            target
        );
        assert_eq!(
            compute_throw_flight_particles(hand, &[[1.0, 2.0, 3.0]], 0.3),
            vec![[1.0, 2.0, 3.0]]
        );
        assert!(compute_throw_flight_particles(hand, &[], 0.3).is_empty());
    }

    #[test]
    fn remote_throw_flight_wall_clock_frame_rate_independence_15_to_240_hz() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let hand = [20.0f32, 40.0, 110.0];
        let guid = test_guid(140);
        let cable = make_cable(guid, style, Guid::ZERO);
        let target_pts: Vec<[f32; 3]> = ensure_valid_cable_curve(&cable, cable.particle_positions.len())
            .into_iter()
            .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
            .collect();

        let expected_t1 =
            vanilla_throw_flight_duration_secs(hand, target_pts[0], false) as f64;
        let expected_t2 =
            vanilla_throw_flight_duration_secs(hand, *target_pts.last().unwrap(), true) as f64;
        let expected_total = expected_t1
            + expected_t2
            + POST_LANDING_SWING_MAX_SECS as f64
            + CONVERGE_BLEND_DURATION_SECS as f64;

        // Compare wall-clock duration, stage progression, zero NaN/overshoot, exact convergence,
        // and matched ballistic positions at shared wall-clock timestamps across 15, 30, 60, 144, and 240 Hz.
        let mut mid_samples_150ms: Vec<(u32, [f32; 3])> = Vec::new();
        let mut mid_samples_200ms: Vec<(u32, [f32; 3])> = Vec::new();

        for &hz in &[15u32, 30, 60, 144, 240] {
            let dt = 1.0f32 / (hz as f32);
            let mut host = DecorationSyncManager::default();
            host.set_session(true, true, HOST_PEER_ID);
            host.set_local_zone("Suburb01");
            let mut out = Vec::new();
            let req = NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid,
                op: DecEditOp::Upsert {
                    record: cable.clone(),
                    is_throw: true,
                },
            };
            assert!(host.on_net_message_with_hand_origin(
                None,
                1,
                &req,
                Some((1, hand)),
                &mut out,
            ));
            assert_eq!(host.active_throw_flights_len(), 1);
            assert_eq!(
                host.active_throw_flight_stage(guid),
                Some(ThrowFlightStage::Throw1Flight)
            );
            assert_eq!(host.throw_flights_started(), 1);

            // Adversarial zero / NaN / negative dt ticks must NEVER corrupt elapsed or produce NaN.
            host.tick(None, 0.0, &mut out);
            host.tick(None, f32::NAN, &mut out);
            host.tick(None, -0.5, &mut out);
            assert_eq!(host.active_throw_flights_len(), 1);
            assert!((host.active_throw_flights[&guid].elapsed_secs - 0.0).abs() < 1e-9);

            let mut frames = 0usize;
            let mut total_secs = 0.0f64;
            let mut saw_throw2 = false;
            let mut saw_swing = false;
            let mut saw_blend = false;
            while host.active_throw_flights_len() > 0 {
                host.tick(None, dt, &mut out);
                frames += 1;
                total_secs += dt as f64;
                if let Some(fl) = host.active_throw_flights.get(&guid) {
                    assert!(fl.elapsed_secs.is_finite() && fl.stage_elapsed_secs.is_finite());
                    match fl.stage {
                        ThrowFlightStage::Throw1Flight => {
                            let p = eval_vanilla_ballistic_arc(
                                fl.throw1_start_pos,
                                fl.target_pts[0],
                                fl.stage_duration_secs,
                                fl.stage_elapsed_secs as f32,
                            );
                            assert!(is_finite_vec3_f32(p));
                            if (total_secs - 0.20).abs() < 1e-4 {
                                mid_samples_200ms.push((hz, p));
                            }
                            if (total_secs - 0.15).abs() < 1e-4 {
                                mid_samples_150ms.push((hz, p));
                            }
                        }
                        ThrowFlightStage::Throw2Flight => {
                            saw_throw2 = true;
                            let p = eval_vanilla_ballistic_arc(
                                fl.throw2_start_pos,
                                *fl.target_pts.last().unwrap(),
                                fl.stage_duration_secs,
                                fl.stage_elapsed_secs as f32,
                            );
                            assert!(is_finite_vec3_f32(p));
                        }
                        ThrowFlightStage::PostLandingSwing => {
                            saw_swing = true;
                        }
                        ThrowFlightStage::ConvergeBlend => {
                            saw_blend = true;
                            let alpha = (fl.stage_elapsed_secs
                                / CONVERGE_BLEND_DURATION_SECS as f64)
                                .clamp(0.0, 1.0) as f32;
                            let pts = blend_cable_particles(
                                &fl.blend_start_pts,
                                &fl.target_pts,
                                alpha,
                            );
                            assert!(pts.iter().all(|p| is_finite_vec3_f32(*p)));
                        }
                    }
                }
                assert!(
                    frames <= 700,
                    "{hz}Hz flight failed to finish within 700 frames"
                );
            }
            assert!(saw_throw2 && saw_swing && saw_blend, "{hz}Hz must traverse all stages");

            // Must finish within 2 frames of exact wall-clock stage sum across all 5 refresh rates.
            assert!(
                total_secs >= expected_total - 0.05
                    && total_secs <= expected_total + (dt as f64) * 2.0 + 0.05,
                "{hz}Hz finished at {total_secs:.5}s (expected ~{expected_total:.5}s)"
            );
            let snap = host.snapshot();
            assert_eq!(snap.active_throw_flights, 0);
            assert_eq!(snap.throw_flights_started, 1);
            assert_eq!(snap.throw_flights_completed, 1);
            assert_eq!(
                blend_cable_particles(&target_pts, &target_pts, 1.0),
                target_pts
            );

            // Fast empty early-out check at 240Hz: 1000 idle ticks must stay ultra-lightweight.
            if hz == 240 {
                let t0 = Instant::now();
                for _ in 0..1000 {
                    host.tick(None, dt, &mut out);
                }
                assert!(
                    t0.elapsed().as_secs_f64() * 1000.0 < 50.0,
                    "1000 idle 240Hz ticks exceeded lightweight budget"
                );
            }
        }

        // Exact frame-rate independence at shared timestamps t=0.20s (15/30/60/240Hz) and t=0.15s (60/240Hz).
        assert_eq!(mid_samples_200ms.len(), 4, "15/30/60/240Hz must all hit t=0.20s");
        assert!(mid_samples_150ms.len() >= 2, "60/240Hz must hit t=0.15s");
        for samples in [&mid_samples_200ms, &mid_samples_150ms] {
            let base = samples[0].1;
            for (hz, pt) in &samples[1..] {
                assert!(
                    dist3_f32(base, *pt) < 1e-2,
                    "frame-rate drift detected at {hz}Hz: {base:?} vs {pt:?}"
                );
            }
        }
    }

    #[test]
    fn remote_throw_flight_gating_distance_bulk_snapshot_cap_and_purges() {
        use crate::sync::proxies::{yaw_deg_to_i16, ProxySyncManager};
        use lutt_protocol::hash_location_id;
        use lutt_protocol::messages::{pose_flags, PlayerPose};

        // 1. Verify ProxySyncManager::peer_throw_hand_origin visibility, yaw, and hidden/zone guards.
        let mut proxies = ProxySyncManager::default();
        proxies.set_session(true, HOST_PEER_ID, true, None);
        proxies.set_local_zone_state("Suburb01", true, false, false, None);
        let mut p_out = Vec::new();
        proxies.on_peer_connected(1, &mut p_out);
        proxies.set_peer_zone(1, "Suburb01", true, None);
        let pose_ok = NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: hash_location_id("Suburb01"),
            pos: [100.0, 200.0, 50.0],
            yaw_i16: yaw_deg_to_i16(90.0),
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        });
        assert!(proxies.on_net_message(None, 1, &pose_ok));
        let mut outfits = crate::sync::outfits::OutfitSyncManager::default();
        proxies.tick(None, 0.05, &mut outfits, &mut p_out);

        let hand = proxies
            .peer_throw_hand_origin(1, "Suburb01")
            .expect("visible same-zone peer must expose hand origin");
        assert!((hand[0] - 100.0).abs() < 0.5, "yaw=90 x={}", hand[0]);
        assert!((hand[1] - 228.0).abs() < 0.5, "yaw=90 y={}", hand[1]);
        assert!((hand[2] - 40.0).abs() < 0.5, "z-10={}", hand[2]);
        assert!(proxies.peer_throw_hand_origin(HOST_PEER_ID, "Suburb01").is_none());
        assert!(proxies.peer_throw_hand_origin(1, "Midtown").is_none());

        // Cutscene-hidden or scene-hidden peer must return None.
        proxies.set_local_zone_state("Suburb01", true, true, false, None);
        assert!(proxies.peer_throw_hand_origin(1, "Suburb01").is_none());
        proxies.set_local_zone_state("Suburb01", true, false, false, None);
        let pose_hidden = NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: hash_location_id("Suburb01"),
            pos: [100.0, 200.0, 50.0],
            yaw_i16: yaw_deg_to_i16(90.0),
            vel: [0; 3],
            flags: pose_flags::IS_HIDDEN_IN_SCENE,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        });
        assert!(proxies.on_net_message(None, 1, &pose_hidden));
        proxies.tick(None, 0.12, &mut outfits, &mut p_out);
        assert!(proxies.peer_throw_hand_origin(1, "Suburb01").is_none());

        // 2. Live remote cable Upsert within 3500cm starts flight & defers pending_swing_settles;
        //    >3500cm skips; remote prop skips; local cable skips; style swap on existing skips.
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Blue.DS_StringLight_Blue";
        let style2 = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Red.DS_StringLight_Red";
        let mut host = DecorationSyncManager::default();
        let mut guest2 = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");
        guest2.set_session(true, false, 2);
        guest2.set_local_zone("Suburb01");
        let mut h_out = Vec::new();
        let mut g2_out = Vec::new();

        // Near remote cable from Guest 1 -> starts flight on Host AND Guest 2 (via DecEditCommit).
        let g_near = test_guid(150);
        let near_cable = make_cable(g_near, style, Guid::ZERO);
        let req_near = NetMessage::DecEditReq {
            location_id: "Suburb01".to_string(),
            guid: g_near,
            op: DecEditOp::Upsert {
                record: near_cable.clone(),
                is_throw: true,
            },
        };
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &req_near,
            Some((1, hand)),
            &mut h_out,
        ));
        assert_eq!(host.active_throw_flights_len(), 1);
        assert_eq!(host.pending_swing_settles_len(), 1);

        // Relay commit to Guest 2 -> also starts flight on Guest 2 (author_peer == 1 != 2).
        for (_, msg) in h_out.drain(..) {
            assert!(guest2.on_net_message_with_hand_origin(
                None,
                HOST_PEER_ID,
                &msg,
                Some((1, hand)),
                &mut g2_out,
            ));
        }
        assert_eq!(guest2.active_throw_flights_len(), 1);

        // Pending swing settle MUST stay deferred (delay_secs untouched) while flight is active!
        let settle_before = host.pending_swing_settles[0].delay_secs;
        host.tick(None, 0.20, &mut h_out);
        assert_eq!(host.active_throw_flights_len(), 1);
        assert!(
            (host.pending_swing_settles[0].delay_secs - settle_before).abs() < 1e-6,
            "pending_swing_settle must stay deferred mid-flight"
        );

        // Mid-flight RefineCurve updates target_pts smoothly without aborting the active flight.
        let mut refined_pts = near_cable.particle_positions.clone();
        refined_pts[1][2] -= 12.0;
        let refine_req = NetMessage::DecEditReq {
            location_id: "Suburb01".to_string(),
            guid: g_near,
            op: DecEditOp::RefineCurve {
                particle_positions: refined_pts.clone(),
            },
        };
        assert!(host.on_net_message(None, 1, &refine_req, &mut h_out));
        assert_eq!(host.active_throw_flights_len(), 1);
        assert!((host.active_throw_flights[&g_near].target_pts[1][2] - 248.0).abs() < 1e-3);
        h_out.clear();

        // Advance through full Throw1 -> Throw2 -> PostLandingSwing -> ConvergeBlend (~2.3s),
        // then verify pending_swing_settles resumes ticking.
        for _ in 0..12 {
            host.tick(None, 0.20, &mut h_out);
        }
        host.tick(None, 0.10, &mut h_out);
        assert_eq!(host.active_throw_flights_len(), 0);
        assert!(host.pending_swing_settles[0].delay_secs < settle_before);

        // Style swap (`is_throw: false`) on existing cable must NOT re-launch a throw flight.
        let mut swapped = near_cable.clone();
        swapped.style_path = style2.to_string();
        let req_swap = NetMessage::DecEditReq {
            location_id: "Suburb01".to_string(),
            guid: g_near,
            op: DecEditOp::Upsert {
                record: swapped,
                is_throw: false,
            },
        };
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &req_swap,
            Some((1, hand)),
            &mut h_out,
        ));
        assert_eq!(host.active_throw_flights_len(), 0);

        // Too-far remote cable (>3500cm) must NOT start flight.
        let g_far = test_guid(151);
        let far_hand = [hand[0] + 4000.0, hand[1], hand[2]];
        let req_far = NetMessage::DecEditReq {
            location_id: "Suburb01".to_string(),
            guid: g_far,
            op: DecEditOp::Upsert {
                record: make_cable(g_far, style, Guid::ZERO),
                is_throw: true,
            },
        };
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &req_far,
            Some((1, far_hand)),
            &mut h_out,
        ));
        assert_eq!(host.active_throw_flights_len(), 0);

        // Remote prop must NOT start flight.
        let g_prop = test_guid(152);
        let req_prop = NetMessage::DecEditReq {
            location_id: "Suburb01".to_string(),
            guid: g_prop,
            op: DecEditOp::Upsert {
                record: make_prop(
                    g_prop,
                    "/Game/Blueprints/Decorations/Props/Wreath01/DS_Prop_Wreath01.DS_Prop_Wreath01",
                    [150.0, 200.0, 250.0],
                    None,
                ),
                is_throw: true,
            },
        };
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &req_prop,
            Some((1, hand)),
            &mut h_out,
        ));
        assert_eq!(host.active_throw_flights_len(), 0);

        // Local player's own cable (via rpc_place_decoration or self-authored DecEditCommit) NEVER starts flight.
        let g_local = test_guid(153);
        host.rpc_place_decoration(None, make_cable(g_local, style, Guid::ZERO), true, &mut h_out)
            .unwrap();
        assert_eq!(host.active_throw_flights_len(), 0);
        let self_commit = NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 99,
            author_peer: 2,
            guid: test_guid(154),
            op: DecEditOp::Upsert {
                record: make_cable(test_guid(154), style, Guid::ZERO),
                is_throw: true,
            },
        };
        guest2.set_local_zone("Midtown");
        guest2.set_local_zone("Suburb01");
        assert!(guest2.on_net_message_with_hand_origin(
            None,
            HOST_PEER_ID,
            &self_commit,
            Some((2, hand)),
            &mut g2_out,
        ));
        assert_eq!(guest2.active_throw_flights_len(), 0);

        // 3. Bulk ZoneSnapshot MUST NEVER enqueue active_throw_flights.
        let mut late_guest = DecorationSyncManager::default();
        late_guest.set_session(true, false, 3);
        late_guest.set_local_zone("Suburb01");
        h_out.clear();
        host.send_zone_snapshot_to_peer(None, 3, "Suburb01", &mut h_out);
        let mut lg_out = Vec::new();
        for (_, msg) in h_out.drain(..) {
            assert!(late_guest.on_net_message_with_hand_origin(
                None,
                HOST_PEER_ID,
                &msg,
                Some((HOST_PEER_ID, hand)),
                &mut lg_out,
            ));
        }
        assert!(late_guest.snapshot().active_zone_count >= 3);
        assert_eq!(late_guest.active_throw_flights_len(), 0);
        assert_eq!(late_guest.throw_flights_started(), 0);

        // `seed_zone_from_disk` / `seed_zone_from_dir` MUST NEVER enqueue active_throw_flights.
        let mut disk_host = DecorationSyncManager::default();
        disk_host.set_session(true, true, HOST_PEER_ID);
        disk_host.set_local_zone("TutHome");
        let _ = disk_host.seed_zone_from_disk("TutHome");
        assert_eq!(disk_host.active_throw_flights_len(), 0);
        assert_eq!(disk_host.throw_flights_started(), 0);
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
            let sav_dir = PathBuf::from(local_app)
                .join("LightUpTheTown")
                .join("Saved")
                .join("SaveGames");
            if sav_dir.join("Tutorial_Home_0.sav").exists() {
                let mut disk_host2 = DecorationSyncManager::default();
                disk_host2.set_session(true, true, HOST_PEER_ID);
                let seeded = disk_host2.seed_zone_from_dir("TutHome", &sav_dir);
                assert!(seeded >= 1);
                assert_eq!(disk_host2.active_throw_flights_len(), 0);
                assert_eq!(disk_host2.throw_flights_started(), 0);
            }
        }

        // 4. Concurrency cap (`MAX_LIVE_REMOTE_CABLES == 12`), Delete purge, zone change & session end purge.
        let mut burst = DecorationSyncManager::default();
        burst.set_session(true, true, HOST_PEER_ID);
        burst.set_local_zone("Suburb01");
        let mut b_out = Vec::new();
        for i in 0..32u8 {
            let g_i = test_guid(170 + i);
            let req = NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g_i,
                op: DecEditOp::Upsert {
                    record: make_cable(g_i, style, Guid::ZERO),
                    is_throw: true,
                },
            };
            assert!(burst.on_net_message_with_hand_origin(
                None,
                1,
                &req,
                Some((1, hand)),
                &mut b_out,
            ));
            // Stagger elapsed slightly so eviction order is deterministic.
            burst.tick(None, 0.002, &mut b_out);
        }
        assert_eq!(burst.active_throw_flights_len(), MAX_LIVE_REMOTE_CABLES);
        assert_eq!(burst.snapshot().throw_flights_started, 32);
        assert_eq!(
            burst.snapshot().throw_flights_completed,
            (32 - MAX_LIVE_REMOTE_CABLES) as u64
        );

        // Delete purges matching GUID immediately while preserving remaining flights.
        let survivor_guid = *burst.active_throw_flights.keys().next().unwrap();
        let del_req = NetMessage::DecEditReq {
            location_id: "Suburb01".to_string(),
            guid: survivor_guid,
            op: DecEditOp::Delete {
                cascade_children: false,
            },
        };
        assert!(burst.on_net_message(None, 1, &del_req, &mut b_out));
        assert!(!burst.active_throw_flights.contains_key(&survivor_guid));
        assert_eq!(burst.active_throw_flights_len(), MAX_ACTIVE_THROW_FLIGHTS - 1);

        // set_local_zone clears all active flights.
        burst.set_local_zone("Midtown");
        assert_eq!(burst.active_throw_flights_len(), 0);

        // Re-start one flight and verify set_session(false) clears it completely.
        let g_end = test_guid(220);
        let req_end = NetMessage::DecEditReq {
            location_id: "Midtown".to_string(),
            guid: g_end,
            op: DecEditOp::Upsert {
                record: make_cable(g_end, style, Guid::ZERO),
                is_throw: true,
            },
        };
        assert!(burst.on_net_message_with_hand_origin(
            None,
            1,
            &req_end,
            Some((1, hand)),
            &mut b_out,
        ));
        assert_eq!(burst.active_throw_flights_len(), 1);
        burst.set_session(false, false, HOST_PEER_ID);
        assert_eq!(burst.active_throw_flights_len(), 0);
    }

    #[test]
    fn bug_wave6_01_guest_ignores_self_author_echo_ue_replay() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon";
        let mut host = DecorationSyncManager::default();
        let mut guest = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");
        guest.set_session(true, false, 1);
        guest.set_local_zone("Suburb01");

        let guid = test_guid(230);
        let cable = make_cable(guid, style, Guid::ZERO);
        let dummy_g = EngineGlobals::default();
        let mut g_out = Vec::new();
        let mut h_out = Vec::new();

        // Native local Guest throw (`replay_local_ue = false`) -> DecEditReq -> Host -> DecEditCommit echo.
        assert!(guest.handle_local_upsert_event(
            None,
            "Suburb01",
            cable.clone(),
            core::ptr::null_mut(),
            Some(true),
            None,
            true,
        ));
        guest.tick(None, 0.01, &mut g_out);
        assert_eq!(g_out.len(), 1);
        for (_, msg) in g_out.drain(..) {
            assert!(host.on_net_message(None, 1, &msg, &mut h_out));
        }
        assert_eq!(h_out.len(), 1);

        // Pass `Some(&dummy_g)` to verify the live paced-UE path queues ZERO local UE ops and
        // ZERO echo-suppression on self-authored commits (never dereferences `g`!).
        for (_, msg) in h_out.drain(..) {
            assert!(guest.on_net_message(Some(&dummy_g), HOST_PEER_ID, &msg, &mut g_out));
        }
        assert_eq!(guest.snapshot().active_zone_count, 1);
        assert_eq!(guest.local_applied_total(), 1);
        assert_eq!(
            guest.pending_ue_ops_len(),
            0,
            "Guest must queue 0 local UE replay ops on self-authored Upsert echo"
        );
        assert_eq!(
            guest.echo_suppression_len(),
            0,
            "Guest must not suppress its own actor on self-authored Upsert echo"
        );
        assert_eq!(guest.snapshot().neon_fixes_applied, 0);

        // Echoed `RefineCurve` for Guest's own cable updates only the zone graph and `local_applied`,
        // queuing ZERO local UE `SetCableParticleLocations` ops.
        let refined_pts = vec![
            [100.0, 200.0, 300.0],
            [200.0, 200.0, 245.0],
            [300.0, 200.0, 300.0],
        ];
        let refine_commit = NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 2,
            author_peer: 1,
            guid,
            op: DecEditOp::RefineCurve {
                particle_positions: refined_pts.clone(),
            },
        };
        assert!(guest.on_net_message(Some(&dummy_g), HOST_PEER_ID, &refine_commit, &mut g_out));
        assert_eq!(
            guest.pending_ue_ops_len(),
            0,
            "Guest must queue 0 local UE ops on self-authored RefineCurve echo"
        );
        assert_eq!(
            guest.zone_dag("Suburb01").unwrap().get(&guid).unwrap().particle_positions,
            refined_pts
        );
        assert_eq!(
            guest.local_applied["Suburb01"][&guid].particle_positions,
            refined_pts
        );

        // Contrast: Host-authored commit for another cable MUST still queue a paced UE op on Guest.
        let host_guid = test_guid(231);
        let host_commit = NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 3,
            author_peer: HOST_PEER_ID,
            guid: host_guid,
            op: DecEditOp::Upsert {
                record: make_cable(host_guid, style, Guid::ZERO),
                is_throw: true,
            },
        };
        assert!(guest.on_net_message(Some(&dummy_g), HOST_PEER_ID, &host_commit, &mut g_out));
        assert_eq!(
            guest.pending_ue_ops_len(),
            1,
            "Foreign peer commit must still queue paced UE replay on Guest"
        );
    }

    #[test]
    fn bug_wave6_01_live_particle_count_alignment_and_fallback_preserve_exact_count() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let start = [-30036.68, -451.22, 5271.69];
        let end = [-30220.0, -455.0, 5268.0];
        let pts_21 = synthesize_catenary_fallback(start, end, 220.0, 21);

        // Resampling helper always hits exact live count (downsampling 21->6, 21->11, upsampling 6->11).
        let aligned_6 = align_cable_particles_to_live_count(&pts_21, 6).expect("21->6");
        assert_eq!(aligned_6.len(), 6);
        assert_eq!(aligned_6[0], start);
        assert_eq!(*aligned_6.last().unwrap(), end);

        let aligned_11 = align_cable_particles_to_live_count(&pts_21, 11).expect("21->11");
        assert_eq!(aligned_11.len(), 11);
        assert_eq!(aligned_11[0], start);
        assert_eq!(*aligned_11.last().unwrap(), end);

        let same_11 = align_cable_particles_to_live_count(&aligned_11, 11).expect("11->11");
        assert_eq!(same_11, aligned_11);

        // Rejects degenerate / invalid live counts and non-finite inputs.
        assert!(align_cable_particles_to_live_count(&pts_21, 0).is_none());
        assert!(align_cable_particles_to_live_count(&pts_21, 1).is_none());
        assert!(align_cable_particles_to_live_count(&pts_21, 513).is_none());
        assert!(align_cable_particles_to_live_count(&[start], 6).is_none());
        assert!(align_cable_particles_to_live_count(&[[f64::NAN, 0.0, 0.0], end], 6).is_none());

        // Regression for L445 fallback bug: even when `rec.particle_positions` has 21 stale points
        // (>15cm away from `rec.end_location`, triggering catenary fallback) and `target_points == 6`
        // (< 8!), `ensure_valid_cable_curve` MUST return exact `target_points` (6), NEVER 21 or 8!
        let mut stale_rec = make_cable(test_guid(232), style, Guid::ZERO);
        stale_rec.start_translation = start;
        stale_rec.end_location = [-30072.35, 930.05, 4824.72]; // stale snow pos -> forces fallback
        stale_rec.particle_positions = pts_21;
        let fallback_6 = ensure_valid_cable_curve(&stale_rec, 6);
        assert_eq!(
            fallback_6.len(),
            6,
            "fallback must strictly preserve live target_points=6 instead of resizing to 21 or 8"
        );
        let fallback_11 = ensure_valid_cable_curve(&stale_rec, 11);
        assert_eq!(
            fallback_11.len(),
            11,
            "fallback must strictly preserve live target_points=11 instead of resizing to 21"
        );
    }

    #[test]
    fn bug_wave6_02_refine_endpoint_shift_upgrades_to_upsert_without_second_flight() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let mut host = DecorationSyncManager::default();
        let mut guest = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");
        guest.set_session(true, false, 1);
        guest.set_local_zone("Suburb01");

        let guid = test_guid(233);
        let roof_start = [-30036.68, -451.22, 5271.69];
        let stale_snow_end = [-30072.35, 930.05, 4824.72];
        let landed_wall_end = [-30220.0, -455.0, 5268.0];
        let hand_origin = [-30231.0_f32, 899.0, 4836.0];

        // 1. Initial early commit with stale snow EndLocation -> Host starts 1 throw flight.
        let mut early_rec = make_cable(guid, style, Guid::ZERO);
        early_rec.start_translation = roof_start;
        early_rec.end_location = stale_snow_end;
        early_rec.length = 1450.0;
        early_rec.particle_positions = synthesize_catenary_fallback(roof_start, stale_snow_end, 1450.0, 11);

        let mut g_out = Vec::new();
        let mut h_out = Vec::new();
        guest
            .submit_local_upsert(None, "Suburb01", early_rec, true, false, &mut g_out)
            .unwrap();
        for (_, msg) in g_out.drain(..) {
            assert!(host.on_net_message_with_hand_origin(
                None,
                1,
                &msg,
                Some((1, hand_origin)),
                &mut h_out,
            ));
        }
        assert_eq!(host.throw_flights_started(), 1);
        for (_, msg) in h_out.drain(..) {
            assert!(guest.on_net_message(None, HOST_PEER_ID, &msg, &mut g_out));
        }
        // Finish Host's initial throw flight (Throw1 + Throw2 + PostLandingSwing + ConvergeBlend).
        for _ in 0..18 {
            host.tick(None, 0.15, &mut h_out);
        }
        assert_eq!(host.active_throw_flights_len(), 0);

        // 2. Post-impact refine pass reads landed GetSaveInfo (EndLocation moved >5cm to garage wall)
        //    + real landed particles -> Guest MUST emit an endpoint-updating `Upsert { is_throw: false }`!
        let mut landed_rec = make_cable(guid, style, Guid::ZERO);
        landed_rec.start_translation = roof_start;
        landed_rec.end_location = landed_wall_end;
        landed_rec.length = 210.0;
        let mut landed_pts = synthesize_catenary_fallback(roof_start, landed_wall_end, 210.0, 11);
        landed_pts[5][2] -= 18.0; // real settled sag

        guest.process_ready_curve_refine(
            "Suburb01",
            guid,
            Some(landed_rec.clone()),
            Some(landed_pts.clone()),
            &mut g_out,
        );
        assert_eq!(g_out.len(), 1);
        assert!(
            matches!(
                &g_out[0].1,
                NetMessage::DecEditReq {
                    op: DecEditOp::Upsert { is_throw: false, record },
                    ..
                } if dist3(record.end_location, landed_wall_end) < 1e-6
            ),
            "endpoint shift > 5cm must upgrade refine to full Upsert(is_throw=false), got {:?}",
            g_out[0].1
        );

        // 3. Host applies the endpoint-updating Upsert -> updates zone graph & local_applied cleanly,
        //    does NOT trigger a second throw flight, and `ensure_valid_cable_curve` preserves
        //    the landed garage-wall sag (never falling back to a snow-pole)!
        for (_, msg) in g_out.drain(..) {
            assert!(host.on_net_message_with_hand_origin(
                None,
                1,
                &msg,
                Some((1, hand_origin)),
                &mut h_out,
            ));
        }
        assert_eq!(
            host.throw_flights_started(),
            1,
            "endpoint-updating Upsert on existing cable must NEVER launch a second throw flight"
        );
        assert_eq!(host.active_throw_flights_len(), 0);
        let host_rec = host.zone_dag("Suburb01").unwrap().get(&guid).unwrap();
        assert!(dist3(host_rec.end_location, landed_wall_end) < 1e-6);
        let host_curve = ensure_valid_cable_curve(host_rec, 11);
        assert_eq!(host_curve.len(), 11);
        assert!(dist3(*host_curve.last().unwrap(), landed_wall_end) < 1e-6);
        assert!(
            (host_curve[5][2] - landed_pts[5][2]).abs() < 1e-3,
            "landed wall curve sag must be preserved on Host, not flattened to catenary fallback"
        );

        // 4. Subsequent refine with <=5cm endpoint delta emits lightweight `RefineCurve` (not Upsert).
        let mut minor_pts = landed_pts.clone();
        minor_pts[5][2] -= 2.0;
        guest.process_ready_curve_refine(
            "Suburb01",
            guid,
            Some(landed_rec),
            Some(minor_pts),
            &mut g_out,
        );
        assert_eq!(g_out.len(), 1);
        assert!(matches!(
            &g_out[0].1,
            NetMessage::DecEditReq {
                op: DecEditOp::RefineCurve { .. },
                ..
            }
        ));
    }

    #[test]
    fn bug_wave6_02_unsettled_local_throw_waits_for_endpoint_stability_before_commit() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, false, 1);
        mgr.set_local_zone("Suburb01");
        let ep = mgr.zone_epoch;

        let guid = test_guid(234);
        let roof_start = [-30036.68, -451.22, 5271.69];
        let snow_preview_end = [-30072.35, 930.05, 4824.72];
        let wall_landed_end = [-30220.0, -455.0, 5268.0];

        let mut stale_rec = make_cable(guid, style, Guid::ZERO);
        stale_rec.start_translation = roof_start;
        stale_rec.end_location = snow_preview_end;
        stale_rec.length = 1450.0;

        let mut landed_rec = make_cable(guid, style, Guid::ZERO);
        landed_rec.start_translation = roof_start;
        landed_rec.end_location = wall_landed_end;
        landed_rec.length = 210.0;

        let midflight_live_pts =
            synthesize_catenary_fallback(roof_start, [-30150.0, 120.0, 5100.0], 600.0, 11);
        let landed_live_pts = synthesize_catenary_fallback(roof_start, wall_landed_end, 210.0, 11);

        let weak = FWeakObjectPtr {
            object_index: 777,
            object_serial_number: 42,
        };
        mgr.pending_local_actor_reads.push(PendingLocalActorRead {
            zone_epoch: ep,
            location_id: "Suburb01".to_string(),
            actor_weak: weak,
            known_guid: Some(guid),
            delay_secs: 0.15,
            elapsed_secs: 0.0,
            prev_cable_endpoints: None,
            held_preview_end: Some(snow_preview_end),
            require_cable_stability: true,
        });

        let mut out = Vec::new();

        // Poll #1 (t=0.15s): GetSaveInfo still has stale `t_lmb1` snow EndLocation while live
        // particles are mid-flight -> MUST re-queue, NOT commit stale snow pole!
        let ready = mgr.take_ready_local_actor_reads(0.15);
        assert_eq!(ready.len(), 1);
        assert_eq!(
            mgr.process_ready_local_actor_read_with_live_particles(
                None,
                ready[0].clone(),
                Some(stale_rec),
                true,
                Some(&midflight_live_pts),
                &mut out,
            ),
            LocalActorReadOutcome::Requeued
        );
        assert!(out.is_empty());

        // Poll #2 (t=0.40s): End #2 just landed on garage wall (`EndLocation` jumped >5cm from
        // Sample 1) -> saves new endpoints and waits one 0.25s sample to confirm stability.
        let ready = mgr.take_ready_local_actor_reads(0.25);
        assert_eq!(ready.len(), 1);
        assert_eq!(
            mgr.process_ready_local_actor_read_with_live_particles(
                None,
                ready[0].clone(),
                Some(landed_rec.clone()),
                true,
                Some(&landed_live_pts),
                &mut out,
            ),
            LocalActorReadOutcome::Requeued
        );
        assert!(out.is_empty());

        // Poll #3 (t=0.65s): Endpoints stabilized at garage wall AND live particles match -> COMMITS!
        let ready = mgr.take_ready_local_actor_reads(0.25);
        assert_eq!(ready.len(), 1);
        assert_eq!(
            mgr.process_ready_local_actor_read_with_live_particles(
                None,
                ready[0].clone(),
                Some(landed_rec),
                true,
                Some(&landed_live_pts),
                &mut out,
            ),
            LocalActorReadOutcome::Committed
        );
        assert_eq!(out.len(), 1);
        match &out[0].1 {
            NetMessage::DecEditReq {
                op: DecEditOp::Upsert { record, is_throw },
                ..
            } => {
                assert!(*is_throw);
                assert!(dist3(record.end_location, wall_landed_end) < 1e-6);
                assert_eq!(record.particle_positions.len(), 11);
                assert!(dist3(*record.particle_positions.last().unwrap(), wall_landed_end) < 1e-6);
            }
            other => panic!("expected landed DecEditReq Upsert, got {other:?}"),
        }

        // Also verify `is_unready_or_invalid_cable_record` rejects a cable whose last live particle
        // is still in the player's hand (<= 65 cm from pawn) even if `end_location` differs.
        let mut trailing_hand = make_cable(test_guid(235), style, Guid::ZERO);
        trailing_hand.end_location = wall_landed_end;
        trailing_hand.particle_positions = vec![roof_start, [-30230.0, 900.0, 4835.0]];
        assert!(is_unready_or_invalid_cable_record(
            &trailing_hand,
            None,
            Some([-30231.0, 899.0, 4836.0]),
        ));
    }

    #[test]
    fn held_tether_catenary_endpoints_sag_and_nan_safety() {
        let anchor = [100.0_f32, 200.0, 420.0];
        let hand = [600.0_f32, 200.0, 320.0];
        let pts = compute_held_tether_catenary(anchor, hand, 17);
        assert_eq!(pts.len(), 17);
        assert_eq!(pts[0], anchor);
        assert_eq!(pts[16], hand);
        let mid_lin_z = 0.5 * (anchor[2] + hand[2]);
        assert!(
            pts[8][2] < mid_lin_z - 5.0,
            "midpoint should sag below straight line: mid_z={} lin_z={}",
            pts[8][2],
            mid_lin_z
        );
        assert!(pts.iter().all(|p| is_finite_vec3_f32(*p)));

        // Edge cases: <2 points or NaN inputs return empty safely.
        assert!(compute_held_tether_catenary(anchor, hand, 1).is_empty());
        assert!(compute_held_tether_catenary([f32::NAN, 0.0, 0.0], hand, 8).is_empty());
        assert!(compute_held_tether_catenary(anchor, [0.0, f32::INFINITY, 0.0], 8).is_empty());

        // RGB pack/unpack & HDR normalization.
        assert_eq!(pack_linear_rgb_to_u32([1.0, 0.5, 0.0]), 0x00FF_8000);
        assert_eq!(pack_linear_rgb_to_u32([2.0, 1.0, 0.0]), 0x00FF_8000);
        assert_eq!(pack_linear_rgb_to_u32([f32::NAN, -1.0, 1.0]), 0x0000_00FF);
        let rgb = unpack_u32_to_linear_rgb(0x00FF_0080);
        assert!((rgb[0] - 1.0).abs() < 0.01);
        assert!(rgb[1].abs() < 0.01);
        assert!((rgb[2] - 128.0 / 255.0).abs() < 0.01);
    }

    #[test]
    fn held_tether_local_10hz_throttle_anchor_shift_style_change_and_clear() {
        let mut guest = DecorationSyncManager::default();
        guest.set_session(true, false, 2);
        guest.set_local_zone("Suburb01");

        let style_a =
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let style_b =
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon";
        let sample_a = LocalHeldTetherSample {
            style_asset_path: style_a.to_string(),
            anchor_pos: [100.0, 200.0, 350.0],
            palette: DEFAULT_HELD_TETHER_PALETTE,
        };
        let mut out = Vec::new();

        // 1. Initial start emits immediately to Host.
        guest.update_local_held_tether_sample(
            Some((FWeakObjectPtr::INVALID, sample_a.clone())),
            0.016,
            &mut out,
        );
        assert!(guest.local_held_tether_active());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, Some(HOST_PEER_ID));
        assert!(matches!(
            &out[0].1,
            NetMessage::PlayerHeldTether { peer_id: 2, active: true, zone_id, .. }
                if zone_id == "Suburb01"
        ));

        // 2. Within 0.10s throttle window and <= 10cm anchor delta -> throttled (0 packets).
        out.clear();
        let tiny_shift = LocalHeldTetherSample {
            anchor_pos: [103.0, 200.0, 350.0],
            ..sample_a.clone()
        };
        guest.update_local_held_tether_sample(
            Some((FWeakObjectPtr::INVALID, tiny_shift)),
            0.05,
            &mut out,
        );
        assert!(out.is_empty());

        // 3. Passing 0.10s triggers 10 Hz refresh packet.
        guest.update_local_held_tether_sample(
            Some((FWeakObjectPtr::INVALID, sample_a.clone())),
            0.06,
            &mut out,
        );
        assert_eq!(out.len(), 1);

        // 4. >10cm anchor shift emits immediately even within throttle window.
        out.clear();
        let big_shift = LocalHeldTetherSample {
            anchor_pos: [125.0, 200.0, 350.0],
            ..sample_a.clone()
        };
        guest.update_local_held_tether_sample(
            Some((FWeakObjectPtr::INVALID, big_shift.clone())),
            0.01,
            &mut out,
        );
        assert_eq!(out.len(), 1);

        // 5. Style change emits immediately.
        out.clear();
        let style_changed = LocalHeldTetherSample {
            style_asset_path: style_b.to_string(),
            ..big_shift
        };
        guest.update_local_held_tether_sample(
            Some((FWeakObjectPtr::INVALID, style_changed)),
            0.01,
            &mut out,
        );
        assert_eq!(out.len(), 1);

        // 6. Release / cancel immediately emits ONE reliable clear (active = false).
        out.clear();
        guest.update_local_held_tether_sample(None, 0.016, &mut out);
        assert!(!guest.local_held_tether_active());
        assert_eq!(out.len(), 1);
        assert!(matches!(
            &out[0].1,
            NetMessage::PlayerHeldTether { peer_id: 2, active: false, zone_id, .. }
                if zone_id == "Suburb01"
        ));

        // 7. Subsequent empty ticks emit nothing further.
        out.clear();
        guest.update_local_held_tether_sample(None, 0.10, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn held_tether_remote_cosmetic_zero_dag_pollution_expiry_disconnect_and_zone_cleanup() {
        let mut guest = DecorationSyncManager::default();
        guest.set_session(true, false, 1);
        guest.set_local_zone("Suburb01");

        let style =
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let mut out = Vec::new();
        let tether_msg = NetMessage::PlayerHeldTether {
            peer_id: HOST_PEER_ID,
            active: true,
            zone_id: "Suburb01".to_string(),
            style_asset_path: style.to_string(),
            anchor_pos: [200.0, 100.0, 350.0],
            palette: DEFAULT_HELD_TETHER_PALETTE,
        };
        assert!(guest.on_net_message_with_hand_origin(None, HOST_PEER_ID, &tether_msg, None, &mut out));
        assert_eq!(guest.active_remote_held_tethers_len(), 1);
        // Zero ZoneDecDag / local_applied pollution.
        assert_eq!(guest.snapshot().active_zone_count, 0);
        assert_eq!(guest.snapshot().total_cached_decorations, 0);
        assert_eq!(guest.snapshot().active_remote_held_tethers, 1);

        // Self-tether and non-finite coords are ignored.
        let self_msg = NetMessage::PlayerHeldTether {
            peer_id: 1,
            active: true,
            zone_id: "Suburb01".to_string(),
            style_asset_path: style.to_string(),
            anchor_pos: [10.0, 20.0, 30.0],
            palette: DEFAULT_HELD_TETHER_PALETTE,
        };
        assert!(guest.on_net_message_with_hand_origin(None, HOST_PEER_ID, &self_msg, None, &mut out));
        assert_eq!(guest.active_remote_held_tethers_len(), 1);

        // Stale expiry after 1.5s without refresh (`tick` clamps single-frame dt <= 0.25s).
        for _ in 0..4 {
            guest.tick_with_peer_hand_lookup(None, 0.25, &mut out, |_, _| {
                Some([450.0, 100.0, 280.0])
            });
        }
        assert_eq!(guest.active_remote_held_tethers_len(), 1);
        for _ in 0..3 {
            guest.tick_with_peer_hand_lookup(None, 0.25, &mut out, |_, _| {
                Some([450.0, 100.0, 280.0])
            });
        }
        assert_eq!(guest.active_remote_held_tethers_len(), 0);

        // Re-add and verify peer disconnect cleanup.
        assert!(guest.on_net_message_with_hand_origin(None, HOST_PEER_ID, &tether_msg, None, &mut out));
        assert_eq!(guest.active_remote_held_tethers_len(), 1);
        guest.on_peer_disconnected_ue(None, HOST_PEER_ID);
        assert_eq!(guest.active_remote_held_tethers_len(), 0);

        // Re-add and verify zone-change cleanup.
        assert!(guest.on_net_message_with_hand_origin(None, HOST_PEER_ID, &tether_msg, None, &mut out));
        assert_eq!(guest.active_remote_held_tethers_len(), 1);
        guest.set_local_zone("Midtown");
        assert_eq!(guest.active_remote_held_tethers_len(), 0);
        assert_eq!(guest.snapshot().active_zone_count, 0);
    }

    #[test]
    fn held_tether_phase2_seamless_throw_handoff_and_zero_double_strand() {
        let mut guest = DecorationSyncManager::default();
        guest.set_session(true, false, 1);
        guest.set_local_zone("Suburb01");

        let style =
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let anchor = [120.0_f32, 40.0, 300.0];
        let hand = [420.0_f32, 80.0, 260.0];
        let mut out = Vec::new();

        // 1. Host streams active held tether anchored at `anchor`.
        let tether_msg = NetMessage::PlayerHeldTether {
            peer_id: HOST_PEER_ID,
            active: true,
            zone_id: "Suburb01".to_string(),
            style_asset_path: style.to_string(),
            anchor_pos: anchor,
            palette: DEFAULT_HELD_TETHER_PALETTE,
        };
        assert!(guest.on_net_message_with_hand_origin(None, HOST_PEER_ID, &tether_msg, None, &mut out));
        guest.tick_with_peer_hand_lookup(None, 0.05, &mut out, |pid, _| {
            (pid == HOST_PEER_ID).then_some(hand)
        });
        assert_eq!(guest.active_remote_held_tethers_len(), 1);

        // 2. Finalized throw arrives within 200cm of `anchor` -> destroys cosmetic tether immediately
        //    and starts ActiveThrowFlight directly at stage 2 (`progress = 0.52`).
        let mut rec = make_cable(test_guid(240), style, Guid::ZERO);
        rec.start_translation = [135.0, 42.0, 305.0]; // ~16cm from anchor (<= 200cm)
        rec.end_location = [520.0, 90.0, 310.0];
        rec.particle_positions = vec![rec.start_translation, [325.0, 65.0, 285.0], rec.end_location];
        let commit = NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 1,
            author_peer: HOST_PEER_ID,
            guid: rec.guid,
            op: DecEditOp::Upsert {
                record: rec.clone(),
                is_throw: true,
            },
        };
        assert!(guest.on_net_message_with_hand_origin(
            None,
            HOST_PEER_ID,
            &commit,
            Some((HOST_PEER_ID, hand)),
            &mut out,
        ));
        assert_eq!(
            guest.active_remote_held_tethers_len(),
            0,
            "cosmetic tether must be removed immediately on finalized Upsert (zero double-strand)"
        );
        assert_eq!(guest.remote_tether_phase2_handoffs(), 1);
        assert_eq!(guest.snapshot().remote_tether_phase2_handoffs, 1);
        let flight = guest
            .active_throw_flights
            .get(&rec.guid)
            .expect("Phase-2 throw flight must be active");
        assert_eq!(
            flight.stage,
            ThrowFlightStage::Throw2Flight,
            "Phase-2 handoff must launch directly into Throw2Flight"
        );
        assert!(flight.stage_elapsed_secs.abs() < 1e-6);

        // 3. Finalized throw FAR (>200cm) from a held tether still clears cosmetic tether (0 double-strand)
        //    but starts at Throw1Flight (`elapsed = 0.0`, no stage-2 handoff increment).
        assert!(guest.on_net_message_with_hand_origin(None, HOST_PEER_ID, &tether_msg, None, &mut out));
        assert_eq!(guest.active_remote_held_tethers_len(), 1);
        let mut far_rec = make_cable(test_guid(241), style, Guid::ZERO);
        far_rec.start_translation = [700.0, 40.0, 300.0]; // 580cm from anchor (> 200cm)
        far_rec.end_location = [950.0, 40.0, 300.0];
        far_rec.particle_positions = vec![
            far_rec.start_translation,
            [825.0, 40.0, 280.0],
            far_rec.end_location,
        ];
        let far_commit = NetMessage::DecEditCommit {
            location_id: "Suburb01".to_string(),
            zone_rev: 2,
            author_peer: HOST_PEER_ID,
            guid: far_rec.guid,
            op: DecEditOp::Upsert {
                record: far_rec.clone(),
                is_throw: true,
            },
        };
        assert!(guest.on_net_message_with_hand_origin(
            None,
            HOST_PEER_ID,
            &far_commit,
            Some((HOST_PEER_ID, [650.0, 40.0, 260.0])),
            &mut out,
        ));
        assert_eq!(guest.active_remote_held_tethers_len(), 0);
        assert_eq!(guest.remote_tether_phase2_handoffs(), 1);
        let far_flight = guest
            .active_throw_flights
            .get(&far_rec.guid)
            .expect("Phase-1 throw flight must be active");
        assert_eq!(far_flight.stage, ThrowFlightStage::Throw1Flight);
        assert!(far_flight.elapsed_secs.abs() < 1e-6);
    }

    #[test]
    fn bug_w2a_02_delayed_commit_phase2_handoff_and_immediate_cancel_cleanup() {
        let style =
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
        let anchor = [220.0_f32, 140.0, 320.0];
        let hand = [480.0_f32, 160.0, 290.0];

        // 1. Receiver: `PlayerHeldTether(active=false)` arrives ~350ms BEFORE `DecEditCommit` ->
        //    `recently_cleared_tethers` catches the commit within 2.0s & 200cm and still triggers
        //    stage-2 handoff (`remote_tether_phase2_handoffs == 1`), consumed once.
        let mut guest = DecorationSyncManager::default();
        guest.set_session(true, false, 1);
        guest.set_local_zone("Suburb01");
        let mut out = Vec::new();
        assert!(guest.on_net_message_with_hand_origin(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerHeldTether {
                peer_id: HOST_PEER_ID,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: anchor,
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            None,
            &mut out,
        ));
        guest.tick_with_peer_hand_lookup(None, 0.05, &mut out, |pid, _| {
            (pid == HOST_PEER_ID).then_some(hand)
        });
        assert!(guest.on_net_message_with_hand_origin(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerHeldTether {
                peer_id: HOST_PEER_ID,
                active: false,
                zone_id: "Suburb01".to_string(),
                style_asset_path: String::new(),
                anchor_pos: [0.0; 3],
                palette: [0; 6],
            },
            None,
            &mut out,
        ));
        assert_eq!(guest.active_remote_held_tethers_len(), 0);
        // Advance 0.35s (matching the 2-sample cable settle window).
        guest.tick_with_peer_hand_lookup(None, 0.20, &mut out, |_, _| Some(hand));
        guest.tick_with_peer_hand_lookup(None, 0.15, &mut out, |_, _| Some(hand));
        let mut rec = make_cable(test_guid(242), style, Guid::ZERO);
        rec.start_translation = [232.0, 145.0, 322.0];
        rec.end_location = [540.0, 180.0, 310.0];
        rec.particle_positions = vec![rec.start_translation, [386.0, 160.0, 290.0], rec.end_location];
        assert!(guest.on_net_message_with_hand_origin(
            None,
            HOST_PEER_ID,
            &NetMessage::DecEditCommit {
                location_id: "Suburb01".to_string(),
                zone_rev: 1,
                author_peer: HOST_PEER_ID,
                guid: rec.guid,
                op: DecEditOp::Upsert {
                    record: rec.clone(),
                    is_throw: true,
                },
            },
            Some((HOST_PEER_ID, hand)),
            &mut out,
        ));
        assert_eq!(guest.remote_tether_phase2_handoffs(), 1);
        let flight = guest
            .active_throw_flights
            .get(&rec.guid)
            .expect("delayed commit must still start Phase-2 throw flight");
        assert_eq!(flight.stage, ThrowFlightStage::Throw2Flight);
        assert!(flight.stage_elapsed_secs.abs() < 1e-6);

        // 2. Sender finalize hold-grace vs immediate cancel cleanup:
        let mut host = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");
        let mut h_out = Vec::new();
        let sample = LocalHeldTetherSample {
            style_asset_path: style.to_string(),
            anchor_pos: anchor,
            palette: DEFAULT_HELD_TETHER_PALETTE,
        };
        let cable_guid = test_guid(243);
        host.update_local_held_tether_with_finalize_state(
            Some((FWeakObjectPtr::INVALID, Some(cable_guid), sample.clone())),
            false,
            0.016,
            &mut h_out,
        );
        assert!(host.local_held_tether_active());
        h_out.clear();
        // LMB #2 finalized-settling holds tether active across 0.40s without emitting active=false.
        host.update_local_held_tether_with_finalize_state(None, true, 0.20, &mut h_out);
        host.update_local_held_tether_with_finalize_state(None, true, 0.20, &mut h_out);
        assert!(host.local_held_tether_active());
        assert!(h_out.iter().all(|(_, m)| !matches!(
            m,
            NetMessage::PlayerHeldTether { active: false, .. }
        )));
        // Emitting the finalized cable commit clears the tether AFTER DecEditCommit.
        h_out.clear();
        let mut commit_rec = rec;
        commit_rec.guid = cable_guid;
        host.submit_local_upsert(None, "Suburb01", commit_rec, true, false, &mut h_out)
            .unwrap();
        assert!(!host.local_held_tether_active());
        assert_eq!(h_out.len(), 2);
        assert!(matches!(h_out[0].1, NetMessage::DecEditCommit { .. }));
        assert!(matches!(
            h_out[1].1,
            NetMessage::PlayerHeldTether { active: false, .. }
        ));

        // Cancel (`X` / actor destroyed -> tracked_actor_finalized_settling = false) clears immediately!
        h_out.clear();
        host.update_local_held_tether_with_finalize_state(
            Some((FWeakObjectPtr::INVALID, Some(test_guid(244)), sample)),
            false,
            0.016,
            &mut h_out,
        );
        assert!(host.local_held_tether_active());
        h_out.clear();
        host.update_local_held_tether_with_finalize_state(None, false, 0.016, &mut h_out);
        assert!(!host.local_held_tether_active());
        assert!(matches!(
            h_out.as_slice(),
            [(_, NetMessage::PlayerHeldTether { active: false, .. })]
        ));
    }

    #[test]
    fn bug_w2b_01_queued_spawn_then_delete_purges_pending_ops_with_zero_orphans() {
        let mut guest = DecorationSyncManager::default();
        guest.set_session(true, false, 1);
        guest.set_local_zone("Suburb01");

        let style =
            "/Game/Blueprints/Decorations/Props/Snowman/DS_Prop_Snowman.DS_Prop_Snowman";
        let g1 = test_guid(245);
        let g2 = test_guid(246);
        let rec1 = make_prop(g1, style, [100.0, 200.0, 300.0], None);
        let rec2 = make_prop(g2, style, [160.0, 200.0, 300.0], None);

        // Queue paced spawns for g1 & g2 (as happens during rapid burst / ZoneSnapshot catch-up).
        guest.zones.entry("Suburb01".to_string()).or_insert_with(|| ZoneDecDag::new("Suburb01"));
        guest.zones.get_mut("Suburb01").unwrap().apply_edit(
            HOST_PEER_ID,
            g1,
            &DecEditOp::Upsert { record: rec1.clone(), is_throw: true },
        ).unwrap();
        guest.zones.get_mut("Suburb01").unwrap().apply_edit(
            HOST_PEER_ID,
            g2,
            &DecEditOp::Upsert { record: rec2.clone(), is_throw: true },
        ).unwrap();
        guest.enqueue_commit_for_paced_ue("Suburb01", g1, &DecEditOp::Upsert { record: rec1, is_throw: true });
        guest.enqueue_commit_for_paced_ue("Suburb01", g2, &DecEditOp::Upsert { record: rec2, is_throw: true });
        assert_eq!(guest.pending_ue_ops_len(), 2);

        // Direct Delete replay for g1 must purge its queued paced Spawn from `pending_ue_ops`.
        guest.zones.get_mut("Suburb01").unwrap().apply_edit(
            HOST_PEER_ID,
            g1,
            &DecEditOp::Delete { cascade_children: true },
        ).unwrap();
        guest.replay_commit_to_local(
            None,
            "Suburb01",
            g1,
            &DecEditOp::Delete { cascade_children: true },
            None,
        );
        assert_eq!(guest.pending_ue_ops_len(), 1);

        // Drain remaining paced ops -> only g2 spawns, g1 never resurrects as an orphan.
        let (spawns, _) = guest.drain_paced_ue_ops(None, 8, 16, 10.0);
        assert_eq!(spawns, 1);
        assert_eq!(guest.pending_ue_ops_len(), 0);
        let applied = guest.local_applied.get("Suburb01").unwrap();
        assert!(!applied.contains_key(&g1), "deleted g1 must never spawn as an orphan");
        assert!(applied.contains_key(&g2), "surviving g2 must spawn cleanly");
    }

    #[test]
    fn bug_w2b_04_prop_mesh_scale_preserves_default_and_applies_explicit_custom() {
        // Default / unset / invalid scales skip `SetWorldScale3D` to preserve Blueprint defaults.
        assert!(!should_apply_prop_mesh_scale([0.0, 0.0, 0.0]));
        assert!(!should_apply_prop_mesh_scale([1.0, 1.0, 1.0]));
        assert!(!should_apply_prop_mesh_scale([1.0005, 0.9995, 1.0]));
        assert!(!should_apply_prop_mesh_scale([-1.0, 1.0, 1.0]));
        assert!(!should_apply_prop_mesh_scale([f32::NAN, 1.0, 1.0]));

        // Explicitly resized non-unit scales apply consistently on both direct and snapshot spawn.
        assert!(should_apply_prop_mesh_scale([0.4, 0.4, 0.4]));
        assert!(should_apply_prop_mesh_scale([1.75, 1.75, 1.75]));
        assert!(should_apply_prop_mesh_scale([2.0, 2.0, 2.0]));
        assert!(should_apply_prop_mesh_scale([1.0, 1.5, 1.0]));
    }

    #[test]
    fn bug_w2b_05_big_ornament_subclasses_are_tracked_and_classified() {
        assert!(DECORATION_ACTOR_CLASSES.contains(&"BP_Dec_Ornament_BigRed_C"));
        assert!(DECORATION_ACTOR_CLASSES.contains(&"BP_Dec_Ornament_BigBlue_C"));
        let style = "/Game/Blueprints/Decorations/Props/BigOrnament/DS_Prop_BigOrnament.DS_Prop_BigOrnament";
        assert!(is_valid_decoration_style_path(style));
        let cls_red = "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BigRed.BP_Dec_Ornament_BigRed_C";
        let cls_blue = "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BigBlue.BP_Dec_Ornament_BigBlue_C";
        assert_eq!(expected_big_ornament_class_name(cls_red), Some("BP_Dec_Ornament_BigRed_C"));
        assert_eq!(expected_big_ornament_class_name(cls_blue), Some("BP_Dec_Ornament_BigBlue_C"));
        assert_eq!(expected_big_ornament_class_name("/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BASE.BP_Dec_Ornament_BASE_C"), None);
        assert!(is_valid_decoration_class_path(cls_red));
        assert!(is_valid_decoration_class_path(cls_blue));
        let mut rec = make_prop(test_guid(247), style, [100.0, 200.0, 300.0], None);
        rec.class_path = cls_red.to_string();
        assert!(is_prop_record(&rec));
    }

    #[test]
    fn bug_w2b_01_guest_self_delete_rpc_commit_executes_ue_destroy_not_mirror_only() {
        let mut guest = DecorationSyncManager::default();
        guest.set_session(true, false, 1);
        guest.set_local_zone("Suburb01");

        let style = "/Game/Blueprints/Decorations/Props/Snowman/DS_Prop_Snowman.DS_Prop_Snowman";
        let g1 = test_guid(248);
        let rec1 = make_prop(g1, style, [120.0, 220.0, 310.0], None);

        // Seed g1 on Guest as a live tracked actor in both `zones`, `local_applied`, and `actor_weaks`.
        let mut out = Vec::new();
        assert!(guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::DecEditCommit {
                location_id: "Suburb01".to_string(),
                zone_rev: 1,
                author_peer: HOST_PEER_ID,
                guid: g1,
                op: DecEditOp::Upsert {
                    record: rec1,
                    is_throw: true,
                },
            },
            &mut out,
        ));
        guest.actor_weaks.insert(
            g1,
            FWeakObjectPtr {
                object_index: 42,
                object_serial_number: 7,
            },
        );
        guest.echo_suppression.clear();

        // Guest invokes self-initiated RPC remove (`replay_local_ue = true`), queueing `g1` in
        // `pending_local_rpc_guids` and emitting `DecEditReq::Delete` to Host.
        out.clear();
        guest
            .submit_local_edit(
                None,
                "Suburb01",
                g1,
                DecEditOp::Delete {
                    cascade_children: true,
                },
                true,
                &mut out,
            )
            .unwrap();
        assert!(guest.pending_local_rpc_guids.contains(&g1));
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out[0].1,
            NetMessage::DecEditReq {
                guid,
                op: DecEditOp::Delete { cascade_children: true },
                ..
            } if guid == g1
        ));

        // Host commits the Guest-authored delete back to Guest.
        // Guest MUST consume `pending_local_rpc_guids` BEFORE `purge_queued_ops_for_guids` so it
        // takes the full UE destroy replay path (clearing `actor_weaks` and setting echo-suppress)
        // rather than `mirror_local_applied_only` (which would leak the UE actor as an orphan).
        out.clear();
        assert!(guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::DecEditCommit {
                location_id: "Suburb01".to_string(),
                zone_rev: 2,
                author_peer: 1,
                guid: g1,
                op: DecEditOp::Delete {
                    cascade_children: true,
                },
            },
            &mut out,
        ));
        assert!(
            !guest.local_applied.get("Suburb01").unwrap().contains_key(&g1),
            "g1 must be removed from local_applied"
        );
        assert!(
            !guest.actor_weaks.contains_key(&g1),
            "full UE destroy replay must remove g1 from actor_weaks (0 orphans)"
        );
        assert!(
            guest.is_echo_suppressed(g1),
            "full UE destroy replay must mark echo suppression (proving mirror_local_applied_only was NOT taken)"
        );
        assert!(!guest.pending_local_rpc_guids.contains(&g1));
    }

    #[test]
    fn bug_w2a_02_d4a_guest_to_host_delayed_commit_and_chained_tether_phase2_handoff() {
        let style =
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let anchor_a = [200.0_f32, 120.0, 320.0];
        let anchor_b = [620.0_f32, 140.0, 320.0]; // > 200 cm away (chained tether)
        let anchor_c = [1050.0_f32, 140.0, 320.0]; // > 200 cm away (second chained tether)
        let hand = [450.0_f32, 420.0, 180.0];

        let mut host = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");
        let mut out = Vec::new();

        // Case (a): Guest holds tether at anchor_a -> sends active=false -> 88ms later sends
        // chained tether at anchor_b (> 200cm away) -> 262ms later (350ms total) sends DecEditReq
        // for cable anchored at anchor_a -> Host triggers stage-2 handoff (`0 -> 1`).
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::PlayerHeldTether {
                peer_id: 1,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: anchor_a,
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            None,
            &mut out,
        ));
        host.tick_with_peer_hand_lookup(None, 0.05, &mut out, |pid, _| (pid == 1).then_some(hand));
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::PlayerHeldTether {
                peer_id: 1,
                active: false,
                zone_id: "Suburb01".to_string(),
                style_asset_path: String::new(),
                anchor_pos: [0.0; 3],
                palette: [0; 6],
            },
            None,
            &mut out,
        ));
        host.tick_with_peer_hand_lookup(None, 0.088, &mut out, |pid, _| (pid == 1).then_some(hand));
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::PlayerHeldTether {
                peer_id: 1,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: anchor_b,
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            None,
            &mut out,
        ));
        host.tick_with_peer_hand_lookup(None, 0.262, &mut out, |pid, _| (pid == 1).then_some(hand));

        let mut rec_a = make_cable(test_guid(249), style, Guid::ZERO);
        rec_a.start_translation = [210.0, 125.0, 322.0];
        rec_a.end_location = [615.0, 140.0, 320.0];
        rec_a.particle_positions = vec![rec_a.start_translation, [412.0, 130.0, 290.0], rec_a.end_location];
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: rec_a.guid,
                op: DecEditOp::Upsert {
                    record: rec_a.clone(),
                    is_throw: true,
                },
            },
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(host.remote_tether_phase2_handoffs(), 1);
        let flight_a = host
            .active_throw_flights
            .get(&rec_a.guid)
            .expect("D4a Case (a) must start Phase-2 throw flight");
        assert_eq!(flight_a.stage, ThrowFlightStage::Throw2Flight);

        // Case (b): Guest holds tether at anchor_b -> immediately switches to chained tether at
        // anchor_c (> 200cm away, with NO active=false in between) -> 350ms later DecEditReq for
        // anchor_b arrives -> Host stashed anchor_b into recently_cleared_tethers and triggers
        // stage-2 handoff (`1 -> 2`).
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::PlayerHeldTether {
                peer_id: 1,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: anchor_b,
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            None,
            &mut out,
        ));
        host.tick_with_peer_hand_lookup(None, 0.05, &mut out, |pid, _| (pid == 1).then_some(hand));
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::PlayerHeldTether {
                peer_id: 1,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: anchor_c,
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            None,
            &mut out,
        ));
        host.tick_with_peer_hand_lookup(None, 0.35, &mut out, |pid, _| (pid == 1).then_some(hand));
        let mut rec_b = make_cable(test_guid(250), style, Guid::ZERO);
        rec_b.start_translation = [625.0, 142.0, 321.0];
        rec_b.end_location = [1045.0, 142.0, 320.0];
        rec_b.particle_positions = vec![rec_b.start_translation, [835.0, 142.0, 290.0], rec_b.end_location];
        assert!(host.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: rec_b.guid,
                op: DecEditOp::Upsert {
                    record: rec_b.clone(),
                    is_throw: true,
                },
            },
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(host.remote_tether_phase2_handoffs(), 2);
        assert_eq!(
            host.active_remote_held_tethers_len(),
            1,
            "chained tether at anchor_c must stay alive when delayed anchor_b commit hands off"
        );
        let flight_b = host
            .active_throw_flights
            .get(&rec_b.guid)
            .expect("D4a Case (b) must start Phase-2 throw flight");
        assert_eq!(flight_b.stage, ThrowFlightStage::Throw2Flight);
    }

    #[test]
    fn bug_w2a_01_local_held_tether_gating_rejects_unheld_hidden_and_stale_actors() {
        let valid = LocalHeldTetherCandidateMeta {
            is_holding_cable_decoration: true,
            actor_hidden: false,
            cable_hidden: false,
            throw_click_released: true,
            attachment_finalized: false,
            owner_matches: true,
            cable_attach_start: true,
            cable_attach_end: true,
            cable_len_cm: 821.5,
            anchor_dist_cm: 810.0,
            end_sphere_to_pawn_cm: Some(85.0),
            end_sphere_to_anchor_cm: Some(795.0),
            already_finalized_in_sync: false,
            matches_pawn_held_or_thrown_guid: true,
        };
        assert!(is_valid_local_held_tether_candidate(&valid));

        // Not holding a cable decoration (Scissors / unequipped / empty hands) -> immediate reject.
        let mut unheld = valid;
        unheld.is_holding_cable_decoration = false;
        assert!(!is_valid_local_held_tether_candidate(&unheld));

        // Hidden actor or hidden cable component -> reject.
        let mut hidden_actor = valid;
        hidden_actor.actor_hidden = true;
        assert!(!is_valid_local_held_tether_candidate(&hidden_actor));
        let mut hidden_cable = valid;
        hidden_cable.cable_hidden = true;
        assert!(!is_valid_local_held_tether_candidate(&hidden_cable));

        // EndSphere sitting on the house wall post-LMB#2 (> 260 cm from pawn) -> reject.
        let mut end_on_wall = valid;
        end_on_wall.end_sphere_to_pawn_cm = Some(1460.0);
        assert!(!is_valid_local_held_tether_candidate(&end_on_wall));

        // Collapsed cable (CableLength == 0) even when pawn stands far from anchor -> reject.
        let mut collapsed = valid;
        collapsed.cable_len_cm = 0.0;
        collapsed.anchor_dist_cm = 1460.0;
        assert!(!is_valid_local_held_tether_candidate(&collapsed));

        // Detached cable end, finalized GUID, or stale non-held GUID -> reject.
        let mut detached_end = valid;
        detached_end.cable_attach_end = false;
        assert!(!is_valid_local_held_tether_candidate(&detached_end));
        let mut finalized_sync = valid;
        finalized_sync.already_finalized_in_sync = true;
        assert!(!is_valid_local_held_tether_candidate(&finalized_sync));
        let mut stale_guid = valid;
        stale_guid.matches_pawn_held_or_thrown_guid = false;
        assert!(!is_valid_local_held_tether_candidate(&stale_guid));

        // Dropping hold clears `local_held_tether_active` immediately with zero stuck state.
        let mut host = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("Suburb01");
        let mut out = Vec::new();
        host.update_local_held_tether_with_finalize_state(
            Some((
                FWeakObjectPtr::INVALID,
                Some(test_guid(251)),
                LocalHeldTetherSample {
                    style_asset_path: DEFAULT_HELD_TETHER_STYLE_PATH.to_string(),
                    anchor_pos: [100.0, 200.0, 300.0],
                    palette: DEFAULT_HELD_TETHER_PALETTE,
                },
            )),
            false,
            0.016,
            &mut out,
        );
        assert!(host.local_held_tether_active());
        out.clear();
        host.update_local_held_tether_with_finalize_state(None, false, 0.016, &mut out);
        assert!(!host.local_held_tether_active());
        assert!(matches!(
            out.as_slice(),
            [(_, NetMessage::PlayerHeldTether { active: false, .. })]
        ));
    }

    #[test]
    fn cosmetic_bulb_colors_and_intensity_never_fall_back_to_black_or_dim() {
        assert_eq!(
            PATH_BP_LIB_CPP_CDO,
            "/Script/LightUpTheTown.Default__BlueprintFunctionLibrary_CPP"
        );
        let black = vec![
            FLinearColor { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
            FLinearColor { r: 0.001, g: 0.002, b: 0.001, a: 1.0 },
        ];
        let style_palette = vec![
            FLinearColor { r: 1.0, g: 0.2, b: 0.1, a: 1.0 },
            FLinearColor { r: 0.1, g: 0.9, b: 0.3, a: 1.0 },
        ];
        let wire_palette = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0x00FF_FF00, 0x00FF_00FF, 0x0000_FFFF];
        let zero_palette = [0u32; 6];

        // Black actor colors must fall back to style colors.
        let c1 = resolve_cosmetic_bulb_colors(Some(black.clone()), Some(style_palette.clone()), wire_palette);
        assert_eq!(c1.len(), 2);
        assert!(has_non_black_linear_colors(&c1));
        assert!((c1[0].r - 1.0).abs() < 1e-6);

        // Black actor + empty style must fall back to wire palette.
        let c2 = resolve_cosmetic_bulb_colors(Some(black.clone()), Some(Vec::new()), wire_palette);
        assert_eq!(c2.len(), 6);
        assert!((c2[0].r - 1.0).abs() < 1e-6);
        assert!((c2[1].g - 1.0).abs() < 1e-6);

        // Black actor + black style + zero wire palette must fall back to DEFAULT_HELD_TETHER_PALETTE.
        let c3 = resolve_cosmetic_bulb_colors(Some(black.clone()), Some(black), zero_palette);
        assert_eq!(c3.len(), 6);
        assert!(has_non_black_linear_colors(&c3));

        // Light-bulb cable styles must floor intensity to >= 25.0 while preserving brighter style values.
        let style_path = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        assert_eq!(resolve_cosmetic_bulb_intensity(Some(0.0), None, style_path), DEFAULT_COSMETIC_BULB_LIGHT_INTENSITY);
        assert_eq!(resolve_cosmetic_bulb_intensity(Some(1.0), Some(5.0), style_path), DEFAULT_COSMETIC_BULB_LIGHT_INTENSITY);
        assert_eq!(resolve_cosmetic_bulb_intensity(None, Some(48.0), style_path), 48.0);
        assert_eq!(resolve_cosmetic_bulb_intensity(Some(f32::NAN), Some(-3.0), style_path), DEFAULT_COSMETIC_BULB_LIGHT_INTENSITY);
    }

    #[test]
    fn vanilla_ballistic_arc_and_tautness_curve_physics_invariants() {
        // 1. Curve_CableLengthToTaughtness: 100 cm -> 1.0, 550 cm -> 0.75, 1000 cm -> 0.5, clamped.
        assert!((curve_cable_length_to_tautness(50.0) - 1.0).abs() < 1e-6);
        assert!((curve_cable_length_to_tautness(100.0) - 1.0).abs() < 1e-6);
        assert!((curve_cable_length_to_tautness(550.0) - 0.75).abs() < 1e-6);
        assert!((curve_cable_length_to_tautness(1000.0) - 0.5).abs() < 1e-6);
        assert!((curve_cable_length_to_tautness(2400.0) - 0.5).abs() < 1e-6);
        assert!((curve_cable_length_to_tautness(f32::NAN) - 1.0).abs() < 1e-6);

        assert!((vanilla_cable_length_for_span(100.0) - 100.0).abs() < 1e-4);
        assert!((vanilla_cable_length_for_span(1000.0) - 500.0).abs() < 1e-4);
        assert!(vanilla_cable_length_for_span(20.0) >= 60.0);

        // 2. Vanilla 2x-speed / 4.1g flight duration scales monotonically with distance and clamps cleanly.
        let p0 = [100.0_f32, 200.0, 120.0];
        let p_short = [220.0_f32, 200.0, 140.0];
        let p_mid = [550.0_f32, 200.0, 260.0];
        let p_long = [1600.0_f32, 200.0, 320.0];
        let d1_short = vanilla_throw_flight_duration_secs(p0, p_short, false);
        let d1_mid = vanilla_throw_flight_duration_secs(p0, p_mid, false);
        let d1_long = vanilla_throw_flight_duration_secs(p0, p_long, false);
        assert!((THROW1_FLIGHT_MIN_SECS..=THROW1_FLIGHT_MAX_SECS).contains(&d1_short));
        assert!((THROW1_FLIGHT_MIN_SECS..=THROW1_FLIGHT_MAX_SECS).contains(&d1_mid));
        assert!((THROW1_FLIGHT_MIN_SECS..=THROW1_FLIGHT_MAX_SECS).contains(&d1_long));
        assert!(d1_short <= d1_mid && d1_mid <= d1_long);

        let d2_short = vanilla_throw_flight_duration_secs(p0, p_short, true);
        let d2_long = vanilla_throw_flight_duration_secs(p0, p_long, true);
        assert!((THROW2_FLIGHT_MIN_SECS..=THROW2_FLIGHT_MAX_SECS).contains(&d2_short));
        assert!((THROW2_FLIGHT_MIN_SECS..=THROW2_FLIGHT_MAX_SECS).contains(&d2_long));
        assert_eq!(
            vanilla_throw_flight_duration_secs([f32::NAN, 0.0, 0.0], p_mid, false),
            THROW1_FLIGHT_MIN_SECS
        );

        // 3. Exact constant -4018 cm/s^2 vertical acceleration, exact endpoints, positive apex lift.
        let dur = d1_mid;
        assert_eq!(eval_vanilla_ballistic_arc(p0, p_mid, dur, 0.0), p0);
        assert_eq!(eval_vanilla_ballistic_arc(p0, p_mid, dur, -0.5), p0);
        assert_eq!(eval_vanilla_ballistic_arc(p0, p_mid, dur, dur), p_mid);
        assert_eq!(eval_vanilla_ballistic_arc(p0, p_mid, dur, dur + 1.0), p_mid);
        assert_eq!(eval_vanilla_ballistic_arc(p0, p_mid, dur, f32::NAN), p_mid);

        let mid = eval_vanilla_ballistic_arc(p0, p_mid, dur, dur * 0.5);
        let chord_mid_z = 0.5 * (p0[2] + p_mid[2]);
        let expected_lift = 0.125 * VANILLA_THROW_GRAVITY_CM_S2 * dur * dur;
        assert!(
            (mid[2] - (chord_mid_z + expected_lift)).abs() < 1e-3,
            "mid lift mismatch: got {} expected {}",
            mid[2] - chord_mid_z,
            expected_lift
        );
        // Numerical 2nd derivative check: d2z/dt2 == -4018.0 cm/s^2.
        let dt_eps = 0.01_f32;
        let z_prev = eval_vanilla_ballistic_arc(p0, p_mid, dur, dur * 0.5 - dt_eps)[2];
        let z_curr = mid[2];
        let z_next = eval_vanilla_ballistic_arc(p0, p_mid, dur, dur * 0.5 + dt_eps)[2];
        let accel_z = (z_next - 2.0 * z_curr + z_prev) / (dt_eps * dt_eps);
        assert!(
            (accel_z + VANILLA_THROW_GRAVITY_CM_S2).abs() < 2.0,
            "expected -4018 cm/s^2 gravity, got {accel_z}"
        );

        // 4. Smoothstep particle blending handles mismatched counts & NaN safely.
        let from_pts = vec![[0.0, 0.0, 100.0], [100.0, 0.0, 50.0], [200.0, 0.0, 100.0]];
        let to_pts = vec![
            [0.0, 0.0, 100.0],
            [66.0, 0.0, 80.0],
            [133.0, 0.0, 80.0],
            [200.0, 0.0, 100.0],
        ];
        let b0 = blend_cable_particles(&from_pts, &to_pts, 0.0);
        let b_mid = blend_cable_particles(&from_pts, &to_pts, 0.5);
        let b1 = blend_cable_particles(&from_pts, &to_pts, 1.0);
        assert_eq!(b0.len(), to_pts.len());
        assert_eq!(b_mid.len(), to_pts.len());
        assert_eq!(b1, to_pts);
        assert_eq!(blend_cable_particles(&from_pts, &to_pts, f32::NAN), to_pts);

        // 5. Hysteretic span rebuild & origin validation guards.
        assert!(!should_rebuild_tether_span(350.0, 300.0, 0.0)); // delta 50 <= 120
        assert!(!should_rebuild_tether_span(500.0, 300.0, 0.25)); // cooldown active
        assert!(should_rebuild_tether_span(500.0, 300.0, 0.0)); // delta 200 > 120, ratio 1.67 > 1.35
        assert!(should_rebuild_tether_span(150.0, 300.0, 0.0)); // delta 150 > 120, ratio 0.50 < 0.65
        assert!(!is_valid_throw_origin([0.0, 0.0, 0.0], p_mid));
        assert!(!is_valid_throw_origin(p0, [0.0, 0.0, 0.0]));
        assert!(!is_valid_throw_origin([f32::NAN, 10.0, 20.0], p_mid));
        assert!(!is_valid_throw_origin([0.0, 0.0, 100.0], [4000.0, 0.0, 100.0]));
        assert!(is_valid_throw_origin(p0, p_mid));
    }

    #[test]
    fn live_verlet_3stage_state_machine_cap_pause_cancel_refine_and_scene_hide() {
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let mut out = Vec::new();

        let hand = [120.0_f32, 240.0, 110.0];
        let anchor = [520.0_f32, 260.0, 310.0];

        // 1. Stage 1: PlayerHeldTether starts in Throw1Flight, transitions cleanly to HeldLive,
        //    and freezes completely while `physics_paused == true`.
        let tether_msg = NetMessage::PlayerHeldTether {
            peer_id: 1,
            active: true,
            zone_id: "Suburb01".to_string(),
            style_asset_path: style.to_string(),
            anchor_pos: anchor,
            palette: DEFAULT_HELD_TETHER_PALETTE,
        };
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &tether_msg,
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(mgr.remote_held_tether_phase(1), Some(HeldTetherPhase::Throw1Flight));

        // While paused for 2.0s, neither Throw1Flight nor stale expiry advances!
        for _ in 0..10 {
            mgr.tick_with_peer_hand_lookup_and_pause(None, 0.20, true, &mut out, |pid, _| {
                (pid == 1).then_some(hand)
            });
        }
        assert_eq!(mgr.active_remote_held_tethers_len(), 1);
        assert_eq!(mgr.remote_held_tether_phase(1), Some(HeldTetherPhase::Throw1Flight));

        // Unpause -> finishes Throw1Flight (<= 0.38s) -> enters HeldLive.
        mgr.tick_with_peer_hand_lookup_and_pause(None, 0.20, false, &mut out, |pid, _| {
            (pid == 1).then_some(hand)
        });
        mgr.tick_with_peer_hand_lookup_and_pause(None, 0.20, false, &mut out, |pid, _| {
            (pid == 1).then_some(hand)
        });
        assert_eq!(mgr.remote_held_tether_phase(1), Some(HeldTetherPhase::HeldLive));

        // Anchor shift > 40 cm relaunches Throw1Flight cleanly on same peer.
        let shifted_anchor = [580.0_f32, 260.0, 310.0];
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::PlayerHeldTether {
                peer_id: 1,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: shifted_anchor,
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(mgr.remote_held_tether_phase(1), Some(HeldTetherPhase::Throw1Flight));

        // Origin (0,0,0) anchor rejected cleanly.
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            2,
            &NetMessage::PlayerHeldTether {
                peer_id: 2,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: [0.0, 0.0, 0.0],
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            Some((2, hand)),
            &mut out,
        ));
        assert_eq!(mgr.active_remote_held_tethers_len(), 1);

        // 2. Stage 2 -> Stage 3: stage-2 handoff launches Throw2Flight -> PostLandingSwing ->
        //    buffered RefineCurve mid-swing does NOT interrupt swing -> ConvergeBlend -> Sleep.
        let g1 = test_guid(251);
        let mut rec = make_cable(g1, style, Guid::ZERO);
        rec.start_translation = [585.0, 260.0, 310.0];
        rec.end_location = [880.0, 290.0, 305.0];
        rec.particle_positions = vec![rec.start_translation, [732.0, 275.0, 270.0], rec.end_location];
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g1,
                op: DecEditOp::Upsert {
                    record: rec.clone(),
                    is_throw: true,
                },
            },
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(mgr.active_remote_held_tethers_len(), 0);
        assert_eq!(mgr.active_throw_flight_stage(g1), Some(ThrowFlightStage::Throw2Flight));

        // Advance past Throw2Flight (~0.42s max) into PostLandingSwing.
        mgr.tick(None, 0.25, &mut out);
        mgr.tick(None, 0.20, &mut out);
        assert_eq!(
            mgr.active_throw_flight_stage(g1),
            Some(ThrowFlightStage::PostLandingSwing)
        );

        // Pause mid-PostLandingSwing: stage & elapsed stay completely frozen!
        let elapsed_before_pause = mgr.active_throw_flights[&g1].elapsed_secs;
        for _ in 0..8 {
            mgr.tick_with_peer_hand_lookup_and_pause(None, 0.25, true, &mut out, |_, _| None);
        }
        assert_eq!(
            mgr.active_throw_flight_stage(g1),
            Some(ThrowFlightStage::PostLandingSwing)
        );
        assert!((mgr.active_throw_flights[&g1].elapsed_secs - elapsed_before_pause).abs() < 1e-9);

        // Arriving RefineCurve mid-swing updates target_pts WITHOUT aborting PostLandingSwing!
        let mut refined = rec.particle_positions.clone();
        refined[1][2] -= 18.0;
        assert!(mgr.on_net_message(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g1,
                op: DecEditOp::RefineCurve {
                    particle_positions: refined,
                },
            },
            &mut out,
        ));
        assert_eq!(
            mgr.active_throw_flight_stage(g1),
            Some(ThrowFlightStage::PostLandingSwing)
        );
        assert!((mgr.active_throw_flights[&g1].target_pts[1][2] - 252.0).abs() < 1e-3);

        // Advance through PostLandingSwing (1.30s) into ConvergeBlend (0.25s) -> complete.
        for _ in 0..6 {
            mgr.tick(None, 0.22, &mut out);
        }
        assert_eq!(
            mgr.active_throw_flight_stage(g1),
            Some(ThrowFlightStage::ConvergeBlend)
        );
        mgr.tick(None, 0.25, &mut out);
        mgr.tick(None, 0.05, &mut out);
        assert_eq!(mgr.active_throw_flights_len(), 0);
        assert_eq!(mgr.snapshot().throw_flights_completed, 1);

        // 3. 8P combined live cap (`MAX_LIVE_REMOTE_CABLES == 12`): 7 held tethers + 8 thrown cables
        //    must NEVER exceed 12 live remote cables, evicting flights before held tethers!
        for peer in 1..=7u8 {
            assert!(mgr.on_net_message_with_hand_origin(
                None,
                peer,
                &NetMessage::PlayerHeldTether {
                    peer_id: peer,
                    active: true,
                    zone_id: "Suburb01".to_string(),
                    style_asset_path: style.to_string(),
                    anchor_pos: [200.0 + peer as f32 * 50.0, 300.0, 320.0],
                    palette: DEFAULT_HELD_TETHER_PALETTE,
                },
                Some((peer, hand)),
                &mut out,
            ));
        }
        assert_eq!(mgr.active_remote_held_tethers_len(), 7);
        for i in 0..8u8 {
            let g_i = test_guid(10 + i);
            let mut c = make_cable(g_i, style, Guid::ZERO);
            c.start_translation = [900.0 + i as f64 * 40.0, 300.0, 320.0];
            c.end_location = [1100.0 + i as f64 * 40.0, 300.0, 320.0];
            c.particle_positions = vec![c.start_translation, c.end_location];
            assert!(mgr.on_net_message_with_hand_origin(
                None,
                8,
                &NetMessage::DecEditReq {
                    location_id: "Suburb01".to_string(),
                    guid: g_i,
                    op: DecEditOp::Upsert {
                        record: c,
                        is_throw: true,
                    },
                },
                Some((8, hand)),
                &mut out,
            ));
            assert!(
                mgr.live_remote_cables_len() <= MAX_LIVE_REMOTE_CABLES,
                "live remote cables exceeded cap: {}",
                mgr.live_remote_cables_len()
            );
            mgr.tick(None, 0.01, &mut out);
        }
        assert_eq!(mgr.live_remote_cables_len(), MAX_LIVE_REMOTE_CABLES);
        assert_eq!(mgr.active_remote_held_tethers_len(), 7);
        assert_eq!(mgr.active_throw_flights_len(), 5);

        // 4. Peer disconnect settles that peer's active flights without disturbing other peers' tethers.
        mgr.on_peer_disconnected_ue(None, 8);
        assert_eq!(mgr.active_throw_flights_len(), 0);
        assert_eq!(mgr.active_remote_held_tethers_len(), 7);

        // 5. Cutscene/wardrobe hide clears all cosmetic tethers & settles all active throw flights.
        let g_cs = test_guid(99);
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g_cs,
                op: DecEditOp::Upsert {
                    record: make_cable(g_cs, style, Guid::ZERO),
                    is_throw: true,
                },
            },
            Some((1, hand)),
            &mut out,
        ));
        assert!(mgr.active_throw_flights_len() >= 1);
        mgr.on_scene_hide_changed(None, true);
        assert_eq!(mgr.active_throw_flights_len(), 0);
        assert_eq!(mgr.active_remote_held_tethers_len(), 0);
    }

    #[test]
    fn cycle2_l2_01_stale_num_instances_never_masks_zero_live_ism_bulbs() {
        // L2-01: After ClearInstances(), live ISM instance count is 0 even if actor.NumInstances
        // still holds a stale pre-clear count (e.g. 4). The reported count MUST be 0 so fallback
        // bulb spawning always triggers.
        assert_eq!(resolve_reported_cosmetic_instances(0, Some(4)), 0);
        assert_eq!(resolve_reported_cosmetic_instances(0, Some(14)), 0);
        assert_eq!(resolve_reported_cosmetic_instances(0, None), 0);
        assert_eq!(resolve_reported_cosmetic_instances(15, Some(4)), 15);
        assert_eq!(resolve_reported_cosmetic_instances(28, Some(28)), 28);
    }

    #[test]
    fn cycle2_l2_02_held_tether_cable_length_preserves_slack_for_sag_and_sway() {
        // L2-02: Live remote held tethers use tight vanilla-matched slack (`1.01x` span) across
        // short, mid, and 17m long spans so Verlet gravity creates realistic hanging sag & live
        // sway without dipping 140+ cm underground through ramps, while keeping full bulb density.
        for span in [100.0_f32, 350.0, 1000.0, 1692.4, 2400.0] {
            let len = held_tether_cable_length_for_span(span);
            assert!(
                len > span && len <= span * 1.03,
                "held tether length {len} must provide tight vanilla-matched slack over span {span}"
            );
        }
        assert!(held_tether_cable_length_for_span(20.0) >= 65.0);
        assert!(held_tether_cable_length_for_span(f32::NAN) >= 100.0);
    }

    #[test]
    fn cycle2_l2_03_local_midair_gating_and_smooth_inflight_throw1_retarget() {
        // L2-03 Sender: while DecStaticMesh is simulating physics mid-air, prefer valid
        // IntendedMouseWorldHit.ImpactPoint; gate (None) if impact point is missing, origin, or
        // out of range; once landed (!simulating), use K2_GetActorLocation directly.
        let pawn = [0.0_f32, 0.0, 100.0];
        let midair = [300.0_f32, 0.0, 220.0];
        let roof = [1650.0_f32, 100.0, 480.0];
        assert_eq!(
            resolve_local_tether_anchor_pos(midair, true, Some(roof), Some(pawn)),
            Some(roof)
        );
        assert_eq!(
            resolve_local_tether_anchor_pos(midair, true, None, Some(pawn)),
            None
        );
        assert_eq!(
            resolve_local_tether_anchor_pos(midair, true, Some([0.0, 0.0, 0.0]), Some(pawn)),
            None
        );
        assert_eq!(
            resolve_local_tether_anchor_pos(midair, true, Some([5000.0, 0.0, 400.0]), Some(pawn)),
            None
        );
        assert_eq!(
            resolve_local_tether_anchor_pos(roof, false, None, Some(pawn)),
            Some(roof)
        );

        // L2-03 Receiver: an anchor update > 40 cm arriving while Throw1Flight is already in-flight
        // MUST smoothly retarget anchor_pos without re-collapsing to hand (`relaunch_throw1_pending == false`),
        // without resetting `throw1_elapsed_secs`, and without polluting `recently_cleared_tethers`.
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, false, 1);
        mgr.set_local_zone("Suburb01");
        let mut out = Vec::new();
        let hand = [100.0_f32, 100.0, 110.0];

        assert!(mgr.on_net_message_with_hand_origin(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerHeldTether {
                peer_id: HOST_PEER_ID,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: [410.0, 100.0, 240.0],
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            Some((HOST_PEER_ID, hand)),
            &mut out,
        ));
        mgr.tick_with_peer_hand_lookup_and_pause(None, 0.12, false, &mut out, |pid, _| {
            (pid == HOST_PEER_ID).then_some(hand)
        });
        let elapsed_before = mgr.remote_held_tethers[&HOST_PEER_ID].throw1_elapsed_secs;
        assert!(elapsed_before >= 0.11);
        assert_eq!(
            mgr.remote_held_tether_phase(HOST_PEER_ID),
            Some(HeldTetherPhase::Throw1Flight)
        );

        // Large > 40 cm roof update arrives mid-flight -> smooth retarget, no relaunch reset!
        let roof_anchor = [1750.0_f32, 120.0, 510.0];
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerHeldTether {
                peer_id: HOST_PEER_ID,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: roof_anchor,
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            Some((HOST_PEER_ID, hand)),
            &mut out,
        ));
        let tether = &mgr.remote_held_tethers[&HOST_PEER_ID];
        assert_eq!(tether.phase, HeldTetherPhase::Throw1Flight);
        assert_eq!(tether.anchor_pos, roof_anchor);
        assert!(!tether.relaunch_throw1_pending);
        assert!((tether.throw1_elapsed_secs - elapsed_before).abs() < 1e-6);
    }

    #[test]
    fn cycle2_l2_04_phase2_throw2_interpolates_cable_length_and_validates_seed_snapshot() {
        // L2-04: Roof-to-roof short cable (250 cm) thrown from 1692 cm away starts Throw2Flight
        // with full hand-to-roof slack CableLength and smoothly steps down to rec.length by landing.
        let hand = [0.0_f32, 0.0, 100.0];
        let roof1 = [1600.0_f32, 0.0, 650.0];
        let roof2 = [1850.0_f32, 0.0, 650.0];
        let (init_len, final_len) = compute_throw2_cable_lengths(roof1, roof2, hand, 250.0, true);
        let hand_span = dist3_f32(roof1, hand);
        assert!(
            init_len > hand_span,
            "Phase-2 initial CableLength ({init_len}) must span full roof1->hand ({hand_span})"
        );
        assert!((final_len - 250.0).abs() < 1e-3);
        assert!((eval_throw2_cable_length(init_len, final_len, 0.0) - init_len).abs() < 1e-3);
        assert!((eval_throw2_cable_length(init_len, final_len, 1.0) - final_len).abs() < 1e-3);
        let mid_len = eval_throw2_cable_length(init_len, final_len, 0.5);
        assert!(mid_len < init_len && mid_len > final_len);
        assert!(should_step_throw2_cable_length(init_len, mid_len));
        assert!(!should_step_throw2_cable_length(init_len, init_len - 50.0));

        // Seed snapshot validation rejects collapsed/mid-air truncated snapshots and accepts full ones.
        let collapsed = vec![hand; 19];
        assert!(!is_valid_phase2_seed_particles(&collapsed, roof1, hand));
        let truncated = compute_held_tether_catenary([300.0, 0.0, 200.0], hand, 19);
        assert!(!is_valid_phase2_seed_particles(&truncated, roof1, hand));
        let valid_seed = compute_held_tether_catenary(roof1, hand, 19);
        assert!(is_valid_phase2_seed_particles(&valid_seed, roof1, hand));

        // State machine test: headless stage-2 handoff tracks initial -> stepped -> final CableLength.
        let style = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01";
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let mut out = Vec::new();
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::PlayerHeldTether {
                peer_id: 1,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: style.to_string(),
                anchor_pos: roof1,
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            Some((1, hand)),
            &mut out,
        ));
        mgr.tick_with_peer_hand_lookup_and_pause(None, 0.25, false, &mut out, |pid, _| {
            (pid == 1).then_some(hand)
        });
        mgr.tick_with_peer_hand_lookup_and_pause(None, 0.25, false, &mut out, |pid, _| {
            (pid == 1).then_some(hand)
        });
        assert_eq!(mgr.remote_held_tether_phase(1), Some(HeldTetherPhase::HeldLive));

        let g2 = test_guid(252);
        let mut rec = make_cable(g2, style, Guid::ZERO);
        rec.start_translation = [roof1[0] as f64, roof1[1] as f64, roof1[2] as f64];
        rec.end_location = [roof2[0] as f64, roof2[1] as f64, roof2[2] as f64];
        rec.length = 250.0;
        rec.particle_positions = vec![
            rec.start_translation,
            [1725.0, 0.0, 620.0],
            rec.end_location,
        ];
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g2,
                op: DecEditOp::Upsert {
                    record: rec,
                    is_throw: true,
                },
            },
            Some((1, hand)),
            &mut out,
        ));
        let fl = &mgr.active_throw_flights[&g2];
        assert_eq!(fl.stage, ThrowFlightStage::Throw2Flight);
        assert!(fl.current_cable_len > hand_span);
        assert!((fl.final_cable_len - 250.0).abs() < 1e-3);

        // Advance midway through Throw2Flight -> current_cable_len steps downward smoothly.
        mgr.tick(None, 0.22, &mut out);
        assert_eq!(mgr.active_throw_flight_stage(g2), Some(ThrowFlightStage::Throw2Flight));
        assert!(mgr.active_throw_flights[&g2].current_cable_len < init_len);

        // Advance to landing -> enters PostLandingSwing with exact final CableLength restored.
        mgr.tick(None, 0.25, &mut out);
        assert_eq!(
            mgr.active_throw_flight_stage(g2),
            Some(ThrowFlightStage::PostLandingSwing)
        );
        assert!((mgr.active_throw_flights[&g2].current_cable_len - 250.0).abs() < 1e-3);
    }

    #[test]
    fn bug_manual_02_pending_prop_finalize_resamples_origin_to_settled_and_commits() {
        let mut host = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("School");
        let mut guest = DecorationSyncManager::default();
        guest.set_session(true, false, 1);
        guest.set_local_zone("School");

        // All manual prop families: BP_Decoration_Prop_C (TreeLight, NeonHeart, Wreath01) AND
        // Tab 3 DS_Prop_BigOrnament (which uses BP_Dec_Ornament_BASE_C with DS_Prop_ style!).
        let cases = [
            (
                test_guid(253),
                "/Game/Blueprints/Decorations/Props/BP_Decoration_Prop.BP_Decoration_Prop_C",
                "/Game/Blueprints/DecorationData/Props/DS_Prop_TreeLight.DS_Prop_TreeLight",
                [-1750.0, 210.0, -63.0],
            ),
            (
                test_guid(254),
                "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BASE.BP_Dec_Ornament_BASE_C",
                "/Game/Blueprints/DecorationData/Ornaments/DS_Prop_BigOrnament.DS_Prop_BigOrnament",
                [-1420.0, 340.0, 180.0],
            ),
            (
                test_guid(255),
                "/Game/Blueprints/Decorations/Props/BP_Decoration_Prop.BP_Decoration_Prop_C",
                "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
                [-2600.0, 620.0, -190.0],
            ),
        ];

        for (guid, cls, style, landed_pos) in cases {
            let mut origin_rec = make_prop(guid, style, [0.0, 0.0, 0.0], Some(1.0));
            origin_rec.class_path = cls.to_string();
            assert!(is_prop_record(&origin_rec));

            // Initial SpawnAndRegisterDecorationV2 fires at origin while AttachmentFinalized=false.
            assert!(!host.handle_local_upsert_event(
                None,
                "School",
                origin_rec.clone(),
                core::ptr::null_mut(),
                Some(false),
                None,
                true,
            ));
            assert!(host.pending_prop_finalizes_len() >= 1);

            // Still unfinalized or still attached to hand -> evaluate_pending_prop_finalize returns None.
            let mut landed_rec = origin_rec.clone();
            landed_rec.start_translation = landed_pos;
            landed_rec.adjustments.clear(); // verify queued adjustments from base are preserved
            assert!(evaluate_pending_prop_finalize(&origin_rec, Some(landed_rec.clone()), false, false).is_none());
            assert!(evaluate_pending_prop_finalize(&origin_rec, Some(landed_rec.clone()), true, true).is_none());
            assert!(evaluate_pending_prop_finalize(&origin_rec, None, true, false).is_none());

            // Once finalized & detached, live re-sampled record commits with preserved adjustments!
            let settled = evaluate_pending_prop_finalize(&origin_rec, Some(landed_rec), true, false)
                .expect("finalized detached prop must resolve from live actor sample");
            assert_eq!(settled.start_translation, landed_pos);
            assert!(settled.adjustments.contains_key(&UserAdjustmentType::Size));

            // Simulate settled record updating pending_prop_finalizes entry and ticking Host -> Guest.
            if let Some(pf) = host.pending_prop_finalizes.iter_mut().find(|p| p.record.guid == guid) {
                pf.record = settled;
            }
            let mut out = Vec::new();
            host.tick(None, 0.05, &mut out);
            assert!(!out.is_empty(), "settled manual prop {style} must emit DecEditCommit");
            let mut g_out = Vec::new();
            for (_, msg) in &out {
                guest.on_net_message(None, HOST_PEER_ID, msg, &mut g_out);
            }
        }

        assert_eq!(host.pending_prop_finalizes_len(), 0);
        assert_eq!(host.snapshot().active_zone_count, 3);
        assert_eq!(guest.snapshot().active_zone_count, 3);
    }

    #[test]
    fn bug_manual_02_deferred_held_prop_release_requeues_and_stuck_held_guid_clears() {
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("School");
        let mut out = Vec::new();

        // Alive prop released while still at origin / AttachmentFinalized=false MUST hand off to
        // pending_prop_finalizes instead of silently dropping!
        let g_live = test_guid(250);
        let style = "/Game/Blueprints/DecorationData/Props/DS_Prop_Wreath01.DS_Prop_Wreath01";
        let origin_prop = make_prop(g_live, style, [0.0, 0.0, 0.0], None);
        mgr.deferred_held.insert(g_live, origin_prop);
        assert!(!mgr.flush_deferred_held_release(
            "School",
            g_live,
            Some(true),
            Some(false),
            None,
            &mut out,
        ));
        assert_eq!(
            mgr.pending_prop_finalizes_len(),
            1,
            "alive unfinalized prop must transition into pending_prop_finalizes"
        );
        assert!(out.is_empty());

        // Cancelled / destroyed prop (`actor_alive == Some(false)`) MUST still be dropped cleanly.
        let g_dead = test_guid(249);
        mgr.deferred_held
            .insert(g_dead, make_prop(g_dead, style, [0.0, 0.0, 0.0], None));
        assert!(!mgr.flush_deferred_held_release(
            "School",
            g_dead,
            Some(false),
            Some(false),
            None,
            &mut out,
        ));
        assert_eq!(mgr.pending_prop_finalizes_len(), 1);

        // Stuck held_guid helper: clears ONLY when finalized == Some(true) AND detached from pawn.
        assert!(should_clear_stuck_held_guid(Some(true), false));
        assert!(!should_clear_stuck_held_guid(Some(true), true));
        assert!(!should_clear_stuck_held_guid(Some(false), false));
        assert!(!should_clear_stuck_held_guid(None, false));

        // UE5 rotator -> quaternion sanity (identity and +90 deg yaw).
        let q0 = ue_rotator_to_quat_f64(0.0, 0.0, 0.0);
        assert!((q0[3] - 1.0).abs() < 1e-9);
        let q90 = ue_rotator_to_quat_f64(0.0, 90.0, 0.0);
        assert!((q90[2] - core::f64::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert!((q90[3] - core::f64::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    }

    #[test]
    fn prop_visual_parity_rejects_midair_and_waits_for_impact_and_transform_stability() {
        // Mid-flight BP_Decoration_Prop_C: AttachmentFinalized=true & detached from pawn, yet still
        // simulating physics / CanSleep1=false / PlaceLocation=(0,0,0) -> MUST NOT be considered landed!
        let mid_air_phys = PropLiveSettleProbe {
            attachment_finalized: true,
            attached_to_local_pawn: false,
            is_prop_class: true,
            simulating_physics: true,
            can_sleep: Some(false),
            place_location_set: false,
        };
        assert!(!is_prop_actor_landed(mid_air_phys, 0.08));
        assert!(!is_prop_actor_landed(mid_air_phys, 3.0));

        // Even if physics just stopped before AttachDecToWorldHit sets CanSleep1 / PlaceLocation:
        let pre_impact = PropLiveSettleProbe {
            simulating_physics: false,
            ..mid_air_phys
        };
        assert!(!is_prop_actor_landed(pre_impact, 0.15));
        assert!(!is_prop_actor_landed(pre_impact, 2.0));
        // Bounded fallback after PROP_IMPACT_FALLBACK_SECS still allows non-simulating props to settle.
        assert!(is_prop_actor_landed(pre_impact, PROP_IMPACT_FALLBACK_SECS));

        // On real wall impact (`AttachDecToWorldHit`): CanSleep1=true or PlaceLocation!=0 -> landed immediately!
        let landed_sleep = PropLiveSettleProbe {
            can_sleep: Some(true),
            place_location_set: false,
            ..pre_impact
        };
        let landed_place = PropLiveSettleProbe {
            can_sleep: Some(false),
            place_location_set: true,
            ..pre_impact
        };
        assert!(is_prop_actor_landed(landed_sleep, 0.30));
        assert!(is_prop_actor_landed(landed_place, 0.30));

        // Non-prop ornament (`BP_Dec_Ornament_BASE_C` for `DS_Prop_BigOrnament`) lands immediately once detached & non-simulating.
        let ornament_landed = PropLiveSettleProbe {
            is_prop_class: false,
            ..pre_impact
        };
        assert!(is_prop_actor_landed(ornament_landed, 0.10));

        // Transform stability: mid-air scale=0.20 -> wall hit wiggling -> settled 0.70 over 0.20s.
        let mut prev = None;
        let mut stable = 0.0_f32;
        let wall_loc = [-1404.7, -148.9, 399.3];
        let q_mid = ue_rotator_to_quat_f64(83.5, -0.4, 35.8);
        let q_wiggle = ue_rotator_to_quat_f64(7.2, 17.5, -3.1);
        let q_rest = ue_rotator_to_quat_f64(4.7, 16.7, -2.4);
        let q_rest_neg = [-q_rest[0], -q_rest[1], -q_rest[2], -q_rest[3]];

        // First sample seeds baseline (never commits immediately on frame 0).
        assert!(!advance_prop_transform_stability(&mut prev, &mut stable, [-1543.6, 45.8, 249.3], q_mid, [0.2, 0.2, 0.2], 0.05, 0.10));
        // Impact jump to wall resets stability timer.
        assert!(!advance_prop_transform_stability(&mut prev, &mut stable, wall_loc, q_wiggle, [0.55, 0.55, 0.55], 0.05, 0.35));
        assert_eq!(stable, 0.0);
        // Scale finishes lerping to 0.70 & wiggle settles to q_rest -> resets timer once more.
        assert!(!advance_prop_transform_stability(&mut prev, &mut stable, wall_loc, q_rest, [0.7, 0.7, 0.7], 0.05, 0.50));
        assert_eq!(stable, 0.0);
        // Stable for 0.10s (still < 0.20s), including quaternion double-cover `-q` invariance.
        assert!(!advance_prop_transform_stability(&mut prev, &mut stable, wall_loc, q_rest_neg, [0.7, 0.7, 0.7], 0.10, 0.60));
        // Reaches >= 0.20s stability -> commits exact settled wall transform!
        assert!(advance_prop_transform_stability(&mut prev, &mut stable, wall_loc, q_rest, [0.7, 0.7, 0.7], 0.12, 0.72));
    }

    #[test]
    fn same_synced_record_detects_prop_rot_scale_variant_and_zero_ism_log_is_clean() {
        let g = test_guid(252);
        let base = make_prop(
            g,
            "/Game/Blueprints/Decorations/Props/TreeLight02/DS_Prop_TreeLight02.DS_Prop_TreeLight02",
            [-1404.7, -148.9, 399.3],
            None,
        );
        assert!(same_synced_decoration_record(&base, &base));

        let mut rot_diff = base.clone();
        rot_diff.start_rotation_quat = ue_rotator_to_quat_f64(0.0, 90.0, 0.0);
        assert!(!same_synced_decoration_record(&base, &rot_diff));

        let mut scale_diff = base.clone();
        scale_diff.start_scale = [0.7, 0.7, 0.7];
        scale_diff.rendered_mesh_scale = [0.7, 0.7, 0.7];
        assert!(!same_synced_decoration_record(&base, &scale_diff));

        let mut variant_diff = base.clone();
        variant_diff.icicle_variant = Some(2);
        assert!(!same_synced_decoration_record(&base, &variant_diff));

        // 0-ISM cosmetic cable log helper emits "na" instead of a misleading "ok=false".
        assert_eq!(format_cosmetic_ism_log_status(0, false), "na");
        assert_eq!(format_cosmetic_ism_log_status(0, true), "na");
        assert_eq!(format_cosmetic_ism_log_status(1, true), "true");
        assert_eq!(format_cosmetic_ism_log_status(1, false), "false");
    }

    #[test]
    fn enqueue_prop_finalize_preserves_settle_progress_and_merges_adjustments() {
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("School");

        let g = test_guid(251);
        let style = "/Game/Blueprints/Decorations/Props/CandyCaneLight/DS_Prop_CandyCaneLight.DS_Prop_CandyCaneLight";
        let initial = make_prop(g, style, [0.0, 0.0, 0.0], None);
        mgr.enqueue_prop_finalize("School", initial.clone());
        assert_eq!(mgr.pending_prop_finalizes_len(), 1);

        // Simulate in-progress settle tracking.
        let wall_loc = [-1413.9, -730.8, 394.9];
        let q_rest = ue_rotator_to_quat_f64(24.3, -60.5, -0.3);
        {
            let pf = &mut mgr.pending_prop_finalizes[0];
            pf.elapsed_secs = 0.42;
            pf.prev_transform = Some((wall_loc, q_rest, [1.05, 1.05, 1.05]));
            pf.stable_secs = 0.12;
        }

        // Duplicate UpdateDecorationInfoInManager / SetAttachmentFinalized callback arrives with
        // an adjustment and mesh variant -> MUST merge without wiping elapsed/stable progress!
        let mut dup = make_prop(g, style, [0.0, 0.0, 0.0], Some(1.25));
        dup.icicle_variant = Some(3);
        mgr.enqueue_prop_finalize("School", dup);

        assert_eq!(mgr.pending_prop_finalizes_len(), 1);
        let pf = &mgr.pending_prop_finalizes[0];
        assert!((pf.elapsed_secs - 0.42).abs() < 1e-6);
        assert!((pf.stable_secs - 0.12).abs() < 1e-6);
        assert!(pf.prev_transform.is_some());
        assert!(pf.record.adjustments.contains_key(&UserAdjustmentType::Size));
        assert_eq!(pf.record.icicle_variant, Some(3));
    }

    #[test]
    fn prop_wiggle_fallback_commits_when_loc_and_scale_settled_after_timeout() {
        let mut prev = None;
        let mut stable = 0.0_f32;
        let loc = [-1739.3, 614.9, 312.2];
        let scl = [0.7, 0.7, 0.7];
        let q1 = ue_rotator_to_quat_f64(3.3, 22.5, 2.1);
        let q2 = ue_rotator_to_quat_f64(6.0, 22.5, 2.1); // > 0.8 deg wiggle

        // Before PROP_WIGGLE_FALLBACK_SECS, rotation wiggle resets stability timer.
        assert!(!advance_prop_transform_stability(&mut prev, &mut stable, loc, q1, scl, 0.05, 0.5));
        assert!(!advance_prop_transform_stability(&mut prev, &mut stable, loc, q2, scl, 0.15, 0.65));
        assert_eq!(stable, 0.0);

        // Once elapsed >= PROP_WIGGLE_FALLBACK_SECS, stable loc + scale commits cleanly even if slight wiggle persists.
        assert!(!advance_prop_transform_stability(&mut prev, &mut stable, loc, q1, scl, 0.10, PROP_WIGGLE_FALLBACK_SECS));
        assert!(advance_prop_transform_stability(&mut prev, &mut stable, loc, q2, scl, 0.12, PROP_WIGGLE_FALLBACK_SECS + 0.12));

        // Origin location never advances stability.
        assert!(!advance_prop_transform_stability(&mut prev, &mut stable, [0.0, 0.0, 0.0], q1, scl, 0.5, 4.0));
        assert!(prev.is_none());
        assert_eq!(stable, 0.0);
    }

    #[test]
    fn manual_ornaments_at_origin_queue_for_finalize_instead_of_committing_zero() {
        let mut host = DecorationSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_local_zone("School");

        for (i, (cls, style)) in [
            (
                "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BASE.BP_Dec_Ornament_BASE_C",
                "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Red.DS_Ornament_Red",
            ),
            (
                "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_LunarLantern.BP_Dec_Ornament_LunarLantern_C",
                "/Game/Meshes/Decorations/ValentinesLunar/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern",
            ),
        ]
        .iter()
        .enumerate()
        {
            let mut rec = make_prop(test_guid(240 + i as u8), style, [0.0, 0.0, 0.0], None);
            rec.class_path = (*cls).to_string();
            assert!(is_ornament_record(&rec));
            assert!(is_prop_or_ornament_record(&rec));
            assert!(!host.handle_local_upsert_event(
                None,
                "School",
                rec,
                core::ptr::null_mut(),
                Some(true),
                None,
                true,
            ));
        }
        assert_eq!(host.pending_prop_finalizes_len(), 2);
        assert_eq!(host.snapshot().active_zone_count, 0);
    }

    #[test]
    fn ornament_settled_scale_preserves_actor_root_and_detects_attach_sphere() {
        let mut orn = make_prop(
            test_guid(245),
            "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Red.DS_Ornament_Red",
            [-1316.0, -549.0, 384.0],
            None,
        );
        orn.class_path =
            "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BASE.BP_Dec_Ornament_BASE_C"
                .to_string();
        let mut big_orn = make_prop(
            test_guid(246),
            "/Game/Blueprints/DecorationData/Props/DS_Prop_BigOrnament.DS_Prop_BigOrnament",
            [-1322.0, -636.0, 465.0],
            None,
        );
        big_orn.class_path =
            "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BigBlue.BP_Dec_Ornament_BigBlue_C"
                .to_string();
        let star = make_prop(
            test_guid(247),
            "/Game/Blueprints/Decorations/Props/Star/DS_Prop_Star.DS_Prop_Star",
            [-1339.0, -328.0, 386.0],
            None,
        );

        // Ornaments must emit unit [1.0] even when RootComponent (OrnamentAttachSphere) reads [0.4],
        // so CreateDecorationFromSaveInfo preserves exact 2.0 == 2.0 world scale on OrnamentMesh.
        assert_eq!(
            choose_settled_prop_scale(&orn, [0.4, 0.4, 0.4], Some([0.4, 0.4, 0.4])),
            [1.0, 1.0, 1.0]
        );
        assert_eq!(
            choose_settled_prop_scale(&big_orn, [0.4, 0.4, 0.4], Some([0.4, 0.4, 0.4])),
            [1.0, 1.0, 1.0]
        );
        // Normal props must still prefer DecStaticMesh's live world scale [0.7].
        assert_eq!(
            choose_settled_prop_scale(&star, [1.0, 1.0, 1.0], Some([0.7, 0.7, 0.7])),
            [0.7, 0.7, 0.7]
        );
        // Attach sphere detection for BigOrnament OrnamentMesh fallback.
        assert!(is_ornament_attach_sphere_mesh(
            "/Game/Meshes/Decorations/OrnamentAttachSphere.OrnamentAttachSphere"
        ));
        assert!(!is_ornament_attach_sphere_mesh(
            "/Game/ChristmasMarket/Meshes/SM_BigOrnament02.SM_BigOrnament02"
        ));
    }

    #[test]
    fn big_ornament_variant_identity_changes_sync_record_equality() {
        let mut a = make_prop(
            test_guid(248),
            "/Game/Blueprints/DecorationData/Props/DS_Prop_BigOrnament.DS_Prop_BigOrnament",
            [-1322.0, -636.0, 465.0],
            None,
        );
        a.icicle_variant = Some(0);
        a.class_path =
            "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BigBlue.BP_Dec_Ornament_BigBlue_C"
                .to_string();
        let mut b = a.clone();
        b.icicle_variant = Some(1);
        assert!(is_ornament_record(&a));
        assert!(is_prop_or_ornament_record(&a));
        assert!(!same_synced_decoration_record(&a, &b));
    }

    #[test]
    fn neon_tether_material_gating_detects_missing_or_default_material() {
        let neon_style =
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon";
        let warm_style =
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";

        assert!(should_apply_neon_cable_material(neon_style, None));
        assert!(should_apply_neon_cable_material(
            neon_style,
            Some("/Game/Meshes/Decorations/M_CableBase.M_CableBase"),
        ));
        assert!(should_apply_neon_cable_material(
            neon_style,
            Some("/Game/Meshes/Wearable/PWAPP/M_PWAPP_Cable.M_PWAPP_Cable"),
        ));
        assert!(!should_apply_neon_cable_material(
            neon_style,
            Some(NEON_CABLE_MATERIAL_PATH),
        ));
        assert!(!should_apply_neon_cable_material(
            neon_style,
            Some("/Game/Levels/School.School:PersistentLevel:BP_Decoration_Cable_C_1:Cable:MID_M_Cable_Neon01_1"),
        ));
        assert!(!should_apply_neon_cable_material(warm_style, None));
        assert!(!should_apply_neon_cable_material(
            warm_style,
            Some("/Game/Meshes/Decorations/M_CableBase.M_CableBase"),
        ));
    }

    #[test]
    fn held_tether_verlet_collision_and_tight_slack_match_vanilla() {
        // HeldLive cosmetic tethers enable vanilla Chaos world collision (friction 0.2, gravity 1.0)
        // so cables drape over ramps/railings instead of clipping underground; fast flights and
        // registered placed cables keep collision disabled for zero snags/spikes.
        let held_live = remote_cable_verlet_config(true, true);
        assert!(held_live.enable_collision);
        assert!((held_live.collision_friction - 0.2).abs() < 1e-6);
        assert!((held_live.gravity_scale - 1.0).abs() < 1e-6);

        let throw1_flight = remote_cable_verlet_config(true, false);
        assert!(!throw1_flight.enable_collision);

        let placed_throw2 = remote_cable_verlet_config(false, true);
        assert!(!placed_throw2.enable_collision);

        let placed_swing = remote_cable_verlet_config(false, false);
        assert!(!placed_swing.enable_collision);

        // Tight 1.02x slack keeps 600 cm tether within ~612 cm (never 648 cm over-sag).
        assert!((held_tether_cable_length_for_span(600.0) - 612.0).abs() < 0.01);
    }

    #[test]
    fn remote_prop_and_ornament_throw_flight_lifecycle_pause_and_guards() {
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let mut out = Vec::new();
        let hand = [100.0f32, 200.0, 260.0];
        let prop_style = "/Game/Blueprints/DecorationData/Props/DS_Prop_CandyCane.DS_Prop_CandyCane";
        let cable_style = DEFAULT_HELD_TETHER_STYLE_PATH;

        // Seed a stale held tether for peer 1; throwing a prop must clear it cleanly.
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::PlayerHeldTether {
                peer_id: 1,
                active: true,
                zone_id: "Suburb01".to_string(),
                style_asset_path: cable_style.to_string(),
                anchor_pos: [300.0, 200.0, 260.0],
                palette: DEFAULT_HELD_TETHER_PALETTE,
            },
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(mgr.active_remote_held_tethers_len(), 1);

        // Remote prop throw starts active_prop_flights (NOT active_throw_flights).
        let g_prop = test_guid(201);
        let prop_pos = [500.0, 200.0, 260.0];
        let prop_rec = make_prop(g_prop, prop_style, prop_pos, None);
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g_prop,
                op: DecEditOp::Upsert {
                    record: prop_rec.clone(),
                    is_throw: true,
                },
            },
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(mgr.active_remote_held_tethers_len(), 0);
        assert_eq!(mgr.active_throw_flights_len(), 0);
        assert_eq!(mgr.active_prop_flights_len(), 1);
        let fl = &mgr.active_prop_flights[&g_prop];
        assert_eq!(fl.author_peer, 1);
        assert_eq!(fl.start_pos, hand);
        assert_eq!(fl.target_pos, [500.0, 200.0, 260.0]);
        let expected_dur = vanilla_throw_flight_duration_secs(hand, fl.target_pos, false);
        assert!((fl.duration_secs - expected_dur).abs() < 1e-6);

        // Mid-flight ballistic arc rises above straight-line lerp.
        let mid = eval_vanilla_ballistic_arc(fl.start_pos, fl.target_pos, expected_dur, expected_dur * 0.5);
        assert!(mid[2] > 260.0);

        // Local save-diff polling / upsert guards drop reads while flight is active.
        let rd = PendingLocalActorRead {
            zone_epoch: mgr.zone_epoch,
            location_id: "Suburb01".to_string(),
            actor_weak: FWeakObjectPtr::INVALID,
            known_guid: Some(g_prop),
            delay_secs: 0.0,
            elapsed_secs: 0.0,
            prev_cable_endpoints: None,
            held_preview_end: None,
            require_cable_stability: false,
        };
        assert_eq!(
            mgr.process_ready_local_actor_read_with_live_particles(
                None,
                rd,
                Some(prop_rec.clone()),
                true,
                None,
                &mut out,
            ),
            LocalActorReadOutcome::Dropped
        );
        assert!(!mgr.handle_local_upsert_event(
            None,
            "Suburb01",
            prop_rec.clone(),
            core::ptr::null_mut(),
            Some(true),
            None,
            false,
        ));

        // Pause freezes prop flight clock.
        mgr.tick(None, 0.05, &mut out);
        let elapsed_before_pause = mgr.active_prop_flights[&g_prop].elapsed_secs;
        assert!((elapsed_before_pause - 0.05).abs() < 1e-6);
        mgr.tick_with_peer_hand_lookup_and_pause(None, 0.25, true, &mut out, |_, _| None);
        assert!((mgr.active_prop_flights[&g_prop].elapsed_secs - elapsed_before_pause).abs() < 1e-9);

        // Completing the flight clears active_prop_flights and keeps echo suppression active.
        mgr.tick(None, 0.25, &mut out);
        mgr.tick(None, 0.25, &mut out);
        assert_eq!(mgr.active_prop_flights_len(), 0);
        assert!(mgr.is_echo_suppressed(g_prop));

        // Re-upsert of existing prop never re-animates flight.
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g_prop,
                op: DecEditOp::Upsert {
                    record: make_prop(g_prop, prop_style, [520.0, 200.0, 260.0], None),
                    is_throw: true,
                },
            },
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(mgr.active_prop_flights_len(), 0);

        // Gating rejections: is_throw=false, origin hand, mismatched peer, distance > max.
        for (idx, is_throw, origin_opt) in [
            (202u8, false, Some((1u8, hand))),
            (203, true, Some((1, [0.0, 0.0, 0.0]))),
            (204, true, Some((2, hand))),
            (205, true, Some((1, [hand[0] + THROW_FLIGHT_MAX_DIST_CM + 500.0, hand[1], hand[2]]))),
            (206, true, Some((1, [f32::NAN, hand[1], hand[2]]))),
        ] {
            let gi = test_guid(idx);
            assert!(mgr.on_net_message_with_hand_origin(
                None,
                1,
                &NetMessage::DecEditReq {
                    location_id: "Suburb01".to_string(),
                    guid: gi,
                    op: DecEditOp::Upsert {
                        record: make_prop(gi, prop_style, prop_pos, None),
                        is_throw,
                    },
                },
                origin_opt,
                &mut out,
            ));
            assert_eq!(mgr.active_prop_flights_len(), 0, "idx={idx} should not animate");
        }

        // Local peer's own throw never animates.
        let g_local = test_guid(207);
        mgr.spawn_and_track_local(
            None,
            "Suburb01",
            &make_prop(g_local, prop_style, prop_pos, None),
            true,
            Some(ThrowFlightOrigin {
                author_peer: HOST_PEER_ID,
                hand_pos: hand,
                start_at_phase2: false,
                seeded_particles: None,
            }),
        );
        assert_eq!(mgr.active_prop_flights_len(), 0);

        // Remote ornament (BigBlue) animates and keeps unit settled scale invariant.
        let g_orn = test_guid(208);
        let mut orn = make_prop(
            g_orn,
            "/Game/Blueprints/DecorationData/Props/DS_Prop_BigOrnament.DS_Prop_BigOrnament",
            [420.0, 200.0, 300.0],
            None,
        );
        orn.class_path =
            "/Game/Blueprints/Decorations/Ornaments/BP_Dec_Ornament_BigBlue.BP_Dec_Ornament_BigBlue_C"
                .to_string();
        assert_eq!(choose_settled_prop_scale(&orn, [0.4, 0.4, 0.4], Some([0.4, 0.4, 0.4])), [1.0, 1.0, 1.0]);
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g_orn,
                op: DecEditOp::Upsert {
                    record: orn,
                    is_throw: true,
                },
            },
            Some((1, hand)),
            &mut out,
        ));
        assert_eq!(mgr.active_prop_flights_len(), 1);
    }

    #[test]
    fn remote_prop_flight_cap_eviction_delete_disconnect_zone_and_hide() {
        let mut mgr = DecorationSyncManager::default();
        mgr.set_session(true, true, HOST_PEER_ID);
        mgr.set_local_zone("Suburb01");
        let mut out = Vec::new();
        let hand = [100.0f32, 200.0, 260.0];
        let prop_style = "/Game/Blueprints/DecorationData/Props/DS_Prop_CandyCane.DS_Prop_CandyCane";

        // Burst MAX_ACTIVE_PROP_FLIGHTS + 4 throws; oldest 4 are evicted so cap stays at 16.
        for i in 0..(MAX_ACTIVE_PROP_FLIGHTS + 4) {
            let g_i = test_guid(1 + i as u8);
            let rec = make_prop(
                g_i,
                prop_style,
                [300.0 + i as f64 * 10.0, 200.0, 260.0],
                None,
            );
            assert!(mgr.on_net_message_with_hand_origin(
                None,
                1,
                &NetMessage::DecEditReq {
                    location_id: "Suburb01".to_string(),
                    guid: g_i,
                    op: DecEditOp::Upsert {
                        record: rec,
                        is_throw: true,
                    },
                },
                Some((1, hand)),
                &mut out,
            ));
            assert!(mgr.active_prop_flights_len() <= MAX_ACTIVE_PROP_FLIGHTS);
            mgr.tick(None, 0.005, &mut out);
        }
        assert_eq!(mgr.active_prop_flights_len(), MAX_ACTIVE_PROP_FLIGHTS);
        assert!(!mgr.active_prop_flights.contains_key(&test_guid(1)));
        assert!(!mgr.active_prop_flights.contains_key(&test_guid(4)));
        assert!(mgr.active_prop_flights.contains_key(&test_guid((MAX_ACTIVE_PROP_FLIGHTS + 4) as u8)));

        // Delete removes target immediately.
        let del_guid = test_guid((MAX_ACTIVE_PROP_FLIGHTS + 4) as u8);
        assert!(mgr.on_net_message(
            None,
            1,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: del_guid,
                op: DecEditOp::Delete {
                    cascade_children: false,
                },
            },
            &mut out,
        ));
        assert!(!mgr.active_prop_flights.contains_key(&del_guid));
        assert_eq!(mgr.active_prop_flights_len(), MAX_ACTIVE_PROP_FLIGHTS - 1);

        // Peer 2 flight survives peer 1 disconnect.
        let g_p2 = test_guid(250);
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            2,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g_p2,
                op: DecEditOp::Upsert {
                    record: make_prop(g_p2, prop_style, [420.0, 220.0, 260.0], None),
                    is_throw: true,
                },
            },
            Some((2, hand)),
            &mut out,
        ));
        mgr.on_peer_disconnected_ue(None, 1);
        assert_eq!(mgr.active_prop_flights_len(), 1);
        assert!(mgr.active_prop_flights.contains_key(&g_p2));

        // Cutscene hide clears active prop flights.
        mgr.on_scene_hide_changed(None, true);
        assert_eq!(mgr.active_prop_flights_len(), 0);

        // Zone change clears active prop flights.
        let g_z = test_guid(251);
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            2,
            &NetMessage::DecEditReq {
                location_id: "Suburb01".to_string(),
                guid: g_z,
                op: DecEditOp::Upsert {
                    record: make_prop(g_z, prop_style, [420.0, 220.0, 260.0], None),
                    is_throw: true,
                },
            },
            Some((2, hand)),
            &mut out,
        ));
        assert_eq!(mgr.active_prop_flights_len(), 1);
        mgr.set_local_zone("Midtown");
        assert_eq!(mgr.active_prop_flights_len(), 0);

        // Session leave clears active prop flights.
        let g_s = test_guid(252);
        assert!(mgr.on_net_message_with_hand_origin(
            None,
            2,
            &NetMessage::DecEditReq {
                location_id: "Midtown".to_string(),
                guid: g_s,
                op: DecEditOp::Upsert {
                    record: make_prop(g_s, prop_style, [420.0, 220.0, 260.0], None),
                    is_throw: true,
                },
            },
            Some((2, hand)),
            &mut out,
        ));
        assert_eq!(mgr.active_prop_flights_len(), 1);
        mgr.set_session_ue(None, false, true, HOST_PEER_ID);
        assert_eq!(mgr.active_prop_flights_len(), 0);
    }
}
