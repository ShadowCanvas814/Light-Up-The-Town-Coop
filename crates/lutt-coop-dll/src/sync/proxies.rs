//! Remote player proxies (2-8 players), movement interpolation, `AnimBP_Holiday`,
//! Held-Item Cosmetic Sync, Cosmetic `BP_Bike2`, Bounce Pads & Optional Head-Bounce.
//!
//! Remote proxy safety rules:
//! - Deferred spawn (`BeginDeferredSpawn` -> `AutoPossessPlayer/AutoPossessAI = Disabled`,
//!   `AIControllerClass = null`, pre-register `FWeakObjectPtr` -> `FinishDeferredSpawn`).
//! - Immediately neutralizes proxy collision, `CharMoveComp` tick, AutoCam/SpringArm/
//!   CommandStack/Perception/Nav, and unregisters `CustomClothingManager` &
//!   `ConversationManager`, suppressing proxy `ReceiveTick` while keeping `CharacterMesh0`
//!   + `AnimBP_Holiday` + `CustomClothingManager` ticking.
//! - Hard `is_safe_proxy` invariant checked before EVERY proxy move, material edit, or destroy.
//! - Stores only `FWeakObjectPtr` across frames so no raw `UObject*` handles outlive GC.

use core::cell::Cell;
use core::ffi::c_void;
use core::mem::size_of;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;

use lutt_protocol::messages::{
    pose_flags, AnimMontageId, FlightMode, HeldItemKind, NetMessage, PlayerPose,
};
use lutt_protocol::{
    clamp_move_speed_pct, hash_location_id, PeerId, HOST_PEER_ID, MIN_MOVE_SPEED_PCT,
};
use lutt_ue5::{
    find_property, fname_from_str, global_name_pool, is_in_mod_call, is_readable_range,
    resolve_property_offset, static_find_object, static_load_object, with_mod_call_guard,
    EFindName, EngineGlobals, FArrayProperty, FGuid, FLinearColor, FMemory, FName, FProperty,
    FQuat, FRotator, FStructProperty, FTransform, FVector, FWeakObjectPtr, TArray, UFunction,
    UObject, UStruct,
};
use serde::Serialize;

use crate::logger;
use crate::sync::flight::{
    self, FlightMeshBaseline, FlightSparklePool, StarlightFlightController,
};
use crate::sync::outfits::OutfitSyncManager;
use crate::ui::registry::ue_ui;

// ---------------------------------------------------------------------------
// Verified Asset Paths, Montage Table & Tuning Constants
// ---------------------------------------------------------------------------

pub const HEAD_NAMETAG_Z_OFFSET_CM: f32 = 95.0;
pub const TELEPORT_SNAP_DISTANCE_CM: f32 = 1500.0;

/// Verified `BP_HolidayCharacter_C` movement & throw-distance baselines.
pub const BASE_DEFAULT_WALK_SPEED_CM_S: f64 = 200.0;
pub const BASE_DEFAULT_RUN_SPEED_CM_S: f64 = 500.0;
pub const BASE_DEFAULT_AIR_CONTROL_WALK_SPEED_CM_S: f32 = 400.0;
pub const BASE_MAX_THROW_DISTANCE_CM: f64 = 3500.0;
pub const UNLIMITED_MAX_THROW_DISTANCE_CM: f64 = 7000.0;
pub const SUMMON_LATERAL_OFFSET_CM: f32 = 120.0;

/// Draped in-hand pose for kinematic remote `HeldCableSK` coils (`StringLight` / `Neon`).
/// Local `BP_Item_Cable_StringLight*_C::SkeletalMesh` hangs vertically under a Chaos
/// `PhysicsConstraint` beside the leg, whereas a kinematic remote `ASkeletalMeshActor` renders
/// the wider circular rest pose. Under the `LeftHand` bone rotation, `scale.z` aligns with the
/// world-vertical hang axis, so pinching X/Y (`0.34`) while keeping Z (`0.60`) and offsetting
/// down along `LeftHand` matches the local teardrop bundle without running Chaos on remote proxies.
pub const HELD_CABLE_SOCKET: &str = "LeftHand";
pub const HELD_CABLE_REL_POS: [f32; 3] = [-19.0, -16.0, -7.0];
pub const HELD_CABLE_REL_ROT: [f32; 3] = [-78.67, 34.21, 4.30];
pub const HELD_CABLE_REL_SCALE: [f32; 3] = [0.34, 0.34, 0.60];

/// Returns the effective `(rel_pos, rel_rot, rel_scale)` for an attached remote held actor.
/// Skeletal string-light and neon coils always use the draped pose so mid-`SpawnAnim` scales
/// never stick on remote proxies.
fn effective_remote_held_pose(
    is_sk: bool,
    item: &HeldItemVisualState,
    sway_deg: f32,
) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let sway = if item.uses_sway() {
        sway_deg * 0.35
    } else {
        0.0
    };
    if is_sk && matches!(item.kind, HeldItemKind::StringLight | HeldItemKind::Neon) {
        (
            HELD_CABLE_REL_POS,
            [
                HELD_CABLE_REL_ROT[0] + sway,
                HELD_CABLE_REL_ROT[1],
                HELD_CABLE_REL_ROT[2] + sway * 0.35,
            ],
            HELD_CABLE_REL_SCALE,
        )
    } else {
        (
            item.rel_pos,
            [
                item.rel_rot[0] + sway,
                item.rel_rot[1],
                item.rel_rot[2] + sway * 0.35,
            ],
            item.rel_scale,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffhandBulbSpec {
    None,
    StringLight,
    Neon,
}

/// Decides which RightHand cosmetic bulb piece accompanies a remote cable spool.
/// Non-skeletal held lights (such as large lanterns) and non-cable items omit the off-hand piece.
pub fn derive_offhand_bulb_spec(
    kind: HeldItemKind,
    is_neon: bool,
    is_skeletal: bool,
) -> OffhandBulbSpec {
    if !is_skeletal {
        return OffhandBulbSpec::None;
    }
    if kind == HeldItemKind::Neon || is_neon {
        OffhandBulbSpec::Neon
    } else if kind == HeldItemKind::StringLight {
        OffhandBulbSpec::StringLight
    } else {
        OffhandBulbSpec::None
    }
}

/// Resolves the primary HDR bulb color applied across `M_Light_VertexColor` slots on the
/// RightHand `Light_Style1_MidPoly` mesh.
pub fn primary_offhand_bulb_hdr_color(
    mesh_path: Option<&str>,
    bulb_palette: Option<&[[f32; 3]; 6]>,
) -> [f32; 3] {
    let pal = if let Some(p) = bulb_palette {
        *p
    } else {
        derive_held_bulb_palette(
            HeldItemKind::StringLight,
            &[],
            mesh_path.unwrap_or(""),
            &[],
        )
        .unwrap_or(DEFAULT_STRING_LIGHT_PALETTE)
    };
    effective_hdr_bulb_palette(&pal)[0]
}

/// Live-verified fallback hand offset relative to capsule center when a proxy's live skeletal
/// hand socket cannot be sampled yet (vanilla `LeftHand` / `RightHand` sit ~10 cm below capsule
/// center, never above the head).
pub const FALLBACK_THROW_HAND_FORWARD_CM: f32 = 28.0;
pub const FALLBACK_THROW_HAND_Z_OFFSET_CM: f32 = -10.0;
/// Maximum plausible distance from capsule center to a live proxy hand socket.
pub const MAX_VALID_HAND_SOCKET_DIST_CM: f32 = 140.0;

pub const HELD_SCISSORS_SOCKET: &str = "RightHand";
pub const HELD_SCISSORS_REL_POS: [f32; 3] = [4.5, 2.0, -2.0];
pub const HELD_SCISSORS_REL_ROT: [f32; 3] = [12.0, 90.0, -15.0];
pub const HELD_SCISSORS_REL_SCALE: [f32; 3] = [0.75, 0.75, 0.75];
pub const HELD_SCALE_MIN: f32 = 0.05;
pub const HELD_SCALE_MAX: f32 = 3.0;
pub const HELD_SCALE_WIRE_MAX: f32 = 5.0;
pub const MAX_HELD_MAT_OVERRIDES: usize = 3;
pub const MAX_HELD_MAT_SLOT: u8 = 2;

pub const DEFAULT_STRING_LIGHT_PALETTE: [[f32; 3]; 6] = [
    [1.0, 0.20, 0.16],
    [0.16, 0.90, 0.28],
    [0.18, 0.54, 1.0],
    [1.0, 0.84, 0.16],
    [0.96, 0.34, 0.86],
    [1.0, 0.96, 0.80],
];

/// Returns the live-verified `(socket, rel_pos, rel_rot, rel_scale)` for a cosmetic held item.
pub const fn default_held_item_pose(kind: HeldItemKind) -> (&'static str, [f32; 3], [f32; 3], [f32; 3]) {
    match kind {
        HeldItemKind::StringLight | HeldItemKind::Neon => (
            HELD_CABLE_SOCKET,
            HELD_CABLE_REL_POS,
            HELD_CABLE_REL_ROT,
            HELD_CABLE_REL_SCALE,
        ),
        HeldItemKind::Garland | HeldItemKind::Tinsel => (
            HELD_CABLE_SOCKET,
            [-6.03, -4.71, -2.11],
            [-74.70, 18.32, 25.70],
            [0.60, 0.60, 0.60],
        ),
        HeldItemKind::Scissors => (
            HELD_SCISSORS_SOCKET,
            HELD_SCISSORS_REL_POS,
            HELD_SCISSORS_REL_ROT,
            HELD_SCISSORS_REL_SCALE,
        ),
        _ => ("RightHand", [0.0; 3], [0.0; 3], [1.0, 1.0, 1.0]),
    }
}
pub const IDLE_VEL_CLAMP_CM_S: f32 = 15.0;
pub const THROW_AIR_SUPPRESS_SECS: f64 = 0.45;
pub const POSE_ACTIVE_INTERVAL_SECS: f32 = 1.0 / 32.0; // 32 Hz target -> full 30 Hz even on 30 FPS senders
pub const POSE_IDLE_INTERVAL_SECS: f32 = 0.50; // 2 Hz idle heartbeat
pub const INTERP_DELAY_MIN_SECS: f64 = 0.065;
pub const INTERP_DELAY_MAX_SECS: f64 = 0.120;
pub const INTERP_DELAY_DEFAULT_SECS: f64 = 0.085;
pub const MAX_EXTRAPOLATION_SECS: f64 = 0.120;
pub const EXTRAPOLATION_TAU_SECS: f64 = 0.065;
pub const LOCAL_SETTLE_DELAY_SECS: f32 = 1.5;

pub const BOUNCE_PAD_SEARCH_RADIUS_CM: f32 = 50.0;
pub const HEAD_BOUNCE_DZ_MIN_CM: f32 = 45.0;
pub const HEAD_BOUNCE_DZ_MAX_CM: f32 = 95.0;
pub const HEAD_BOUNCE_DXY_MAX_CM: f32 = 45.0;
pub const HEAD_BOUNCE_VZ_MAX_CM_S: f32 = -80.0;
pub const HEAD_BOUNCE_LAUNCH_VZ_CM_S: f64 = 750.0;
pub const HEAD_BOUNCE_COOLDOWN_SECS: f32 = 0.40;

pub const PATH_HOLIDAY_CHARACTER_CLASS: &str =
    "/Game/Blueprints/BP_HolidayCharacter.BP_HolidayCharacter_C";
pub const PATH_BP_LIB_CPP_CDO: &str =
    "/Script/LightUpTheTown.Default__BlueprintFunctionLibrary_CPP";
pub const PATH_STATIC_MESH_ACTOR_CLASS: &str = "/Script/Engine.StaticMeshActor";
pub const PATH_SKELETAL_MESH_ACTOR_CLASS: &str = "/Script/Engine.SkeletalMeshActor";
pub const PATH_POINT_LIGHT_ACTOR_CLASS: &str = "/Script/Engine.PointLight";
pub const PATH_BP_BIKE2_CLASS: &str = "/Game/Blueprints/Bike/BP_Bike2.BP_Bike2_C";
pub const PATH_BIKE_MESH: &str = "/Game/Blueprints/Bike/Mesh/Bikev1.Bikev1";
pub const PATH_HELD_CABLE_SK: &str =
    "/Game/Meshes/Decorations/Items/Current/SkeletalMesh/Cable/StringLight/HeldCableSK.HeldCableSK";
pub const PATH_ITEM_MESH_TINSEL: &str =
    "/Game/Meshes/Decorations/Tinsel/ItemMesh_Tinsel.ItemMesh_Tinsel";
pub const PATH_SCISSORS_MESH: &str = "/Game/Meshes/Props/scissors/Scissors01.Scissors01";
pub const PATH_PROP_STAR_STYLE: &str =
    "/Game/Blueprints/Decorations/Props/Star/DS_Prop_Star.DS_Prop_Star";
pub const PATH_PROP_STAR_MESH: &str = "/Game/Meshes/Decorations/Star/Star.Star";
pub const PATH_MAT_CABLE_NEON: &str = "/Game/Meshes/Decorations/M_Cable_Neon01.M_Cable_Neon01";
pub const PATH_MAT_INVIS: &str =
    "/Engine/Engine_MI_Shaders/Instances/M_Shader_SimpleTranslucent_Invis.M_Shader_SimpleTranslucent_Invis";
pub const PATH_MAT_LIGHT_VERTEX_COLOR: &str =
    "/Game/Meshes/Decorations/Items/Current/SkeletalMesh/Cable/StringLight/M_Light_VertexColor.M_Light_VertexColor";
pub const PATH_OFFHAND_BULB_MESH: &str =
    "/Game/Meshes/Decorations/Light_Style1_MidPoly.Light_Style1_MidPoly";
pub const PATH_CABLE_START_SPHERE_MESH: &str =
    "/Game/Blueprints/Cables/CableStartSphere.CableStartSphere";
pub const PATH_MAT_CABLE_BASE: &str = "/Game/Meshes/Decorations/M_CableBase.M_CableBase";
pub const HELD_OFFHAND_SOCKET: &str = "RightHand";
pub const HELD_OFFHAND_REL_POS: [f32; 3] = [0.0, 0.0, 0.0];
pub const HELD_OFFHAND_REL_ROT: [f32; 3] = [0.0, 0.0, 0.0];
pub const HELD_OFFHAND_BULB_SCALE: [f32; 3] = [0.42, 0.42, 0.42];
pub const HELD_OFFHAND_NEON_SCALE: [f32; 3] = [0.60, 0.60, 0.60];

/// Returns the RightHand relative scale matching vanilla held bulb/neon dimensions.
pub const fn offhand_bulb_rel_scale(spec: OffhandBulbSpec) -> [f32; 3] {
    match spec {
        OffhandBulbSpec::StringLight => HELD_OFFHAND_BULB_SCALE,
        OffhandBulbSpec::Neon => HELD_OFFHAND_NEON_SCALE,
        OffhandBulbSpec::None => [1.0, 1.0, 1.0],
    }
}

const MOVE_WALKING_MODE: u8 = 1;
const MOVE_FALLING_MODE: u8 = 3;
pub const PATH_MAT_GARLAND: &str = "/Game/Meshes/Decorations/Garland/M_Garland.M_Garland";
pub const PATH_MAT_TINSEL: &str =
    "/Game/Meshes/Decorations/Tinsel/M_Tinsel_Cards_Single.M_Tinsel_Cards_Single";
pub const PATH_MAT_TINSEL_GOLD: &str =
    "/Game/Meshes/Decorations/Tinsel/M_Tinsel_Gold.M_Tinsel_Gold";
pub const PATH_MAT_STREET_LED: &str =
    "/Game/ChristmasMarket/Materials/MI_StreetLED.MI_StreetLED";

/// Upper bound for HDR linear emissive radiance on `M_Light_VertexColor` (`Color01..Color06`).
/// Vanilla `BP_Item_Cable_StringLight_C` drives `15.0..=30.0` (`style.Colors * style.LightIntensity`).
pub const HELD_BULB_HDR_MAX_CHANNEL: f32 = 100.0;
/// Default HDR boost applied when a `StringLight` palette is normalized LDR (`<= 1.05`, e.g. bots
/// or name-derived fallbacks) so remote held bulbs still emit the exact vanilla UE5 bloom halo.
pub const HELD_STRINGLIGHT_DEFAULT_HDR_BOOST: f32 = 25.0;
/// Exact vanilla `BP_Item_Cable_StringLight_C` / `BP_Item_Cable_StringLightNeon_C` `PointLight` parameters.
pub const HELD_CABLE_POINT_LIGHT_INTENSITY: f32 = 150.0;
pub const HELD_CABLE_POINT_LIGHT_RADIUS: f32 = 1000.0;
pub const HELD_CABLE_POINT_LIGHT_SOURCE_RADIUS: f32 = 86.4;
/// Warm/colored glow pool parameters for emissive held props & ornaments (`TreeLight`, `NeonHeart`, etc.).
pub const HELD_PROP_POINT_LIGHT_INTENSITY: f32 = 115.0;
pub const HELD_PROP_POINT_LIGHT_RADIUS: f32 = 720.0;
pub const HELD_PROP_POINT_LIGHT_SOURCE_RADIUS: f32 = 60.0;
pub const SFX_BOUNCE_PAD: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_Impact_BouncePad.Play_Impact_BouncePad";

/// Singleton, camera, controller, and dialogue components deactivated on every spawned remote proxy.
pub const PROXY_NEUTRALIZED_COMPONENTS: &[&str] = &[
    "BP_AutoCamComponent",
    "BP_AutoCamSource",
    "FirstPersonCamSource",
    "CustomSpringArm1",
    "ViewModeManagerComponent",
    "TrajectoryFinderComponent",
    "Ak_Camera",
    "CommandStack",
    "BP_MeadowPerceiverComponent",
    "MeadowSensed",
    "NavigationInvoker",
    "DialogueComponent",
    "CharacterVoiceComponent",
    "CharacterInteractionTrigger",
    "InteractionTrigger",
    "BP_InteractionTrigger",
];

/// All 10 verified `AnimBP_Holiday` montages in Steam Build `3419910`.
pub const ALL_PLAYER_MONTAGES: &[(AnimMontageId, &str)] = &[
    (
        AnimMontageId::Jump,
        "/Game/Blueprints/Player/Animation/Movement/JumpingFalling/Player_Jump_01_Montage.Player_Jump_01_Montage",
    ),
    (
        AnimMontageId::FallStart,
        "/Game/Blueprints/Player/Animation/Movement/JumpingFalling/PlayerAnim_FallStart_Montage.PlayerAnim_FallStart_Montage",
    ),
    (
        AnimMontageId::Throw01,
        "/Game/Blueprints/Player/Animation/Throw/Player_Throw_01_Montage.Player_Throw_01_Montage",
    ),
    (
        AnimMontageId::ThrowVar2,
        "/Game/Blueprints/Player/Animation/Throw/Player_Throw_var2_v01_Montage.Player_Throw_var2_v01_Montage",
    ),
    (
        AnimMontageId::ThrowVar3,
        "/Game/Blueprints/Player/Animation/Throw/Player_Throw_var3_v01_Montage.Player_Throw_var3_v01_Montage",
    ),
    (
        AnimMontageId::Reload,
        "/Game/Blueprints/Player/Animation/Throw/PlayerAnim_Reload_Montage.PlayerAnim_Reload_Montage",
    ),
    (
        AnimMontageId::GrabFromBag,
        "/Game/Blueprints/Player/Animation/GrabFromBag01_Montage.GrabFromBag01_Montage",
    ),
    (
        AnimMontageId::BumpFwd,
        "/Game/Blueprints/Player/Animation/Movement/Bumps/BumpFWD01_Montage.BumpFWD01_Montage",
    ),
    (
        AnimMontageId::RunChangeDir180,
        "/Game/Blueprints/Player/Animation/Movement/DirectionChanges/RunChangeDir180_v01_Montage.RunChangeDir180_v01_Montage",
    ),
    (
        AnimMontageId::RunStop,
        "/Game/Blueprints/Player/Animation/Movement/RunStartStop/PlayerRunStop01_Montage.PlayerRunStop01_Montage",
    ),
];

/// Exact verified UE5 asset path for an `AnimMontageId`.
pub fn montage_asset_path(id: AnimMontageId) -> &'static str {
    ALL_PLAYER_MONTAGES
        .iter()
        .find(|(m, _)| *m == id)
        .map(|(_, p)| *p)
        .unwrap_or(ALL_PLAYER_MONTAGES[0].1)
}

/// Resolve a UE montage asset name or path back to `AnimMontageId`.
pub fn montage_from_asset_name(name_or_path: &str) -> Option<AnimMontageId> {
    let leaf = name_or_path
        .rsplit('/')
        .next()
        .unwrap_or(name_or_path)
        .split('.')
        .next()
        .unwrap_or(name_or_path);
    for &(id, path) in ALL_PLAYER_MONTAGES {
        let p_leaf = path.rsplit('/').next().unwrap_or(path).split('.').next().unwrap_or(path);
        if p_leaf == leaf {
            return Some(id);
        }
    }
    None
}

#[inline]
pub const fn is_throw_montage(id: AnimMontageId) -> bool {
    matches!(
        id,
        AnimMontageId::Throw01 | AnimMontageId::ThrowVar2 | AnimMontageId::ThrowVar3
    )
}

/// Whitelist held-item cosmetic mesh paths to safe `/Game/` paths only.
pub fn is_valid_held_mesh_path(path: &str) -> bool {
    let trimmed = path.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 256
        && trimmed.starts_with("/Game/")
        && !trimmed.contains("..")
        && !trimmed.contains('\\')
        && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Normalizes a raw UE `UStaticMesh` object path (e.g. `StaticMesh'/Game/.../SM_X.SM_X'` or
/// `/Game/.../SM_X`) into a validated `/Game/.../Asset.Asset` load path.
pub fn normalize_held_mesh_path(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(first_quote) = s.find('\'') {
        let rest = &s[first_quote + 1..];
        if let Some(end_quote) = rest.rfind('\'') {
            s = rest[..end_quote].trim();
        }
    }
    s = s.trim_matches('"').trim();
    if !is_valid_held_mesh_path(s) {
        return None;
    }
    let leaf = s.rsplit('/').next().unwrap_or("");
    if leaf.is_empty() {
        return None;
    }
    let normalized = if leaf.contains('.') {
        s.to_string()
    } else {
        format!("{s}.{leaf}")
    };
    is_valid_held_mesh_path(&normalized).then_some(normalized)
}

/// Resolution outcome after inspecting the loaded UE5 `UObject`'s runtime `UClass` name
/// for a remote peer's cosmetic held-item mesh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldMeshResolution {
    /// Valid `USkeletalMesh`: spawn `ASkeletalMeshActor` and call `SetSkeletalMeshAsset`.
    UseSkeletal,
    /// Valid `UStaticMesh`: spawn `AStaticMeshActor` and call `SetStaticMesh`.
    UseStatic,
    /// Sway/cable held item received a missing, `StaticMesh`, or non-mesh asset; fall back
    /// to `PATH_HELD_CABLE_SK` (and verify its loaded class is `SkeletalMesh` before setting).
    FallbackCableSk,
    /// Non-sway held item received a missing or non-mesh asset (e.g. `UDA_DecorationStyle`,
    /// `MaterialInstanceConstant`, `BlueprintGeneratedClass`); skip setting mesh safely.
    RejectInvalid,
}

/// Returns `true` ONLY when `cls` names a `USkeletalMesh` asset class (stripping any
/// package prefix like `/Script/Engine.SkeletalMesh`), strictly rejecting components,
/// actors, `StaticMesh`, `DataAsset`, `DecorationStyle`, `Blueprint`, and `Material`.
pub fn is_skeletal_mesh_class_name(cls: &str) -> bool {
    let trimmed = cls.trim();
    if trimmed.is_empty() {
        return false;
    }
    let leaf = trimmed.rsplit(['.', '/']).next().unwrap_or(trimmed);
    leaf.eq_ignore_ascii_case("SkeletalMesh") || leaf.eq_ignore_ascii_case("USkeletalMesh")
}

/// Returns `true` ONLY when `cls` names a `UStaticMesh` asset class (stripping any
/// package prefix like `/Script/Engine.StaticMesh`), strictly rejecting components,
/// actors, `SkeletalMesh`, `DataAsset`, `DecorationStyle`, `Blueprint`, and `Material`.
pub fn is_static_mesh_class_name(cls: &str) -> bool {
    let trimmed = cls.trim();
    if trimmed.is_empty() {
        return false;
    }
    let leaf = trimmed.rsplit(['.', '/']).next().unwrap_or(trimmed);
    leaf.eq_ignore_ascii_case("StaticMesh") || leaf.eq_ignore_ascii_case("UStaticMesh")
}

/// Returns `true` when `cls` names a UE `UMaterialInterface` hierarchy class.
pub fn is_material_interface_class_name(cls: &str) -> bool {
    let trimmed = cls.trim();
    if trimmed.is_empty() {
        return false;
    }
    let leaf = trimmed.rsplit(['.', '/']).next().unwrap_or(trimmed);
    leaf.eq_ignore_ascii_case("MaterialInterface")
        || leaf.eq_ignore_ascii_case("UMaterialInterface")
        || leaf.eq_ignore_ascii_case("Material")
        || leaf.eq_ignore_ascii_case("UMaterial")
        || leaf.eq_ignore_ascii_case("MaterialInstance")
        || leaf.eq_ignore_ascii_case("UMaterialInstance")
        || leaf.eq_ignore_ascii_case("MaterialInstanceConstant")
        || leaf.eq_ignore_ascii_case("UMaterialInstanceConstant")
        || leaf.eq_ignore_ascii_case("MaterialInstanceDynamic")
        || leaf.eq_ignore_ascii_case("UMaterialInstanceDynamic")
}

/// Returns `true` when `cls` names a transient `UMaterialInstanceDynamic`.
pub fn is_material_instance_dynamic_class_name(cls: &str) -> bool {
    let trimmed = cls.trim();
    if trimmed.is_empty() {
        return false;
    }
    let leaf = trimmed.rsplit(['.', '/']).next().unwrap_or(trimmed);
    leaf.eq_ignore_ascii_case("MaterialInstanceDynamic")
        || leaf.eq_ignore_ascii_case("UMaterialInstanceDynamic")
}

/// Validates inbound held-item material overrides (bounded count, valid slot 0..=2,
/// unique slots, strict `/Game/` path whitelist).
pub fn is_valid_held_mat_overrides(overrides: &[(u8, String)]) -> bool {
    if overrides.len() > MAX_HELD_MAT_OVERRIDES {
        return false;
    }
    let mut seen_mask = 0u8;
    for (slot, path) in overrides {
        if *slot > MAX_HELD_MAT_SLOT || !is_valid_held_mesh_path(path) {
            return false;
        }
        let bit = 1u8 << *slot;
        if (seen_mask & bit) != 0 {
            return false;
        }
        seen_mask |= bit;
    }
    true
}

/// Sanitizes, deduplicates, and sorts held-item material overrides by slot index.
pub fn sanitize_held_mat_overrides(raw: &[(u8, String)]) -> Vec<(u8, String)> {
    let mut out: Vec<(u8, String)> = Vec::with_capacity(raw.len().min(MAX_HELD_MAT_OVERRIDES));
    let mut seen_mask = 0u8;
    for (slot, path) in raw {
        if out.len() >= MAX_HELD_MAT_OVERRIDES || *slot > MAX_HELD_MAT_SLOT {
            continue;
        }
        let bit = 1u8 << *slot;
        if (seen_mask & bit) != 0 {
            continue;
        }
        if let Some(norm) = normalize_held_mesh_path(path) {
            seen_mask |= bit;
            out.push((*slot, norm));
        }
    }
    out.sort_by_key(|(slot, _)| *slot);
    out
}

/// Pure selector combining per-slot `(slot, active_mat, default_mesh_mat)` sampled from a live
/// component with an optional `(Style) Material Override` from the decoration DataAsset.
/// Only falls back to `style_override` when the live component reported no slot-0 material
/// (preventing unused inherited DataAsset defaults like `DA_Ornament_BASE_C`'s `MI_Ornament03`
/// from overwriting custom meshes like `DS_Ornament_LunarLantern`).
pub fn select_held_mat_overrides(
    comp_slots: &[(u8, Option<String>, Option<String>)],
    style_override: Option<String>,
) -> Vec<(u8, String)> {
    let mut out: Vec<(u8, String)> = Vec::with_capacity(MAX_HELD_MAT_OVERRIDES);
    let mut seen_mask = 0u8;
    let mut has_live_slot0 = false;
    let mut default_slot0: Option<&str> = None;

    for (slot, active_opt, default_opt) in comp_slots {
        if *slot == 0 {
            if default_slot0.is_none() {
                default_slot0 = default_opt.as_deref();
            }
            if active_opt.is_some() {
                has_live_slot0 = true;
            }
        }
        if *slot > MAX_HELD_MAT_SLOT || out.len() >= MAX_HELD_MAT_OVERRIDES {
            continue;
        }
        let bit = 1u8 << *slot;
        if (seen_mask & bit) != 0 {
            continue;
        }
        if let Some(active) = active_opt.as_deref().and_then(normalize_held_mesh_path) {
            let def_norm = default_opt.as_deref().and_then(normalize_held_mesh_path);
            if def_norm.as_deref() != Some(active.as_str()) {
                seen_mask |= bit;
                out.push((*slot, active));
            }
        }
    }

    if !has_live_slot0 && (seen_mask & 1) == 0 && out.len() < MAX_HELD_MAT_OVERRIDES {
        if let Some(so) = style_override.as_deref().and_then(normalize_held_mesh_path) {
            let def0_norm = default_slot0.and_then(normalize_held_mesh_path);
            if def0_norm.as_deref() != Some(so.as_str()) {
                out.push((0, so));
            }
        }
    }

    out.sort_by_key(|(slot, _)| *slot);
    out
}

/// Returns the built-in decoration mesh fallback for vanilla DataAssets whose cooked
/// `Spawned Mesh(s)[0]` pointer is `nullptr` (specifically `DS_Prop_Star` in Steam Build 27239059).
pub fn should_repair_null_style_mesh(style_name: &str) -> Option<&'static str> {
    let leaf = style_name
        .trim()
        .rsplit(['/', '.', ':'])
        .next()
        .unwrap_or("");
    if leaf.eq_ignore_ascii_case("DS_Prop_Star") {
        Some(PATH_PROP_STAR_MESH)
    } else {
        None
    }
}

/// Pure helper selecting the first valid non-helper `/Game/` mesh path from candidate asset paths
/// (e.g. `DA_DecStyle_*::Spawned Mesh(s)` entries).
pub fn choose_held_mesh_from_candidates(candidates: &[&str]) -> Option<String> {
    for raw in candidates {
        if let Some(norm) = normalize_held_mesh_path(raw) {
            if !is_helper_or_collision_mesh_path(&norm) {
                return Some(norm);
            }
        }
    }
    None
}

/// Returns `true` only when `visual_actor`'s `RootComponent` is actually attached to a valid hand
/// socket (not an unattached world-space physics-constrained `Item_*_C` such as `Item_LanternLarge_C`,
/// whose `RelativeLocation`/`RelativeRotation` contain world coordinates and physics swing Euler
/// angles that would tilt the remote held mesh inward into the character's torso).
pub fn should_sample_root_relative_transform(attached_socket: Option<&str>) -> bool {
    attached_socket.is_some_and(|s| {
        let t = s.trim();
        !t.is_empty() && !t.eq_ignore_ascii_case("None")
    })
}

/// Returns `true` when the `RightHand`-pivoted decoration preview actor (`BP_Decoration_Prop_C`)
/// should be preferred over `EquippedItem` (`Item_*_C`). Specifically, `DS_Prop_Snowflake` uses
/// `RightHand`-pivoted `SnowFlake.SnowFlake` on `BP_Decoration_Prop_C` while `Item_Snowflake_C`
/// holds `LeftHand` marketplace `SM_Snowflake.SM_Snowflake` whose pivot hides inside the torso
/// when attached to `RightHand`.
pub fn should_prefer_hand_decoration_mesh(
    style_name: &str,
    eq_mesh: Option<&str>,
    hand_mesh: Option<&str>,
) -> bool {
    let Some(hm) = hand_mesh else {
        return false;
    };
    let s = style_name.to_ascii_lowercase();
    let h = hm.to_ascii_lowercase();
    let e = eq_mesh.unwrap_or_default().to_ascii_lowercase();
    s.contains("snowflake") || (h.contains("snowflake") && e != h)
}

fn is_skeletal_mesh_component_class_name(cls: &str) -> bool {
    let trimmed = cls.trim();
    if trimmed.is_empty() {
        return false;
    }
    let leaf = trimmed.rsplit(['.', '/']).next().unwrap_or(trimmed);
    leaf.eq_ignore_ascii_case("SkeletalMeshComponent")
        || leaf.eq_ignore_ascii_case("USkeletalMeshComponent")
}

fn is_static_mesh_component_class_name(cls: &str) -> bool {
    let trimmed = cls.trim();
    if trimmed.is_empty() {
        return false;
    }
    let leaf = trimmed.rsplit(['.', '/']).next().unwrap_or(trimmed);
    leaf.eq_ignore_ascii_case("StaticMeshComponent")
        || leaf.eq_ignore_ascii_case("UStaticMeshComponent")
}

/// Pure UClass-safe dispatch deciding how to apply a loaded held-item asset on a remote proxy.
pub fn classify_loaded_held_mesh_asset(
    uses_sway: bool,
    loaded_class_name: Option<&str>,
) -> HeldMeshResolution {
    let cls = loaded_class_name.unwrap_or("");
    if uses_sway {
        if is_skeletal_mesh_class_name(cls) {
            HeldMeshResolution::UseSkeletal
        } else {
            HeldMeshResolution::FallbackCableSk
        }
    } else if is_static_mesh_class_name(cls) {
        HeldMeshResolution::UseStatic
    } else if is_skeletal_mesh_class_name(cls) {
        HeldMeshResolution::UseSkeletal
    } else {
        HeldMeshResolution::RejectInvalid
    }
}

/// Classifies an equipped item into `HeldItemKind` using its actor class name, its
/// `DecorationStyle` data-asset name/path, and up to 6 mesh material slot names.
pub fn classify_held_style(
    class_name: &str,
    style_name: &str,
    material_names: &[String],
) -> HeldItemKind {
    let cls = class_name.to_ascii_lowercase();
    let sty = style_name.to_ascii_lowercase();
    let mats_has = |needle: &str| {
        material_names
            .iter()
            .any(|m| m.to_ascii_lowercase().contains(needle))
    };

    if cls.contains("scissor") || sty.contains("scissor") {
        return HeldItemKind::Scissors;
    }
    // Check explicit Prop / Ornament classification BEFORE cable keywords so items like
    // `DS_Prop_NeonHeart`, `DS_Prop_BigOrnament`, `DS_Prop_CandyCaneLight`, `Item_LanternLarge_C`
    // (`DS_StringLight_LanternLarge` holds a static lantern mesh, NOT `HeldCableSK`), and
    // `DS_Ornament_LunarLantern` never get misclassified as HeldCableSK lights/neon.
    if cls.contains("prop")
        || cls.contains("lanternlarge")
        || sty.contains("ds_prop_")
        || sty.contains("/props/")
    {
        return HeldItemKind::Prop;
    }
    if cls.contains("ornament") || sty.contains("ds_ornament_") || sty.contains("/ornaments/") {
        return HeldItemKind::Ornament;
    }

    if cls.contains("neon") || sty.contains("neon") || mats_has("neon") {
        return HeldItemKind::Neon;
    }
    if cls.contains("garland") || sty.contains("garland") || mats_has("garland") {
        return HeldItemKind::Garland;
    }
    if cls.contains("tinsel") || sty.contains("tinsel") || mats_has("tinsel") {
        return HeldItemKind::Tinsel;
    }
    if cls.contains("stringlight")
        || cls.contains("string_light")
        || cls.contains("cable")
        || sty.contains("stringlight")
        || sty.contains("string_light")
        || sty.contains("ds_cable_")
        || sty.contains("lantern")
        || sty.contains("bigbulb")
        || mats_has("light_vertexcolor")
        || mats_has("stringlight")
        || mats_has("cable")
    {
        return HeldItemKind::StringLight;
    }
    if sty.contains("ornament") || mats_has("ornament") {
        return HeldItemKind::Ornament;
    }
    if sty.contains("prop") || mats_has("prop") {
        return HeldItemKind::Prop;
    }
    HeldItemKind::Empty
}

/// Resolves the fallback material path for held Garland or Tinsel items when live material
/// sampling returns no slots, distinguishing Gold Tinsel (`DS_Cable_TinselGold`) from Silver.
pub fn default_garland_or_tinsel_material(
    kind: HeldItemKind,
    actor_class: &str,
    style_name: &str,
    material_names: &[String],
) -> &'static str {
    if kind == HeldItemKind::Garland {
        return PATH_MAT_GARLAND;
    }
    let is_gold = actor_class.to_ascii_lowercase().contains("gold")
        || style_name.to_ascii_lowercase().contains("gold")
        || material_names
            .iter()
            .any(|m| m.to_ascii_lowercase().contains("gold"));
    if is_gold {
        PATH_MAT_TINSEL_GOLD
    } else {
        PATH_MAT_TINSEL
    }
}

/// Sanitizes live linear RGB colors (preserving hue for HDR emissive values > 1.0 and skipping
/// uninitialized pure-black entries) and packs them cyclically into a 6-bulb palette.
pub fn pack_palette_from_colors(raw_colors: &[[f32; 3]]) -> Option<[[f32; 3]; 6]> {
    let mut valid: Vec<[f32; 3]> = Vec::with_capacity(6);
    for &rgb in raw_colors {
        if !rgb.iter().all(|c| c.is_finite()) {
            continue;
        }
        let r = rgb[0].max(0.0);
        let g = rgb[1].max(0.0);
        let b = rgb[2].max(0.0);
        if r + g + b <= 0.001 {
            continue;
        }
        let max_c = r.max(g).max(b);
        let norm = if max_c > 1.0 {
            [r / max_c, g / max_c, b / max_c]
        } else {
            [r, g, b]
        };
        valid.push(norm);
        if valid.len() == 6 {
            break;
        }
    }
    if valid.is_empty() {
        return None;
    }
    let mut out = [[0.0f32; 3]; 6];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = valid[i % valid.len()];
    }
    Some(out)
}

/// Packs live linear RGB colors into a 6-bulb palette while PRESERVING HDR emissive radiance
/// (`> 1.0`, e.g. `15.0..=30.0` from `MID_M_Light_VertexColor::Color01..Color06`) so remote held
/// string lights produce the exact same UE5 bloom halo as local held lights.
pub fn pack_hdr_palette_from_colors(raw_colors: &[[f32; 3]]) -> Option<[[f32; 3]; 6]> {
    let mut valid: Vec<[f32; 3]> = Vec::with_capacity(6);
    for &rgb in raw_colors {
        if !rgb.iter().all(|c| c.is_finite()) {
            continue;
        }
        let r = rgb[0].clamp(0.0, HELD_BULB_HDR_MAX_CHANNEL);
        let g = rgb[1].clamp(0.0, HELD_BULB_HDR_MAX_CHANNEL);
        let b = rgb[2].clamp(0.0, HELD_BULB_HDR_MAX_CHANNEL);
        if r + g + b <= 0.001 {
            continue;
        }
        valid.push([r, g, b]);
        if valid.len() == 6 {
            break;
        }
    }
    if valid.is_empty() {
        return None;
    }
    let mut out = [[0.0f32; 3]; 6];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = valid[i % valid.len()];
    }
    Some(out)
}

/// Converts a 6-bulb palette to HDR linear emissive radiance for `M_Light_VertexColor`.
/// Already-HDR palettes (`max_channel > 1.05`) are preserved verbatim (clamped to
/// `HELD_BULB_HDR_MAX_CHANNEL`); LDR `[0..1]` palettes (e.g. name fallbacks or bot peers)
/// are boosted by `HELD_STRINGLIGHT_DEFAULT_HDR_BOOST` (`25.0`) to match vanilla bloom.
pub fn effective_hdr_bulb_palette(palette: &[[f32; 3]; 6]) -> [[f32; 3]; 6] {
    let max_c = palette
        .iter()
        .flat_map(|rgb| rgb.iter())
        .copied()
        .filter(|c| c.is_finite())
        .fold(0.0f32, f32::max);
    let gain = if max_c > 1.05 {
        1.0
    } else {
        HELD_STRINGLIGHT_DEFAULT_HDR_BOOST
    };
    palette.map(|rgb| {
        [
            sanitize_hdr_rgb_f32(rgb[0] * gain),
            sanitize_hdr_rgb_f32(rgb[1] * gain),
            sanitize_hdr_rgb_f32(rgb[2] * gain),
        ]
    })
}

/// Desired remote proxy `APointLight` glow pool parameters for a held item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeldGlowLightSpec {
    pub color: [f32; 3],
    pub intensity: f32,
    pub attenuation_radius: f32,
    pub source_radius: f32,
}

/// Computes normalized chromaticity (`peak == 1.0`) from a 6-bulb palette for `PointLight::LightColor`.
fn average_palette_chromaticity(palette: &[[f32; 3]; 6]) -> [f32; 3] {
    let mut sum = [0.0f32; 3];
    let mut count = 0.0f32;
    for rgb in palette {
        if !rgb.iter().all(|c| c.is_finite()) {
            continue;
        }
        let r = rgb[0].max(0.0);
        let g = rgb[1].max(0.0);
        let b = rgb[2].max(0.0);
        let m = r.max(g).max(b);
        if m > 0.001 {
            sum[0] += r / m;
            sum[1] += g / m;
            sum[2] += b / m;
            count += 1.0;
        }
    }
    if count <= 0.0 {
        return [1.0, 0.78, 0.35];
    }
    let avg = [sum[0] / count, sum[1] / count, sum[2] / count];
    let peak = avg[0].max(avg[1]).max(avg[2]).max(0.001);
    [
        (avg[0] / peak).clamp(0.0, 1.0),
        (avg[1] / peak).clamp(0.0, 1.0),
        (avg[2] / peak).clamp(0.0, 1.0),
    ]
}

/// Derives the remote proxy `PointLight` glow pool specification for any held item.
/// Returns `None` for non-emissive items (`Empty`, `Scissors`, `Garland`, `Tinsel`, non-glowing props/baubles).
pub fn derive_held_glow_light_spec(
    kind: HeldItemKind,
    mesh_path: Option<&str>,
    bulb_palette: Option<&[[f32; 3]; 6]>,
    is_neon: bool,
) -> Option<HeldGlowLightSpec> {
    if is_neon || kind == HeldItemKind::Neon {
        return Some(HeldGlowLightSpec {
            color: [1.0, 0.15, 0.85],
            intensity: HELD_CABLE_POINT_LIGHT_INTENSITY,
            attenuation_radius: HELD_CABLE_POINT_LIGHT_RADIUS,
            source_radius: HELD_CABLE_POINT_LIGHT_SOURCE_RADIUS,
        });
    }
    match kind {
        HeldItemKind::Neon => unreachable!(),
        HeldItemKind::StringLight => {
            let color = bulb_palette
                .map(average_palette_chromaticity)
                .unwrap_or([1.0, 0.78, 0.35]);
            Some(HeldGlowLightSpec {
                color,
                intensity: HELD_CABLE_POINT_LIGHT_INTENSITY,
                attenuation_radius: HELD_CABLE_POINT_LIGHT_RADIUS,
                source_radius: HELD_CABLE_POINT_LIGHT_SOURCE_RADIUS,
            })
        }
        HeldItemKind::Prop | HeldItemKind::Ornament => {
            let m = mesh_path.unwrap_or_default().to_ascii_lowercase();
            if m.contains("lanternlarge") {
                return Some(HeldGlowLightSpec {
                    color: [1.0, 0.44, 0.14],
                    intensity: HELD_CABLE_POINT_LIGHT_INTENSITY,
                    attenuation_radius: HELD_CABLE_POINT_LIGHT_RADIUS,
                    source_radius: HELD_CABLE_POINT_LIGHT_SOURCE_RADIUS,
                });
            }
            let color = if m.contains("heartneon") {
                Some([1.0, 0.22, 0.65])
            } else if m.contains("candycaneglow") {
                Some([1.0, 0.24, 0.20])
            } else if m.contains("treelight02") {
                Some([0.12, 1.0, 0.22])
            } else if m.contains("sm_treelight") {
                Some([1.0, 0.86, 0.50])
            } else if m.contains("sm_starlight") {
                Some([1.0, 0.90, 0.32])
            } else if m.contains("snowflake") {
                Some([0.45, 0.88, 1.0])
            } else if m.contains("sm_ornamentlight") {
                Some([1.0, 0.28, 0.18])
            } else if m.contains("lanternfix") {
                Some([1.0, 0.72, 0.30])
            } else if m.contains("/star/star") || m.ends_with(".star") {
                Some([1.0, 0.85, 0.22])
            } else if m.contains("menorah") {
                Some([1.0, 0.76, 0.28])
            } else {
                None
            };
            color.map(|c| HeldGlowLightSpec {
                color: c,
                intensity: HELD_PROP_POINT_LIGHT_INTENSITY,
                attenuation_radius: HELD_PROP_POINT_LIGHT_RADIUS,
                source_radius: HELD_PROP_POINT_LIGHT_SOURCE_RADIUS,
            })
        }
        HeldItemKind::Empty
        | HeldItemKind::Scissors
        | HeldItemKind::Garland
        | HeldItemKind::Tinsel => None,
    }
}

/// Derives an accurate 6-color linear RGB bulb palette from a `DecorationStyle` asset name or
/// material slot names when direct color properties are absent.
pub fn derive_palette_from_style_name(
    style_name: &str,
    material_names: &[String],
) -> Option<[[f32; 3]; 6]> {
    let mut combined = style_name.to_ascii_lowercase();
    for m in material_names {
        combined.push(' ');
        combined.push_str(&m.to_ascii_lowercase());
    }
    if combined.trim().is_empty() {
        return None;
    }
    let repeat_1 = |c: [f32; 3]| [c; 6];
    let alt_2 = |a: [f32; 3], b: [f32; 3]| [a, b, a, b, a, b];

    if combined.contains("redgreen") || (combined.contains("red") && combined.contains("green")) {
        Some(alt_2([1.0, 0.14, 0.12], [0.12, 0.88, 0.24]))
    } else if combined.contains("warmwhite")
        || combined.contains("warm_white")
        || combined.contains("warm")
        || combined.contains("vintage")
    {
        Some([
            [1.0, 0.78, 0.42],
            [1.0, 0.74, 0.36],
            [1.0, 0.80, 0.46],
            [1.0, 0.76, 0.40],
            [1.0, 0.78, 0.42],
            [1.0, 0.75, 0.38],
        ])
    } else if combined.contains("coolwhite")
        || combined.contains("cool_white")
        || combined.contains("whiteflicker")
        || combined.contains("white_flicker")
        || combined.contains("icicle")
    {
        Some(repeat_1([0.82, 0.92, 1.0]))
    } else if combined.contains("neon") {
        Some(alt_2([1.0, 0.12, 0.78], [0.12, 0.92, 1.0]))
    } else if combined.contains("blue") {
        Some(repeat_1([0.12, 0.46, 1.0]))
    } else if combined.contains("red") {
        Some(repeat_1([1.0, 0.12, 0.12]))
    } else if combined.contains("green") {
        Some(repeat_1([0.12, 0.88, 0.24]))
    } else if combined.contains("orange") {
        Some(repeat_1([1.0, 0.48, 0.08]))
    } else if combined.contains("pink") || combined.contains("heart") {
        Some(repeat_1([1.0, 0.28, 0.68]))
    } else if combined.contains("purple") || combined.contains("violet") {
        Some(repeat_1([0.66, 0.20, 1.0]))
    } else if combined.contains("gold") || combined.contains("yellow") || combined.contains("star") {
        Some(repeat_1([1.0, 0.84, 0.18]))
    } else if combined.contains("lantern") {
        Some(alt_2([1.0, 0.56, 0.16], [1.0, 0.28, 0.14]))
    } else if combined.contains("garland") {
        Some(alt_2([0.14, 0.52, 0.20], [1.0, 0.80, 0.28]))
    } else if combined.contains("tinsel") {
        Some(alt_2([0.86, 0.92, 1.0], [0.72, 0.84, 0.98]))
    } else if combined.contains("multicolor") || combined.contains("bigbulb") {
        Some(DEFAULT_STRING_LIGHT_PALETTE)
    } else if combined.contains("white") {
        Some(repeat_1([0.98, 0.96, 0.90]))
    } else {
        None
    }
}

/// Computes the 6-bulb palette for cable/light held items using live reflected colors first,
/// style/material keywords second, and `DEFAULT_STRING_LIGHT_PALETTE` only as a final fallback.
pub fn derive_held_bulb_palette(
    kind: HeldItemKind,
    raw_colors: &[[f32; 3]],
    style_name: &str,
    material_names: &[String],
) -> Option<[[f32; 3]; 6]> {
    if !matches!(
        kind,
        HeldItemKind::StringLight
            | HeldItemKind::Neon
            | HeldItemKind::Garland
            | HeldItemKind::Tinsel
    ) {
        return None;
    }
    if let Some(live) = pack_palette_from_colors(raw_colors) {
        return Some(live);
    }
    if let Some(styled) = derive_palette_from_style_name(style_name, material_names) {
        return Some(styled);
    }
    match kind {
        HeldItemKind::Neon => derive_palette_from_style_name("neon", &[]),
        HeldItemKind::Garland => derive_palette_from_style_name("garland", &[]),
        HeldItemKind::Tinsel => derive_palette_from_style_name("tinsel", &[]),
        HeldItemKind::StringLight => Some(DEFAULT_STRING_LIGHT_PALETTE),
        _ => None,
    }
}

/// Computes outgoing local `PlayerPose::flags`, setting `pose_flags::IS_HIDDEN_IN_SCENE` whenever
/// the local player is in a shared cutscene, local personal scene, or wardrobe preview.
#[inline]
pub fn compute_local_pose_flags(
    base_flags: u8,
    cutscene_hidden: bool,
    wardrobe_hidden: bool,
) -> u8 {
    if cutscene_hidden || wardrobe_hidden {
        base_flags | pose_flags::IS_HIDDEN_IN_SCENE
    } else {
        base_flags & !pose_flags::IS_HIDDEN_IN_SCENE
    }
}

/// Pure guard deciding whether an intercepted `PlayDialogueFromID` or `CharacterInteracted`
/// event belongs to a registered remote proxy actor or any of its owned components.
pub fn should_suppress_proxy_dialogue_event(
    func_name: &str,
    obj_addr: usize,
    outer_addrs: &[usize],
    proxy_addrs: &[usize],
) -> bool {
    if !matches!(func_name, "PlayDialogueFromID" | "CharacterInteracted") {
        return false;
    }
    if obj_addr == 0 || proxy_addrs.is_empty() {
        return false;
    }
    if proxy_addrs.contains(&obj_addr) {
        return true;
    }
    outer_addrs
        .iter()
        .any(|&outer| outer != 0 && proxy_addrs.contains(&outer))
}

fn trace_dialogue_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LUTT_TRACE_DIALOGUE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

/// Selects the skeletal mesh hand socket that remote held tethers & throw launches should anchor
/// to on a remote proxy. Live vanilla `BP_Decoration_Cable_C::EndSphere` attaches directly to
/// `CharacterMesh0:RightHand` (`dist = 0.13 cm`, `dz = -9.4 cm` below capsule center) while the
/// coiled spool (`HeldCableSK`) hangs from `LeftHand`; anchoring the tether to `RightHand` keeps
/// the rope on the throwing hand at waist height without cutting through the proxy's shoulder/back.
pub fn preferred_tether_hand_socket(held_socket: &str, held_kind: HeldItemKind) -> &'static str {
    let norm = normalize_hand_socket(held_socket);
    match held_kind {
        HeldItemKind::StringLight
        | HeldItemKind::Neon
        | HeldItemKind::Garland
        | HeldItemKind::Tinsel => "RightHand",
        _ => {
            if norm == "LeftHand" {
                "LeftHand"
            } else {
                "RightHand"
            }
        }
    }
}

/// Validates a live skeletal hand socket world location against the peer's capsule center.
pub fn validate_proxy_hand_socket_pos(
    socket_pos: [f32; 3],
    peer_pos: [f32; 3],
) -> Option<[f32; 3]> {
    if !is_valid_world_pos(socket_pos) || !is_valid_world_pos(peer_pos) {
        return None;
    }
    if socket_pos[0].abs() < 1e-3 && socket_pos[1].abs() < 1e-3 && socket_pos[2].abs() < 1e-3 {
        return None;
    }
    let dx = socket_pos[0] - peer_pos[0];
    let dy = socket_pos[1] - peer_pos[1];
    let dz = socket_pos[2] - peer_pos[2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    if !dist_sq.is_finite() || dist_sq > MAX_VALID_HAND_SOCKET_DIST_CM * MAX_VALID_HAND_SOCKET_DIST_CM
    {
        return None;
    }
    Some(socket_pos)
}

/// Waist-height fallback hand origin used when no live skeletal socket location is cached yet.
pub fn fallback_peer_throw_hand_origin(peer_pos: [f32; 3], yaw_deg: f32) -> Option<[f32; 3]> {
    if !is_valid_world_pos(peer_pos) || !yaw_deg.is_finite() {
        return None;
    }
    let rad = yaw_deg.to_radians();
    let hand = [
        peer_pos[0] + rad.cos() * FALLBACK_THROW_HAND_FORWARD_CM,
        peer_pos[1] + rad.sin() * FALLBACK_THROW_HAND_FORWARD_CM,
        peer_pos[2] + FALLBACK_THROW_HAND_Z_OFFSET_CM,
    ];
    is_valid_world_pos(hand).then_some(hand)
}

/// Prefer hand sockets (`LeftHand` / `RightHand`) over `ObjectLeft` / `ObjectRight`.
pub fn normalize_hand_socket(raw: &str) -> String {
    match raw.trim() {
        "LeftHand" | "ObjectLeft" => "LeftHand".to_string(),
        "RightHand" | "ObjectRight" | "" => "RightHand".to_string(),
        other if other.len() <= 32 && other.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
            other.to_string()
        }
        _ => "RightHand".to_string(),
    }
}

/// Live proxy world-space nametag anchor (`+115 cm` Z head offset).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProxyNametagPos {
    pub peer_id: PeerId,
    pub world_pos: [f32; 3],
    pub zone: String,
    pub visible: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProxyPeerTelemetry {
    pub peer_id: PeerId,
    pub zone: String,
    pub settled: bool,
    pub spawned: bool,
    pub hidden: bool,
    pub pos: [f32; 3],
    pub yaw_deg: f32,
    pub vel: [f32; 3],
    pub flags: u8,
    pub aim_pitch_deg: f32,
    pub held_kind: String,
    pub held_mesh_path: Option<String>,
    pub held_socket: String,
    pub held_scale: [f32; 3],
    pub held_mat_overrides: Vec<(u8, String)>,
    pub held_glow_active: bool,
    pub held_sway_deg: f32,
    pub bike_attached: bool,
    pub last_montage: Option<AnimMontageId>,
    pub interp_delay_ms: f32,
    pub outfit_applied: bool,
    pub snap_count: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProxySyncSnapshot {
    pub in_session: bool,
    pub local_peer_id: PeerId,
    pub head_bounce_enabled: bool,
    pub local_zone: String,
    pub local_settled: bool,
    pub cutscene_hidden: bool,
    pub wardrobe_hidden: bool,
    pub local_pos: Option<[f32; 3]>,
    pub local_yaw_deg: f32,
    pub local_vel: [f32; 3],
    pub local_held_kind: String,
    pub local_held_mesh_path: Option<String>,
    pub local_held_scale: [f32; 3],
    pub local_held_mat_overrides: Vec<(u8, String)>,
    pub active_proxy_count: usize,
    pub spawned_ue_proxy_count: usize,
    pub poses_sent: u64,
    pub poses_received: u64,
    pub anim_events_sent: u64,
    pub anim_events_received: u64,
    pub held_items_sent: u64,
    pub held_items_received: u64,
    pub bounce_pads_sent: u64,
    pub bounce_pads_received: u64,
    pub head_bounces_triggered: u64,
    pub pe_suppressed_possess: u64,
    pub pe_suppressed_clothing_reg: u64,
    pub pe_suppressed_convo_reg: u64,
    pub pe_suppressed_proxy_tick: u64,
    pub suppressed_proxy_dialogue_calls: u64,
    pub unsafe_proxy_drops: u64,
    pub rejected_invalid_held_meshes: u64,
    pub peers: Vec<ProxyPeerTelemetry>,
}

// ---------------------------------------------------------------------------
// Quantization, Adaptive 70-100ms Interpolation, Spring Sway & Head-Bounce Math
// ---------------------------------------------------------------------------

#[inline]
pub fn normalize_angle_deg(mut deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    deg %= 360.0;
    if deg >= 180.0 {
        deg -= 360.0;
    } else if deg < -180.0 {
        deg += 360.0;
    }
    deg
}

#[inline]
pub fn yaw_deg_to_i16(deg: f32) -> i16 {
    let norm = normalize_angle_deg(deg);
    ((norm / 180.0) * 32767.0).round().clamp(-32767.0, 32767.0) as i16
}

#[inline]
pub fn yaw_i16_to_deg(v: i16) -> f32 {
    (v as f32 / 32767.0) * 180.0
}

#[inline]
pub fn lerp_angle_deg(a: f32, b: f32, t: f32) -> f32 {
    let t_safe = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let diff = normalize_angle_deg(b - a);
    normalize_angle_deg(a + diff * t_safe)
}

/// World-coordinate bound (100 km in cm) rejecting `NaN`, `Inf`, and out-of-range coordinates.
pub const MAX_WORLD_COORD_CM: f32 = 1.0e7;
/// Delayed re-attach pass (250 ms) after a remote proxy swaps its `Body` coat slot.
pub const COAT_SWAP_HELD_REATTACH_DELAY_SECS: f32 = 0.25;

#[inline]
pub fn is_valid_vec3_bounded(v: [f32; 3], max_abs: f32) -> bool {
    v.iter().all(|c| c.is_finite() && c.abs() <= max_abs)
}

#[inline]
pub fn is_valid_world_pos(pos: [f32; 3]) -> bool {
    is_valid_vec3_bounded(pos, MAX_WORLD_COORD_CM)
}

#[inline]
pub fn is_valid_held_scale(s: [f32; 3]) -> bool {
    s.iter()
        .all(|c| c.is_finite() && *c >= 0.0 && *c <= HELD_SCALE_WIRE_MAX)
}

#[inline]
pub fn quantize_held_scale(s: [f32; 3]) -> [f32; 3] {
    [
        ((s[0].clamp(HELD_SCALE_MIN, HELD_SCALE_MAX)) * 100.0).round() / 100.0,
        ((s[1].clamp(HELD_SCALE_MIN, HELD_SCALE_MAX)) * 100.0).round() / 100.0,
        ((s[2].clamp(HELD_SCALE_MIN, HELD_SCALE_MAX)) * 100.0).round() / 100.0,
    ]
}

/// Sanitizes an inbound wire `rel_scale`: zero/sub-minimum sentinels fall back to `fallback`,
/// while finite positive scales are clamped into `[HELD_SCALE_MIN, HELD_SCALE_MAX]`.
#[inline]
pub fn sanitize_held_scale(raw: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    if raw
        .iter()
        .all(|c| c.is_finite() && *c >= HELD_SCALE_MIN && *c <= HELD_SCALE_WIRE_MAX)
    {
        [
            raw[0].clamp(HELD_SCALE_MIN, HELD_SCALE_MAX),
            raw[1].clamp(HELD_SCALE_MIN, HELD_SCALE_MAX),
            raw[2].clamp(HELD_SCALE_MIN, HELD_SCALE_MAX),
        ]
    } else {
        fallback
    }
}

/// Composes a component attachment scale chain `[root_scale, ..., child_mesh_scale]` into a single
/// clamped & quantized relative scale so child `StaticMeshComponent`/`SkeletalMeshComponent` scaling
/// is preserved 1:1 on remote proxies.
pub fn compose_held_rel_scale(chain_scales: &[[f32; 3]], fallback: [f32; 3]) -> [f32; 3] {
    let mut acc = [1.0f32; 3];
    let mut any_valid = false;
    for &sc in chain_scales {
        if sc
            .iter()
            .all(|c| c.is_finite() && *c > 0.005 && *c <= 20.0)
        {
            acc[0] *= sc[0];
            acc[1] *= sc[1];
            acc[2] *= sc[2];
            any_valid = true;
        }
    }
    if any_valid && acc.iter().all(|c| c.is_finite() && *c > 0.005) {
        quantize_held_scale(acc)
    } else {
        fallback
    }
}

/// Computes exact hand-socket-relative scale from a visible mesh component's world scale and the
/// local character mesh's hand socket world scale (`comp_world_scale / socket_world_scale`).
pub fn ratio_world_scale_to_socket(
    comp_world_scale: [f32; 3],
    socket_world_scale: [f32; 3],
) -> Option<[f32; 3]> {
    if !comp_world_scale
        .iter()
        .all(|c| c.is_finite() && *c > 0.005 && *c <= 20.0)
        || !socket_world_scale
            .iter()
            .all(|c| c.is_finite() && *c > 0.005 && *c <= 20.0)
    {
        return None;
    }
    let ratio = [
        comp_world_scale[0] / socket_world_scale[0],
        comp_world_scale[1] / socket_world_scale[1],
        comp_world_scale[2] / socket_world_scale[2],
    ];
    if ratio.iter().all(|c| c.is_finite() && *c > 0.005 && *c <= 10.0) {
        Some(quantize_held_scale(ratio))
    } else {
        None
    }
}

/// Validates inbound proxy network messages against `NaN`/`Inf`/out-of-bounds payloads before
/// local application or Host relay.
pub fn is_valid_proxy_net_message(msg: &NetMessage) -> bool {
    match msg {
        NetMessage::PlayerPose(pose) => is_valid_world_pos(pose.pos),
        NetMessage::PlayerHeldItem {
            rel_pos,
            rel_rot,
            rel_scale,
            bulb_palette,
            mat_overrides,
            ..
        } => {
            is_valid_vec3_bounded(*rel_pos, MAX_WORLD_COORD_CM)
                && is_valid_vec3_bounded(*rel_rot, MAX_WORLD_COORD_CM)
                && is_valid_held_scale(*rel_scale)
                && is_valid_held_mat_overrides(mat_overrides)
                && bulb_palette.as_ref().is_none_or(|pal| {
                    pal.iter()
                        .all(|rgb| rgb.iter().all(|c| c.is_finite()))
                })
        }
        NetMessage::PlayerAnimEvent { play_rate, .. } => play_rate.is_finite(),
        NetMessage::WorldBouncePad { pad_pos_cm, .. } => pad_pos_cm
            .iter()
            .all(|&c| c.unsigned_abs() <= MAX_WORLD_COORD_CM as u32),
        _ => true,
    }
}

#[inline]
fn sanitize_hdr_rgb_f32(c: f32) -> f32 {
    if c.is_finite() {
        c.clamp(0.0, HELD_BULB_HDR_MAX_CHANNEL)
    } else {
        0.0
    }
}

#[inline]
pub fn vel_f32_to_i16(vel: [f32; 3]) -> [i16; 3] {
    let conv = |v: f32| -> i16 {
        if v.is_finite() {
            v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
        } else {
            0
        }
    };
    [conv(vel[0]), conv(vel[1]), conv(vel[2])]
}

#[inline]
pub fn vel_i16_to_f32(vel: [i16; 3]) -> [f32; 3] {
    [vel[0] as f32, vel[1] as f32, vel[2] as f32]
}

#[inline]
pub fn pitch_deg_to_i8(deg: f32) -> i8 {
    if !deg.is_finite() {
        return 0;
    }
    ((deg.clamp(-90.0, 90.0) / 90.0) * 127.0).round() as i8
}

#[inline]
pub fn pitch_i8_to_deg(v: i8) -> f32 {
    (v as f32 / 127.0) * 90.0
}

/// Clamp horizontal velocity below `15 cm/s` to zero for crisp `AnimBP_Holiday` idle transitions.
#[inline]
pub fn clamp_idle_horizontal_vel(vel: [f32; 3]) -> [f32; 3] {
    if !vel.iter().all(|c| c.is_finite()) {
        return [0.0, 0.0, 0.0];
    }
    let horiz = (vel[0] * vel[0] + vel[1] * vel[1]).sqrt();
    if horiz < IDLE_VEL_CLAMP_CM_S {
        [0.0, 0.0, vel[2]]
    } else {
        vel
    }
}

#[inline]
pub fn dist3_cm(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[inline]
pub fn quat_from_yaw_deg(yaw_deg: f32) -> FQuat {
    let half = (yaw_deg as f64).to_radians() * 0.5;
    FQuat {
        x: 0.0,
        y: 0.0,
        z: half.sin(),
        w: half.cos(),
    }
}

/// Pure cylinder test for optional Co-op Head-Bounce (`dz in [45, 95]cm`, `dxy < 45cm`, `vz < -80cm/s`).
#[inline]
pub fn check_head_bounce_collision(
    local_pos: [f32; 3],
    local_vel: [f32; 3],
    proxy_pos: [f32; 3],
) -> bool {
    let dz = local_pos[2] - proxy_pos[2];
    let dx = local_pos[0] - proxy_pos[0];
    let dy = local_pos[1] - proxy_pos[1];
    let dxy = (dx * dx + dy * dy).sqrt();
    (HEAD_BOUNCE_DZ_MIN_CM..=HEAD_BOUNCE_DZ_MAX_CM).contains(&dz)
        && dxy < HEAD_BOUNCE_DXY_MAX_CM
        && local_vel[2] < HEAD_BOUNCE_VZ_MAX_CM_S
}

#[derive(Debug, Clone, Copy)]
struct PoseSample {
    recv_time: f64,
    sample_t: f64,
    pos: [f32; 3],
    yaw_deg: f32,
    vel: [f32; 3],
    flags: u8,
    aim_pitch_deg: f32,
}

#[derive(Debug, Clone)]
struct PoseInterpBuffer {
    samples: VecDeque<PoseSample>,
    interp_delay_secs: f64,
    jitter_ema_secs: f64,
    interval_ema_secs: f64,
    last_interval_secs: f64,
    render_t: Option<f64>,
    last_eval_now: Option<f64>,
    snap_count: u64,
}

impl Default for PoseInterpBuffer {
    fn default() -> Self {
        Self {
            samples: VecDeque::with_capacity(24),
            interp_delay_secs: INTERP_DELAY_DEFAULT_SECS,
            jitter_ema_secs: 0.012,
            interval_ema_secs: POSE_ACTIVE_INTERVAL_SECS as f64,
            last_interval_secs: POSE_ACTIVE_INTERVAL_SECS as f64,
            render_t: None,
            last_eval_now: None,
            snap_count: 0,
        }
    }
}

#[inline]
fn hermite_pos_and_vel(
    p0: [f32; 3],
    v0: [f32; 3],
    p1: [f32; 3],
    v1: [f32; 3],
    span: f32,
    t: f32,
) -> ([f32; 3], [f32; 3]) {
    let d = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let seg_len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let lerp_pos = [p0[0] + d[0] * t, p0[1] + d[1] * t, p0[2] + d[2] * t];
    let lerp_vel = [
        v0[0] + (v1[0] - v0[0]) * t,
        v0[1] + (v1[1] - v0[1]) * t,
        v0[2] + (v1[2] - v0[2]) * t,
    ];
    if seg_len < 0.5 || span < 1e-3 {
        return (lerp_pos, lerp_vel);
    }

    // Clamp endpoint tangents against overshoot on abrupt stops or sharp 180-deg reversals.
    let clamp_tangent = |v: [f32; 3]| -> [f32; 3] {
        let m = [v[0] * span, v[1] * span, v[2] * span];
        let dot = m[0] * d[0] + m[1] * d[1] + m[2] * d[2];
        if dot < 0.0 {
            // Velocity opposes segment displacement (e.g. reversal): dampen to chord direction.
            return [d[0] * 0.5, d[1] * 0.5, d[2] * 0.5];
        }
        let m_len = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt();
        let max_m = seg_len * 1.45;
        if m_len > max_m && m_len > 1e-4 {
            let s = max_m / m_len;
            [m[0] * s, m[1] * s, m[2] * s]
        } else {
            m
        }
    };

    let m0 = clamp_tangent(v0);
    let m1 = clamp_tangent(v1);
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;

    let dh00 = 6.0 * t2 - 6.0 * t;
    let dh10 = 3.0 * t2 - 4.0 * t + 1.0;
    let dh01 = -6.0 * t2 + 6.0 * t;
    let dh11 = 3.0 * t2 - 2.0 * t;

    let mut pos = [0.0f32; 3];
    let mut deriv = [0.0f32; 3];
    for k in 0..3 {
        pos[k] = h00 * p0[k] + h10 * m0[k] + h01 * p1[k] + h11 * m1[k];
        deriv[k] = (dh00 * p0[k] + dh10 * m0[k] + dh01 * p1[k] + dh11 * m1[k]) / span;
    }
    // Blend analytic Hermite derivative with interpolated network velocity so AnimBP foot speed
    // tracks actual ground travel 1:1 without noise.
    let vel = [
        deriv[0] * 0.65 + lerp_vel[0] * 0.35,
        deriv[1] * 0.65 + lerp_vel[1] * 0.35,
        deriv[2] * 0.65 + lerp_vel[2] * 0.35,
    ];
    (pos, vel)
}

impl PoseInterpBuffer {
    fn push(&mut self, recv_time: f64, pose: &PlayerPose) {
        if !recv_time.is_finite() || !is_valid_world_pos(pose.pos) {
            return;
        }
        let vel = vel_i16_to_f32(pose.vel);
        let sample_t = if let Some(prev) = self.samples.back().copied() {
            let raw_dt = (recv_time - prev.recv_time).max(0.0);
            if raw_dt.is_finite() && raw_dt > 0.001 && raw_dt < 0.40 {
                let jitter = (raw_dt - self.last_interval_secs).abs();
                self.jitter_ema_secs = self.jitter_ema_secs * 0.8 + jitter * 0.2;
                self.interval_ema_secs = self.interval_ema_secs * 0.85 + raw_dt * 0.15;
                self.last_interval_secs = raw_dt;
                // Adaptive 65..120ms delay based on smoothed packet interval + jitter headroom.
                let raw_target = self.interval_ema_secs * 1.6 + self.jitter_ema_secs * 2.2;
                let target = if raw_target.is_finite() {
                    raw_target.clamp(INTERP_DELAY_MIN_SECS, INTERP_DELAY_MAX_SECS)
                } else {
                    INTERP_DELAY_DEFAULT_SECS
                };
                self.interp_delay_secs = self.interp_delay_secs * 0.90 + target * 0.10;
            }
            let dist = dist3_cm(prev.pos, pose.pos) as f64;
            if dist > TELEPORT_SNAP_DISTANCE_CM as f64 {
                recv_time.max(prev.sample_t + 0.001)
            } else {
                // Reconstruct a de-jittered kinematic timestamp so same-tick UDP packet bursts or
                // receiver frame-boundary quantization never create 2x velocity surges or stalls.
                let prev_spd = ((prev.vel[0] * prev.vel[0]
                    + prev.vel[1] * prev.vel[1]
                    + prev.vel[2] * prev.vel[2]) as f64)
                    .sqrt();
                let cur_spd = ((vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2]) as f64).sqrt();
                let avg_spd = 0.5 * (prev_spd + cur_spd);
                let kin_dt = if avg_spd > 40.0 && dist > 1.0 {
                    Some(dist / avg_spd)
                } else {
                    None
                };
                let base_dt = match kin_dt {
                    Some(kdt) if (0.012..=0.160).contains(&kdt) => kdt,
                    _ if (0.012..=0.250).contains(&raw_dt) => raw_dt,
                    _ => self.interval_ema_secs.clamp(0.020, 0.100),
                };
                let candidate_t = prev.sample_t + base_dt;
                let phase_err = recv_time - candidate_t;
                if phase_err.abs() > 0.35 {
                    recv_time.max(prev.sample_t + 0.016)
                } else {
                    let pull = phase_err.clamp(-base_dt * 0.12, base_dt * 0.12);
                    (candidate_t + pull).max(prev.sample_t + 0.012)
                }
            }
        } else {
            recv_time
        };

        if self.samples.len() >= 24 {
            self.samples.pop_front();
        }
        self.samples.push_back(PoseSample {
            recv_time,
            sample_t,
            pos: pose.pos,
            yaw_deg: yaw_i16_to_deg(pose.yaw_i16),
            vel,
            flags: pose.flags,
            aim_pitch_deg: pitch_i8_to_deg(pose.aim_pitch_i8),
        });
    }

    fn advance_render_time(&mut self, now_secs: f64) -> f64 {
        let target = now_secs - self.interp_delay_secs;
        let next = match (self.render_t, self.last_eval_now) {
            (Some(cur), Some(prev_now)) if now_secs >= prev_now => {
                let dt_eval = (now_secs - prev_now).clamp(0.0, 0.10);
                let err = target - cur;
                if err.abs() > 0.25 {
                    target
                } else {
                    // Strictly monotonic playback clock: slew gently (+/-12%) toward target delay
                    // so adaptive delay growth NEVER steps render_t backward for a frame.
                    let rate = (1.0 + err * 3.0).clamp(0.88, 1.12);
                    cur + dt_eval * rate
                }
            }
            _ => target,
        };
        self.render_t = Some(next);
        self.last_eval_now = Some(now_secs);
        next
    }

    fn evaluate(&mut self, now_secs: f64) -> Option<([f32; 3], f32, [f32; 3], u8, f32, bool)> {
        if !now_secs.is_finite() {
            return None;
        }
        let len = self.samples.len();
        if len == 0 {
            return None;
        }
        if len == 1 {
            let s = self.samples[0];
            let _ = self.advance_render_time(now_secs);
            return Some((
                s.pos,
                s.yaw_deg,
                clamp_idle_horizontal_vel(s.vel),
                s.flags,
                s.aim_pitch_deg,
                false,
            ));
        }

        let render_t = self.advance_render_time(now_secs);
        let first = self.samples[0];
        if render_t <= first.sample_t {
            return Some((
                first.pos,
                first.yaw_deg,
                clamp_idle_horizontal_vel(first.vel),
                first.flags,
                first.aim_pitch_deg,
                false,
            ));
        }

        let last = self.samples[len - 1];
        if render_t >= last.sample_t {
            let raw_extra = (render_t - last.sample_t).max(0.0);
            let clamped = raw_extra.min(MAX_EXTRAPOLATION_SECS * 2.5);
            // Smooth exponential velocity damping to avoid a hard velocity cutoff at 120ms.
            let tau = EXTRAPOLATION_TAU_SECS;
            let decay = (-clamped / tau).exp() as f32;
            let eff_extra = (tau * (1.0 - (-clamped / tau).exp())) as f32;
            let pos = [
                last.pos[0] + last.vel[0] * eff_extra,
                last.pos[1] + last.vel[1] * eff_extra,
                last.pos[2] + last.vel[2] * eff_extra,
            ];
            let vel = clamp_idle_horizontal_vel([
                last.vel[0] * decay,
                last.vel[1] * decay,
                last.vel[2] * decay,
            ]);
            return Some((pos, last.yaw_deg, vel, last.flags, last.aim_pitch_deg, false));
        }

        for i in 0..(len - 1) {
            let a = self.samples[i];
            let b = self.samples[i + 1];
            if render_t >= a.sample_t && render_t <= b.sample_t {
                if dist3_cm(a.pos, b.pos) > TELEPORT_SNAP_DISTANCE_CM {
                    self.snap_count = self.snap_count.saturating_add(1);
                    self.render_t = Some(b.sample_t);
                    return Some((
                        b.pos,
                        b.yaw_deg,
                        clamp_idle_horizontal_vel(b.vel),
                        b.flags,
                        b.aim_pitch_deg,
                        true,
                    ));
                }
                let span = (b.sample_t - a.sample_t).max(1e-4);
                let raw_alpha = (render_t - a.sample_t) / span;
                let alpha = if raw_alpha.is_finite() {
                    raw_alpha.clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                let (pos, raw_vel) = hermite_pos_and_vel(a.pos, a.vel, b.pos, b.vel, span as f32, alpha);
                let yaw = lerp_angle_deg(a.yaw_deg, b.yaw_deg, alpha);
                let vel = clamp_idle_horizontal_vel(raw_vel);
                let pitch = a.aim_pitch_deg + (b.aim_pitch_deg - a.aim_pitch_deg) * alpha;
                let flags = if alpha >= 0.5 { b.flags } else { a.flags };
                return Some((pos, yaw, vel, flags, pitch, false));
            }
        }
        None
    }
}

/// Local damped spring oscillator driving string-light (`HeldCableSK`) hand-sway on proxies.
#[derive(Debug, Clone, Copy, Default)]
struct HeldItemSpringState {
    angle_deg: f32,
    angular_vel: f32,
    prev_horiz_speed: f32,
}

impl HeldItemSpringState {
    fn step(&mut self, dt: f32, vel: [f32; 3], active: bool) -> f32 {
        let dt = crate::sync::sanitize_dt(dt, 0.05);
        if !self.angle_deg.is_finite() {
            self.angle_deg = 0.0;
        }
        if !self.angular_vel.is_finite() {
            self.angular_vel = 0.0;
        }
        if !self.prev_horiz_speed.is_finite() {
            self.prev_horiz_speed = 0.0;
        }
        let vel = if vel.iter().all(|c| c.is_finite()) {
            vel
        } else {
            [0.0; 3]
        };
        let horiz = (vel[0] * vel[0] + vel[1] * vel[1]).sqrt();
        let horiz = if horiz.is_finite() { horiz } else { 0.0 };
        let accel = if dt > 1e-4 {
            let a = (horiz - self.prev_horiz_speed) / dt;
            if a.is_finite() { a } else { 0.0 }
        } else {
            0.0
        };
        self.prev_horiz_speed = horiz;

        if !active {
            self.angle_deg *= (1.0 - 10.0 * dt).max(0.0);
            self.angular_vel *= (1.0 - 10.0 * dt).max(0.0);
            return self.angle_deg;
        }
        // Rest angle leans slightly back proportional to running speed + acceleration impulse.
        let target_deg = -(horiz * 0.045).clamp(0.0, 22.0);
        let stiffness = 42.0;
        let damping = 7.5;
        let impulse = (-accel * 0.018).clamp(-180.0, 180.0);
        let ang_acc = stiffness * (target_deg - self.angle_deg) - damping * self.angular_vel + impulse;
        let next_vel = self.angular_vel + ang_acc * dt;
        self.angular_vel = if next_vel.is_finite() {
            next_vel.clamp(-260.0, 260.0)
        } else {
            0.0
        };
        let next_angle = self.angle_deg + self.angular_vel * dt;
        self.angle_deg = if next_angle.is_finite() {
            next_angle.clamp(-35.0, 35.0)
        } else {
            0.0
        };
        self.angle_deg
    }
}

#[derive(Debug, Clone, PartialEq)]
struct HeldItemVisualState {
    kind: HeldItemKind,
    mesh_path: Option<String>,
    socket_name: String,
    rel_pos: [f32; 3],
    rel_rot: [f32; 3],
    rel_scale: [f32; 3],
    bulb_palette: Option<[[f32; 3]; 6]>,
    is_neon: bool,
    mat_overrides: Vec<(u8, String)>,
}

impl Default for HeldItemVisualState {
    fn default() -> Self {
        Self {
            kind: HeldItemKind::Empty,
            mesh_path: None,
            socket_name: "RightHand".to_string(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [1.0, 1.0, 1.0],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        }
    }
}

impl HeldItemVisualState {
    fn uses_sway(&self) -> bool {
        matches!(
            self.kind,
            HeldItemKind::StringLight
                | HeldItemKind::Neon
                | HeldItemKind::Garland
                | HeldItemKind::Tinsel
        )
    }

    fn same_cosmetic_identity(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.mesh_path == other.mesh_path
            && self.socket_name == other.socket_name
            && self.bulb_palette == other.bulb_palette
            && self.is_neon == other.is_neon
            && self.mat_overrides == other.mat_overrides
    }

    fn same_network_state(&self, other: &Self) -> bool {
        if !self.same_cosmetic_identity(other) {
            return false;
        }
        let pos_ok = (0..3).all(|i| (self.rel_pos[i] - other.rel_pos[i]).abs() <= 3.0);
        let rot_ok = (0..3).all(|i| (self.rel_rot[i] - other.rel_rot[i]).abs() <= 10.0);
        let scale_ok = (0..3).all(|i| (self.rel_scale[i] - other.rel_scale[i]).abs() <= 0.03);
        pos_ok && rot_ok && scale_ok
    }
}

fn should_emit_polled_montage(
    prev_active: Option<AnimMontageId>,
    prev_pos: f32,
    cur: Option<(AnimMontageId, f32)>,
    last_emitted: Option<(AnimMontageId, f64)>,
    clock_secs: f64,
) -> Option<AnimMontageId> {
    let (id, pos) = cur?;
    let changed_or_restarted = prev_active != Some(id) || (pos + 0.10 < prev_pos);
    if !changed_or_restarted {
        return None;
    }
    if let Some((last_id, last_t)) = last_emitted {
        if last_id == id && (clock_secs - last_t) < 0.15 {
            return None;
        }
    }
    Some(id)
}

fn held_kind_label(kind: HeldItemKind) -> &'static str {
    match kind {
        HeldItemKind::Empty => "Empty",
        HeldItemKind::Scissors => "Scissors",
        HeldItemKind::StringLight => "StringLight",
        HeldItemKind::Neon => "Neon",
        HeldItemKind::Prop => "Prop",
        HeldItemKind::Ornament => "Ornament",
        HeldItemKind::Garland => "Garland",
        HeldItemKind::Tinsel => "Tinsel",
    }
}

struct RemoteProxyEntry {
    peer_id: PeerId,
    zone: String,
    settled: bool,
    actor_weak: FWeakObjectPtr,
    clothing_mgr_weak: FWeakObjectPtr,
    dialogue_comp_weak: FWeakObjectPtr,
    voice_comp_weak: FWeakObjectPtr,
    interaction_trigger_weak: FWeakObjectPtr,
    held_actor_weak: FWeakObjectPtr,
    held_offhand_actor_weak: FWeakObjectPtr,
    held_offhand_kind: OffhandBulbSpec,
    held_light_actor_weak: FWeakObjectPtr,
    flight_aura_light_weak: FWeakObjectPtr,
    flight_sparkles: FlightSparklePool,
    flight_sparkle: u8,
    prev_is_flying: bool,
    flight_mesh_baseline: Option<FlightMeshBaseline>,
    bike_actor_weak: FWeakObjectPtr,
    interp: PoseInterpBuffer,
    pos: [f32; 3],
    yaw_deg: f32,
    vel: [f32; 3],
    flags: u8,
    aim_pitch_deg: f32,
    prev_is_falling: bool,
    hidden: bool,
    last_throw_time: f64,
    last_montage: Option<AnimMontageId>,
    pending_montages: VecDeque<(AnimMontageId, f32)>,
    held_item: HeldItemVisualState,
    held_dirty: bool,
    held_mesh_rejected: bool,
    held_is_skeletal: bool,
    held_reattach_delay_secs: Option<f32>,
    last_applied_body_asset: Option<String>,
    sway: HeldItemSpringState,
    bike_attached: bool,
    outfit_applied: bool,
    has_pose: bool,
    cached_hand_world_pos: Option<[f32; 3]>,
}

impl RemoteProxyEntry {
    fn new(peer_id: PeerId) -> Self {
        Self {
            peer_id,
            zone: String::new(),
            settled: false,
            actor_weak: FWeakObjectPtr::INVALID,
            clothing_mgr_weak: FWeakObjectPtr::INVALID,
            dialogue_comp_weak: FWeakObjectPtr::INVALID,
            voice_comp_weak: FWeakObjectPtr::INVALID,
            interaction_trigger_weak: FWeakObjectPtr::INVALID,
            held_actor_weak: FWeakObjectPtr::INVALID,
            held_offhand_actor_weak: FWeakObjectPtr::INVALID,
            held_offhand_kind: OffhandBulbSpec::None,
            held_light_actor_weak: FWeakObjectPtr::INVALID,
            flight_aura_light_weak: FWeakObjectPtr::INVALID,
            flight_sparkles: FlightSparklePool::remote(),
            flight_sparkle: 0,
            prev_is_flying: false,
            flight_mesh_baseline: None,
            bike_actor_weak: FWeakObjectPtr::INVALID,
            interp: PoseInterpBuffer::default(),
            pos: [0.0; 3],
            yaw_deg: 0.0,
            vel: [0.0; 3],
            flags: 0,
            aim_pitch_deg: 0.0,
            prev_is_falling: false,
            hidden: false,
            last_throw_time: -10.0,
            last_montage: None,
            pending_montages: VecDeque::with_capacity(8),
            held_item: HeldItemVisualState::default(),
            held_dirty: false,
            held_mesh_rejected: false,
            held_is_skeletal: false,
            held_reattach_delay_secs: None,
            last_applied_body_asset: None,
            sway: HeldItemSpringState::default(),
            bike_attached: false,
            outfit_applied: false,
            has_pose: false,
            cached_hand_world_pos: None,
        }
    }
}

// ---------------------------------------------------------------------------
// ProxySyncManager: core state and sync methods
// ---------------------------------------------------------------------------

pub struct ProxySyncManager {
    in_session: bool,
    local_peer_id: PeerId,
    head_bounce_enabled: bool,
    local_flight_mode: FlightMode,
    local_paused: bool,
    local_move_speed_pct: u16,
    flight_controller: StarlightFlightController,
    local_flight_mesh_baseline: Option<FlightMeshBaseline>,
    local_flight_aura_light_weak: FWeakObjectPtr,
    local_flight_montage_weak: FWeakObjectPtr,
    local_flight_sparkles: FlightSparklePool,
    pending_flight_toggle: Option<bool>,
    local_zone: String,
    local_settled: bool,
    cutscene_hidden: bool,
    wardrobe_hidden: bool,
    effective_wardrobe_hidden: bool,
    settle_elapsed_secs: f32,
    local_valid_ticks: u32,
    clock_secs: f64,
    pose_send_accum_secs: f32,
    head_bounce_cooldown_secs: f32,
    is_replaying_bounce: bool,

    local_pos: Option<[f32; 3]>,
    local_yaw_deg: f32,
    local_vel: [f32; 3],
    local_flags: u8,
    local_aim_pitch_deg: f32,
    last_sent_pose: Option<PlayerPose>,
    local_held_item: HeldItemVisualState,
    last_sent_held_item: Option<HeldItemVisualState>,
    local_held_poll_accum: f32,
    local_held_override: bool,
    override_baseline_equipped_ptr: usize,
    override_baseline_scissor: bool,
    local_montage_poll_accum: f32,
    local_active_montage: Option<AnimMontageId>,
    local_active_montage_pos: f32,
    last_emitted_montage: Option<(AnimMontageId, f64)>,

    pending_out_anim_events: VecDeque<(AnimMontageId, f32)>,
    pending_out_bounce_pads: VecDeque<(u32, [i32; 3])>,
    pending_in_bounce_pads: VecDeque<[i32; 3]>,

    peers: BTreeMap<PeerId, RemoteProxyEntry>,
    cached_loading_movie_weak: FWeakObjectPtr,
    cached_level_mgr_weak: FWeakObjectPtr,
    can_spawn_poll_cooldown_secs: f32,
    cached_env_spawn_ready: bool,

    poses_sent: u64,
    poses_received: u64,
    anim_events_sent: u64,
    anim_events_received: u64,
    held_items_sent: u64,
    held_items_received: u64,
    bounce_pads_sent: u64,
    bounce_pads_received: u64,
    head_bounces_triggered: u64,
    pe_suppressed_possess: u64,
    pe_suppressed_clothing_reg: u64,
    pe_suppressed_convo_reg: u64,
    pe_suppressed_proxy_tick: u64,
    suppressed_proxy_dialogue_calls: u64,
    dialogue_trace_count: u32,
    unsafe_proxy_drops: u64,
    rejected_invalid_held_meshes: u64,
    rejected_held_mesh_warn_count: u32,
}

impl Default for ProxySyncManager {
    fn default() -> Self {
        Self {
            in_session: false,
            local_peer_id: 0,
            head_bounce_enabled: true,
            local_flight_mode: FlightMode::Off,
            local_paused: false,
            local_move_speed_pct: MIN_MOVE_SPEED_PCT,
            flight_controller: StarlightFlightController::new(),
            local_flight_mesh_baseline: None,
            local_flight_aura_light_weak: FWeakObjectPtr::INVALID,
            local_flight_montage_weak: FWeakObjectPtr::INVALID,
            local_flight_sparkles: FlightSparklePool::local(),
            pending_flight_toggle: None,
            local_zone: String::new(),
            local_settled: false,
            cutscene_hidden: false,
            wardrobe_hidden: false,
            effective_wardrobe_hidden: false,
            settle_elapsed_secs: 0.0,
            local_valid_ticks: 0,
            clock_secs: 0.0,
            pose_send_accum_secs: 0.0,
            head_bounce_cooldown_secs: 0.0,
            is_replaying_bounce: false,
            local_pos: None,
            local_yaw_deg: 0.0,
            local_vel: [0.0; 3],
            local_flags: 0,
            local_aim_pitch_deg: 0.0,
            last_sent_pose: None,
            local_held_item: HeldItemVisualState::default(),
            last_sent_held_item: None,
            local_held_poll_accum: 0.0,
            local_held_override: false,
            override_baseline_equipped_ptr: 0,
            override_baseline_scissor: false,
            local_montage_poll_accum: 0.0,
            local_active_montage: None,
            local_active_montage_pos: 0.0,
            last_emitted_montage: None,
            pending_out_anim_events: VecDeque::with_capacity(8),
            pending_out_bounce_pads: VecDeque::with_capacity(4),
            pending_in_bounce_pads: VecDeque::with_capacity(4),
            peers: BTreeMap::new(),
            cached_loading_movie_weak: FWeakObjectPtr::INVALID,
            cached_level_mgr_weak: FWeakObjectPtr::INVALID,
            can_spawn_poll_cooldown_secs: 0.0,
            cached_env_spawn_ready: true,
            poses_sent: 0,
            poses_received: 0,
            anim_events_sent: 0,
            anim_events_received: 0,
            held_items_sent: 0,
            held_items_received: 0,
            bounce_pads_sent: 0,
            bounce_pads_received: 0,
            head_bounces_triggered: 0,
            pe_suppressed_possess: 0,
            pe_suppressed_clothing_reg: 0,
            pe_suppressed_convo_reg: 0,
            pe_suppressed_proxy_tick: 0,
            suppressed_proxy_dialogue_calls: 0,
            dialogue_trace_count: 0,
            unsafe_proxy_drops: 0,
            rejected_invalid_held_meshes: 0,
            rejected_held_mesh_warn_count: 0,
        }
    }
}

impl ProxySyncManager {
    /// Despawns all live UE5 remote proxy actors/sub-actors currently tracked in `self.peers`
    /// without clearing the map yet, returning how many peer entries were processed.
    fn despawn_all_peers(&mut self, g: Option<&EngineGlobals>) -> usize {
        let count = self.peers.len();
        if count == 0 {
            return 0;
        }
        if let Some(g) = g {
            let local_pawn = unsafe { resolve_local_pawn(g) };
            for peer in self.peers.values_mut() {
                unsafe {
                    despawn_peer_actors(g, peer, local_pawn, &mut self.unsafe_proxy_drops);
                }
            }
            logger::info(
                "PROXY_SYNC",
                &format!("despawn_all_peers cleared={count}"),
            );
        }
        count
    }

    fn teardown_local_flight(&mut self, g: Option<&EngineGlobals>, for_zone_change: bool) {
        let step = if for_zone_change {
            self.flight_controller.on_zone_change()
        } else {
            self.flight_controller.on_leave_session()
        };
        self.pending_flight_toggle = None;
        self.local_flags &= !(pose_flags::IS_FLYING | pose_flags::IS_FLIGHT_BOOST);
        if let Some(g) = g {
            let local_pawn = unsafe { resolve_local_pawn(g) }.unwrap_or(core::ptr::null_mut());
            unsafe {
                flight::apply_local_flight_step(
                    g,
                    local_pawn,
                    &step,
                    &mut self.local_flight_mesh_baseline,
                    &mut self.local_flight_aura_light_weak,
                    &mut self.local_flight_montage_weak,
                );
                flight::destroy_flight_aura_light(g, &mut self.local_flight_aura_light_weak);
                self.local_flight_sparkles.destroy_all(g);
            }
        } else {
            self.local_flight_mesh_baseline = None;
            self.local_flight_montage_weak = FWeakObjectPtr::INVALID;
            self.local_flight_sparkles.clear_sim();
        }
    }

    pub fn set_local_flight_mode(&mut self, mode: FlightMode, g: Option<&EngineGlobals>) {
        self.local_flight_mode = mode;
        self.last_sent_pose = None;
        if !mode.is_enabled() {
            self.teardown_local_flight(g, false);
        } else if !mode.has_sparkles() {
            if let Some(g) = g {
                unsafe {
                    self.local_flight_sparkles.destroy_all(g);
                }
            } else {
                self.local_flight_sparkles.clear_sim();
            }
        }
    }

    pub fn local_flight_mode(&self) -> FlightMode {
        self.local_flight_mode
    }

    pub fn set_local_flight_context(&mut self, paused: bool, move_speed_pct: u16) {
        self.local_paused = paused;
        self.local_move_speed_pct = clamp_move_speed_pct(move_speed_pct);
    }

    pub fn request_toggle_local_flight(&mut self, enable: Option<bool>) -> bool {
        if !self.local_flight_mode.is_enabled() {
            self.pending_flight_toggle = Some(false);
            return false;
        }
        let want_fly = enable.unwrap_or(!self.flight_controller.is_flying());
        self.pending_flight_toggle = Some(want_fly);
        self.local_flight_mode.is_enabled()
    }

    pub fn is_local_flying(&self) -> bool {
        self.flight_controller.is_flying()
    }

    pub fn local_flight_stats(&self) -> (bool, bool, usize) {
        (
            self.flight_controller.is_flying(),
            self.flight_controller.is_boosting(),
            self.local_flight_sparkles.active_count(),
        )
    }

    pub fn reset(&mut self, g: Option<&EngineGlobals>) -> usize {
        let saved_flight_mode = self.local_flight_mode;
        self.teardown_local_flight(g, false);
        let cleared = self.despawn_all_peers(g);
        *self = Self::default();
        self.local_flight_mode = saved_flight_mode;
        cleared
    }

    pub fn set_session(
        &mut self,
        in_session: bool,
        local_peer_id: PeerId,
        head_bounce_enabled: bool,
        g: Option<&EngineGlobals>,
    ) {
        self.in_session = in_session;
        self.local_peer_id = local_peer_id;
        self.head_bounce_enabled = head_bounce_enabled;
        if !in_session {
            // Despawn live proxy actors and disengage active flight before clearing peers.
            self.teardown_local_flight(g, false);
            self.despawn_all_peers(g);
            self.peers.clear();
            self.last_sent_pose = None;
            self.last_sent_held_item = None;
            self.pending_out_anim_events.clear();
            self.pending_out_bounce_pads.clear();
            self.pending_in_bounce_pads.clear();
        }
    }

    /// Forces immediate pose + held-item replication to a newly connected or reconnecting peer.
    pub fn on_peer_connected(
        &mut self,
        peer_id: PeerId,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if !self.in_session || peer_id == self.local_peer_id {
            return;
        }
        // Force fresh broadcast on next tick even if local pawn is stationary/idle.
        self.last_sent_pose = None;
        self.last_sent_held_item = None;
        self.pose_send_accum_secs = POSE_ACTIVE_INTERVAL_SECS;
        if self.local_settled && !self.local_zone.is_empty() {
            if let Some(pos) = self.local_pos {
                let pose = self.build_local_pose(pos);
                out_msgs.push((Some(peer_id), NetMessage::PlayerPose(pose)));
                self.poses_sent = self.poses_sent.saturating_add(1);
            }
            if self.local_held_item.kind != HeldItemKind::Empty {
                out_msgs.push((
                    Some(peer_id),
                    NetMessage::PlayerHeldItem {
                        peer_id: self.local_peer_id,
                        kind: self.local_held_item.kind,
                        mesh_path: self.local_held_item.mesh_path.clone(),
                        socket_name: self.local_held_item.socket_name.clone(),
                        rel_pos: self.local_held_item.rel_pos,
                        rel_rot: self.local_held_item.rel_rot,
                        rel_scale: self.local_held_item.rel_scale,
                        bulb_palette: self.local_held_item.bulb_palette,
                        is_neon: self.local_held_item.is_neon,
                        mat_overrides: self.local_held_item.mat_overrides.clone(),
                    },
                ));
                self.held_items_sent = self.held_items_sent.saturating_add(1);
            }
        }
    }

    pub fn set_head_bounce_enabled(&mut self, enabled: bool) {
        self.head_bounce_enabled = enabled;
    }

    pub fn local_zone(&self) -> &str {
        &self.local_zone
    }

    pub fn local_settled(&self) -> bool {
        self.local_settled
    }

    pub fn set_local_zone_state(
        &mut self,
        location_id: &str,
        settled: bool,
        cutscene_hidden: bool,
        wardrobe_hidden: bool,
        g: Option<&EngineGlobals>,
    ) {
        let zone_changed = self.local_zone != location_id;
        let became_unsettled = self.local_settled && !settled;
        let prev_hidden = self.cutscene_hidden || self.effective_wardrobe_hidden;

        self.local_zone = location_id.to_string();
        self.local_settled = settled;
        self.cutscene_hidden = cutscene_hidden;
        self.wardrobe_hidden = wardrobe_hidden;
        self.effective_wardrobe_hidden = wardrobe_hidden;
        self.local_flags = compute_local_pose_flags(
            self.local_flags,
            self.cutscene_hidden,
            self.effective_wardrobe_hidden,
        );

        if zone_changed || !settled {
            self.teardown_local_flight(g, true);
            self.settle_elapsed_secs = 0.0;
            self.local_valid_ticks = 0;
            self.last_sent_pose = None;
            self.pending_in_bounce_pads.clear();
        }

        if let Some(g) = g {
            let local_pawn = unsafe { resolve_local_pawn(g) };
            if zone_changed || became_unsettled {
                for peer in self.peers.values_mut() {
                    if !settled || peer.zone != self.local_zone {
                        unsafe {
                            despawn_peer_actors(g, peer, local_pawn, &mut self.unsafe_proxy_drops);
                        }
                    }
                }
            }
            let now_hidden = self.cutscene_hidden || self.effective_wardrobe_hidden;
            if prev_hidden != now_hidden {
                for peer in self.peers.values_mut() {
                    if !now_hidden {
                        // Refresh hand socket attachments when wardrobe or cutscene closes.
                        peer.held_dirty = true;
                    }
                    let want_hidden = now_hidden || (peer.flags & pose_flags::IS_HIDDEN_IN_SCENE) != 0;
                    peer.hidden = want_hidden;
                    unsafe {
                        apply_proxy_visibility(
                            g,
                            peer,
                            local_pawn,
                            want_hidden,
                            &mut self.unsafe_proxy_drops,
                        );
                    }
                }
            }
        }
    }

    pub fn set_peer_zone(
        &mut self,
        peer_id: PeerId,
        location_id: &str,
        settled: bool,
        g: Option<&EngineGlobals>,
    ) {
        if peer_id == self.local_peer_id {
            return;
        }
        let peer = self
            .peers
            .entry(peer_id)
            .or_insert_with(|| RemoteProxyEntry::new(peer_id));
        let changed = peer.zone != location_id;
        peer.zone = location_id.to_string();
        peer.settled = settled;
        if changed {
            peer.interp = PoseInterpBuffer::default();
            peer.has_pose = false;
        }
        let same_zone = !self.local_zone.is_empty()
            && self.local_settled
            && peer.settled
            && peer.zone == self.local_zone;
        if !same_zone {
            if let Some(g) = g {
                let local_pawn = unsafe { resolve_local_pawn(g) };
                unsafe {
                    despawn_peer_actors(g, peer, local_pawn, &mut self.unsafe_proxy_drops);
                }
            }
        }
    }

    pub fn on_peer_disconnected(&mut self, peer_id: PeerId, g: Option<&EngineGlobals>) {
        if let Some(mut peer) = self.peers.remove(&peer_id) {
            if let Some(g) = g {
                let local_pawn = unsafe { resolve_local_pawn(g) };
                unsafe {
                    despawn_peer_actors(g, &mut peer, local_pawn, &mut self.unsafe_proxy_drops);
                }
            }
        }
    }

    /// Returns the raw object addresses of all currently live registered remote proxy actors
    /// so pawn-possession recovery strictly excludes remote proxies.
    pub fn registered_proxy_actor_ptrs(&self, g: &EngineGlobals) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.peers.len());
        unsafe {
            for peer in self.peers.values() {
                if !peer.actor_weak.is_explicitly_null() {
                    if let Some(actor) = ue_ui::resolve_weak(g, peer.actor_weak) {
                        out.push(actor as usize);
                    }
                }
            }
        }
        out
    }

    /// Returns `true` iff `obj` resolves to any registered remote proxy actor or proxy-owned sub-actor/component.
    pub fn is_registered_proxy_ptr(&self, g: &EngineGlobals, obj: *mut c_void) -> bool {
        if obj.is_null() || self.peers.is_empty() {
            return false;
        }
        let target = obj as *mut UObject;
        unsafe {
            for peer in self.peers.values() {
                for weak in [
                    peer.actor_weak,
                    peer.clothing_mgr_weak,
                    peer.dialogue_comp_weak,
                    peer.voice_comp_weak,
                    peer.interaction_trigger_weak,
                    peer.held_actor_weak,
                    peer.held_offhand_actor_weak,
                    peer.held_light_actor_weak,
                    peer.flight_aura_light_weak,
                    peer.bike_actor_weak,
                ] {
                    if !weak.is_explicitly_null() && ue_ui::resolve_weak(g, weak) == Some(target) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Intercepts `PossessPawn`, `ReceivePossessed`, `RegisterClothingManagerComponent`,
    /// `RegisterCharacter`, `ReceiveTick` on proxies (returning `true` to suppress) and
    /// observes local `VisualMeshBounceAnim` + `Montage_Play`/`PlayAnimMontage` triggers.
    pub fn on_process_event(
        &mut self,
        g: &EngineGlobals,
        obj: *mut c_void,
        func_name: &str,
        parms: *mut c_void,
    ) -> bool {
        if obj.is_null() {
            return false;
        }
        match func_name {
            "PossessPawn" => {
                if !self.peers.is_empty()
                    && unsafe { self.parms_reference_proxy(g, obj as *mut UObject, func_name, parms) }
                {
                    self.pe_suppressed_possess = self.pe_suppressed_possess.saturating_add(1);
                    return true;
                }
            }
            "ReceivePossessed" => {
                if self.is_registered_proxy_ptr(g, obj) {
                    self.pe_suppressed_possess = self.pe_suppressed_possess.saturating_add(1);
                    return true;
                }
            }
            "RegisterClothingManagerComponent" => {
                if !self.peers.is_empty()
                    && unsafe { self.parms_reference_proxy(g, obj as *mut UObject, func_name, parms) }
                {
                    self.pe_suppressed_clothing_reg =
                        self.pe_suppressed_clothing_reg.saturating_add(1);
                    return true;
                }
            }
            "RegisterCharacter" => {
                if !self.peers.is_empty()
                    && unsafe { self.parms_reference_proxy(g, obj as *mut UObject, func_name, parms) }
                {
                    self.pe_suppressed_convo_reg = self.pe_suppressed_convo_reg.saturating_add(1);
                    return true;
                }
            }
            "ReceiveTick" => {
                // Suppress BP_HolidayCharacter_C::ReceiveTick ONLY on registered remote proxies
                // (while keeping CharacterMesh0 + AnimBP_Holiday + CustomClothingManager ticking).
                if !self.peers.is_empty() && self.is_proxy_character_actor_ptr(g, obj) {
                    self.pe_suppressed_proxy_tick =
                        self.pe_suppressed_proxy_tick.saturating_add(1);
                    return true;
                }
            }
            "PlayDialogueFromID" | "CharacterInteracted" => {
                let is_proxy_target = !self.peers.is_empty()
                    && (self.is_proxy_dialogue_or_interaction_obj(g, obj)
                        || (func_name == "CharacterInteracted"
                            && unsafe {
                                self.parms_reference_proxy(g, obj as *mut UObject, func_name, parms)
                            }));
                let suppressed = is_proxy_target && !is_in_mod_call();
                if trace_dialogue_enabled() && self.dialogue_trace_count < 64 {
                    self.dialogue_trace_count = self.dialogue_trace_count.saturating_add(1);
                    unsafe {
                        log_dialogue_trace(g, obj as *mut UObject, func_name, parms, suppressed);
                    }
                }
                if suppressed {
                    self.suppressed_proxy_dialogue_calls =
                        self.suppressed_proxy_dialogue_calls.saturating_add(1);
                    return true;
                }
            }
            "VisualMeshBounceAnim" => {
                if self.in_session
                    && !self.is_replaying_bounce
                    && !is_in_mod_call()
                    && !self.local_zone.is_empty()
                {
                    if let Some(loc) = unsafe { get_actor_location(g, obj as *mut UObject) } {
                        let loc_hash = hash_location_id(&self.local_zone);
                        let quantized = [
                            loc.x.round() as i32,
                            loc.y.round() as i32,
                            loc.z.round() as i32,
                        ];
                        if self.pending_out_bounce_pads.len() < 8 {
                            self.pending_out_bounce_pads.push_back((loc_hash, quantized));
                        }
                    }
                }
            }
            "Montage_Play" | "PlayAnimMontage" => {
                if self.in_session
                    && !is_in_mod_call()
                    && !self.is_registered_proxy_ptr(g, obj)
                    && !parms.is_null()
                {
                    unsafe {
                        self.try_capture_local_montage(g, obj as *mut UObject, func_name, parms);
                    }
                }
            }
            _ => {}
        }
        false
    }
}

impl ProxySyncManager {
    /// Resolves the true owning remote peer for a proxy packet.
    ///
    /// - On the Host (`local_peer_id == HOST_PEER_ID`), packets arriving from a Guest (`from != 0`)
    ///   authoritatively belong to transport sender `from`.
    /// - On Guests, packets arriving from `from == HOST_PEER_ID` may be either Host's own pose
    ///   (`payload_peer_id == 0`) or a Host star-relayed peer (`payload_peer_id == 1..=7`), so we
    ///   key on `payload_peer_id` rather than collapsing peers 2..7 onto peer 0.
    #[inline]
    fn resolve_sender_peer_id(&self, from: PeerId, payload_peer_id: PeerId) -> PeerId {
        if self.local_peer_id == HOST_PEER_ID && from != HOST_PEER_ID {
            from
        } else if from == HOST_PEER_ID {
            payload_peer_id
        } else if payload_peer_id == HOST_PEER_ID {
            from
        } else {
            payload_peer_id
        }
    }

    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    pub fn peer_held_dirty_and_delay(&self, peer_id: PeerId) -> Option<(bool, Option<f32>)> {
        self.peers
            .get(&peer_id)
            .map(|p| (p.held_dirty, p.held_reattach_delay_secs))
    }

    pub fn clock_secs(&self) -> f64 {
        self.clock_secs
    }

    pub fn on_net_message(
        &mut self,
        g: Option<&EngineGlobals>,
        from: PeerId,
        msg: &NetMessage,
    ) -> bool {
        if from == self.local_peer_id {
            return false;
        }
        let local_hash = hash_location_id(&self.local_zone);
        match msg {
            NetMessage::PlayerPose(pose) => {
                if !is_valid_world_pos(pose.pos) {
                    return true;
                }
                let sender = self.resolve_sender_peer_id(from, pose.peer_id);
                if sender == self.local_peer_id {
                    return false;
                }
                if !self.local_zone.is_empty() && pose.location_id_hash != local_hash {
                    return true;
                }
                let peer = self
                    .peers
                    .entry(sender)
                    .or_insert_with(|| RemoteProxyEntry::new(sender));
                if peer.zone.is_empty() && !self.local_zone.is_empty() {
                    peer.zone = self.local_zone.clone();
                }
                peer.interp.push(self.clock_secs, pose);
                peer.flight_sparkle = pose.flight_sparkle;
                if !peer.has_pose {
                    peer.pos = pose.pos;
                    peer.yaw_deg = yaw_i16_to_deg(pose.yaw_i16);
                    peer.vel = clamp_idle_horizontal_vel(vel_i16_to_f32(pose.vel));
                    peer.flags = pose.flags;
                    peer.aim_pitch_deg = pitch_i8_to_deg(pose.aim_pitch_i8);
                    peer.has_pose = true;
                }
                self.poses_received = self.poses_received.saturating_add(1);
                true
            }
            NetMessage::PlayerAnimEvent {
                peer_id,
                location_id_hash,
                montage,
                play_rate,
            } => {
                let sender = self.resolve_sender_peer_id(from, *peer_id);
                if sender == self.local_peer_id {
                    return false;
                }
                if !self.local_zone.is_empty() && *location_id_hash != local_hash {
                    return true;
                }
                let peer = self
                    .peers
                    .entry(sender)
                    .or_insert_with(|| RemoteProxyEntry::new(sender));
                let rate = if play_rate.is_finite() {
                    play_rate.clamp(0.25, 3.0)
                } else {
                    1.0
                };
                if is_throw_montage(*montage) {
                    peer.last_throw_time = self.clock_secs;
                }
                peer.last_montage = Some(*montage);
                if peer.pending_montages.len() >= 8 {
                    peer.pending_montages.pop_front();
                }
                peer.pending_montages.push_back((*montage, rate));
                self.anim_events_received = self.anim_events_received.saturating_add(1);
                true
            }
            NetMessage::PlayerHeldItem {
                peer_id,
                kind,
                mesh_path,
                socket_name,
                rel_pos,
                rel_rot,
                rel_scale,
                bulb_palette,
                is_neon,
                mat_overrides,
            } => {
                if !is_valid_vec3_bounded(*rel_pos, MAX_WORLD_COORD_CM)
                    || !is_valid_vec3_bounded(*rel_rot, MAX_WORLD_COORD_CM)
                    || !is_valid_held_scale(*rel_scale)
                    || !is_valid_held_mat_overrides(mat_overrides)
                {
                    return true;
                }
                let sender = self.resolve_sender_peer_id(from, *peer_id);
                if sender == self.local_peer_id {
                    return false;
                }
                let clean_mesh = mesh_path
                    .as_deref()
                    .filter(|p| is_valid_held_mesh_path(p))
                    .map(str::to_string);
                let clean_mats = sanitize_held_mat_overrides(mat_overrides);
                let peer = self
                    .peers
                    .entry(sender)
                    .or_insert_with(|| RemoteProxyEntry::new(sender));
                let (def_sock, def_pos, def_rot, def_scale) = default_held_item_pose(*kind);
                let is_zero_pose =
                    *rel_pos == [0.0, 0.0, 0.0] && *rel_rot == [0.0, 0.0, 0.0];
                let norm_sock = if socket_name.trim().is_empty() && *kind != HeldItemKind::Empty {
                    def_sock.to_string()
                } else {
                    normalize_hand_socket(socket_name)
                };
                let (eff_pos, eff_rot) = if is_zero_pose {
                    (def_pos, def_rot)
                } else {
                    (*rel_pos, *rel_rot)
                };
                let eff_scale = sanitize_held_scale(*rel_scale, def_scale);
                let eff_palette = bulb_palette
                    .map(|pal| {
                        pal.map(|rgb| [
                            sanitize_hdr_rgb_f32(rgb[0]),
                            sanitize_hdr_rgb_f32(rgb[1]),
                            sanitize_hdr_rgb_f32(rgb[2]),
                        ])
                    })
                    .or_else(|| {
                        matches!(*kind, HeldItemKind::StringLight)
                            .then_some(DEFAULT_STRING_LIGHT_PALETTE)
                    });
                let next = HeldItemVisualState {
                    kind: *kind,
                    mesh_path: clean_mesh,
                    socket_name: norm_sock,
                    rel_pos: eff_pos,
                    rel_rot: eff_rot,
                    rel_scale: eff_scale,
                    bulb_palette: eff_palette,
                    is_neon: *is_neon,
                    mat_overrides: clean_mats,
                };
                let cosmetic_changed = !peer.held_item.same_cosmetic_identity(&next);
                if cosmetic_changed || !peer.held_item.same_network_state(&next) {
                    peer.held_item = next;
                    if cosmetic_changed {
                        peer.held_dirty = true;
                    }
                }
                self.held_items_received = self.held_items_received.saturating_add(1);
                true
            }
            NetMessage::WorldBouncePad {
                location_id_hash,
                pad_pos_cm,
            } => {
                if !self.local_zone.is_empty() && *location_id_hash != local_hash {
                    return true;
                }
                self.bounce_pads_received = self.bounce_pads_received.saturating_add(1);
                if let Some(g) = g {
                    self.is_replaying_bounce = true;
                    unsafe {
                        trigger_nearest_bounce_pad_fx(g, *pad_pos_cm);
                    }
                    self.is_replaying_bounce = false;
                } else if self.pending_in_bounce_pads.len() < 8 {
                    self.pending_in_bounce_pads.push_back(*pad_pos_cm);
                }
                true
            }
            _ => false,
        }
    }

    pub fn tick(
        &mut self,
        g: Option<&EngineGlobals>,
        dt: f32,
        outfits: &mut OutfitSyncManager,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let dt = crate::sync::sanitize_dt(dt, 0.25);
        self.clock_secs += dt as f64;
        if self.head_bounce_cooldown_secs > 0.0 {
            self.head_bounce_cooldown_secs = (self.head_bounce_cooldown_secs - dt).max(0.0);
        }
        if self.local_settled {
            self.settle_elapsed_secs += dt;
        }

        // Merge OutfitSyncManager's live `UI_ClothingSelect_C` visibility into wardrobe hide state.
        let prev_effective_hidden = self.cutscene_hidden || self.effective_wardrobe_hidden;
        self.effective_wardrobe_hidden = self.wardrobe_hidden || outfits.is_wardrobe_open();
        let now_effective_hidden = self.cutscene_hidden || self.effective_wardrobe_hidden;
        let refresh_hands_all = prev_effective_hidden && !now_effective_hidden;

        let local_pawn = g.and_then(|gg| unsafe { resolve_local_pawn(gg) });
        if local_pawn.is_some() && self.local_settled {
            self.local_valid_ticks = self.local_valid_ticks.saturating_add(1);
        }

        // 1. Sample live local pawn transform/velocity/held-item (if live UE engine is attached).
        if let (Some(g), Some(pawn)) = (g, local_pawn) {
            unsafe {
                self.sample_local_pawn_state(g, pawn, dt);
            }
        }

        // 1b. Step Starlight Flight (works in solo, host, and guest sessions) and read camera position
        // once per tick for billboard sparkle orientation.
        let local_cam_loc = self.tick_local_flight(g, local_pawn, now_effective_hidden, dt);

        // 2. Drain PE-captured outbound animation & bounce-pad events.
        let loc_hash = hash_location_id(&self.local_zone);
        if self.in_session {
            while let Some((montage, play_rate)) = self.pending_out_anim_events.pop_front() {
                out_msgs.push((
                    None,
                    NetMessage::PlayerAnimEvent {
                        peer_id: self.local_peer_id,
                        location_id_hash: loc_hash,
                        montage,
                        play_rate,
                    },
                ));
                self.anim_events_sent = self.anim_events_sent.saturating_add(1);
            }
            while let Some((bh, pad_pos_cm)) = self.pending_out_bounce_pads.pop_front() {
                out_msgs.push((
                    None,
                    NetMessage::WorldBouncePad {
                        location_id_hash: bh,
                        pad_pos_cm,
                    },
                ));
                self.bounce_pads_sent = self.bounce_pads_sent.saturating_add(1);
            }

            // 3. Emit 25 Hz active / 2 Hz idle PlayerPose packets.
            self.emit_local_pose_if_due(dt, out_msgs);

            // 4. Emit PlayerHeldItem on meaningful change (ignoring sub-3cm / sub-10deg idle hand sway).
            let held_changed = self
                .last_sent_held_item
                .as_ref()
                .is_none_or(|prev| !prev.same_network_state(&self.local_held_item));
            if held_changed {
                self.last_sent_held_item = Some(self.local_held_item.clone());
                out_msgs.push((
                    None,
                    NetMessage::PlayerHeldItem {
                        peer_id: self.local_peer_id,
                        kind: self.local_held_item.kind,
                        mesh_path: self.local_held_item.mesh_path.clone(),
                        socket_name: self.local_held_item.socket_name.clone(),
                        rel_pos: self.local_held_item.rel_pos,
                        rel_rot: self.local_held_item.rel_rot,
                        rel_scale: self.local_held_item.rel_scale,
                        bulb_palette: self.local_held_item.bulb_palette,
                        is_neon: self.local_held_item.is_neon,
                        mat_overrides: self.local_held_item.mat_overrides.clone(),
                    },
                ));
                self.held_items_sent = self.held_items_sent.saturating_add(1);
            }
        }

        // Drain deferred inbound bounce-pad triggers once UE engine is live.
        if let Some(g) = g {
            while let Some(pos_cm) = self.pending_in_bounce_pads.pop_front() {
                self.is_replaying_bounce = true;
                unsafe {
                    trigger_nearest_bounce_pad_fx(g, pos_cm);
                }
                self.is_replaying_bounce = false;
            }
        }

        // 5. Update remote proxies (interpolation, spawn/despawn, anim, outfit, held item, bike).
        self.can_spawn_poll_cooldown_secs = (self.can_spawn_poll_cooldown_secs - dt).max(0.0);
        let can_spawn_ue = g
            .map(|gg| self.can_spawn_proxies(gg, local_pawn))
            .unwrap_or(false);

        let peer_ids: Vec<PeerId> = self.peers.keys().copied().collect();
        for peer_id in peer_ids {
            let Some(peer) = self.peers.get_mut(&peer_id) else {
                continue;
            };
            let same_zone = self.in_session
                && !self.local_zone.is_empty()
                && self.local_settled
                && peer.settled
                && peer.zone == self.local_zone;

            if !same_zone {
                peer.hidden = true;
                if let Some(g) = g {
                    unsafe {
                        despawn_peer_actors(g, peer, local_pawn, &mut self.unsafe_proxy_drops);
                    }
                }
                continue;
            }

            if refresh_hands_all {
                peer.held_dirty = true;
            }
            // Countdown 250ms delayed held-item re-attach pass after a Body coat swap.
            if let Some(rem) = peer.held_reattach_delay_secs {
                let next_rem = rem - dt;
                if next_rem <= 0.0 {
                    peer.held_reattach_delay_secs = None;
                    peer.held_dirty = true;
                } else {
                    peer.held_reattach_delay_secs = Some(next_rem);
                }
            }

            // Advance adaptive monotonic Hermite interpolation buffer.
            let mut interp_snapped = false;
            if let Some((pos, yaw, vel, flags, pitch, snapped)) =
                peer.interp.evaluate(self.clock_secs)
            {
                peer.pos = pos;
                peer.yaw_deg = yaw;
                peer.vel = vel;
                peer.flags = flags;
                peer.aim_pitch_deg = pitch;
                peer.has_pose = true;
                interp_snapped = snapped;
            }

            // Advance local damped spring-sway for cable/light held items.
            let sway_deg = peer.sway.step(dt, peer.vel, peer.held_item.uses_sway());

            // Air-state transition detection -> automatic Jump / FallStart unless flying or within 450ms of throw.
            let is_flying = (peer.flags & pose_flags::IS_FLYING) != 0;
            let is_boosting = is_flying && (peer.flags & pose_flags::IS_FLIGHT_BOOST) != 0;
            let flying_changed = is_flying != peer.prev_is_flying;
            let is_falling = !is_flying && (peer.flags & pose_flags::IS_FALLING) != 0;
            let air_changed = is_falling != peer.prev_is_falling;
            if !is_flying && !peer.prev_is_falling && is_falling {
                if (self.clock_secs - peer.last_throw_time) > THROW_AIR_SUPPRESS_SECS {
                    let auto_montage = if peer.vel[2] > 0.0 {
                        AnimMontageId::Jump
                    } else {
                        AnimMontageId::FallStart
                    };
                    peer.last_montage = Some(auto_montage);
                    peer.pending_montages.push_back((auto_montage, 1.0));
                }
            }
            peer.prev_is_falling = is_falling;
            peer.prev_is_flying = is_flying;

            let want_hidden =
                now_effective_hidden || (peer.flags & pose_flags::IS_HIDDEN_IN_SCENE) != 0;
            peer.hidden = want_hidden;
            peer.bike_attached = (peer.flags & pose_flags::IS_IN_BIKE) != 0;
            let remote_sparkle_mode = FlightMode::from_pose_sparkle_u8(peer.flight_sparkle);

            if let Some(g) = g {
                let mut just_spawned = false;
                if peer.actor_weak.is_explicitly_null() && can_spawn_ue && peer.has_pose {
                    unsafe {
                        if spawn_safe_remote_proxy(g, peer, local_pawn) {
                            just_spawned = true;
                        }
                    }
                    self.pe_suppressed_convo_reg = self
                        .pe_suppressed_convo_reg
                        .saturating_add(SPAWN_PE_SUPPRESSED_CONVO.swap(0, Ordering::Relaxed));
                    self.pe_suppressed_clothing_reg = self
                        .pe_suppressed_clothing_reg
                        .saturating_add(SPAWN_PE_SUPPRESSED_CLOTHING.swap(0, Ordering::Relaxed));
                    self.pe_suppressed_possess = self
                        .pe_suppressed_possess
                        .saturating_add(SPAWN_PE_SUPPRESSED_POSSESS.swap(0, Ordering::Relaxed));
                    self.suppressed_proxy_dialogue_calls = self
                        .suppressed_proxy_dialogue_calls
                        .saturating_add(SPAWN_PE_SUPPRESSED_DIALOGUE.swap(0, Ordering::Relaxed));
                }
                if !peer.actor_weak.is_explicitly_null() {
                    unsafe {
                        let Some(proxy_actor) = is_safe_proxy(g, peer.actor_weak, local_pawn)
                        else {
                            // Hard invariant violation: drop handles WITHOUT destroying actor/controller!
                            drop_unsafe_proxy_handles(peer, &mut self.unsafe_proxy_drops);
                            continue;
                        };
                        apply_proxy_visibility(
                            g,
                            peer,
                            local_pawn,
                            want_hidden,
                            &mut self.unsafe_proxy_drops,
                        );
                        apply_proxy_kinematics(
                            g,
                            proxy_actor,
                            peer,
                            air_changed || flying_changed,
                            is_flying,
                            is_boosting,
                            is_falling,
                            just_spawned || interp_snapped,
                        );
                        flight::sync_flight_aura_light(
                            g,
                            proxy_actor,
                            &mut peer.flight_aura_light_weak,
                            is_flying && !want_hidden,
                            if is_boosting { 1.0 } else { 0.0 },
                            want_hidden,
                        );
                        if is_flying && !want_hidden && remote_sparkle_mode.has_sparkles() {
                            peer.flight_sparkles.tick_ue(
                                g,
                                peer.pos,
                                peer.vel,
                                local_cam_loc,
                                remote_sparkle_mode,
                                true,
                                is_boosting,
                                false,
                                dt,
                            );
                        } else {
                            peer.flight_sparkles.destroy_all(g);
                        }

                        // Drain queued montages onto proxy `AnimBP_Holiday`.
                        while let Some((m, rate)) = peer.pending_montages.pop_front() {
                            play_montage_on_actor(g, proxy_actor, m, rate);
                        }

                        // Apply pending, cached, or default starter 3-slot outfit directly to proxy `CustomClothingManager`.
                        let outfit_to_apply = outfits.take_pending_proxy_outfit(peer_id).or_else(
                            || {
                                if just_spawned || !peer.outfit_applied {
                                    Some(
                                        outfits
                                            .peer_outfit(peer_id)
                                            .cloned()
                                            .unwrap_or_else(crate::sync::outfits::default_starter_outfit),
                                    )
                                } else {
                                    None
                                }
                            },
                        );
                        if let Some(slots) = outfit_to_apply {
                            let new_body = slots[crate::sync::outfits::SECTION_BODY as usize]
                                .as_ref()
                                .map(|s| s.asset_path.clone());
                            let body_coat_changed =
                                peer.outfit_applied && peer.last_applied_body_asset != new_body;
                            let rep =
                                OutfitSyncManager::apply_outfit_to_proxy_actor(g, proxy_actor, &slots);
                            if rep.ok || slots.iter().all(Option::is_none) {
                                peer.outfit_applied = true;
                                peer.last_applied_body_asset = new_body;
                                if body_coat_changed {
                                    peer.held_dirty = true;
                                    peer.held_reattach_delay_secs =
                                        Some(COAT_SWAP_HELD_REATTACH_DELAY_SECS);
                                }
                            }
                        }

                        // Sync cosmetic held item + damped spring-sway.
                        sync_proxy_held_item(
                            g,
                            proxy_actor,
                            peer,
                            sway_deg,
                            want_hidden,
                            &mut self.rejected_invalid_held_meshes,
                            &mut self.rejected_held_mesh_warn_count,
                        );

                        // Sync cosmetic BP_Bike2 / Bikev1 beneath proxy.
                        sync_proxy_bike(g, peer, want_hidden);

                        // Sample live skeletal hand socket world position so remote held tethers
                        // and throw launches plug directly into the peer's hand / held light coil.
                        if want_hidden {
                            peer.cached_hand_world_pos = None;
                        } else {
                            let hand_socket = preferred_tether_hand_socket(
                                &peer.held_item.socket_name,
                                peer.held_item.kind,
                            );
                            peer.cached_hand_world_pos =
                                read_proxy_hand_socket_world_pos_ue(g, proxy_actor, hand_socket)
                                    .and_then(|pos| validate_proxy_hand_socket_pos(pos, peer.pos));
                        }
                    }
                } else {
                    peer.cached_hand_world_pos = None;
                    unsafe {
                        peer.flight_sparkles.destroy_all(g);
                    }
                }
            } else {
                if is_flying && !want_hidden && remote_sparkle_mode.has_sparkles() {
                    peer.flight_sparkles.tick_sim(
                        peer.pos,
                        peer.vel,
                        remote_sparkle_mode,
                        true,
                        is_boosting,
                        dt,
                    );
                } else {
                    peer.flight_sparkles.clear_sim();
                }
                if let Some(slots) = outfits.take_pending_proxy_outfit(peer_id) {
                    // Headless coat-swap tracking for offline unit tests.
                    let new_body = slots[crate::sync::outfits::SECTION_BODY as usize]
                        .as_ref()
                        .map(|s| s.asset_path.clone());
                    let body_coat_changed =
                        peer.outfit_applied && peer.last_applied_body_asset != new_body;
                    peer.outfit_applied = true;
                    peer.last_applied_body_asset = new_body;
                    if body_coat_changed {
                        peer.held_dirty = true;
                        peer.held_reattach_delay_secs = Some(COAT_SWAP_HELD_REATTACH_DELAY_SECS);
                    }
                }
            }
        }

        // 6. Optional Co-op Head-Bounce check against visible same-zone proxies.
        if self.in_session && self.head_bounce_enabled && self.head_bounce_cooldown_secs <= 0.0 {
            if let Some(local_pos) = self.local_pos {
                let mut bounced_peer: Option<PeerId> = None;
                for (pid, peer) in &self.peers {
                    let same_zone = !self.local_zone.is_empty()
                        && self.local_settled
                        && peer.settled
                        && peer.zone == self.local_zone
                        && !peer.hidden
                        && peer.has_pose;
                    if same_zone
                        && check_head_bounce_collision(local_pos, self.local_vel, peer.pos)
                    {
                        bounced_peer = Some(*pid);
                        break;
                    }
                }
                if let Some(pid) = bounced_peer {
                    self.execute_head_bounce(g, local_pawn, pid, out_msgs);
                }
            }
        }
    }

    pub fn live_nametag_positions(&self) -> Vec<ProxyNametagPos> {
        let mut out = Vec::with_capacity(self.peers.len());
        let hide_all =
            self.cutscene_hidden || self.effective_wardrobe_hidden || !self.cached_env_spawn_ready;
        for peer in self.peers.values() {
            if peer.peer_id == self.local_peer_id {
                continue;
            }
            let visible = self.in_session
                && self.local_settled
                && peer.settled
                && !self.local_zone.is_empty()
                && peer.zone == self.local_zone
                && !hide_all
                && (peer.flags & pose_flags::IS_HIDDEN_IN_SCENE) == 0;
            out.push(ProxyNametagPos {
                peer_id: peer.peer_id,
                world_pos: [
                    peer.pos[0],
                    peer.pos[1],
                    peer.pos[2] + HEAD_NAMETAG_Z_OFFSET_CM,
                ],
                zone: peer.zone.clone(),
                visible,
            });
        }
        out
    }

    pub fn local_pawn_world_pos(&self) -> Option<[f32; 3]> {
        self.local_pos
    }

    /// Returns `(zone_id, world_pos, yaw_deg)` for `peer_id` (supporting both local and remote
    /// peers) when a valid finite pose and non-empty zone are tracked.
    pub fn peer_live_pos_and_yaw(&self, peer_id: PeerId) -> Option<(String, [f32; 3], f32)> {
        if peer_id == self.local_peer_id {
            let pos = self.local_pos?;
            if self.local_zone.is_empty() || !is_valid_world_pos(pos) {
                return None;
            }
            return Some((
                self.local_zone.clone(),
                pos,
                normalize_angle_deg(self.local_yaw_deg),
            ));
        }
        let peer = self.peers.get(&peer_id)?;
        if !peer.has_pose || peer.zone.is_empty() || !is_valid_world_pos(peer.pos) {
            return None;
        }
        Some((peer.zone.clone(), peer.pos, normalize_angle_deg(peer.yaw_deg)))
    }

    /// Returns the live world-space hand origin for a remote peer ONLY when that peer has a live,
    /// visible (not hidden), same-zone proxy with a valid finite pose. Prefers the freshly sampled
    /// `CharacterMesh0->GetSocketLocation(...)` hand socket and falls back to waist height (`z - 10`).
    pub fn peer_throw_hand_origin(&self, peer_id: PeerId, zone_id: &str) -> Option<[f32; 3]> {
        if !self.in_session || peer_id == self.local_peer_id {
            return None;
        }
        let zone = zone_id.trim();
        if zone.is_empty()
            || !self.local_settled
            || self.local_zone != zone
            || self.cutscene_hidden
            || self.effective_wardrobe_hidden
            || !self.cached_env_spawn_ready
        {
            return None;
        }
        let peer = self.peers.get(&peer_id)?;
        if !peer.settled
            || peer.zone != zone
            || !peer.has_pose
            || peer.hidden
            || (peer.flags & pose_flags::IS_HIDDEN_IN_SCENE) != 0
            || !is_valid_world_pos(peer.pos)
            || (peer.pos[0].abs() < 1e-3 && peer.pos[1].abs() < 1e-3 && peer.pos[2].abs() < 1e-3)
            || !peer.yaw_deg.is_finite()
        {
            return None;
        }
        if let Some(live_hand) = peer
            .cached_hand_world_pos
            .and_then(|pos| validate_proxy_hand_socket_pos(pos, peer.pos))
        {
            return Some(live_hand);
        }
        fallback_peer_throw_hand_origin(peer.pos, peer.yaw_deg)
    }

    #[cfg(test)]
    pub(crate) fn set_peer_cached_hand_world_pos_for_test(
        &mut self,
        peer_id: PeerId,
        pos: Option<[f32; 3]>,
    ) {
        if let Some(peer) = self.peers.get_mut(&peer_id) {
            peer.cached_hand_world_pos = pos;
        }
    }
}

impl ProxySyncManager {
    #[allow(clippy::too_many_arguments)]
    pub fn rpc_drive_local_pawn(
        &mut self,
        g: Option<&EngineGlobals>,
        delta_pos: Option<[f32; 3]>,
        abs_pos: Option<[f32; 3]>,
        yaw_deg: Option<f32>,
        vel: Option<[f32; 3]>,
        montage: Option<AnimMontageId>,
        held_item: Option<(HeldItemKind, Option<String>)>,
        trigger_bounce: bool,
        trigger_head_bounce: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        let live_pawn = g.and_then(|gg| unsafe { resolve_local_pawn(gg) });
        let base_pos = if let (Some(gg), Some(pawn)) = (g, live_pawn) {
            unsafe { get_actor_location(gg, pawn) }
                .map(|v| [v.x as f32, v.y as f32, v.z as f32])
                .or(self.local_pos)
                .unwrap_or([0.0; 3])
        } else {
            self.local_pos.unwrap_or([0.0; 3])
        };

        let mut target_pos = abs_pos.unwrap_or(base_pos);
        if let Some(d) = delta_pos {
            target_pos = [
                target_pos[0] + d[0],
                target_pos[1] + d[1],
                target_pos[2] + d[2],
            ];
        }
        let target_yaw = yaw_deg
            .map(normalize_angle_deg)
            .unwrap_or(self.local_yaw_deg);
        let mut target_vel = vel.unwrap_or(self.local_vel);
        if trigger_head_bounce {
            target_vel[2] = HEAD_BOUNCE_LAUNCH_VZ_CM_S as f32;
            self.local_flags |= pose_flags::IS_FALLING;
        }

        if let Some((kind, ref mesh_opt)) = held_item {
            if let Some(mp) = mesh_opt.as_deref() {
                if !is_valid_held_mesh_path(mp) {
                    return Err(format!(
                        "invalid held_item mesh path '{mp}' (must start with /Game/ without '..')"
                    ));
                }
            }
            let is_neon = matches!(kind, HeldItemKind::Neon);
            let default_mesh = match kind {
                HeldItemKind::Scissors => Some(PATH_SCISSORS_MESH.to_string()),
                HeldItemKind::StringLight
                | HeldItemKind::Neon
                | HeldItemKind::Garland
                | HeldItemKind::Tinsel => Some(PATH_HELD_CABLE_SK.to_string()),
                _ => None,
            };
            let (sock, rel_pos, rel_rot, rel_scale) = default_held_item_pose(kind);
            self.local_held_item = HeldItemVisualState {
                kind,
                mesh_path: mesh_opt.clone().or(default_mesh),
                socket_name: sock.to_string(),
                rel_pos,
                rel_rot,
                rel_scale,
                bulb_palette: if matches!(kind, HeldItemKind::StringLight) {
                    Some(DEFAULT_STRING_LIGHT_PALETTE)
                } else {
                    None
                },
                is_neon,
                mat_overrides: Vec::new(),
            };
            // Latch override so `sample_local_held_item` does NOT clobber explicit RPC held_item
            // back to `StringLight` on the next 0.15s poll unless live in-game equipment changes.
            self.local_held_override = true;
            if let (Some(gg), Some(pawn)) = (g, live_pawn) {
                unsafe {
                    self.override_baseline_equipped_ptr = ue_ui::read_obj_prop(gg, pawn, "EquippedItem")
                        .map(|p| p as usize)
                        .unwrap_or(0);
                    self.override_baseline_scissor = read_bool_prop_any(
                        gg,
                        pawn,
                        &["ScissorModeActive", "IsScissorMode", "bScissorMode", "InScissorMode"],
                    )
                    .unwrap_or(false);
                }
            }
        }

        self.local_pos = Some(target_pos);
        self.local_yaw_deg = target_yaw;
        self.local_vel = target_vel;

        // Drive live UE pawn if available.
        if let (Some(gg), Some(pawn)) = (g, live_pawn) {
            unsafe {
                with_mod_call_guard(|| {
                    if delta_pos.is_some() || abs_pos.is_some() || yaw_deg.is_some() {
                        set_actor_location_and_yaw(gg, pawn, target_pos, target_yaw);
                    }
                    if vel.is_some() || trigger_head_bounce {
                        write_char_move_velocity(gg, pawn, target_vel);
                    }
                    if let Some(m) = montage {
                        play_montage_on_actor(gg, pawn, m, 1.0);
                    }
                    if trigger_head_bounce {
                        launch_character_z(gg, pawn, HEAD_BOUNCE_LAUNCH_VZ_CM_S);
                    }
                });
            }
        }

        let mut emitted = 0usize;
        let loc_hash = hash_location_id(&self.local_zone);
        if self.in_session {
            let pose = self.build_local_pose(target_pos);
            self.last_sent_pose = Some(pose.clone());
            out_msgs.push((None, NetMessage::PlayerPose(pose)));
            self.poses_sent = self.poses_sent.saturating_add(1);
            emitted += 1;

            if let Some(m) = montage {
                out_msgs.push((
                    None,
                    NetMessage::PlayerAnimEvent {
                        peer_id: self.local_peer_id,
                        location_id_hash: loc_hash,
                        montage: m,
                        play_rate: 1.0,
                    },
                ));
                self.anim_events_sent = self.anim_events_sent.saturating_add(1);
                emitted += 1;
            }

            if held_item.is_some() {
                self.last_sent_held_item = Some(self.local_held_item.clone());
                out_msgs.push((
                    None,
                    NetMessage::PlayerHeldItem {
                        peer_id: self.local_peer_id,
                        kind: self.local_held_item.kind,
                        mesh_path: self.local_held_item.mesh_path.clone(),
                        socket_name: self.local_held_item.socket_name.clone(),
                        rel_pos: self.local_held_item.rel_pos,
                        rel_rot: self.local_held_item.rel_rot,
                        rel_scale: self.local_held_item.rel_scale,
                        bulb_palette: self.local_held_item.bulb_palette,
                        is_neon: self.local_held_item.is_neon,
                        mat_overrides: self.local_held_item.mat_overrides.clone(),
                    },
                ));
                self.held_items_sent = self.held_items_sent.saturating_add(1);
                emitted += 1;
            }

            if trigger_bounce {
                let pad_pos_cm = [
                    target_pos[0].round() as i32,
                    target_pos[1].round() as i32,
                    target_pos[2].round() as i32,
                ];
                out_msgs.push((
                    None,
                    NetMessage::WorldBouncePad {
                        location_id_hash: loc_hash,
                        pad_pos_cm,
                    },
                ));
                self.bounce_pads_sent = self.bounce_pads_sent.saturating_add(1);
                emitted += 1;
                if let Some(gg) = g {
                    self.is_replaying_bounce = true;
                    unsafe {
                        trigger_nearest_bounce_pad_fx(gg, pad_pos_cm);
                    }
                    self.is_replaying_bounce = false;
                }
            }

            if trigger_head_bounce {
                let nearest_peer = self
                    .peers
                    .values()
                    .find(|p| p.settled && p.zone == self.local_zone)
                    .map(|p| p.peer_id);
                if let Some(pid) = nearest_peer {
                    self.execute_head_bounce(g, live_pawn, pid, out_msgs);
                    emitted += 1;
                } else {
                    self.head_bounces_triggered = self.head_bounces_triggered.saturating_add(1);
                    out_msgs.push((
                        None,
                        NetMessage::PlayerAnimEvent {
                            peer_id: self.local_peer_id,
                            location_id_hash: loc_hash,
                            montage: AnimMontageId::BumpFwd,
                            play_rate: 1.0,
                        },
                    ));
                    self.anim_events_sent = self.anim_events_sent.saturating_add(1);
                    emitted += 1;
                }
            }
        } else if trigger_head_bounce {
            self.head_bounces_triggered = self.head_bounces_triggered.saturating_add(1);
        }

        Ok(serde_json::json!({
            "pos": target_pos,
            "yaw_deg": target_yaw,
            "vel": target_vel,
            "zone": self.local_zone,
            "held_kind": held_kind_label(self.local_held_item.kind),
            "messages_emitted": emitted,
            "head_bounces_triggered": self.head_bounces_triggered,
        }))
    }

    pub fn snapshot(&self) -> ProxySyncSnapshot {
        let mut spawned_ue = 0usize;
        let mut peers = Vec::with_capacity(self.peers.len());
        for p in self.peers.values() {
            let spawned = !p.actor_weak.is_explicitly_null();
            if spawned {
                spawned_ue += 1;
            }
            peers.push(ProxyPeerTelemetry {
                peer_id: p.peer_id,
                zone: p.zone.clone(),
                settled: p.settled,
                spawned,
                hidden: p.hidden,
                pos: p.pos,
                yaw_deg: p.yaw_deg,
                vel: p.vel,
                flags: p.flags,
                aim_pitch_deg: p.aim_pitch_deg,
                held_kind: held_kind_label(p.held_item.kind).to_string(),
                held_mesh_path: p.held_item.mesh_path.clone(),
                held_socket: p.held_item.socket_name.clone(),
                held_scale: p.held_item.rel_scale,
                held_mat_overrides: p.held_item.mat_overrides.clone(),
                held_glow_active: derive_held_glow_light_spec(
                    p.held_item.kind,
                    p.held_item.mesh_path.as_deref(),
                    p.held_item.bulb_palette.as_ref(),
                    p.held_item.is_neon,
                )
                .is_some(),
                held_sway_deg: p.sway.angle_deg,
                bike_attached: p.bike_attached,
                last_montage: p.last_montage,
                interp_delay_ms: (p.interp.interp_delay_secs * 1000.0) as f32,
                outfit_applied: p.outfit_applied,
                snap_count: p.interp.snap_count,
            });
        }
        ProxySyncSnapshot {
            in_session: self.in_session,
            local_peer_id: self.local_peer_id,
            head_bounce_enabled: self.head_bounce_enabled,
            local_zone: self.local_zone.clone(),
            local_settled: self.local_settled,
            cutscene_hidden: self.cutscene_hidden,
            wardrobe_hidden: self.effective_wardrobe_hidden,
            local_pos: self.local_pos,
            local_yaw_deg: self.local_yaw_deg,
            local_vel: self.local_vel,
            local_held_kind: held_kind_label(self.local_held_item.kind).to_string(),
            local_held_mesh_path: self.local_held_item.mesh_path.clone(),
            local_held_scale: self.local_held_item.rel_scale,
            local_held_mat_overrides: self.local_held_item.mat_overrides.clone(),
            active_proxy_count: self.peers.len(),
            spawned_ue_proxy_count: spawned_ue,
            poses_sent: self.poses_sent,
            poses_received: self.poses_received,
            anim_events_sent: self.anim_events_sent,
            anim_events_received: self.anim_events_received,
            held_items_sent: self.held_items_sent,
            held_items_received: self.held_items_received,
            bounce_pads_sent: self.bounce_pads_sent,
            bounce_pads_received: self.bounce_pads_received,
            head_bounces_triggered: self.head_bounces_triggered,
            pe_suppressed_possess: self.pe_suppressed_possess,
            pe_suppressed_clothing_reg: self.pe_suppressed_clothing_reg,
            pe_suppressed_convo_reg: self.pe_suppressed_convo_reg,
            pe_suppressed_proxy_tick: self.pe_suppressed_proxy_tick,
            suppressed_proxy_dialogue_calls: self.suppressed_proxy_dialogue_calls,
            unsafe_proxy_drops: self.unsafe_proxy_drops,
            rejected_invalid_held_meshes: self.rejected_invalid_held_meshes,
            peers,
        }
    }

    fn build_local_pose(&self, pos: [f32; 3]) -> PlayerPose {
        PlayerPose {
            peer_id: self.local_peer_id,
            location_id_hash: hash_location_id(&self.local_zone),
            pos,
            yaw_i16: yaw_deg_to_i16(self.local_yaw_deg),
            vel: vel_f32_to_i16(self.local_vel),
            flags: compute_local_pose_flags(
                self.local_flags | self.flight_controller.pose_bits(),
                self.cutscene_hidden,
                self.effective_wardrobe_hidden,
            ),
            aim_pitch_i8: pitch_deg_to_i8(self.local_aim_pitch_deg),
            flight_sparkle: self.local_flight_mode.to_pose_sparkle_u8(),
        }
    }

    fn tick_local_flight(
        &mut self,
        g: Option<&EngineGlobals>,
        local_pawn: Option<*mut UObject>,
        now_effective_hidden: bool,
        dt: f32,
    ) -> [f32; 3] {
        let flight_enabled = self.local_flight_mode.is_enabled();
        let flight_zone_ok = self.local_zone.is_empty()
            || (self.local_settled && crate::sync::streaming::is_playable_zone(&self.local_zone));
        let in_bike = (self.local_flags & pose_flags::IS_IN_BIKE) != 0;
        let aiming = (self.local_flags & pose_flags::IS_AIMING) != 0;
        let paused = self.local_paused || now_effective_hidden;

        if let Some(g) = g {
            let world = unsafe { ue_ui::get_live_gworld(g) };
            let pc = world.and_then(|w| unsafe { ue_ui::get_primary_player_controller(g, w) });
            let mut input = if let (Some(pc_ptr), Some(pawn_ptr)) = (pc, local_pawn) {
                unsafe {
                    flight::sample_flight_input(
                        g,
                        pc_ptr,
                        pawn_ptr,
                        flight_enabled && flight_zone_ok,
                        self.local_move_speed_pct,
                        paused,
                        in_bike,
                        aiming,
                    )
                }
            } else {
                flight::FlightInput {
                    host_flight_enabled: false,
                    move_speed_pct: self.local_move_speed_pct,
                    paused,
                    in_bike,
                    aiming,
                    ..flight::FlightInput::default()
                }
            };

            if let Some(want_fly) = self.pending_flight_toggle.take() {
                if !want_fly && self.flight_controller.is_flying() {
                    input.host_flight_enabled = false;
                } else if want_fly
                    && !self.flight_controller.is_flying()
                    && flight_enabled
                    && flight_zone_ok
                    && !in_bike
                    && !paused
                {
                    input.toggle_f = true;
                }
            }

            let step = self.flight_controller.step(input, dt);
            self.local_flags =
                (self.local_flags & !(pose_flags::IS_FLYING | pose_flags::IS_FLIGHT_BOOST))
                    | step.pose_bits;
            if step.flying {
                self.local_vel = step.desired_velocity_cm_s;
            }
            let pawn_ptr = local_pawn.unwrap_or(core::ptr::null_mut());
            unsafe {
                flight::apply_local_flight_step(
                    g,
                    pawn_ptr,
                    &step,
                    &mut self.local_flight_mesh_baseline,
                    &mut self.local_flight_aura_light_weak,
                    &mut self.local_flight_montage_weak,
                );
            }
            let cam_loc = match (pc, self.local_pos) {
                (Some(pc_ptr), Some(pos)) => unsafe {
                    read_local_camera_location_ue(g, pc_ptr, pos)
                },
                (_, Some(pos)) => [pos[0], pos[1], pos[2] + 64.0],
                _ => [0.0, 0.0, 120.0],
            };
            if step.flying
                && !now_effective_hidden
                && self.local_flight_mode.has_sparkles()
                && flight_zone_ok
            {
                let origin = self.local_pos.unwrap_or([0.0; 3]);
                unsafe {
                    self.local_flight_sparkles.tick_ue(
                        g,
                        origin,
                        step.desired_velocity_cm_s,
                        cam_loc,
                        self.local_flight_mode,
                        true,
                        step.boosting,
                        false,
                        dt,
                    );
                }
            } else {
                unsafe {
                    self.local_flight_sparkles.destroy_all(g);
                }
            }
            cam_loc
        } else {
            let mut input = flight::FlightInput {
                host_flight_enabled: flight_enabled && flight_zone_ok,
                move_speed_pct: self.local_move_speed_pct,
                paused,
                in_bike,
                aiming,
                ..flight::FlightInput::default()
            };
            if let Some(want_fly) = self.pending_flight_toggle.take() {
                if !want_fly && self.flight_controller.is_flying() {
                    input.host_flight_enabled = false;
                } else if want_fly
                    && !self.flight_controller.is_flying()
                    && flight_enabled
                    && flight_zone_ok
                    && !in_bike
                    && !paused
                {
                    input.toggle_f = true;
                }
            }
            let step = self.flight_controller.step(input, dt);
            self.local_flags =
                (self.local_flags & !(pose_flags::IS_FLYING | pose_flags::IS_FLIGHT_BOOST))
                    | step.pose_bits;
            if step.flying {
                self.local_vel = step.desired_velocity_cm_s;
            }
            if step.flying
                && !now_effective_hidden
                && self.local_flight_mode.has_sparkles()
                && flight_zone_ok
            {
                let origin = self.local_pos.unwrap_or([0.0; 3]);
                self.local_flight_sparkles.tick_sim(
                    origin,
                    step.desired_velocity_cm_s,
                    self.local_flight_mode,
                    true,
                    step.boosting,
                    dt,
                );
            } else {
                self.local_flight_sparkles.clear_sim();
            }
            let pos = self.local_pos.unwrap_or([0.0; 3]);
            [pos[0], pos[1], pos[2] + 64.0]
        }
    }

    fn emit_local_pose_if_due(
        &mut self,
        dt: f32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if !self.local_settled || self.local_zone.is_empty() {
            return;
        }
        let Some(pos) = self.local_pos else {
            return;
        };
        self.pose_send_accum_secs += dt;
        let pose = self.build_local_pose(pos);
        let speed = (self.local_vel[0] * self.local_vel[0]
            + self.local_vel[1] * self.local_vel[1]
            + self.local_vel[2] * self.local_vel[2])
            .sqrt();
        let changed = self.last_sent_pose.as_ref().map_or(true, |prev| {
            let prev_vel = vel_i16_to_f32(prev.vel);
            let prev_horiz = (prev_vel[0] * prev_vel[0] + prev_vel[1] * prev_vel[1]).sqrt();
            let stop_edge = prev_horiz >= IDLE_VEL_CLAMP_CM_S && speed < IDLE_VEL_CLAMP_CM_S;
            dist3_cm(prev.pos, pose.pos) > 0.5
                || (prev.yaw_i16 as i32 - pose.yaw_i16 as i32).abs() > 16
                || prev.flags != pose.flags
                || prev.flight_sparkle != pose.flight_sparkle
                || speed >= IDLE_VEL_CLAMP_CM_S
                || stop_edge
                || dist3_cm(prev_vel, self.local_vel) > 10.0
        });
        let interval = if changed {
            POSE_ACTIVE_INTERVAL_SECS
        } else {
            POSE_IDLE_INTERVAL_SECS
        };
        if self.pose_send_accum_secs >= interval {
            // Preserve fractional remainder so 30/60/144 FPS cadence never drifts or aliases.
            self.pose_send_accum_secs = (self.pose_send_accum_secs - interval).min(interval);
            self.last_sent_pose = Some(pose.clone());
            out_msgs.push((None, NetMessage::PlayerPose(pose)));
            self.poses_sent = self.poses_sent.saturating_add(1);
        }
    }

    fn execute_head_bounce(
        &mut self,
        g: Option<&EngineGlobals>,
        local_pawn: Option<*mut UObject>,
        bounced_peer_id: PeerId,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        self.head_bounce_cooldown_secs = HEAD_BOUNCE_COOLDOWN_SECS;
        self.head_bounces_triggered = self.head_bounces_triggered.saturating_add(1);
        self.local_vel[2] = HEAD_BOUNCE_LAUNCH_VZ_CM_S as f32;

        if let Some(peer) = self.peers.get_mut(&bounced_peer_id) {
            peer.last_montage = Some(AnimMontageId::BumpFwd);
            if let Some(g) = g {
                unsafe {
                    if let Some(pawn) = local_pawn {
                        with_mod_call_guard(|| {
                            launch_character_z(g, pawn, HEAD_BOUNCE_LAUNCH_VZ_CM_S);
                        });
                    }
                    if let Some(proxy_actor) = is_safe_proxy(g, peer.actor_weak, local_pawn) {
                        play_montage_on_actor(g, proxy_actor, AnimMontageId::BumpFwd, 1.0);
                    }
                    if let Some(world) = ue_ui::get_live_gworld(g) {
                        ue_ui::play_wwise_sfx(g, world, SFX_BOUNCE_PAD);
                    }
                }
            }
        }

        let loc_hash = hash_location_id(&self.local_zone);
        out_msgs.push((
            None,
            NetMessage::PlayerAnimEvent {
                peer_id: self.local_peer_id,
                location_id_hash: loc_hash,
                montage: AnimMontageId::Jump,
                play_rate: 1.0,
            },
        ));
        self.anim_events_sent = self.anim_events_sent.saturating_add(1);
    }

    fn can_spawn_proxies(&mut self, g: &EngineGlobals, local_pawn: Option<*mut UObject>) -> bool {
        if !self.in_session || !self.local_settled || self.local_zone.is_empty() || self.cutscene_hidden
        {
            return false;
        }
        if local_pawn.is_none() {
            return false;
        }
        if self.settle_elapsed_secs < LOCAL_SETTLE_DELAY_SECS && self.local_valid_ticks < 2 {
            return false;
        }
        if self.can_spawn_poll_cooldown_secs <= 0.0 {
            self.can_spawn_poll_cooldown_secs = 0.25;
            unsafe {
                let loading_movie = is_loading_movie_playing_cached(g, &mut self.cached_loading_movie_weak);
                let levels_done = are_all_levels_finished_loading_cached(g, &mut self.cached_level_mgr_weak);
                self.cached_env_spawn_ready =
                    loading_movie != Some(true) && levels_done != Some(false);
            }
        }
        self.cached_env_spawn_ready
    }

    fn is_proxy_character_actor_ptr(&self, g: &EngineGlobals, obj: *mut c_void) -> bool {
        let target = obj as *mut UObject;
        unsafe {
            self.peers.values().any(|p| {
                !p.actor_weak.is_explicitly_null() && ue_ui::resolve_weak(g, p.actor_weak) == Some(target)
            })
        }
    }

    fn is_proxy_dialogue_or_interaction_obj(&self, g: &EngineGlobals, obj: *mut c_void) -> bool {
        if obj.is_null() || self.peers.is_empty() {
            return false;
        }
        let target = obj as *mut UObject;
        let mut proxy_addrs: Vec<usize> = Vec::with_capacity(self.peers.len() * 4);
        unsafe {
            for peer in self.peers.values() {
                for weak in [
                    peer.actor_weak,
                    peer.dialogue_comp_weak,
                    peer.voice_comp_weak,
                    peer.interaction_trigger_weak,
                ] {
                    if !weak.is_explicitly_null() {
                        if let Some(p) = ue_ui::resolve_weak(g, weak) {
                            proxy_addrs.push(p as usize);
                        }
                    }
                }
            }
            if proxy_addrs.is_empty() {
                return false;
            }
            let mut outers = [0usize; 3];
            let mut cur = target;
            for slot in &mut outers {
                if cur.is_null() || !is_readable_range(cur as usize, size_of::<UObject>()) {
                    break;
                }
                let next = (*cur).outer_private;
                if next.is_null() {
                    break;
                }
                *slot = next as usize;
                cur = next;
            }
            should_suppress_proxy_dialogue_event(
                "PlayDialogueFromID",
                target as usize,
                &outers,
                &proxy_addrs,
            )
        }
    }

    unsafe fn parms_reference_proxy(
        &self,
        g: &EngineGlobals,
        receiver: *mut UObject,
        func_name: &str,
        parms: *mut c_void,
    ) -> bool {
        if parms.is_null() {
            return false;
        }
        let check_obj_or_outer = |ptr: *mut UObject| -> bool {
            if ptr.is_null() || !is_readable_range(ptr as usize, size_of::<UObject>()) {
                return false;
            }
            if self.is_registered_proxy_ptr(g, ptr as *mut c_void) {
                return true;
            }
            let outer = (*ptr).outer_private;
            !outer.is_null() && self.is_registered_proxy_ptr(g, outer as *mut c_void)
        };

        if let Some(func) = ue_ui::find_fn_on_obj(g, receiver, func_name) {
            let pool = global_name_pool(g);
            let mut field = (*func).base.child_properties;
            let mut saw_obj_prop = false;
            while !field.is_null() && is_readable_range(field as usize, size_of::<FProperty>()) {
                let prop = &*(field as *const FProperty);
                let is_obj = !prop.base.class_private.is_null()
                    && is_readable_range(prop.base.class_private as usize, 64)
                    && pool
                        .and_then(|p| p.resolve_name((*prop.base.class_private).name))
                        .is_some_and(|n| {
                            matches!(
                                n.as_str(),
                                "ObjectProperty" | "ClassProperty" | "ObjectPropertyBase"
                            )
                        });
                if is_obj {
                    saw_obj_prop = true;
                    let off = prop.offset_internal.max(0) as usize;
                    if is_readable_range(parms as usize + off, size_of::<*mut UObject>()) {
                        let candidate = core::ptr::read_unaligned(
                            (parms as *const u8).add(off) as *const *mut UObject,
                        );
                        if check_obj_or_outer(candidate) {
                            return true;
                        }
                    }
                }
                field = (*field).next;
            }
            if saw_obj_prop {
                return false;
            }
        }

        // Fallback if UFunction reflection was unavailable: inspect first pointer slot safely.
        if is_readable_range(parms as usize, size_of::<*mut UObject>()) {
            let first = core::ptr::read_unaligned(parms as *const *mut UObject);
            if check_obj_or_outer(first) {
                return true;
            }
        }
        false
    }

    unsafe fn try_capture_local_montage(
        &mut self,
        g: &EngineGlobals,
        obj: *mut UObject,
        func_name: &str,
        parms: *mut c_void,
    ) {
        let Some(local_pawn) = resolve_local_pawn(g) else {
            return;
        };
        // Verify obj is either local_pawn itself or its CharacterMesh0 AnimInstance.
        let is_local = obj == local_pawn || {
            let mut cur = obj;
            let mut matched = false;
            for _ in 0..4 {
                if cur.is_null() || !is_readable_range(cur as usize, size_of::<UObject>()) {
                    break;
                }
                if cur == local_pawn {
                    matched = true;
                    break;
                }
                cur = (*cur).outer_private;
            }
            matched
        };
        if !is_local {
            return;
        }
        let Some(func) = ue_ui::find_fn_on_obj(g, obj, func_name) else {
            return;
        };
        let Some(pool) = global_name_pool(g) else {
            return;
        };
        let mut montage_ptr: *mut UObject = core::ptr::null_mut();
        let mut play_rate = 1.0f32;

        let mut field = (*func).base.child_properties;
        while !field.is_null() && is_readable_range(field as usize, size_of::<FProperty>()) {
            let prop = &*(field as *const FProperty);
            let off = prop.offset_internal.max(0) as usize;
            let pname = pool.resolve_name(prop.base.name_private).unwrap_or_default();
            let is_obj = !prop.base.class_private.is_null()
                && is_readable_range(prop.base.class_private as usize, 64)
                && matches!(
                    pool.resolve_name((*prop.base.class_private).name).as_deref(),
                    Some("ObjectProperty" | "ClassProperty" | "ObjectPropertyBase")
                );
            if is_obj && (pname.contains("Montage") || montage_ptr.is_null()) {
                if is_readable_range(parms as usize + off, size_of::<*mut UObject>()) {
                    let p = core::ptr::read_unaligned(
                        (parms as *const u8).add(off) as *const *mut UObject,
                    );
                    if !p.is_null() {
                        montage_ptr = p;
                    }
                }
            } else if prop.element_size == 4 && pname.contains("Rate") {
                if is_readable_range(parms as usize + off, 4) {
                    let r = core::ptr::read_unaligned((parms as *const u8).add(off) as *const f32);
                    if r.is_finite() && r > 0.05 {
                        play_rate = r.clamp(0.25, 3.0);
                    }
                }
            }
            field = (*field).next;
        }

        if !montage_ptr.is_null() && is_readable_range(montage_ptr as usize, size_of::<UObject>()) {
            if let Some(mname) = pool.resolve_name((*montage_ptr).name_private) {
                if let Some(id) = montage_from_asset_name(&mname) {
                    let dup = self
                        .last_emitted_montage
                        .is_some_and(|(lid, lt)| lid == id && (self.clock_secs - lt) < 0.15);
                    if !dup && self.pending_out_anim_events.len() < 8 {
                        self.pending_out_anim_events.push_back((id, play_rate));
                        self.last_emitted_montage = Some((id, self.clock_secs));
                    }
                }
            }
        }
    }

    unsafe fn sample_local_pawn_state(&mut self, g: &EngineGlobals, pawn: *mut UObject, dt: f32) {
        if let Some(loc) = get_actor_location(g, pawn) {
            self.local_pos = Some([loc.x as f32, loc.y as f32, loc.z as f32]);
        }
        if let Some(rot) = get_actor_rotation(g, pawn) {
            self.local_yaw_deg = normalize_angle_deg(rot.yaw as f32);
            let p = rot.pitch as f32;
            self.local_aim_pitch_deg = if p.is_finite() { p.clamp(-90.0, 90.0) } else { 0.0 };
        }
        let mut flags = 0u8;
        if let Some(vel) = read_char_move_velocity(g, pawn) {
            self.local_vel = vel;
            let horiz = (vel[0] * vel[0] + vel[1] * vel[1]).sqrt();
            let char_running = read_bool_prop_any(g, pawn, &["IsRunning"]).unwrap_or(false);
            if char_running || horiz > 360.0 {
                flags |= pose_flags::IS_SPRINTING;
            }
        }
        if read_char_move_is_falling(g, pawn) {
            flags |= pose_flags::IS_FALLING;
        }
        if read_bool_prop_any(g, pawn, &["IsInBike", "bIsInBike", "InBikeMode"]).unwrap_or(false) {
            flags |= pose_flags::IS_IN_BIKE;
        }
        if read_bool_prop_any(
            g,
            pawn,
            &["ScissorModeActive", "IsScissorMode", "bScissorMode", "InScissorMode"],
        )
        .unwrap_or(false)
        {
            flags |= pose_flags::IS_SCISSOR_MODE;
        }
        if read_bool_prop_any(g, pawn, &["IsAiming", "bIsAiming"]).unwrap_or(false) {
            flags |= pose_flags::IS_AIMING;
        }
        self.local_flags = compute_local_pose_flags(
            flags,
            self.cutscene_hidden,
            self.effective_wardrobe_hidden,
        );

        if self.in_session {
            self.local_montage_poll_accum += dt;
            if self.local_montage_poll_accum >= 0.05 {
                self.local_montage_poll_accum = 0.0;
                let cur = poll_local_active_montage(g, pawn);
                if let Some(id) = should_emit_polled_montage(
                    self.local_active_montage,
                    self.local_active_montage_pos,
                    cur,
                    self.last_emitted_montage,
                    self.clock_secs,
                ) {
                    if self.pending_out_anim_events.len() < 8 {
                        self.pending_out_anim_events.push_back((id, 1.0));
                        self.last_emitted_montage = Some((id, self.clock_secs));
                    }
                }
                match cur {
                    Some((id, pos)) => {
                        self.local_active_montage = Some(id);
                        self.local_active_montage_pos = pos;
                    }
                    None => {
                        self.local_active_montage = None;
                        self.local_active_montage_pos = 0.0;
                    }
                }
            }
        }

        self.local_held_poll_accum += dt;
        if self.local_held_poll_accum >= 0.15 {
            self.local_held_poll_accum = 0.0;
            let live_eq_ptr = ue_ui::read_obj_prop(g, pawn, "EquippedItem")
                .map(|p| p as usize)
                .unwrap_or(0);
            let live_scissor = (flags & pose_flags::IS_SCISSOR_MODE) != 0;
            if self.local_held_override {
                if live_eq_ptr != self.override_baseline_equipped_ptr
                    || live_scissor != self.override_baseline_scissor
                {
                    self.local_held_override = false;
                }
            }
            if !self.local_held_override {
                if let Some(sampled) = sample_local_held_item(g, pawn, flags) {
                    self.local_held_item = sampled;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Live UE 5.4.4 Safe Proxy Spawning, Neutralization & Invariants
// ---------------------------------------------------------------------------

/// Hard `is_safe_proxy` invariant checked before EVERY proxy move, material edit, or destroy.
///
/// Returns `None` if `!weak.is_valid()`, `actor == local_pawn`, `actor->IsPlayerControlled()`,
/// or `actor->GetController()` is an `APlayerController`. On `None`, callers MUST drop the
/// handle WITHOUT destroying the actor or its controller.
pub unsafe fn is_safe_proxy(
    g: &EngineGlobals,
    weak: FWeakObjectPtr,
    local_pawn: Option<*mut UObject>,
) -> Option<*mut UObject> {
    if weak.is_explicitly_null() {
        return None;
    }
    let actor = ue_ui::resolve_weak(g, weak)?;
    if actor.is_null() || !is_readable_range(actor as usize, size_of::<UObject>()) {
        return None;
    }
    if local_pawn == Some(actor) {
        return None;
    }
    if is_actor_player_controlled(g, actor) {
        return None;
    }
    if let Some(ctrl) = get_actor_controller(g, actor) {
        if is_player_controller_object(g, ctrl) {
            return None;
        }
    }
    Some(actor)
}

unsafe fn is_actor_player_controlled(g: &EngineGlobals, actor: *mut UObject) -> bool {
    if let Some(func) = ue_ui::find_fn_on_obj(g, actor, "IsPlayerControlled") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, actor, func).is_ok() {
            if let Some(v) = p.read_prop::<u8>(g, func, "ReturnValue") {
                return v != 0;
            }
        }
    }
    false
}

unsafe fn get_actor_controller(g: &EngineGlobals, actor: *mut UObject) -> Option<*mut UObject> {
    if let Some(ctrl) = ue_ui::read_obj_prop(g, actor, "Controller") {
        return Some(ctrl);
    }
    if let Some(func) = ue_ui::find_fn_on_obj(g, actor, "GetController") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, actor, func).is_ok() {
            if let Some(ctrl) = p.read_prop::<*mut UObject>(g, func, "ReturnValue") {
                if !ctrl.is_null() && is_readable_range(ctrl as usize, size_of::<UObject>()) {
                    return Some(ctrl);
                }
            }
        }
    }
    None
}

unsafe fn is_player_controller_object(g: &EngineGlobals, ctrl: *mut UObject) -> bool {
    if ctrl.is_null() || !is_readable_range(ctrl as usize, size_of::<UObject>()) {
        return false;
    }
    let pc_cls = ue_ui::find_or_load_class(g, "/Script/Engine.PlayerController");
    if !pc_cls.is_null() && (*ctrl).is_a(&(*pc_cls).base) {
        return true;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let cls = (*ctrl).class_private;
    if !cls.is_null() && is_readable_range(cls as usize, size_of::<UObject>()) {
        if let Some(cname) = pool.resolve_name((*cls).base.base.base.name_private) {
            return cname.contains("PlayerController") || cname.starts_with("PC_");
        }
    }
    false
}

fn drop_unsafe_proxy_handles(peer: &mut RemoteProxyEntry, drop_counter: &mut u64) {
    *drop_counter = drop_counter.saturating_add(1);
    logger::warn(
        "PROXY_SYNC",
        &format!(
            "is_safe_proxy violated for peer={} — dropping weak handles without destroying actor",
            peer.peer_id
        ),
    );
    peer.actor_weak = FWeakObjectPtr::INVALID;
    peer.clothing_mgr_weak = FWeakObjectPtr::INVALID;
    peer.dialogue_comp_weak = FWeakObjectPtr::INVALID;
    peer.voice_comp_weak = FWeakObjectPtr::INVALID;
    peer.interaction_trigger_weak = FWeakObjectPtr::INVALID;
    peer.held_actor_weak = FWeakObjectPtr::INVALID;
    peer.held_offhand_actor_weak = FWeakObjectPtr::INVALID;
    peer.held_offhand_kind = OffhandBulbSpec::None;
    peer.held_light_actor_weak = FWeakObjectPtr::INVALID;
    peer.flight_aura_light_weak = FWeakObjectPtr::INVALID;
    peer.flight_sparkles = FlightSparklePool::remote();
    peer.flight_mesh_baseline = None;
    peer.prev_is_flying = false;
    peer.bike_actor_weak = FWeakObjectPtr::INVALID;
    peer.cached_hand_world_pos = None;
}

unsafe fn despawn_peer_actors(
    g: &EngineGlobals,
    peer: &mut RemoteProxyEntry,
    local_pawn: Option<*mut UObject>,
    drop_counter: &mut u64,
) {
    if let Some(held) = ue_ui::resolve_weak(g, peer.held_actor_weak) {
        if local_pawn != Some(held) {
            destroy_actor(g, held);
        }
    }
    peer.held_actor_weak = FWeakObjectPtr::INVALID;

    if let Some(offhand) = ue_ui::resolve_weak(g, peer.held_offhand_actor_weak) {
        if local_pawn != Some(offhand) {
            destroy_actor(g, offhand);
        }
    }
    peer.held_offhand_actor_weak = FWeakObjectPtr::INVALID;
    peer.held_offhand_kind = OffhandBulbSpec::None;

    if let Some(held_light) = ue_ui::resolve_weak(g, peer.held_light_actor_weak) {
        if local_pawn != Some(held_light) {
            destroy_actor(g, held_light);
        }
    }
    peer.held_light_actor_weak = FWeakObjectPtr::INVALID;

    if let Some(aura_light) = ue_ui::resolve_weak(g, peer.flight_aura_light_weak) {
        if local_pawn != Some(aura_light) {
            flight::destroy_flight_aura_light(g, &mut peer.flight_aura_light_weak);
        } else {
            peer.flight_aura_light_weak = FWeakObjectPtr::INVALID;
        }
    } else {
        peer.flight_aura_light_weak = FWeakObjectPtr::INVALID;
    }

    peer.flight_sparkles.destroy_all(g);
    peer.flight_mesh_baseline = None;
    peer.prev_is_flying = false;

    if let Some(bike) = ue_ui::resolve_weak(g, peer.bike_actor_weak) {
        if local_pawn != Some(bike) {
            destroy_actor(g, bike);
        }
    }
    peer.bike_actor_weak = FWeakObjectPtr::INVALID;

    if !peer.actor_weak.is_explicitly_null() {
        if let Some(actor) = is_safe_proxy(g, peer.actor_weak, local_pawn) {
            unregister_proxy_from_singletons(g, actor, ue_ui::resolve_weak(g, peer.clothing_mgr_weak));
            destroy_actor(g, actor);
        } else if ue_ui::resolve_weak(g, peer.actor_weak).is_some() {
            // Actor failed safety check; drop reference without destroying.
            drop_unsafe_proxy_handles(peer, drop_counter);
            return;
        }
    }
    peer.actor_weak = FWeakObjectPtr::INVALID;
    peer.clothing_mgr_weak = FWeakObjectPtr::INVALID;
    peer.dialogue_comp_weak = FWeakObjectPtr::INVALID;
    peer.voice_comp_weak = FWeakObjectPtr::INVALID;
    peer.interaction_trigger_weak = FWeakObjectPtr::INVALID;
    peer.outfit_applied = false;
    peer.held_dirty = true;
    peer.cached_hand_world_pos = None;
}

/// Safe deferred spawn protocol (`BeginDeferredSpawn` -> strip possession -> register weak -> `FinishDeferredSpawn` -> neutralize singletons).
unsafe fn spawn_safe_remote_proxy(
    g: &EngineGlobals,
    peer: &mut RemoteProxyEntry,
    local_pawn: Option<*mut UObject>,
) -> bool {
    let Some(world) = ue_ui::get_live_gworld(g) else {
        return false;
    };
    let char_cls = ue_ui::find_or_load_class(g, PATH_HOLIDAY_CHARACTER_CLASS);
    if char_cls.is_null() {
        return false;
    }
    let lib_cdo = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        PATH_BP_LIB_CPP_CDO,
        false,
    );
    if lib_cdo.is_null() {
        return false;
    }
    let Some(begin_fn) = ue_ui::find_fn_on_obj(g, lib_cdo, "BeginDeferredSpawn") else {
        return false;
    };
    let Some(finish_fn) = ue_ui::find_fn_on_obj(g, lib_cdo, "FinishDeferredSpawn") else {
        return false;
    };

    let spawn_xf = FTransform {
        rotation: quat_from_yaw_deg(peer.yaw_deg),
        translation: FVector {
            x: peer.pos[0] as f64,
            y: peer.pos[1] as f64,
            z: peer.pos[2] as f64,
        },
        _pad0: 0.0,
        scale3d: FVector { x: 1.0, y: 1.0, z: 1.0 },
        _pad1: 0.0,
    };

    let mut bp = ue_ui::DynParams::new();
    let _ = write_obj_any(
        &mut bp,
        g,
        begin_fn,
        &["WorldContextObject", "WorldContext", "World"],
        world,
    );
    let _ = write_obj_any(
        &mut bp,
        g,
        begin_fn,
        &["ActorClass", "Class", "SpawnClass"],
        char_cls as *mut UObject,
    );
    let _ = write_transform_any(
        &mut bp,
        g,
        begin_fn,
        &["SpawnTransform", "Transform"],
        spawn_xf,
    );
    // ESpawnActorCollisionHandlingMethod::AlwaysSpawn = 1
    let _ = write_u8_any(
        &mut bp,
        g,
        begin_fn,
        &["CollisionHandlingOverride", "CollisionHandling"],
        1u8,
    );
    let _ = write_obj_any(&mut bp, g, begin_fn, &["Owner"], core::ptr::null_mut());

    if bp.call(g, lib_cdo, begin_fn).is_err() {
        return false;
    }
    let Some(actor) = read_obj_any(&bp, g, begin_fn, &["ReturnValue", "Actor", "SpawnedActor"])
    else {
        return false;
    };
    if actor.is_null() || local_pawn == Some(actor) {
        return false;
    }

    // Pre-FinishDeferredSpawn: disable AutoPossessPlayer/AutoPossessAI and clear AIControllerClass,
    // and disable actor/capsule/dialogue/trigger collision before ReceiveBeginPlay can fire overlaps.
    write_u8_prop(g, actor, "AutoPossessPlayer", 0u8);
    write_u8_prop(g, actor, "AutoPossessAI", 0u8);
    let _ = ue_ui::write_obj_prop(g, actor, "AIControllerClass", core::ptr::null_mut());
    with_mod_call_guard(|| {
        set_actor_enable_collision(g, actor, false);
        if let Some(cap) = ue_ui::read_obj_prop(g, actor, "CapsuleComponent") {
            disable_component_collision_and_overlap(g, cap);
        }
        for pre_comp_name in [
            "DialogueComponent",
            "CharacterVoiceComponent",
            "CharacterInteractionTrigger",
            "InteractionTrigger",
            "BP_InteractionTrigger",
        ] {
            if let Some(comp) = ue_ui::read_obj_prop(g, actor, pre_comp_name) {
                disable_component_collision_and_overlap(g, comp);
            }
        }
    });

    // Step 2b: Register weak handles BEFORE FinishDeferredSpawn so ProcessEvent guards catch ReceiveBeginPlay!
    let pre_cm = ue_ui::read_obj_prop(g, actor, "CustomClothingManager");
    let pre_dlg = ue_ui::read_obj_prop(g, actor, "DialogueComponent");
    let pre_voice = ue_ui::read_obj_prop(g, actor, "CharacterVoiceComponent");
    let pre_trig = ue_ui::read_obj_prop(g, actor, "CharacterInteractionTrigger")
        .or_else(|| ue_ui::read_obj_prop(g, actor, "InteractionTrigger"))
        .or_else(|| ue_ui::read_obj_prop(g, actor, "BP_InteractionTrigger"));
    peer.actor_weak = ue_ui::make_weak(g, actor);
    if let Some(cm) = pre_cm {
        peer.clothing_mgr_weak = ue_ui::make_weak(g, cm);
    }
    if let Some(dlg) = pre_dlg {
        peer.dialogue_comp_weak = ue_ui::make_weak(g, dlg);
    }
    if let Some(voice) = pre_voice {
        peer.voice_comp_weak = ue_ui::make_weak(g, voice);
    }
    if let Some(trig) = pre_trig {
        peer.interaction_trigger_weak = ue_ui::make_weak(g, trig);
    }

    // Step 2c: Complete deferred spawn with a lock-free ProcessEvent filter active inside
    // `IN_MOD_CALL` so `BP_HolidayCharacter_C::ReceiveBeginPlay` CANNOT register the remote proxy
    // into `BP_ConversationManager1_C::Characters` (TMap<u8, AActor*>) or
    // `BP_GlobalClothingManager_C::ClothingManagerComponents`, trigger `PossessPawn`,
    // or fire overlap/greeting dialogue on spawn.
    ensure_spawn_pe_fname_ids(g);
    let mut fp = ue_ui::DynParams::new();
    let _ = write_obj_any(&mut fp, g, finish_fn, &["Actor", "Target", "SpawnedActor"], actor);
    let _ = write_transform_any(
        &mut fp,
        g,
        finish_fn,
        &["SpawnTransform", "Transform"],
        spawn_xf,
    );
    let finish_res = {
        let _spawn_guard = SpawningProxyGuard::enter(
            actor,
            pre_cm.unwrap_or(core::ptr::null_mut()),
            pre_dlg.unwrap_or(core::ptr::null_mut()),
            pre_voice.unwrap_or(core::ptr::null_mut()),
            pre_trig.unwrap_or(core::ptr::null_mut()),
        );
        fp.call_with_filter(g, lib_cdo, finish_fn, filter_spawning_proxy_process_event)
    };
    if finish_res.is_err() {
        peer.actor_weak = FWeakObjectPtr::INVALID;
        peer.clothing_mgr_weak = FWeakObjectPtr::INVALID;
        peer.dialogue_comp_weak = FWeakObjectPtr::INVALID;
        peer.voice_comp_weak = FWeakObjectPtr::INVALID;
        peer.interaction_trigger_weak = FWeakObjectPtr::INVALID;
        return false;
    }

    // Re-cache component weak handles after BeginPlay construction.
    let cm_opt = ue_ui::read_obj_prop(g, actor, "CustomClothingManager");
    if let Some(cm) = cm_opt {
        peer.clothing_mgr_weak = ue_ui::make_weak(g, cm);
    }
    if let Some(dlg) = ue_ui::read_obj_prop(g, actor, "DialogueComponent") {
        peer.dialogue_comp_weak = ue_ui::make_weak(g, dlg);
    }
    if let Some(voice) = ue_ui::read_obj_prop(g, actor, "CharacterVoiceComponent") {
        peer.voice_comp_weak = ue_ui::make_weak(g, voice);
    }
    if let Some(trig) = ue_ui::read_obj_prop(g, actor, "CharacterInteractionTrigger")
        .or_else(|| ue_ui::read_obj_prop(g, actor, "InteractionTrigger"))
        .or_else(|| ue_ui::read_obj_prop(g, actor, "BP_InteractionTrigger"))
    {
        peer.interaction_trigger_weak = ue_ui::make_weak(g, trig);
    }

    // Step 3: Neutralize singleton subsystems, collision, CharMoveComp, AutoCam, dialogue/triggers, and ReceiveTick.
    with_mod_call_guard(|| {
        set_actor_enable_collision(g, actor, false);
        if let Some(cap) = ue_ui::read_obj_prop(g, actor, "CapsuleComponent") {
            disable_component_collision_and_overlap(g, cap);
        }
        if let Some(move_comp) = ue_ui::read_obj_prop(g, actor, "CharMoveComp")
            .or_else(|| ue_ui::read_obj_prop(g, actor, "CharacterMovement"))
        {
            set_movement_mode(g, move_comp, 1u8); // MOVE_Walking so IsMovingOnGround() is true while tick stays off
            set_component_tick_enabled(g, move_comp, false);
        }
        for comp_name in PROXY_NEUTRALIZED_COMPONENTS {
            if let Some(comp) = ue_ui::read_obj_prop(g, actor, comp_name) {
                set_component_tick_enabled(g, comp, false);
                deactivate_component(g, comp);
                disable_component_collision_and_overlap(g, comp);
            }
        }
        unregister_proxy_from_singletons(g, actor, cm_opt);

        // Disable actor ReceiveTick while keeping CharacterMesh0 + AnimBP_Holiday + CustomClothingManager ticking!
        set_actor_tick_enabled(g, actor, false);
        if let Some(mesh) = ue_ui::read_obj_prop(g, actor, "CharacterMesh0")
            .or_else(|| ue_ui::read_obj_prop(g, actor, "Mesh"))
        {
            set_component_tick_enabled(g, mesh, true);
        }
        if let Some(cm) = cm_opt {
            set_component_tick_enabled(g, cm, true);
        }
        if peer.hidden {
            set_actor_hidden_in_game(g, actor, true);
        }
    });

    peer.outfit_applied = false;
    peer.held_dirty = true;
    logger::info(
        "PROXY_SYNC",
        &format!(
            "spawned safe remote proxy peer={} zone={} pos=({:.0},{:.0},{:.0})",
            peer.peer_id, peer.zone, peer.pos[0], peer.pos[1], peer.pos[2]
        ),
    );
    true
}

static SPAWN_FN_REGISTER_CHAR: AtomicU32 = AtomicU32::new(0);
static SPAWN_FN_REGISTER_CLOTHING: AtomicU32 = AtomicU32::new(0);
static SPAWN_FN_POSSESS_PAWN: AtomicU32 = AtomicU32::new(0);
static SPAWN_FN_RECEIVE_POSSESSED: AtomicU32 = AtomicU32::new(0);
static SPAWN_FN_PLAY_DIALOGUE: AtomicU32 = AtomicU32::new(0);
static SPAWN_FN_CHAR_INTERACTED: AtomicU32 = AtomicU32::new(0);
static SPAWN_FN_ACTOR_BEGIN_OVERLAP: AtomicU32 = AtomicU32::new(0);
static SPAWN_FN_COMP_BEGIN_OVERLAP: AtomicU32 = AtomicU32::new(0);

static SPAWN_PE_SUPPRESSED_CONVO: AtomicU64 = AtomicU64::new(0);
static SPAWN_PE_SUPPRESSED_CLOTHING: AtomicU64 = AtomicU64::new(0);
static SPAWN_PE_SUPPRESSED_POSSESS: AtomicU64 = AtomicU64::new(0);
static SPAWN_PE_SUPPRESSED_DIALOGUE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct SpawningProxyCtx {
    actor: usize,
    cm: usize,
    dlg: usize,
    voice: usize,
    trig: usize,
}

thread_local! {
    static SPAWNING_PROXY_CTX: Cell<Option<SpawningProxyCtx>> = const { Cell::new(None) };
}

struct SpawningProxyGuard {
    prev: Option<SpawningProxyCtx>,
}

impl SpawningProxyGuard {
    fn enter(
        actor: *mut UObject,
        cm: *mut UObject,
        dlg: *mut UObject,
        voice: *mut UObject,
        trig: *mut UObject,
    ) -> Self {
        let prev = SPAWNING_PROXY_CTX.with(|c| {
            c.replace(Some(SpawningProxyCtx {
                actor: actor as usize,
                cm: cm as usize,
                dlg: dlg as usize,
                voice: voice as usize,
                trig: trig as usize,
            }))
        });
        Self { prev }
    }
}

impl Drop for SpawningProxyGuard {
    fn drop(&mut self) {
        SPAWNING_PROXY_CTX.with(|c| c.set(self.prev));
    }
}

unsafe fn ensure_spawn_pe_fname_ids(g: &EngineGlobals) {
    let entries: [(&AtomicU32, &str); 8] = [
        (&SPAWN_FN_REGISTER_CHAR, "RegisterCharacter"),
        (&SPAWN_FN_REGISTER_CLOTHING, "RegisterClothingManagerComponent"),
        (&SPAWN_FN_POSSESS_PAWN, "PossessPawn"),
        (&SPAWN_FN_RECEIVE_POSSESSED, "ReceivePossessed"),
        (&SPAWN_FN_PLAY_DIALOGUE, "PlayDialogueFromID"),
        (&SPAWN_FN_CHAR_INTERACTED, "CharacterInteracted"),
        (&SPAWN_FN_ACTOR_BEGIN_OVERLAP, "ReceiveActorBeginOverlap"),
        (&SPAWN_FN_COMP_BEGIN_OVERLAP, "OnComponentBeginOverlap"),
    ];
    for (slot, name) in entries {
        if slot.load(Ordering::Relaxed) == 0 {
            if let Ok(fnm) = fname_from_str(g, name, EFindName::Find) {
                if fnm.comparison_index != 0 {
                    slot.store(fnm.comparison_index, Ordering::Release);
                }
            }
        }
    }
}

unsafe fn ptr_belongs_to_spawning_proxy(ptr: *mut UObject, ctx: SpawningProxyCtx) -> bool {
    if ptr.is_null() {
        return false;
    }
    let addr = ptr as usize;
    if addr == ctx.actor
        || (ctx.cm != 0 && addr == ctx.cm)
        || (ctx.dlg != 0 && addr == ctx.dlg)
        || (ctx.voice != 0 && addr == ctx.voice)
        || (ctx.trig != 0 && addr == ctx.trig)
    {
        return true;
    }
    let mut cur = ptr;
    for _ in 0..3 {
        if cur.is_null() || !is_readable_range(cur as usize, size_of::<UObject>()) {
            break;
        }
        let outer = (*cur).outer_private;
        let outer_addr = outer as usize;
        if outer_addr == 0 {
            break;
        }
        if outer_addr == ctx.actor {
            return true;
        }
        cur = outer;
    }
    false
}

/// Lock-free `ProcessEvent` filter active ONLY while `FinishDeferredSpawn` runs for a remote proxy.
/// Suppresses `RegisterCharacter`, `RegisterClothingManagerComponent`, `PossessPawn`,
/// `ReceivePossessed`, `PlayDialogueFromID`, `CharacterInteracted`, `ReceiveActorBeginOverlap`,
/// and `OnComponentBeginOverlap` targeting or involving the spawning proxy without taking any mutex.
fn filter_spawning_proxy_process_event(
    obj: *mut c_void,
    func: *mut c_void,
    parms: *mut c_void,
) -> bool {
    if obj.is_null() || func.is_null() {
        return false;
    }
    let Some(ctx) = SPAWNING_PROXY_CTX.with(Cell::get) else {
        return false;
    };
    let fn_id = unsafe { (*(func as *const UObject)).name_private.comparison_index };
    if fn_id == 0 {
        return false;
    }

    let reg_char = SPAWN_FN_REGISTER_CHAR.load(Ordering::Relaxed);
    if reg_char != 0 && fn_id == reg_char {
        // `BP_ConversationManager1_C::RegisterCharacter(CharacterActor @ 0, VoiceComponent @ 8, CharacterID @ 16)`
        if !parms.is_null() {
            unsafe {
                for off in [0usize, 8usize] {
                    let slot = (parms as usize).saturating_add(off);
                    if is_readable_range(slot, size_of::<*mut UObject>()) {
                        let cand = core::ptr::read_unaligned(slot as *const *mut UObject);
                        if ptr_belongs_to_spawning_proxy(cand, ctx) {
                            SPAWN_PE_SUPPRESSED_CONVO.fetch_add(1, Ordering::Relaxed);
                            return true;
                        }
                    }
                }
            }
        }
        return false;
    }

    let reg_cloth = SPAWN_FN_REGISTER_CLOTHING.load(Ordering::Relaxed);
    if reg_cloth != 0 && fn_id == reg_cloth {
        // `BP_GlobalClothingManager_C::RegisterClothingManagerComponent(NewItem @ 0)`
        if !parms.is_null() && is_readable_range(parms as usize, size_of::<*mut UObject>()) {
            unsafe {
                let cand = core::ptr::read_unaligned(parms as *const *mut UObject);
                if ptr_belongs_to_spawning_proxy(cand, ctx) {
                    SPAWN_PE_SUPPRESSED_CLOTHING.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
            }
        }
        return false;
    }

    let recv_poss = SPAWN_FN_RECEIVE_POSSESSED.load(Ordering::Relaxed);
    if recv_poss != 0 && fn_id == recv_poss {
        if unsafe { ptr_belongs_to_spawning_proxy(obj as *mut UObject, ctx) } {
            SPAWN_PE_SUPPRESSED_POSSESS.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        return false;
    }

    let poss_pawn = SPAWN_FN_POSSESS_PAWN.load(Ordering::Relaxed);
    if poss_pawn != 0 && fn_id == poss_pawn {
        if unsafe { ptr_belongs_to_spawning_proxy(obj as *mut UObject, ctx) } {
            SPAWN_PE_SUPPRESSED_POSSESS.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        if !parms.is_null() && is_readable_range(parms as usize, size_of::<*mut UObject>()) {
            unsafe {
                let cand = core::ptr::read_unaligned(parms as *const *mut UObject);
                if ptr_belongs_to_spawning_proxy(cand, ctx) {
                    SPAWN_PE_SUPPRESSED_POSSESS.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
            }
        }
        return false;
    }

    let play_dlg = SPAWN_FN_PLAY_DIALOGUE.load(Ordering::Relaxed);
    if play_dlg != 0 && fn_id == play_dlg {
        if unsafe { ptr_belongs_to_spawning_proxy(obj as *mut UObject, ctx) } {
            SPAWN_PE_SUPPRESSED_DIALOGUE.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        return false;
    }

    let char_int = SPAWN_FN_CHAR_INTERACTED.load(Ordering::Relaxed);
    if char_int != 0 && fn_id == char_int {
        if unsafe { ptr_belongs_to_spawning_proxy(obj as *mut UObject, ctx) } {
            SPAWN_PE_SUPPRESSED_DIALOGUE.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        if !parms.is_null() {
            unsafe {
                for off in [0usize, 8usize] {
                    let slot = (parms as usize).saturating_add(off);
                    if is_readable_range(slot, size_of::<*mut UObject>()) {
                        let cand = core::ptr::read_unaligned(slot as *const *mut UObject);
                        if ptr_belongs_to_spawning_proxy(cand, ctx) {
                            SPAWN_PE_SUPPRESSED_DIALOGUE.fetch_add(1, Ordering::Relaxed);
                            return true;
                        }
                    }
                }
            }
        }
        return false;
    }

    let actor_ov = SPAWN_FN_ACTOR_BEGIN_OVERLAP.load(Ordering::Relaxed);
    if actor_ov != 0 && fn_id == actor_ov {
        if unsafe { ptr_belongs_to_spawning_proxy(obj as *mut UObject, ctx) } {
            SPAWN_PE_SUPPRESSED_DIALOGUE.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        if !parms.is_null() && is_readable_range(parms as usize, size_of::<*mut UObject>()) {
            unsafe {
                let other = core::ptr::read_unaligned(parms as *const *mut UObject);
                if ptr_belongs_to_spawning_proxy(other, ctx) {
                    SPAWN_PE_SUPPRESSED_DIALOGUE.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
            }
        }
        return false;
    }

    let comp_ov = SPAWN_FN_COMP_BEGIN_OVERLAP.load(Ordering::Relaxed);
    if comp_ov != 0 && fn_id == comp_ov {
        if unsafe { ptr_belongs_to_spawning_proxy(obj as *mut UObject, ctx) } {
            SPAWN_PE_SUPPRESSED_DIALOGUE.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        if !parms.is_null() {
            unsafe {
                for off in [0usize, 8usize, 16usize] {
                    let slot = (parms as usize).saturating_add(off);
                    if is_readable_range(slot, size_of::<*mut UObject>()) {
                        let cand = core::ptr::read_unaligned(slot as *const *mut UObject);
                        if ptr_belongs_to_spawning_proxy(cand, ctx) {
                            SPAWN_PE_SUPPRESSED_DIALOGUE.fetch_add(1, Ordering::Relaxed);
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// Validates reflected UE `FProperty` metadata before mutating a raw `TArray<*mut UObject>`.
/// Strictly rejects non-array containers such as `MapProperty` (`BP_ConversationManager1_C::Characters`
/// is a `TMap<uint8, AActor*>` whose `TSparseArray` layout would be corrupted by 8-byte TArray shifts,
/// causing an access violation on level change).
pub fn is_object_array_property_type(
    prop_class: &str,
    inner_class: Option<&str>,
    inner_element_size: i32,
) -> bool {
    if prop_class != "ArrayProperty" {
        return false;
    }
    if inner_element_size != size_of::<*mut UObject>() as i32 {
        return false;
    }
    matches!(
        inner_class,
        Some("ObjectProperty" | "ObjectPropertyBase" | "ClassProperty")
    )
}

unsafe fn unregister_proxy_from_singletons(
    g: &EngineGlobals,
    _proxy_actor: *mut UObject,
    proxy_cm: Option<*mut UObject>,
) {
    // `BP_GlobalClothingManager_C::ClothingManagerComponents` is live-verified `ArrayProperty<ObjectProperty>`.
    // Note: `BP_ConversationManager1_C::Characters` is a `MapProperty` (`TMap<uint8, AActor*>`) and MUST
    // must not be mutated as a `TArray<*mut UObject>`; proxy registration is blocked up front
    // by `filter_spawning_proxy_process_event` during `FinishDeferredSpawn` and `on_process_event` thereafter.
    if let Some(cm) = proxy_cm {
        for gcm in ue_ui::find_live_objects_by_class(g, "BP_GlobalClothingManager_C") {
            remove_ptr_from_object_tarray_prop(g, gcm, "ClothingManagerComponents", cm);
        }
    }
}

unsafe fn remove_ptr_from_object_tarray_prop(
    g: &EngineGlobals,
    owner: *mut UObject,
    prop_name: &str,
    target: *mut UObject,
) {
    if owner.is_null() || target.is_null() || (*owner).class_private.is_null() {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let Some(prop_ptr) = find_property(&(*(*owner).class_private).base, pool, prop_name) else {
        return;
    };
    let prop = &*prop_ptr;
    let prop_class = if !prop.base.class_private.is_null()
        && is_readable_range(prop.base.class_private as usize, 40)
    {
        pool.resolve_name((*prop.base.class_private).name)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let array_prop = &*(prop_ptr as *const FArrayProperty);
    let (inner_class, inner_elem_size) = if !array_prop.inner.is_null()
        && is_readable_range(array_prop.inner as usize, size_of::<FProperty>())
    {
        let inner = &*array_prop.inner;
        let ic = if !inner.base.class_private.is_null()
            && is_readable_range(inner.base.class_private as usize, 40)
        {
            pool.resolve_name((*inner.base.class_private).name)
        } else {
            None
        };
        (ic, inner.element_size)
    } else {
        (None, 0)
    };
    if !is_object_array_property_type(&prop_class, inner_class.as_deref(), inner_elem_size) {
        return;
    }

    let offset = prop.offset_internal.max(0) as usize;
    let arr_ptr = (owner as *mut u8).add(offset) as *mut TArray<*mut UObject>;
    if !is_readable_range(arr_ptr as usize, size_of::<TArray<*mut UObject>>()) {
        return;
    }
    let arr = &mut *arr_ptr;
    let len = arr.len();
    if len == 0 || arr.data.is_null() || !is_readable_range(arr.data as usize, len * 8) {
        return;
    }
    let mut write_idx = 0usize;
    let slice = core::slice::from_raw_parts_mut(arr.data, len);
    for read_idx in 0..len {
        if slice[read_idx] != target {
            slice[write_idx] = slice[read_idx];
            write_idx += 1;
        }
    }
    if write_idx != len {
        arr.num = write_idx as i32;
    }
}

// ---------------------------------------------------------------------------
// Proxy Kinematics, Montages, Cosmetic Held Items, Cosmetic Bike & Bounce Pads
// ---------------------------------------------------------------------------

unsafe fn apply_proxy_visibility(
    g: &EngineGlobals,
    peer: &mut RemoteProxyEntry,
    local_pawn: Option<*mut UObject>,
    hidden: bool,
    drop_counter: &mut u64,
) {
    if !peer.actor_weak.is_explicitly_null() {
        if let Some(actor) = is_safe_proxy(g, peer.actor_weak, local_pawn) {
            set_actor_hidden_in_game(g, actor, hidden);
        } else if ue_ui::resolve_weak(g, peer.actor_weak).is_some() {
            drop_unsafe_proxy_handles(peer, drop_counter);
            return;
        }
    }
    if let Some(held) = ue_ui::resolve_weak(g, peer.held_actor_weak) {
        set_actor_hidden_in_game(g, held, hidden);
    }
    if let Some(offhand) = ue_ui::resolve_weak(g, peer.held_offhand_actor_weak) {
        set_actor_hidden_in_game(g, offhand, hidden);
    }
    if hidden {
        flight::destroy_flight_aura_light(g, &mut peer.flight_aura_light_weak);
        peer.flight_sparkles.destroy_all(g);
    }
    if let Some(held_light) = ue_ui::resolve_weak(g, peer.held_light_actor_weak) {
        let glow_on = derive_held_glow_light_spec(
            peer.held_item.kind,
            peer.held_item.mesh_path.as_deref(),
            peer.held_item.bulb_palette.as_ref(),
            peer.held_item.is_neon,
        )
        .is_some();
        set_actor_hidden_in_game(g, held_light, hidden || !glow_on);
        if let Some(lcomp) = resolve_point_light_component(g, held_light) {
            set_point_light_visibility_and_intensity(
                g,
                lcomp,
                !hidden && glow_on,
                if !hidden && glow_on {
                    derive_held_glow_light_spec(
                        peer.held_item.kind,
                        peer.held_item.mesh_path.as_deref(),
                        peer.held_item.bulb_palette.as_ref(),
                        peer.held_item.is_neon,
                    )
                    .map_or(0.0, |s| s.intensity)
                } else {
                    0.0
                },
            );
        }
    }
    if let Some(bike) = ue_ui::resolve_weak(g, peer.bike_actor_weak) {
        set_actor_hidden_in_game(g, bike, hidden || !peer.bike_attached);
    }
}

unsafe fn apply_proxy_kinematics(
    g: &EngineGlobals,
    proxy_actor: *mut UObject,
    peer: &mut RemoteProxyEntry,
    air_changed: bool,
    is_flying: bool,
    is_boosting: bool,
    is_falling: bool,
    b_teleport: bool,
) {
    with_mod_call_guard(|| {
        set_actor_location_and_yaw_mode(g, proxy_actor, peer.pos, peer.yaw_deg, b_teleport);
        let vel = clamp_idle_horizontal_vel(peer.vel);
        write_char_move_velocity(g, proxy_actor, vel);
        let is_sprinting = !is_flying && (peer.flags & pose_flags::IS_SPRINTING) != 0;
        let _ = ue_ui::write_bool_prop(g, proxy_actor, "IsRunning", is_sprinting);
        if let Some(mesh) = ue_ui::read_obj_prop(g, proxy_actor, "CharacterMesh0")
            .or_else(|| ue_ui::read_obj_prop(g, proxy_actor, "Mesh"))
        {
            if let Some(get_ai) = ue_ui::find_fn_on_obj(g, mesh, "GetAnimInstance") {
                let mut p = ue_ui::DynParams::new();
                if p.call(g, mesh, get_ai).is_ok() {
                    if let Some(anim_inst) = p.read_prop::<*mut UObject>(g, get_ai, "ReturnValue") {
                        if !anim_inst.is_null() && is_readable_range(anim_inst as usize, size_of::<UObject>()) {
                            let _ = ue_ui::write_bool_prop(g, anim_inst, "Is Running", is_sprinting);
                        }
                    }
                }
            }
            if is_flying {
                let base = peer.flight_mesh_baseline.get_or_insert_with(|| FlightMeshBaseline {
                    loc: read_comp_relative_loc(g, mesh).unwrap_or([0.0; 3]),
                    rot_pyr_deg: read_comp_relative_rot(g, mesh).unwrap_or([0.0, -90.0, 0.0]),
                });
                let (bank_pitch, bank_roll) =
                    flight::compute_flight_bank_deg(peer.vel, peer.yaw_deg, is_boosting);
                set_comp_relative_rot(
                    g,
                    mesh,
                    [
                        base.rot_pyr_deg[0] + bank_pitch as f64,
                        base.rot_pyr_deg[1],
                        base.rot_pyr_deg[2] + bank_roll as f64,
                    ],
                );
            } else if let Some(base) = peer.flight_mesh_baseline.take() {
                set_comp_relative_rot(g, mesh, base.rot_pyr_deg);
            }
        }
        if air_changed {
            if let Some(move_comp) = ue_ui::read_obj_prop(g, proxy_actor, "CharMoveComp")
                .or_else(|| ue_ui::read_obj_prop(g, proxy_actor, "CharacterMovement"))
            {
                // Use MOVE_Falling while flying so AnimBP_Holiday stays in its falling pose;
                // CharMoveComp tick remains disabled on remote proxies so gravity does not apply.
                let mode = if is_flying || is_falling {
                    MOVE_FALLING_MODE
                } else {
                    MOVE_WALKING_MODE
                };
                set_movement_mode(g, move_comp, mode);
                set_component_tick_enabled(g, move_comp, false);
            }
        }
    });
}

unsafe fn play_montage_on_actor(
    g: &EngineGlobals,
    actor: *mut UObject,
    montage: AnimMontageId,
    play_rate: f32,
) {
    let path = montage_asset_path(montage);
    let mut montage_obj = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        path,
        false,
    );
    if montage_obj.is_null() {
        montage_obj = static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path);
    }
    if montage_obj.is_null() {
        return;
    }
    if let Some(func) = ue_ui::find_fn_on_obj(g, actor, "PlayAnimMontage") {
        let mut p = ue_ui::DynParams::new();
        let _ = write_obj_any(&mut p, g, func, &["AnimMontage", "Montage"], montage_obj);
        let _ = write_f32_any(&mut p, g, func, &["InPlayRate", "PlayRate"], play_rate);
        let _ = p.write_prop::<FName>(g, func, "StartSectionName", FName::NONE);
        let _ = p.call(g, actor, func);
    }
}

unsafe fn sync_proxy_held_item(
    g: &EngineGlobals,
    proxy_actor: *mut UObject,
    peer: &mut RemoteProxyEntry,
    sway_deg: f32,
    hidden: bool,
    rejected_invalid_held_meshes: &mut u64,
    rejected_warn_count: &mut u32,
) {
    if peer.held_item.kind == HeldItemKind::Empty {
        if let Some(held) = ue_ui::resolve_weak(g, peer.held_actor_weak) {
            destroy_actor(g, held);
        }
        peer.held_actor_weak = FWeakObjectPtr::INVALID;
        if let Some(offhand) = ue_ui::resolve_weak(g, peer.held_offhand_actor_weak) {
            destroy_actor(g, offhand);
        }
        peer.held_offhand_actor_weak = FWeakObjectPtr::INVALID;
        peer.held_offhand_kind = OffhandBulbSpec::None;
        if let Some(held_light) = ue_ui::resolve_weak(g, peer.held_light_actor_weak) {
            destroy_actor(g, held_light);
        }
        peer.held_light_actor_weak = FWeakObjectPtr::INVALID;
        peer.held_dirty = false;
        peer.held_mesh_rejected = false;
        peer.held_is_skeletal = false;
        return;
    }

    let glow_spec = derive_held_glow_light_spec(
        peer.held_item.kind,
        peer.held_item.mesh_path.as_deref(),
        peer.held_item.bulb_palette.as_ref(),
        peer.held_item.is_neon,
    );
    let need_rebuild = peer.held_dirty
        || (!peer.held_mesh_rejected && ue_ui::resolve_weak(g, peer.held_actor_weak).is_none());
    if need_rebuild {
        peer.held_dirty = false;
        peer.held_mesh_rejected = false;
        peer.held_is_skeletal = false;
        if let Some(old) = ue_ui::resolve_weak(g, peer.held_actor_weak) {
            destroy_actor(g, old);
        }
        peer.held_actor_weak = FWeakObjectPtr::INVALID;
        if let Some(old_off) = ue_ui::resolve_weak(g, peer.held_offhand_actor_weak) {
            destroy_actor(g, old_off);
        }
        peer.held_offhand_actor_weak = FWeakObjectPtr::INVALID;
        peer.held_offhand_kind = OffhandBulbSpec::None;

        let uses_sway = peer.held_item.uses_sway();
        let raw_mesh_path = peer.held_item.mesh_path.as_deref().unwrap_or(match peer.held_item.kind {
            HeldItemKind::Scissors => PATH_SCISSORS_MESH,
            HeldItemKind::StringLight | HeldItemKind::Neon => PATH_HELD_CABLE_SK,
            HeldItemKind::Garland | HeldItemKind::Tinsel => PATH_ITEM_MESH_TINSEL,
            _ => "",
        });
        let mesh_path = if is_valid_held_mesh_path(raw_mesh_path) {
            raw_mesh_path
        } else if uses_sway {
            PATH_HELD_CABLE_SK
        } else {
            peer.held_mesh_rejected = true;
            return;
        };

        // Load and strictly validate the runtime UClass BEFORE spawning any cosmetic actor or
        // invoking SetSkeletalMeshAsset / SetStaticMesh (prevents UClass type-confusion crashes).
        let loaded = with_mod_call_guard(|| load_asset(g, mesh_path));
        let loaded_cls = loaded.and_then(|obj| resolve_held_mesh_class_name(g, obj));
        let resolution = classify_loaded_held_mesh_asset(uses_sway, loaded_cls.as_deref());

        let (is_sk, validated_asset) = match resolution {
            HeldMeshResolution::UseSkeletal => {
                let Some(asset) = loaded else {
                    peer.held_mesh_rejected = true;
                    return;
                };
                (true, asset)
            }
            HeldMeshResolution::UseStatic => {
                let Some(asset) = loaded else {
                    peer.held_mesh_rejected = true;
                    return;
                };
                (false, asset)
            }
            HeldMeshResolution::FallbackCableSk => {
                let cls_desc = loaded_cls.as_deref().unwrap_or("missing");
                *rejected_invalid_held_meshes = rejected_invalid_held_meshes.saturating_add(1);
                if *rejected_warn_count < 16 {
                    *rejected_warn_count = rejected_warn_count.saturating_add(1);
                    logger::warn(
                        "PROXY_SYNC",
                        &format!(
                            "[proxies] rejected non-mesh held asset peer={} kind={:?} class={} path={} fallback=HeldCableSK",
                            peer.peer_id, peer.held_item.kind, cls_desc, mesh_path
                        ),
                    );
                }
                if mesh_path == PATH_HELD_CABLE_SK {
                    peer.held_mesh_rejected = true;
                    return;
                }
                let fb = with_mod_call_guard(|| load_asset(g, PATH_HELD_CABLE_SK));
                let fb_cls = fb.and_then(|obj| resolve_held_mesh_class_name(g, obj));
                if let (Some(fb_asset), Some(ref c)) = (fb, fb_cls) {
                    if is_skeletal_mesh_class_name(c) {
                        (true, fb_asset)
                    } else {
                        peer.held_mesh_rejected = true;
                        return;
                    }
                } else {
                    peer.held_mesh_rejected = true;
                    return;
                }
            }
            HeldMeshResolution::RejectInvalid => {
                let cls_desc = loaded_cls.as_deref().unwrap_or("missing");
                *rejected_invalid_held_meshes = rejected_invalid_held_meshes.saturating_add(1);
                if *rejected_warn_count < 16 {
                    *rejected_warn_count = rejected_warn_count.saturating_add(1);
                    logger::warn(
                        "PROXY_SYNC",
                        &format!(
                            "[proxies] rejected non-mesh held asset peer={} kind={:?} class={} path={}",
                            peer.peer_id, peer.held_item.kind, cls_desc, mesh_path
                        ),
                    );
                }
                peer.held_mesh_rejected = true;
                return;
            }
        };

        let class_path = if is_sk {
            PATH_SKELETAL_MESH_ACTOR_CLASS
        } else {
            PATH_STATIC_MESH_ACTOR_CLASS
        };
        if let Some(cosmetic) = spawn_cosmetic_actor(g, class_path, peer.pos, peer.yaw_deg) {
            with_mod_call_guard(|| {
                set_actor_enable_collision(g, cosmetic, false);
                set_actor_hidden_in_game(g, cosmetic, hidden);
                let comp = if is_sk {
                    ue_ui::read_obj_prop(g, cosmetic, "SkeletalMeshComponent")
                } else {
                    ue_ui::read_obj_prop(g, cosmetic, "StaticMeshComponent")
                };
                if let Some(c) = comp {
                    disable_component_collision_and_overlap(g, c);
                    // `AStaticMeshActor::StaticMeshComponent` defaults to `Static` mobility in UE5,
                    // which silently rejects runtime `SetStaticMesh` & `K2_AttachToComponent`!
                    // Switch to `EComponentMobility::Movable (2)` before setting mesh & attaching.
                    if let Some(mob_fn) = ue_ui::find_fn_on_obj(g, c, "SetMobility") {
                        let mut mp = ue_ui::DynParams::new();
                        let _ = mp.write_prop::<u8>(g, mob_fn, "NewMobility", 2u8);
                        let _ = mp.call(g, c, mob_fn);
                    }
                    if is_sk {
                        if is_skeletal_mesh_asset(g, validated_asset)
                            && object_has_super_class(g, c, is_skeletal_mesh_component_class_name)
                        {
                            if let Some(f) = ue_ui::find_fn_on_obj(g, c, "SetSkeletalMeshAsset")
                                .or_else(|| ue_ui::find_fn_on_obj(g, c, "SetSkeletalMesh"))
                            {
                                let mut p = ue_ui::DynParams::new();
                                let _ = write_obj_any(
                                    &mut p,
                                    g,
                                    f,
                                    &["NewMesh", "InMesh"],
                                    validated_asset,
                                );
                                let _ = p.call(g, c, f);
                            }
                        }
                    } else if is_static_mesh_asset(g, validated_asset)
                        && object_has_super_class(g, c, is_static_mesh_component_class_name)
                    {
                        if let Some(f) = ue_ui::find_fn_on_obj(g, c, "SetStaticMesh") {
                            let mut p = ue_ui::DynParams::new();
                            let _ = write_obj_any(
                                &mut p,
                                g,
                                f,
                                &["NewMesh", "InMesh"],
                                validated_asset,
                            );
                            let _ = p.call(g, c, f);
                        }
                    }
                    // Apply neon material slot layout, garland/tinsel materials, HDR 6-color bulb palette MID,
                    // OR static prop/ornament material overrides.
                    if peer.held_item.is_neon || peer.held_item.kind == HeldItemKind::Neon {
                        if let Some(m_neon) = load_asset(g, PATH_MAT_CABLE_NEON) {
                            set_component_material(g, c, 0, m_neon);
                        }
                        if let Some(m_inv) = load_asset(g, PATH_MAT_INVIS) {
                            set_component_material(g, c, 1, m_inv);
                            set_component_material(g, c, 2, m_inv);
                        }
                    } else if matches!(
                        peer.held_item.kind,
                        HeldItemKind::Garland | HeldItemKind::Tinsel
                    ) {
                        if !peer.held_item.mat_overrides.is_empty() {
                            for &(slot, ref mat_path) in &peer.held_item.mat_overrides {
                                if slot <= MAX_HELD_MAT_SLOT && is_valid_held_mesh_path(mat_path) {
                                    if let Some(mat_obj) = load_asset(g, mat_path) {
                                        if is_material_interface_asset(g, mat_obj) {
                                            set_component_material(g, c, slot as i32, mat_obj);
                                        }
                                    }
                                }
                            }
                        } else {
                            let default_mat = if peer.held_item.kind == HeldItemKind::Garland {
                                PATH_MAT_GARLAND
                            } else {
                                PATH_MAT_TINSEL
                            };
                            if let Some(mat_obj) = load_asset(g, default_mat) {
                                if is_material_interface_asset(g, mat_obj) {
                                    set_component_material(g, c, 0, mat_obj);
                                    set_component_material(g, c, 1, mat_obj);
                                }
                            }
                        }
                    } else if let Some(palette) = peer.held_item.bulb_palette {
                        apply_bulb_palette_to_component(g, c, &palette);
                    } else if !peer.held_item.mat_overrides.is_empty() {
                        for &(slot, ref mat_path) in &peer.held_item.mat_overrides {
                            if slot <= MAX_HELD_MAT_SLOT && is_valid_held_mesh_path(mat_path) {
                                if let Some(mat_obj) = load_asset(g, mat_path) {
                                    if is_material_interface_asset(g, mat_obj) {
                                        set_component_material(g, c, slot as i32, mat_obj);
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(char_mesh) = ue_ui::read_obj_prop(g, proxy_actor, "CharacterMesh0")
                    .or_else(|| ue_ui::read_obj_prop(g, proxy_actor, "Mesh"))
                {
                    attach_actor_to_component(
                        g,
                        cosmetic,
                        char_mesh,
                        &peer.held_item.socket_name,
                    );
                }
            });
            peer.held_actor_weak = ue_ui::make_weak(g, cosmetic);
            peer.held_is_skeletal = is_sk;
        }
        sync_proxy_held_glow_light(g, proxy_actor, peer, glow_spec, hidden);
    } else if glow_spec.is_some() && ue_ui::resolve_weak(g, peer.held_light_actor_weak).is_none() {
        sync_proxy_held_glow_light(g, proxy_actor, peer, glow_spec, hidden);
    }

    // Keep visibility synced and apply calibrated compact draped pose + gentle spring-sway.
    if let Some(held) = ue_ui::resolve_weak(g, peer.held_actor_weak) {
        with_mod_call_guard(|| {
            set_actor_hidden_in_game(g, held, hidden);
            let (rel_pos, rel_rot, rel_scale) =
                effective_remote_held_pose(peer.held_is_skeletal, &peer.held_item, sway_deg);
            set_actor_relative_location_rot_scale(g, held, rel_pos, rel_rot, rel_scale);
        });
    }

    sync_proxy_held_offhand_bulb(g, proxy_actor, peer, hidden, need_rebuild);
}

unsafe fn sync_proxy_held_offhand_bulb(
    g: &EngineGlobals,
    proxy_actor: *mut UObject,
    peer: &mut RemoteProxyEntry,
    hidden: bool,
    force_rebuild: bool,
) {
    let want = derive_offhand_bulb_spec(
        peer.held_item.kind,
        peer.held_item.is_neon,
        peer.held_is_skeletal,
    );
    if want == OffhandBulbSpec::None {
        if let Some(old) = ue_ui::resolve_weak(g, peer.held_offhand_actor_weak) {
            destroy_actor(g, old);
        }
        peer.held_offhand_actor_weak = FWeakObjectPtr::INVALID;
        peer.held_offhand_kind = OffhandBulbSpec::None;
        return;
    }

    let need_spawn = force_rebuild
        || peer.held_offhand_kind != want
        || ue_ui::resolve_weak(g, peer.held_offhand_actor_weak).is_none();
    if need_spawn {
        if let Some(old) = ue_ui::resolve_weak(g, peer.held_offhand_actor_weak) {
            destroy_actor(g, old);
        }
        peer.held_offhand_actor_weak = FWeakObjectPtr::INVALID;
        peer.held_offhand_kind = OffhandBulbSpec::None;

        let mesh_path = match want {
            OffhandBulbSpec::StringLight => PATH_OFFHAND_BULB_MESH,
            OffhandBulbSpec::Neon => PATH_CABLE_START_SPHERE_MESH,
            OffhandBulbSpec::None => return,
        };
        let Some(mesh_obj) = with_mod_call_guard(|| load_asset(g, mesh_path)) else {
            return;
        };
        if !is_static_mesh_asset(g, mesh_obj) {
            return;
        }
        let Some(offhand) =
            spawn_cosmetic_actor(g, PATH_STATIC_MESH_ACTOR_CLASS, peer.pos, peer.yaw_deg)
        else {
            return;
        };
        with_mod_call_guard(|| {
            set_actor_enable_collision(g, offhand, false);
            set_actor_hidden_in_game(g, offhand, hidden);
            if let Some(c) = ue_ui::read_obj_prop(g, offhand, "StaticMeshComponent") {
                disable_component_collision_and_overlap(g, c);
                // Set Movable before assigning mesh and attaching to RightHand.
                if let Some(mob_fn) = ue_ui::find_fn_on_obj(g, c, "SetMobility") {
                    let mut mp = ue_ui::DynParams::new();
                    let _ = mp.write_prop::<u8>(g, mob_fn, "NewMobility", 2u8);
                    let _ = mp.call(g, c, mob_fn);
                }
                if object_has_super_class(g, c, is_static_mesh_component_class_name) {
                    if let Some(f) = ue_ui::find_fn_on_obj(g, c, "SetStaticMesh") {
                        let mut p = ue_ui::DynParams::new();
                        let _ = write_obj_any(&mut p, g, f, &["NewMesh", "InMesh"], mesh_obj);
                        let _ = p.call(g, c, f);
                    }
                }
                match want {
                    OffhandBulbSpec::StringLight => {
                        let primary = primary_offhand_bulb_hdr_color(
                            peer.held_item.mesh_path.as_deref(),
                            peer.held_item.bulb_palette.as_ref(),
                        );
                        apply_bulb_palette_to_slot(g, c, 0, &[primary; 6]);
                        if let Some(m_base) = load_asset(g, PATH_MAT_CABLE_BASE) {
                            set_component_material(g, c, 1, m_base);
                        }
                    }
                    OffhandBulbSpec::Neon => {
                        if let Some(m_neon) = load_asset(g, PATH_MAT_CABLE_NEON) {
                            set_component_material(g, c, 0, m_neon);
                        }
                    }
                    OffhandBulbSpec::None => {}
                }
            }
            if let Some(char_mesh) = ue_ui::read_obj_prop(g, proxy_actor, "CharacterMesh0")
                .or_else(|| ue_ui::read_obj_prop(g, proxy_actor, "Mesh"))
            {
                attach_actor_to_component(g, offhand, char_mesh, HELD_OFFHAND_SOCKET);
            }
            set_actor_relative_location_rot_scale(
                g,
                offhand,
                HELD_OFFHAND_REL_POS,
                HELD_OFFHAND_REL_ROT,
                offhand_bulb_rel_scale(want),
            );
        });
        peer.held_offhand_actor_weak = ue_ui::make_weak(g, offhand);
        peer.held_offhand_kind = want;
        return;
    }

    if let Some(offhand) = ue_ui::resolve_weak(g, peer.held_offhand_actor_weak) {
        with_mod_call_guard(|| {
            set_actor_hidden_in_game(g, offhand, hidden);
            set_actor_relative_location_rot_scale(
                g,
                offhand,
                HELD_OFFHAND_REL_POS,
                HELD_OFFHAND_REL_ROT,
                offhand_bulb_rel_scale(want),
            );
        });
    }
}

unsafe fn sync_proxy_bike(g: &EngineGlobals, peer: &mut RemoteProxyEntry, hidden: bool) {
    if !peer.bike_attached {
        if let Some(bike) = ue_ui::resolve_weak(g, peer.bike_actor_weak) {
            destroy_actor(g, bike);
        }
        peer.bike_actor_weak = FWeakObjectPtr::INVALID;
        return;
    }

    let bike = match ue_ui::resolve_weak(g, peer.bike_actor_weak) {
        Some(b) => b,
        None => {
            let Some(spawned) =
                spawn_cosmetic_actor(g, PATH_SKELETAL_MESH_ACTOR_CLASS, peer.pos, peer.yaw_deg)
            else {
                return;
            };
            with_mod_call_guard(|| {
                set_actor_enable_collision(g, spawned, false);
                if let (Some(sk), Some(mesh)) = (
                    ue_ui::read_obj_prop(g, spawned, "SkeletalMeshComponent"),
                    load_asset(g, PATH_BIKE_MESH),
                ) {
                    if is_skeletal_mesh_asset(g, mesh)
                        && object_has_super_class(g, sk, is_skeletal_mesh_component_class_name)
                    {
                        if let Some(f) = ue_ui::find_fn_on_obj(g, sk, "SetSkeletalMeshAsset")
                            .or_else(|| ue_ui::find_fn_on_obj(g, sk, "SetSkeletalMesh"))
                        {
                            let mut p = ue_ui::DynParams::new();
                            let _ = write_obj_any(&mut p, g, f, &["NewMesh", "InMesh"], mesh);
                            let _ = p.call(g, sk, f);
                        }
                    }
                }
            });
            peer.bike_actor_weak = ue_ui::make_weak(g, spawned);
            spawned
        }
    };

    with_mod_call_guard(|| {
        set_actor_hidden_in_game(g, bike, hidden);
        set_actor_location_and_yaw(g, bike, [peer.pos[0], peer.pos[1], peer.pos[2] - 12.0], peer.yaw_deg);
        // Drive AnimBP_Bike wheel speed from horizontal velocity if AnimInstance exposes Speed/WheelSpeed.
        if let Some(sk) = ue_ui::read_obj_prop(g, bike, "SkeletalMeshComponent") {
            if let Some(get_anim) = ue_ui::find_fn_on_obj(g, sk, "GetAnimInstance") {
                let mut p = ue_ui::DynParams::new();
                if p.call(g, sk, get_anim).is_ok() {
                    if let Some(anim) = p.read_prop::<*mut UObject>(g, get_anim, "ReturnValue") {
                        if !anim.is_null() && is_readable_range(anim as usize, size_of::<UObject>()) {
                            let speed = (peer.vel[0] * peer.vel[0] + peer.vel[1] * peer.vel[1]).sqrt();
                            write_f32_prop_any(g, anim, &["Speed", "WheelSpeed", "BikeSpeed"], speed);
                        }
                    }
                }
            }
        }
    });
}

/// Find nearest `BP_BouncePadBase_C` / `BP_BouncePad_Umbrella_C` within 50 cm and play FX + Wwise sound.
unsafe fn trigger_nearest_bounce_pad_fx(g: &EngineGlobals, target_pos_cm: [i32; 3]) -> bool {
    let target = [
        target_pos_cm[0] as f32,
        target_pos_cm[1] as f32,
        target_pos_cm[2] as f32,
    ];
    let mut best: Option<(*mut UObject, f32)> = None;
    for cls_name in ["BP_BouncePadBase_C", "BP_BouncePad_Umbrella_C"] {
        for pad in ue_ui::find_live_objects_by_class(g, cls_name) {
            if let Some(loc) = get_actor_location(g, pad) {
                let d = dist3_cm([loc.x as f32, loc.y as f32, loc.z as f32], target);
                if d <= BOUNCE_PAD_SEARCH_RADIUS_CM && best.map_or(true, |(_, bd)| d < bd) {
                    best = Some((pad, d));
                }
            }
        }
    }
    let Some((pad, _)) = best else {
        return false;
    };
    with_mod_call_guard(|| {
        if let Some(func) = ue_ui::find_fn_on_obj(g, pad, "VisualMeshBounceAnim") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.call(g, pad, func);
        }
        if let Some(world) = ue_ui::get_live_gworld(g) {
            ue_ui::play_wwise_sfx(g, world, SFX_BOUNCE_PAD);
        }
    });
    true
}

// ---------------------------------------------------------------------------
// Low-Level Safe UE 5.4.4 Actor, Movement & Material Wrappers
// ---------------------------------------------------------------------------

unsafe fn is_playable_character_pawn(g: &EngineGlobals, pawn: *mut UObject) -> bool {
    if pawn.is_null() || (*pawn).class_private.is_null() {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let Some(cls) = pool.resolve_name((*(*pawn).class_private).base.base.base.name_private) else {
        return false;
    };
    cls == "BP_HolidayCharacter_C" || (!cls.contains("Cinematic") && !cls.contains("Spectator") && !cls.contains("DefaultPawn"))
}

unsafe fn resolve_local_pawn(g: &EngineGlobals) -> Option<*mut UObject> {
    let world = ue_ui::get_live_gworld(g)?;
    let pc = ue_ui::get_primary_player_controller(g, world)?;
    if let Some(pawn) = ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
        .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))
    {
        if is_playable_character_pawn(g, pawn) {
            return Some(pawn);
        }
    }
    if let Some(func) = ue_ui::find_fn_on_obj(g, pc, "K2_GetPawn") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, pc, func).is_ok() {
            if let Some(pawn) = p.read_prop::<*mut UObject>(g, func, "ReturnValue") {
                if !pawn.is_null()
                    && is_readable_range(pawn as usize, size_of::<UObject>())
                    && is_playable_character_pawn(g, pawn)
                {
                    return Some(pawn);
                }
            }
        }
    }
    None
}

unsafe fn is_loading_movie_playing_cached(
    g: &EngineGlobals,
    weak: &mut FWeakObjectPtr,
) -> Option<bool> {
    let sub = if let Some(p) = ue_ui::resolve_weak(g, *weak) {
        Some(p)
    } else {
        let found = ue_ui::find_live_objects_by_class(g, "LoadingMovieEventsSubsystem")
            .into_iter()
            .next();
        if let Some(p) = found {
            *weak = ue_ui::make_weak(g, p);
        }
        found
    }?;
    if let Some(func) = ue_ui::find_fn_on_obj(g, sub, "IsLoadingMoviePlaying") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, sub, func).is_ok() {
            if let Some(v) = p.read_prop::<u8>(g, func, "ReturnValue") {
                return Some(v != 0);
            }
        }
    }
    None
}

unsafe fn are_all_levels_finished_loading_cached(
    g: &EngineGlobals,
    weak: &mut FWeakObjectPtr,
) -> Option<bool> {
    let mgr = if let Some(p) = ue_ui::resolve_weak(g, *weak) {
        Some(p)
    } else {
        let found = ue_ui::find_live_objects_by_class(g, "BP_LevelStreamingManager_C")
            .into_iter()
            .next();
        if let Some(p) = found {
            *weak = ue_ui::make_weak(g, p);
        }
        found
    }?;
    if let Some(func) = ue_ui::find_fn_on_obj(g, mgr, "AreAllLevelsFinishedLoading") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, mgr, func).is_ok() {
            if let Some(v) = p
                .read_prop::<u8>(g, func, "Finished")
                .or_else(|| p.read_prop::<u8>(g, func, "ReturnValue"))
            {
                return Some(v != 0);
            }
        }
    }
    None
}

unsafe fn load_asset(g: &EngineGlobals, path: &str) -> Option<*mut UObject> {
    let mut obj = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        path,
        false,
    );
    if obj.is_null() {
        obj = static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path);
    }
    if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
        None
    } else {
        Some(obj)
    }
}

unsafe fn spawn_cosmetic_actor(
    g: &EngineGlobals,
    class_path: &str,
    pos: [f32; 3],
    yaw_deg: f32,
) -> Option<*mut UObject> {
    let world = ue_ui::get_live_gworld(g)?;
    let cls = ue_ui::find_or_load_class(g, class_path);
    if cls.is_null() {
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
        return None;
    }
    let begin_fn = ue_ui::find_fn_on_obj(g, lib_cdo, "BeginDeferredSpawn")?;
    let finish_fn = ue_ui::find_fn_on_obj(g, lib_cdo, "FinishDeferredSpawn")?;
    let xf = FTransform {
        rotation: quat_from_yaw_deg(yaw_deg),
        translation: FVector {
            x: pos[0] as f64,
            y: pos[1] as f64,
            z: pos[2] as f64,
        },
        _pad0: 0.0,
        scale3d: FVector { x: 1.0, y: 1.0, z: 1.0 },
        _pad1: 0.0,
    };
    let mut bp = ue_ui::DynParams::new();
    let _ = write_obj_any(&mut bp, g, begin_fn, &["WorldContextObject", "WorldContext", "World"], world);
    let _ = write_obj_any(&mut bp, g, begin_fn, &["ActorClass", "Class"], cls as *mut UObject);
    let _ = write_transform_any(&mut bp, g, begin_fn, &["SpawnTransform", "Transform"], xf);
    let _ = write_u8_any(&mut bp, g, begin_fn, &["CollisionHandlingOverride", "CollisionHandling"], 1u8);
    bp.call(g, lib_cdo, begin_fn).ok()?;
    let actor = read_obj_any(&bp, g, begin_fn, &["ReturnValue", "Actor"])?;
    if actor.is_null() {
        return None;
    }
    let mut fp = ue_ui::DynParams::new();
    let _ = write_obj_any(&mut fp, g, finish_fn, &["Actor", "Target"], actor);
    let _ = write_transform_any(&mut fp, g, finish_fn, &["SpawnTransform", "Transform"], xf);
    fp.call(g, lib_cdo, finish_fn).ok()?;
    Some(actor)
}

unsafe fn set_component_material(
    g: &EngineGlobals,
    comp: *mut UObject,
    element_index: i32,
    mat: *mut UObject,
) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetMaterial") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(g, f, "ElementIndex", element_index);
        let _ = write_obj_any(&mut p, g, f, &["Material", "InMaterial"], mat);
        let _ = p.call(g, comp, f);
    }
}

unsafe fn apply_bulb_palette_to_component(
    g: &EngineGlobals,
    comp: *mut UObject,
    palette: &[[f32; 3]; 6],
) {
    apply_bulb_palette_to_slot(g, comp, 1, palette);
}

unsafe fn apply_bulb_palette_to_slot(
    g: &EngineGlobals,
    comp: *mut UObject,
    element_index: i32,
    palette: &[[f32; 3]; 6],
) {
    let base_mat = load_asset(g, PATH_MAT_LIGHT_VERTEX_COLOR);
    let mid = if let Some(create_mid) = ue_ui::find_fn_on_obj(g, comp, "CreateDynamicMaterialInstance")
    {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(g, create_mid, "ElementIndex", element_index);
        if let Some(m) = base_mat {
            let _ = write_obj_any(&mut p, g, create_mid, &["SourceMaterial", "Parent"], m);
        }
        if p.call(g, comp, create_mid).is_ok() {
            p.read_prop::<*mut UObject>(g, create_mid, "ReturnValue")
                .filter(|ptr| !ptr.is_null())
        } else {
            None
        }
    } else {
        None
    };
    let Some(mid) = mid else {
        return;
    };
    let Some(set_vec) = ue_ui::find_fn_on_obj(g, mid, "SetVectorParameterValue") else {
        return;
    };
    let hdr_palette = effective_hdr_bulb_palette(palette);
    for (idx, pname) in [
        "Color01", "Color02", "Color03", "Color04", "Color05", "Color06",
    ]
    .iter()
    .enumerate()
    {
        if let Ok(fnm) = fname_from_str(g, pname, EFindName::Add) {
            let rgb = hdr_palette[idx];
            let col = FLinearColor {
                r: sanitize_hdr_rgb_f32(rgb[0]),
                g: sanitize_hdr_rgb_f32(rgb[1]),
                b: sanitize_hdr_rgb_f32(rgb[2]),
                a: 1.0,
            };
            let mut vp = ue_ui::DynParams::new();
            let _ = vp.write_prop::<FName>(g, set_vec, "ParameterName", fnm);
            let _ = vp.write_prop::<FLinearColor>(g, set_vec, "Value", col);
            let _ = vp.call(g, mid, set_vec);
        }
    }
}

unsafe fn resolve_point_light_component(
    g: &EngineGlobals,
    light_actor: *mut UObject,
) -> Option<*mut UObject> {
    ue_ui::read_obj_prop(g, light_actor, "PointLightComponent")
        .or_else(|| ue_ui::read_obj_prop(g, light_actor, "LightComponent"))
        .or_else(|| ue_ui::read_obj_prop(g, light_actor, "RootComponent"))
}

unsafe fn set_point_light_visibility_and_intensity(
    g: &EngineGlobals,
    lcomp: *mut UObject,
    visible: bool,
    intensity: f32,
) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetIntensity") {
        let mut p = ue_ui::DynParams::new();
        let _ = write_f32_any(&mut p, g, f, &["NewIntensity", "Intensity", "NewValue"], intensity);
        let _ = p.call(g, lcomp, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetVisibility") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bNewVisibility", visible);
        let _ = p.write_bool(g, f, "bPropagateToChildren", false);
        let _ = p.call(g, lcomp, f);
    }
}

unsafe fn sync_proxy_held_glow_light(
    g: &EngineGlobals,
    proxy_actor: *mut UObject,
    peer: &mut RemoteProxyEntry,
    glow_spec: Option<HeldGlowLightSpec>,
    hidden: bool,
) {
    let Some(spec) = glow_spec else {
        if let Some(light_actor) = ue_ui::resolve_weak(g, peer.held_light_actor_weak) {
            with_mod_call_guard(|| {
                set_actor_hidden_in_game(g, light_actor, true);
                if let Some(lcomp) = resolve_point_light_component(g, light_actor) {
                    set_point_light_visibility_and_intensity(g, lcomp, false, 0.0);
                }
            });
        }
        return;
    };

    let light_actor = if let Some(existing) = ue_ui::resolve_weak(g, peer.held_light_actor_weak) {
        existing
    } else if let Some(spawned) =
        spawn_cosmetic_actor(g, PATH_POINT_LIGHT_ACTOR_CLASS, peer.pos, peer.yaw_deg)
    {
        peer.held_light_actor_weak = ue_ui::make_weak(g, spawned);
        spawned
    } else {
        return;
    };

    with_mod_call_guard(|| {
        set_actor_enable_collision(g, light_actor, false);
        set_actor_hidden_in_game(g, light_actor, hidden);
        if let Some(lcomp) = resolve_point_light_component(g, light_actor) {
            if let Some(mob_fn) = ue_ui::find_fn_on_obj(g, lcomp, "SetMobility") {
                let mut mp = ue_ui::DynParams::new();
                let _ = mp.write_prop::<u8>(g, mob_fn, "NewMobility", 2u8); // Movable
                let _ = mp.call(g, lcomp, mob_fn);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetIntensityUnits") {
                let mut p = ue_ui::DynParams::new();
                let _ = write_u8_any(&mut p, g, f, &["NewIntensityUnits", "IntensityUnits"], 0u8); // Unitless
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetAttenuationRadius") {
                let mut p = ue_ui::DynParams::new();
                let _ = write_f32_any(
                    &mut p,
                    g,
                    f,
                    &["NewRadius", "NewAttenuationRadius", "NewValue"],
                    spec.attenuation_radius,
                );
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetSourceRadius") {
                let mut p = ue_ui::DynParams::new();
                let _ = write_f32_any(
                    &mut p,
                    g,
                    f,
                    &["bNewValue", "NewValue", "NewRadius", "NewSourceRadius"],
                    spec.source_radius,
                );
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetCastShadows") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bNewValue", false);
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetLightColor") {
                let mut p = ue_ui::DynParams::new();
                let col = FLinearColor {
                    r: spec.color[0].clamp(0.0, 1.0),
                    g: spec.color[1].clamp(0.0, 1.0),
                    b: spec.color[2].clamp(0.0, 1.0),
                    a: 1.0,
                };
                let _ = p.write_prop::<FLinearColor>(g, f, "NewLightColor", col);
                let _ = p.write_bool(g, f, "bSRGB", true);
                let _ = p.call(g, lcomp, f);
            }
            set_point_light_visibility_and_intensity(
                g,
                lcomp,
                !hidden,
                if hidden { 0.0 } else { spec.intensity },
            );
        }
        if let Some(char_mesh) = ue_ui::read_obj_prop(g, proxy_actor, "CharacterMesh0")
            .or_else(|| ue_ui::read_obj_prop(g, proxy_actor, "Mesh"))
        {
            attach_actor_to_component(g, light_actor, char_mesh, &peer.held_item.socket_name);
        }
        set_actor_relative_location_rot_scale(g, light_actor, [0.0; 3], [0.0; 3], [1.0; 3]);
    });
}

unsafe fn attach_actor_to_component(
    g: &EngineGlobals,
    actor: *mut UObject,
    parent_comp: *mut UObject,
    socket_name: &str,
) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_AttachToComponent") {
        let Ok(sock) = fname_from_str(g, socket_name, EFindName::Add) else {
            return;
        };
        let mut p = ue_ui::DynParams::new();
        let _ = write_obj_any(&mut p, g, f, &["Parent", "InParent"], parent_comp);
        let _ = p.write_prop::<FName>(g, f, "SocketName", sock);
        // EAttachmentRule::SnapToTarget = 2, KeepRelative = 0
        let _ = p.write_prop::<u8>(g, f, "LocationRule", 2u8);
        let _ = p.write_prop::<u8>(g, f, "RotationRule", 2u8);
        let _ = p.write_prop::<u8>(g, f, "ScaleRule", 0u8); // KeepRelative = 0
        let _ = p.write_bool(g, f, "bWeldSimulatedBodies", false);
        let _ = p.call(g, actor, f);
    }
}

unsafe fn read_local_camera_location_ue(
    g: &EngineGlobals,
    pc: *mut UObject,
    fallback_pos: [f32; 3],
) -> [f32; 3] {
    let fallback = [fallback_pos[0], fallback_pos[1], fallback_pos[2] + 64.0];
    if let Some(cam_mgr) = ue_ui::read_obj_prop(g, pc, "PlayerCameraManager") {
        if let Some(f) = ue_ui::find_fn_on_obj(g, cam_mgr, "GetCameraLocation") {
            let mut p = ue_ui::DynParams::new();
            if p.call(g, cam_mgr, f).is_ok() {
                if let Some(v) = p.read_prop::<FVector>(g, f, "ReturnValue") {
                    let pos = [v.x as f32, v.y as f32, v.z as f32];
                    if is_valid_world_pos(pos) {
                        return pos;
                    }
                }
            }
        }
    }
    fallback
}

unsafe fn read_comp_relative_loc(g: &EngineGlobals, comp: *mut UObject) -> Option<[f64; 3]> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*comp).class_private).base, pool, "RelativeLocation")?;
    let v = core::ptr::read_unaligned((comp as *const u8).add(info.offset) as *const FVector);
    Some([v.x, v.y, v.z])
}

unsafe fn read_comp_relative_rot(g: &EngineGlobals, comp: *mut UObject) -> Option<[f64; 3]> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*comp).class_private).base, pool, "RelativeRotation")?;
    let r = core::ptr::read_unaligned((comp as *const u8).add(info.offset) as *const FRotator);
    Some([r.pitch, r.yaw, r.roll])
}

unsafe fn set_comp_relative_rot(g: &EngineGlobals, comp: *mut UObject, rot_pyr: [f64; 3]) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "K2_SetRelativeRotation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewRotation",
            FRotator {
                pitch: rot_pyr[0],
                yaw: rot_pyr[1],
                roll: rot_pyr[2],
            },
        );
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", true);
        let _ = p.call(g, comp, f);
    }
}

unsafe fn read_comp_relative_scale_3d(
    g: &EngineGlobals,
    comp: *mut UObject,
) -> Option<[f32; 3]> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let cls = (*comp).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UStruct>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*cls).base, pool, "RelativeScale3D")?;
    let addr = (comp as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<FVector>()) {
        return None;
    }
    let s = core::ptr::read_unaligned(addr as *const FVector);
    if s.x.is_finite() && s.y.is_finite() && s.z.is_finite() && s.x > 0.005 && s.y > 0.005 && s.z > 0.005 {
        Some([s.x as f32, s.y as f32, s.z as f32])
    } else {
        None
    }
}

unsafe fn read_comp_world_scale_ue(
    g: &EngineGlobals,
    comp: *mut UObject,
) -> Option<[f32; 3]> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let f = ue_ui::find_fn_on_obj(g, comp, "K2_GetComponentScale")?;
    let v = with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        p.call(g, comp, f).ok()?;
        p.read_prop::<FVector>(g, f, "ReturnValue")
    })?;
    if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() && v.x > 0.005 && v.y > 0.005 && v.z > 0.005 {
        Some([v.x as f32, v.y as f32, v.z as f32])
    } else {
        None
    }
}

unsafe fn read_proxy_hand_socket_world_pos_ue(
    g: &EngineGlobals,
    proxy_actor: *mut UObject,
    socket_name: &str,
) -> Option<[f32; 3]> {
    let char_mesh = ue_ui::read_obj_prop(g, proxy_actor, "CharacterMesh0")
        .or_else(|| ue_ui::read_obj_prop(g, proxy_actor, "Mesh"))?;
    let f = ue_ui::find_fn_on_obj(g, char_mesh, "GetSocketLocation")?;
    let sock_fnm = fname_from_str(g, socket_name, EFindName::Add).ok()?;
    let v = with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop::<FName>(g, f, "InSocketName", sock_fnm);
        p.call(g, char_mesh, f).ok()?;
        p.read_prop::<FVector>(g, f, "ReturnValue")
    })?;
    let pos = [v.x as f32, v.y as f32, v.z as f32];
    is_valid_world_pos(pos).then_some(pos)
}

unsafe fn read_socket_world_scale_ue(
    g: &EngineGlobals,
    pawn: *mut UObject,
    socket_name: &str,
) -> Option<[f32; 3]> {
    let char_mesh = ue_ui::read_obj_prop(g, pawn, "CharacterMesh0")
        .or_else(|| ue_ui::read_obj_prop(g, pawn, "Mesh"))?;
    if let Some(f) = ue_ui::find_fn_on_obj(g, char_mesh, "GetSocketTransform") {
        if let Ok(sock_fnm) = fname_from_str(g, socket_name, EFindName::Add) {
            let tf_opt = with_mod_call_guard(|| {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_prop::<FName>(g, f, "InSocketName", sock_fnm);
                let _ = p.write_prop::<u8>(g, f, "TransformSpace", 0u8); // RTS_World = 0
                p.call(g, char_mesh, f).ok()?;
                p.read_prop::<FTransform>(g, f, "ReturnValue")
            });
            if let Some(tf) = tf_opt {
                let s = tf.scale3d;
                if s.x.is_finite() && s.y.is_finite() && s.z.is_finite() && s.x > 0.005 && s.y > 0.005 && s.z > 0.005 {
                    return Some([s.x as f32, s.y as f32, s.z as f32]);
                }
            }
        }
    }
    read_comp_world_scale_ue(g, char_mesh)
}

unsafe fn read_attach_parent_comp_ue(
    g: &EngineGlobals,
    comp: *mut UObject,
) -> Option<*mut UObject> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let f = ue_ui::find_fn_on_obj(g, comp, "GetAttachParent")?;
    with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        p.call(g, comp, f).ok()?;
        p.read_prop::<*mut UObject>(g, f, "ReturnValue")
            .filter(|ptr| !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>()))
    })
}

unsafe fn sample_effective_held_rel_scale(
    g: &EngineGlobals,
    pawn: *mut UObject,
    visual_actor: *mut UObject,
    visual_comp: Option<*mut UObject>,
    socket_name: &str,
    fallback: [f32; 3],
) -> [f32; 3] {
    let root = ue_ui::read_obj_prop(g, visual_actor, "RootComponent");
    let target_comp = visual_comp.or(root);

    // 1. Exact world-scale ratio relative to the hand socket: captures root + every child
    //    component RelativeScale3D + KeepWorld/KeepRelative attachment scaling in one shot.
    if let (Some(comp), Some(sock_scale)) = (
        target_comp.and_then(|c| read_comp_world_scale_ue(g, c)),
        read_socket_world_scale_ue(g, pawn, socket_name),
    ) {
        if let Some(rel) = ratio_world_scale_to_socket(comp, sock_scale) {
            return rel;
        }
    }

    // 2. Fallback: multiply RelativeScale3D along `visual_comp -> ... -> RootComponent`.
    let mut chain: Vec<[f32; 3]> = Vec::with_capacity(6);
    if let Some(vc) = visual_comp {
        let mut cur = vc;
        let mut reached_root = false;
        for _ in 0..6 {
            if let Some(sc) = read_comp_relative_scale_3d(g, cur) {
                chain.push(sc);
            }
            if root == Some(cur) {
                reached_root = true;
                break;
            }
            let Some(parent) = read_attach_parent_comp_ue(g, cur) else {
                break;
            };
            if parent == cur {
                break;
            }
            cur = parent;
        }
        if !reached_root {
            if let Some(r) = root {
                if let Some(sc) = read_comp_relative_scale_3d(g, r) {
                    chain.push(sc);
                }
            }
        }
    } else if let Some(r) = root {
        if let Some(sc) = read_comp_relative_scale_3d(g, r) {
            chain.push(sc);
        }
    }
    compose_held_rel_scale(&chain, fallback)
}

unsafe fn find_attached_hand_decoration_actor(
    g: &EngineGlobals,
    pawn: *mut UObject,
) -> Option<*mut UObject> {
    let pool = global_name_pool(g)?;
    let f = ue_ui::find_fn_on_obj(g, pawn, "GetAttachedActors")?;
    let mut attached: Vec<*mut UObject> = Vec::new();
    with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bResetArray", true);
        let _ = p.write_bool(g, f, "bRecursivelyIncludeAttachedActors", true);
        if p.call(g, pawn, f).is_ok() {
            if let Some(arr) = p.read_prop::<TArray<*mut UObject>>(g, f, "OutActors") {
                if !arr.data.is_null()
                    && arr.num > 0
                    && arr.num <= 64
                    && is_readable_range(arr.data as usize, (arr.num as usize) * size_of::<*mut UObject>())
                {
                    for &aa in arr.as_slice().iter().take(24) {
                        if !aa.is_null()
                            && is_readable_range(aa as usize, size_of::<UObject>())
                            && !(*aa).is_being_destroyed()
                        {
                            attached.push(aa);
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
    });
    if attached.is_empty() {
        return None;
    }

    // Optional active held GUID on `BP_HolidayCharacter_C::CurrentHeldDecoration` to pick the
    // exact active in-hand prop preview when multiple attached actors exist.
    let held_guid = (|| -> Option<FGuid> {
        let cls = (*pawn).class_private;
        if cls.is_null() {
            return None;
        }
        let info = resolve_property_offset(&(*cls).base, pool, "CurrentHeldDecoration")?;
        let addr = (pawn as usize).saturating_add(info.offset);
        if !is_readable_range(addr, size_of::<FGuid>()) {
            return None;
        }
        let fg = core::ptr::read_unaligned(addr as *const FGuid);
        ((fg.a | fg.b | fg.c | fg.d) != 0).then_some(fg)
    })();

    let mut fallback_cand: Option<*mut UObject> = None;
    for aa in attached {
        let cls = (*aa).class_private;
        if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
            continue;
        }
        let cname = pool
            .resolve_name((*cls).base.base.base.name_private)
            .unwrap_or_default();
        if !(cname.contains("BP_Decoration_Prop") || cname.contains("BP_Dec_Ornament")) {
            continue;
        }
        let Some(root) = ue_ui::read_obj_prop(g, aa, "RootComponent") else {
            continue;
        };
        let on_hand = ue_ui::find_fn_on_obj(g, root, "GetAttachSocketName")
            .and_then(|sf| {
                with_mod_call_guard(|| {
                    let mut sp = ue_ui::DynParams::new();
                    sp.call(g, root, sf).ok()?;
                    let fnm = sp.read_prop::<FName>(g, sf, "ReturnValue")?;
                    pool.resolve_name(fnm)
                })
            })
            .is_some_and(|sn| {
                matches!(
                    sn.trim(),
                    "RightHand" | "LeftHand" | "ObjectRight" | "ObjectLeft"
                )
            });
        if !on_hand {
            continue;
        }
        if let Some(hg) = held_guid {
            if let Some(info) = resolve_property_offset(&(*cls).base, pool, "Self GUID") {
                let addr = (aa as usize).saturating_add(info.offset);
                if is_readable_range(addr, size_of::<FGuid>()) {
                    let ag = core::ptr::read_unaligned(addr as *const FGuid);
                    if ag.a == hg.a && ag.b == hg.b && ag.c == hg.c && ag.d == hg.d {
                        return Some(aa);
                    }
                }
            }
        }
        if fallback_cand.is_none() {
            fallback_cand = Some(aa);
        }
    }
    fallback_cand
}

unsafe fn sample_local_held_item(
    g: &EngineGlobals,
    pawn: *mut UObject,
    flags: u8,
) -> Option<HeldItemVisualState> {
    if (flags & pose_flags::IS_SCISSOR_MODE) != 0 {
        let (sock, rel_pos, rel_rot, rel_scale) = default_held_item_pose(HeldItemKind::Scissors);
        return Some(HeldItemVisualState {
            kind: HeldItemKind::Scissors,
            mesh_path: Some(PATH_SCISSORS_MESH.to_string()),
            socket_name: sock.to_string(),
            rel_pos,
            rel_rot,
            rel_scale,
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        });
    }
    let equipped = ue_ui::read_obj_prop(g, pawn, "EquippedItem");
    let Some(eq) = equipped else {
        return Some(HeldItemVisualState::default());
    };
    let pool = global_name_pool(g)?;
    let cls = (*eq).class_private;
    let cname = if !cls.is_null() && is_readable_range(cls as usize, size_of::<UObject>()) {
        pool.resolve_name((*cls).base.base.base.name_private).unwrap_or_default()
    } else {
        String::new()
    };

    // Inspect DecorationStyle / Dec Style data asset and up to 6 material slot names so held Neon,
    // Tinsel, Garland, Ornament, and Prop items classify accurately beyond actor class name.
    let style_obj = resolve_equipped_style_object(g, eq, pawn);
    let style_name = style_obj
        .and_then(|so| {
            get_object_path_name(g, so)
                .or_else(|| pool.resolve_name((*so).name_private))
        })
        .unwrap_or_default();
    let mesh_comps = collect_equipped_mesh_components(g, eq);
    let material_names = collect_mesh_material_names(g, &mesh_comps);

    let kind = classify_held_style(&cname, &style_name, &material_names);
    let is_neon = kind == HeldItemKind::Neon;
    let uses_cable_sway = matches!(
        kind,
        HeldItemKind::StringLight
            | HeldItemKind::Neon
            | HeldItemKind::Garland
            | HeldItemKind::Tinsel
    );

    // For Prop/Ornament items, vanilla LUTT attaches a live `BP_Decoration_Prop_C` /
    // `BP_Dec_Ornament_*` preview actor directly to `CharacterMesh0:RightHand` with the exact
    // in-hand offset, rotation, and scale (`rel_scl` e.g. `[0.5,0.5,0.5]` + child `DecStaticMesh`
    // scale). Prefer that live hand actor when present; otherwise inspect `EquippedItem` directly.
    let mut visual_actor = eq;
    let mut visual_comp: Option<*mut UObject> = None;
    let mut scale_actor = eq;
    let mut scale_comp: Option<*mut UObject> = None;
    let mut mat_sample_comp: Option<*mut UObject> = None;
    let mut fallback_mat_comp: Option<*mut UObject> = None;
    let mesh_path = match kind {
        HeldItemKind::Scissors => Some(PATH_SCISSORS_MESH.to_string()),
        HeldItemKind::StringLight | HeldItemKind::Neon => {
            visual_comp = mesh_comps
                .iter()
                .copied()
                .find(|&c| object_has_super_class(g, c, is_skeletal_mesh_component_class_name));
            scale_comp = visual_comp;
            Some(PATH_HELD_CABLE_SK.to_string())
        }
        HeldItemKind::Garland | HeldItemKind::Tinsel => {
            visual_comp = mesh_comps
                .iter()
                .copied()
                .find(|&c| object_has_super_class(g, c, is_skeletal_mesh_component_class_name));
            scale_comp = visual_comp;
            mat_sample_comp = visual_comp;
            let live_sk = visual_comp
                .and_then(|c| {
                    ue_ui::read_obj_prop(g, c, "SkinnedAsset")
                        .or_else(|| ue_ui::read_obj_prop(g, c, "SkeletalMesh"))
                })
                .and_then(|m| get_object_path_name(g, m))
                .and_then(|p| normalize_held_mesh_path(&p));
            Some(live_sk.unwrap_or_else(|| PATH_ITEM_MESH_TINSEL.to_string()))
        }
        HeldItemKind::Ornament | HeldItemKind::Prop => {
            let mut found: Option<(String, Option<*mut UObject>)> = None;
            let hand_dec_opt = find_attached_hand_decoration_actor(g, pawn);
            let hand_comps = hand_dec_opt
                .map(|hd| collect_equipped_mesh_components(g, hd))
                .unwrap_or_default();
            if should_repair_null_style_mesh(&style_name).is_some() {
                let target_comp = hand_comps
                    .first()
                    .copied()
                    .or_else(|| mesh_comps.first().copied());
                let _ = ensure_prop_star_style_mesh_populated(g, style_obj, &style_name, target_comp);
            }
            // Keep hand_dec as `visual_actor` when present so socket/rel_pos/rel_rot stay in clean
            // hand-local space (EquippedItem's PhysicsConstraint puts world coordinates in RelativeLocation).
            if let Some(hand_dec) = hand_dec_opt {
                visual_actor = hand_dec;
            }
            let eq_found = resolve_held_static_mesh_path_and_comp(g, eq, None, &mesh_comps);
            let hand_found = hand_dec_opt.and_then(|hd| {
                resolve_held_static_mesh_path_and_comp(g, hd, style_obj, &hand_comps)
            });
            let is_painted_bauble = kind == HeldItemKind::Ornament
                && !cname.to_ascii_lowercase().contains("lanternlarge")
                && !style_name.to_ascii_lowercase().contains("lunarlantern");
            if is_painted_bauble {
                // Painted baubles (`DS_Ornament_Red/Blue/Gold/...`) apply their slot-1 paint MID
                // on `BP_Dec_Ornament_BASE_C::OrnamentMesh`.
                if let Some((path, comp)) = hand_found.or(eq_found) {
                    visual_comp = comp;
                    scale_actor = visual_actor;
                    scale_comp = comp;
                    mat_sample_comp = comp.or_else(|| hand_comps.first().copied());
                    found = Some((path, comp));
                }
            } else {
                // For Props & LunarLantern/LanternLarge, prefer the actual visible in-hand
                // `EquippedItem` (`Item_*_C::StaticMesh`) mesh, scale, and emissive material
                // (`LanternLarge` @ 1.8, `TreeLight02` @ 0.3, `BigOrnament` @ 0.2,
                // `MI_LanternCandle`, `M_Star_Lit`) over the stashed next-throw `hand_dec`,
                // EXCEPT for `DS_Prop_Snowflake` where `BP_Decoration_Prop_C` provides the
                // `RightHand`-pivoted `SnowFlake.SnowFlake` (whereas `Item_Snowflake_C::SM_Snowflake`
                // has a LeftHand marketplace pivot that hides inside the torso on `RightHand`).
                let prefer_hand = should_prefer_hand_decoration_mesh(
                    &style_name,
                    eq_found.as_ref().map(|(p, _)| p.as_str()),
                    hand_found.as_ref().map(|(p, _)| p.as_str()),
                );
                if prefer_hand {
                    if let Some((path, comp)) = hand_found {
                        visual_comp = comp;
                        scale_actor = visual_actor;
                        scale_comp = comp;
                        mat_sample_comp = comp.or_else(|| hand_comps.first().copied());
                        fallback_mat_comp = eq_found
                            .as_ref()
                            .and_then(|(_, c)| *c)
                            .or_else(|| mesh_comps.first().copied());
                        found = Some((path, comp));
                    }
                } else if let Some((path, comp)) = eq_found {
                    visual_comp = comp;
                    scale_actor = eq;
                    scale_comp = comp;
                    mat_sample_comp = comp.or_else(|| mesh_comps.first().copied());
                    fallback_mat_comp = hand_found
                        .as_ref()
                        .and_then(|(_, c)| *c)
                        .or_else(|| hand_comps.first().copied());
                    found = Some((path, comp));
                } else if let Some((path, comp)) = hand_found {
                    visual_comp = comp;
                    scale_actor = visual_actor;
                    scale_comp = comp;
                    // For `Item_Star_C`, `eq.StaticMesh` has null mesh but carries `M_Star_Lit`!
                    mat_sample_comp = mesh_comps.first().copied().or(comp);
                    fallback_mat_comp = comp.or_else(|| hand_comps.first().copied());
                    found = Some((path, comp));
                } else if let Some((path, comp)) =
                    resolve_held_static_mesh_path_and_comp(g, eq, style_obj, &mesh_comps)
                {
                    visual_comp = comp;
                    scale_actor = eq;
                    scale_comp = comp;
                    mat_sample_comp = comp.or_else(|| mesh_comps.first().copied());
                    found = Some((path, comp));
                }
            }
            if found.is_none() {
                static MISS_DIAG_COUNT: AtomicU32 = AtomicU32::new(0);
                if MISS_DIAG_COUNT.fetch_add(1, Ordering::Relaxed) < 6 {
                    logger::warn(
                        "PROXY_SYNC",
                        &format!(
                            "[proxies] unresolved held prop/ornament mesh kind={:?} eq={} style={}",
                            kind, cname, style_name
                        ),
                    );
                }
            }
            found.map(|(p, _)| p)
        }
        HeldItemKind::Empty => None,
    };

    let (def_sock, mut rel_pos, mut rel_rot, mut rel_scale) = default_held_item_pose(kind);
    let mut socket_name = def_sock.to_string();
    let mut attached_socket: Option<String> = None;
    if let Some(root) = ue_ui::read_obj_prop(g, visual_actor, "RootComponent") {
        if let Some(sf) = ue_ui::find_fn_on_obj(g, root, "GetAttachSocketName") {
            let mut sp = ue_ui::DynParams::new();
            if with_mod_call_guard(|| sp.call(g, root, sf).is_ok()) {
                if let Some(fnm) = sp.read_prop::<FName>(g, sf, "ReturnValue") {
                    if let Some(sn) = pool.resolve_name(fnm) {
                        if !sn.is_empty() && !sn.eq_ignore_ascii_case("None") {
                            socket_name = normalize_hand_socket(&sn);
                            attached_socket = Some(socket_name.clone());
                        }
                    }
                }
            }
        }
        // Cable/light items sway continuously with physics & idle animation on the local pawn while
        // remote proxies already apply local damped spring-sway; keep canonical pose for cables and
        // quantize static props so breathing/sway never floods PlayerHeldItem packets.
        if !uses_cable_sway {
            if should_sample_root_relative_transform(attached_socket.as_deref()) {
                if let Some(info) = resolve_property_offset(&(*(*root).class_private).base, pool, "RelativeLocation") {
                    let addr = (root as usize).saturating_add(info.offset);
                    if is_readable_range(addr, size_of::<FVector>()) {
                        let v = core::ptr::read_unaligned(addr as *const FVector);
                        if v.x.is_finite()
                            && v.y.is_finite()
                            && v.z.is_finite()
                            && v.x.abs() <= 80.0
                            && v.y.abs() <= 80.0
                            && v.z.abs() <= 80.0
                        {
                            rel_pos = [
                                (v.x as f32).round(),
                                (v.y as f32).round(),
                                (v.z as f32).round(),
                            ];
                        }
                    }
                }
                if let Some(info) = resolve_property_offset(&(*(*root).class_private).base, pool, "RelativeRotation") {
                    let addr = (root as usize).saturating_add(info.offset);
                    if is_readable_range(addr, size_of::<FRotator>()) {
                        let r = core::ptr::read_unaligned(addr as *const FRotator);
                        if r.pitch.is_finite() && r.yaw.is_finite() && r.roll.is_finite() {
                            rel_rot = [
                                ((r.pitch as f32) / 5.0).round() * 5.0,
                                ((r.yaw as f32) / 5.0).round() * 5.0,
                                ((r.roll as f32) / 5.0).round() * 5.0,
                            ];
                        }
                    }
                }
            }
            rel_scale = sample_effective_held_rel_scale(
                g,
                pawn,
                scale_actor,
                scale_comp,
                &socket_name,
                rel_scale,
            );
            // Guard tiny sub-0.08 Item_* sub-mesh scales (e.g. `Item_Menorah_C` 0.05) by preferring
            // `visual_actor` (`BP_Decoration_Prop_C`, 0.60) when larger.
            if scale_actor != visual_actor && rel_scale[0] < 0.08 {
                let hand_scl = sample_effective_held_rel_scale(
                    g,
                    pawn,
                    visual_actor,
                    None,
                    &socket_name,
                    rel_scale,
                );
                if hand_scl[0] >= 0.15 {
                    rel_scale = hand_scl;
                }
            }
        } else if matches!(kind, HeldItemKind::StringLight | HeldItemKind::Neon) {
            // `BP_ItemBase_SkeletalMesh_C::SpawnAnim` ramps `HeldCableSK` up from 0 over 0.25s;
            // send the settled `HELD_CABLE_REL_SCALE` so style switches never latch a mid-animation scale.
            rel_scale = HELD_CABLE_REL_SCALE;
        } else if let Some(sk_comp) = visual_comp {
            let sampled = sample_effective_held_rel_scale(
                g,
                pawn,
                visual_actor,
                Some(sk_comp),
                &socket_name,
                rel_scale,
            );
            // Keep `HELD_CABLE_REL_SCALE` unless the skeletal mesh reports an explicit non-unit
            // hand scale, avoiding inflated cables from unscaled roots.
            let is_unit = (sampled[0] - 1.0).abs() <= 0.03
                && (sampled[1] - 1.0).abs() <= 0.03
                && (sampled[2] - 1.0).abs() <= 0.03;
            if !is_unit {
                rel_scale = sampled;
            }
        }
    }

    let live_colors = if matches!(kind, HeldItemKind::StringLight | HeldItemKind::Neon) {
        read_live_held_colors(g, eq, style_obj, &mesh_comps)
    } else {
        Vec::new()
    };
    let bulb_palette = if kind == HeldItemKind::StringLight {
        pack_hdr_palette_from_colors(&live_colors).or_else(|| {
            derive_held_bulb_palette(kind, &live_colors, &style_name, &material_names)
                .map(|p| effective_hdr_bulb_palette(&p))
        })
    } else if kind == HeldItemKind::Neon {
        derive_held_bulb_palette(kind, &live_colors, &style_name, &material_names)
    } else {
        None
    };
    let mat_overrides = if matches!(kind, HeldItemKind::Prop | HeldItemKind::Ornament) {
        let mut chosen =
            sample_held_material_overrides(g, mat_sample_comp, style_obj, mesh_path.as_deref());
        if chosen.is_empty() && fallback_mat_comp.is_some() {
            chosen = sample_held_material_overrides(
                g,
                fallback_mat_comp,
                style_obj,
                mesh_path.as_deref(),
            );
        }
        // Guarantee emissive `MI_StreetLED` on held `DS_Prop_Snowflake` (`SnowFlake.SnowFlake`)
        // so remote proxies always glow vibrant electric blue matching local `RightHand`.
        if mesh_path
            .as_deref()
            .is_some_and(|p| p.to_ascii_lowercase().contains("snowflake"))
            && !chosen.iter().any(|(slot, _)| *slot == 0)
        {
            chosen.push((0, PATH_MAT_STREET_LED.to_string()));
            chosen.sort_by_key(|(slot, _)| *slot);
        }
        chosen
    } else if matches!(kind, HeldItemKind::Garland | HeldItemKind::Tinsel) {
        let sampled = sample_held_material_overrides(g, mat_sample_comp, None, None);
        if sampled.is_empty() {
            let def_mat =
                default_garland_or_tinsel_material(kind, &cname, &style_name, &material_names);
            vec![(0, def_mat.to_string()), (1, def_mat.to_string())]
        } else {
            sampled
        }
    } else {
        Vec::new()
    };

    Some(HeldItemVisualState {
        kind,
        mesh_path,
        socket_name,
        rel_pos,
        rel_rot,
        rel_scale,
        bulb_palette,
        is_neon,
        mat_overrides,
    })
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

unsafe fn find_obj_prop_by_substrings(
    g: &EngineGlobals,
    owner: *mut UObject,
    needles: &[&str],
) -> Option<*mut UObject> {
    if owner.is_null() || !is_readable_range(owner as usize, size_of::<UObject>()) {
        return None;
    }
    let cls = (*owner).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UStruct>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let mut cur_struct: *const UStruct = &(*cls).base;
    for _ in 0..12 {
        if cur_struct.is_null() || !is_readable_range(cur_struct as usize, size_of::<UStruct>()) {
            break;
        }
        let mut field = (*cur_struct).child_properties;
        let mut steps = 0usize;
        while !field.is_null()
            && steps < 256
            && is_readable_range(field as usize, size_of::<FProperty>())
        {
            steps += 1;
            let prop = &*(field as *const FProperty);
            let is_obj = !prop.base.class_private.is_null()
                && is_readable_range(prop.base.class_private as usize, 64)
                && pool
                    .resolve_name((*prop.base.class_private).name)
                    .is_some_and(|n| {
                        matches!(
                            n.as_str(),
                            "ObjectProperty" | "ObjectPropertyBase" | "ClassProperty"
                        )
                    });
            if is_obj {
                if let Some(pname) = pool.resolve_name(prop.base.name_private) {
                    let lower = pname.to_ascii_lowercase();
                    if needles.iter().any(|n| lower.contains(n)) {
                        let off = prop.offset_internal.max(0) as usize;
                        let addr = (owner as usize).saturating_add(off);
                        if is_readable_range(addr, size_of::<*mut UObject>()) {
                            let val = core::ptr::read_unaligned(addr as *const *mut UObject);
                            if !val.is_null()
                                && is_readable_range(val as usize, size_of::<UObject>())
                            {
                                return Some(val);
                            }
                        }
                    }
                }
            }
            field = (*field).next;
        }
        cur_struct = (*cur_struct).super_struct;
    }
    None
}

unsafe fn is_component_visible_ue(g: &EngineGlobals, comp: *mut UObject) -> bool {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return false;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "IsVisible") {
        let vis = with_mod_call_guard(|| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, comp, f).ok()?;
            p.read_prop::<u8>(g, f, "ReturnValue").map(|b| b != 0)
        });
        if vis == Some(false) {
            return false;
        }
    }
    if let Some(pool) = global_name_pool(g) {
        let cls = (*comp).class_private;
        if !cls.is_null() && is_readable_range(cls as usize, size_of::<UStruct>()) {
            if let Some(info) = resolve_property_offset(&(*cls).base, pool, "bHiddenInGame") {
                if lutt_ue5::read_bool_property(comp as *const u8, &info) == Some(true) {
                    return false;
                }
            }
        }
    }
    true
}

/// Pure helper rejecting internal/helper collision static meshes (e.g. `OrnamentAttachSphere`)
/// so remote proxies render the real visible ornament/prop mesh rather than attach helpers.
pub fn is_helper_or_collision_mesh_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("attachsphere")
        || lower.contains("attach_sphere")
        || lower.contains("collision")
        || lower.contains("editorcube")
        || lower.contains("debug")
}

unsafe fn find_decoration_style_obj_on_owner(
    g: &EngineGlobals,
    owner: *mut UObject,
) -> Option<*mut UObject> {
    if owner.is_null() || !is_readable_range(owner as usize, size_of::<UObject>()) {
        return None;
    }
    let cls = (*owner).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UStruct>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let mut cur_struct: *const UStruct = &(*cls).base;
    for _ in 0..12 {
        if cur_struct.is_null() || !is_readable_range(cur_struct as usize, size_of::<UStruct>()) {
            break;
        }
        let mut field = (*cur_struct).child_properties;
        let mut steps = 0usize;
        while !field.is_null()
            && steps < 256
            && is_readable_range(field as usize, size_of::<FProperty>())
        {
            steps += 1;
            let prop = &*(field as *const FProperty);
            let is_obj = !prop.base.class_private.is_null()
                && is_readable_range(prop.base.class_private as usize, 64)
                && pool
                    .resolve_name((*prop.base.class_private).name)
                    .is_some_and(|n| {
                        matches!(
                            n.as_str(),
                            "ObjectProperty" | "ObjectPropertyBase" | "ClassProperty"
                        )
                    });
            if is_obj {
                let off = prop.offset_internal.max(0) as usize;
                let addr = (owner as usize).saturating_add(off);
                if is_readable_range(addr, size_of::<*mut UObject>()) {
                    let val = core::ptr::read_unaligned(addr as *const *mut UObject);
                    if !val.is_null()
                        && is_readable_range(val as usize, size_of::<UObject>())
                        && !(*val).is_being_destroyed()
                    {
                        let oname = pool.resolve_name((*val).name_private).unwrap_or_default();
                        let ocname = object_class_name(g, val).unwrap_or_default();
                        if oname.starts_with("DS_")
                            || ocname.contains("DecStyle")
                            || ocname.contains("DecorationStyle")
                            || ocname.contains("DA_Ornament")
                        {
                            return Some(val);
                        }
                    }
                }
            }
            field = (*field).next;
        }
        cur_struct = (*cur_struct).super_struct;
    }
    None
}

unsafe fn resolve_equipped_style_object(
    g: &EngineGlobals,
    eq: *mut UObject,
    pawn: *mut UObject,
) -> Option<*mut UObject> {
    const EQ_STYLE_PROPS: &[&str] = &[
        "Dec Style",
        "DecorationStyle",
        "Decoration Style",
        "Style",
        "DecStyleInfo",
        "StyleData",
        "DecorationData",
        "CurrentStyle",
        "ItemStyle",
        "DataAsset",
    ];
    for name in EQ_STYLE_PROPS {
        if let Some(obj) = ue_ui::read_obj_prop(g, eq, name) {
            return Some(obj);
        }
    }
    if let Some(obj) = find_decoration_style_obj_on_owner(g, eq) {
        return Some(obj);
    }
    if let Some(obj) = find_obj_prop_by_substrings(
        g,
        eq,
        &["dec style", "decorationstyle", "decstyleinfo", "styledata"],
    ) {
        return Some(obj);
    }
    const PAWN_STYLE_PROPS: &[&str] = &[
        "EquippedDecorationStyle",
        "CurrentDecorationStyle",
        "SelectedDecorationStyle",
        "SelectedStyle",
        "EquippedStyle",
    ];
    for name in PAWN_STYLE_PROPS {
        if let Some(obj) = ue_ui::read_obj_prop(g, pawn, name) {
            return Some(obj);
        }
    }
    find_decoration_style_obj_on_owner(g, pawn)
}

unsafe fn collect_equipped_mesh_components(
    g: &EngineGlobals,
    eq: *mut UObject,
) -> Vec<*mut UObject> {
    const COMP_PROPS: &[&str] = &[
        "OrnamentMesh",
        "PropMesh",
        "DecorationMesh",
        "DecStaticMesh",
        "StaticMeshComponent",
        "StaticMesh",
        "SkeletalMesh",
        "SkeletalMeshComponent",
        "Mesh",
        "MeshComp",
        "CableMesh",
        "CableComponent",
        "HeldMesh",
        "ItemMesh",
        "RootComponent",
    ];
    let mut comps = Vec::with_capacity(8);
    for name in COMP_PROPS {
        if comps.len() >= 8 {
            break;
        }
        if let Some(c) = ue_ui::read_obj_prop(g, eq, name) {
            if !comps.contains(&c) {
                comps.push(c);
            }
        }
    }
    // Also enumerate runtime `StaticMeshComponent` / `SkeletalMeshComponent` children via
    // `K2_GetComponentsByClass` so custom-named Blueprint mesh components are never missed.
    if let Some(f) = ue_ui::find_fn_on_obj(g, eq, "K2_GetComponentsByClass") {
        for cls_path in [
            "/Script/Engine.StaticMeshComponent",
            "/Script/Engine.SkeletalMeshComponent",
        ] {
            if comps.len() >= 8 {
                break;
            }
            let comp_cls = ue_ui::find_or_load_class(g, cls_path);
            if comp_cls.is_null() {
                continue;
            }
            with_mod_call_guard(|| {
                let mut p = ue_ui::DynParams::new();
                if p.write_prop::<*mut UObject>(g, f, "ComponentClass", comp_cls as *mut UObject)
                    && p.call(g, eq, f).is_ok()
                {
                    if let Some(arr) = p.read_prop::<TArray<*mut UObject>>(g, f, "ReturnValue") {
                        if !arr.data.is_null()
                            && arr.num > 0
                            && arr.num <= 32
                            && is_readable_range(
                                arr.data as usize,
                                (arr.num as usize) * size_of::<*mut UObject>(),
                            )
                        {
                            for &c in arr.as_slice().iter().take(8) {
                                if comps.len() >= 8 {
                                    break;
                                }
                                if !c.is_null()
                                    && is_readable_range(c as usize, size_of::<UObject>())
                                    && !(*c).is_being_destroyed()
                                    && !comps.contains(&c)
                                {
                                    comps.push(c);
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
            });
        }
        // Also inspect ChildActorComponents (some props host their visible StaticMesh inside a ChildActor).
        if comps.len() < 8 {
            let child_cls = ue_ui::find_or_load_class(g, "/Script/Engine.ChildActorComponent");
            if !child_cls.is_null() {
                let mut child_actors: Vec<*mut UObject> = Vec::new();
                with_mod_call_guard(|| {
                    let mut p = ue_ui::DynParams::new();
                    if p.write_prop::<*mut UObject>(g, f, "ComponentClass", child_cls as *mut UObject)
                        && p.call(g, eq, f).is_ok()
                    {
                        if let Some(arr) = p.read_prop::<TArray<*mut UObject>>(g, f, "ReturnValue") {
                            if !arr.data.is_null()
                                && arr.num > 0
                                && arr.num <= 16
                                && is_readable_range(
                                    arr.data as usize,
                                    (arr.num as usize) * size_of::<*mut UObject>(),
                                )
                            {
                                for &cac in arr.as_slice().iter().take(4) {
                                    if !cac.is_null()
                                        && is_readable_range(cac as usize, size_of::<UObject>())
                                        && !(*cac).is_being_destroyed()
                                    {
                                        if let Some(ca) = ue_ui::read_obj_prop(g, cac, "ChildActor") {
                                            if !(*ca).is_being_destroyed() && !child_actors.contains(&ca) {
                                                child_actors.push(ca);
                                            }
                                        }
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
                });
                for ca in child_actors {
                    if comps.len() >= 8 {
                        break;
                    }
                    for name in ["DecStaticMesh", "StaticMesh", "StaticMeshComponent", "Mesh", "RootComponent"] {
                        if comps.len() >= 8 {
                            break;
                        }
                        if let Some(c) = ue_ui::read_obj_prop(g, ca, name) {
                            if !comps.contains(&c) {
                                comps.push(c);
                            }
                        }
                    }
                }
            }
        }
    }
    comps
}

unsafe fn collect_mesh_material_names(
    g: &EngineGlobals,
    comps: &[*mut UObject],
) -> Vec<String> {
    let Some(pool) = global_name_pool(g) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(6);
    with_mod_call_guard(|| {
        for &comp in comps {
            if out.len() >= 6 {
                break;
            }
            let Some(get_mat) = ue_ui::find_fn_on_obj(g, comp, "GetMaterial") else {
                continue;
            };
            let num_mats = ue_ui::find_fn_on_obj(g, comp, "GetNumMaterials")
                .and_then(|f| {
                    let mut p = ue_ui::DynParams::new();
                    p.call(g, comp, f).ok()?;
                    p.read_prop::<i32>(g, f, "ReturnValue")
                })
                .unwrap_or(2)
                .clamp(0, 6);
            for slot in 0..num_mats {
                if out.len() >= 6 {
                    break;
                }
                let mut gp = ue_ui::DynParams::new();
                let _ = gp.write_prop(g, get_mat, "ElementIndex", slot);
                if gp.call(g, comp, get_mat).is_ok() {
                    if let Some(mat) = gp.read_prop::<*mut UObject>(g, get_mat, "ReturnValue") {
                        if !mat.is_null() && is_readable_range(mat as usize, size_of::<UObject>()) {
                            if let Some(mname) = pool.resolve_name((*mat).name_private) {
                                if !mname.is_empty() && !out.contains(&mname) {
                                    out.push(mname);
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    out
}

unsafe fn object_class_name(g: &EngineGlobals, obj: *mut UObject) -> Option<String> {
    if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
        return None;
    }
    let cls = (*obj).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    pool.resolve_name((*cls).base.base.base.name_private)
}

unsafe fn object_has_super_class(
    g: &EngineGlobals,
    obj: *mut UObject,
    matcher: fn(&str) -> bool,
) -> bool {
    if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
        return false;
    }
    let cls = (*obj).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UStruct>()) {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let mut cur: *const UStruct = &(*cls).base;
    for _ in 0..8 {
        if cur.is_null() || !is_readable_range(cur as usize, size_of::<UStruct>()) {
            break;
        }
        if let Some(name) = pool.resolve_name((*cur).base.base.name_private) {
            if matcher(&name) {
                return true;
            }
        }
        cur = (*cur).super_struct;
    }
    false
}

unsafe fn resolve_held_mesh_class_name(g: &EngineGlobals, obj: *mut UObject) -> Option<String> {
    if object_has_super_class(g, obj, is_skeletal_mesh_class_name) {
        return Some("SkeletalMesh".to_string());
    }
    if object_has_super_class(g, obj, is_static_mesh_class_name) {
        return Some("StaticMesh".to_string());
    }
    object_class_name(g, obj)
}

unsafe fn is_static_mesh_asset(g: &EngineGlobals, obj: *mut UObject) -> bool {
    object_has_super_class(g, obj, is_static_mesh_class_name)
}

unsafe fn is_skeletal_mesh_asset(g: &EngineGlobals, obj: *mut UObject) -> bool {
    object_has_super_class(g, obj, is_skeletal_mesh_class_name)
}

/// Repairs `DS_Prop_Star`'s null `Spawned Mesh(s)[0]` slot in RAM with `/Game/Meshes/Decorations/Star/Star.Star`
/// (and populates any live null `DecStaticMesh` component) so both in-hand preview rendering and
/// manual LMB throws work identically across Host and Guest.
pub(crate) unsafe fn ensure_prop_star_style_mesh_populated(
    g: &EngineGlobals,
    style_obj: Option<*mut UObject>,
    style_name: &str,
    live_mesh_comp: Option<*mut UObject>,
) -> Option<String> {
    let mesh_path = should_repair_null_style_mesh(style_name)?;
    let star_mesh = with_mod_call_guard(|| load_asset(g, mesh_path))?;
    if !is_static_mesh_asset(g, star_mesh) {
        return None;
    }
    let so = style_obj.or_else(|| with_mod_call_guard(|| load_asset(g, PATH_PROP_STAR_STYLE)));
    if let (Some(so), Some(pool)) = (so, global_name_pool(g)) {
        let cls = (*so).class_private;
        if !cls.is_null() && is_readable_range(cls as usize, size_of::<UStruct>()) {
            if let Some(fp) = find_property(&(*cls).base, pool, "Spawned Mesh(s)") {
                let ap = &*(fp as *const FArrayProperty);
                let inner_ok = !ap.inner.is_null()
                    && is_readable_range(ap.inner as usize, size_of::<FProperty>())
                    && (*ap.inner).element_size as usize == size_of::<*mut UObject>();
                if inner_ok {
                    let addr = (so as usize).saturating_add((*fp).offset_internal.max(0) as usize);
                    if is_readable_range(addr, size_of::<TArray<*mut UObject>>()) {
                        let arr = &*(addr as *const TArray<*mut UObject>);
                        if arr.len() >= 1
                            && !arr.data.is_null()
                            && is_readable_range(arr.data as usize, size_of::<*mut UObject>())
                        {
                            let cur = core::ptr::read_unaligned(arr.data);
                            if cur.is_null() {
                                core::ptr::write_unaligned(arr.data, star_mesh);
                                logger::info(
                                    "PROXY_SYNC",
                                    &format!(
                                        "[proxies] populated null DS_Prop_Star Spawned Mesh(s)[0] -> {}",
                                        mesh_path
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(comp) = live_mesh_comp {
        if !comp.is_null()
            && is_readable_range(comp as usize, size_of::<UObject>())
            && !(*comp).is_being_destroyed()
            && object_has_super_class(g, comp, is_static_mesh_component_class_name)
            && ue_ui::read_obj_prop(g, comp, "StaticMesh").is_none()
        {
            if let Some(set_sm) = ue_ui::find_fn_on_obj(g, comp, "SetStaticMesh") {
                with_mod_call_guard(|| {
                    let mut p = ue_ui::DynParams::new();
                    let _ = write_obj_any(&mut p, g, set_sm, &["NewMesh", "InMesh"], star_mesh);
                    let _ = p.call(g, comp, set_sm);
                });
            }
        }
    }
    Some(mesh_path.to_string())
}

unsafe fn is_material_interface_asset(g: &EngineGlobals, obj: *mut UObject) -> bool {
    object_has_super_class(g, obj, is_material_interface_class_name)
}

/// Resolves a live `UMaterialInterface` (unwrapping transient `UMaterialInstanceDynamic::Parent`
/// chains up to 4 hops) into a validated `/Game/...` asset path.
unsafe fn resolve_static_material_path(g: &EngineGlobals, mat: *mut UObject) -> Option<String> {
    let mut cur = mat;
    for _ in 0..4 {
        if cur.is_null() || !is_readable_range(cur as usize, size_of::<UObject>()) {
            return None;
        }
        let is_mid = object_has_super_class(g, cur, is_material_instance_dynamic_class_name);
        if !is_mid {
            if let Some(path) = get_object_path_name(g, cur).and_then(|r| normalize_held_mesh_path(&r)) {
                if is_material_interface_asset(g, cur) {
                    return Some(path);
                }
            }
        }
        let Some(parent) = ue_ui::read_obj_prop(g, cur, "Parent") else {
            return None;
        };
        if parent == cur {
            return None;
        }
        cur = parent;
    }
    None
}

unsafe fn sample_default_mesh_slot_material(
    g: &EngineGlobals,
    mesh_asset: *mut UObject,
    slot: i32,
) -> Option<String> {
    if mesh_asset.is_null() || !is_readable_range(mesh_asset as usize, size_of::<UObject>()) {
        return None;
    }
    let f = ue_ui::find_fn_on_obj(g, mesh_asset, "GetMaterial")?;
    let mat = with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        let wrote = p.write_prop(g, f, "MaterialIndex", slot)
            || p.write_prop(g, f, "ElementIndex", slot);
        if !wrote || p.call(g, mesh_asset, f).is_err() {
            return None;
        }
        p.read_prop::<*mut UObject>(g, f, "ReturnValue")
            .filter(|ptr| !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>()))
    })?;
    resolve_static_material_path(g, mat)
}

unsafe fn find_style_material_override(
    g: &EngineGlobals,
    style_obj: *mut UObject,
) -> Option<String> {
    if style_obj.is_null() || !is_readable_range(style_obj as usize, size_of::<UObject>()) {
        return None;
    }
    const MAT_PROPS: &[&str] = &[
        "(Style) Material Override",
        "Material Override",
        "MaterialOverride",
        "OverrideMaterial",
        "StyleMaterialOverride",
        "Material",
    ];
    for name in MAT_PROPS {
        if let Some(m) = ue_ui::read_obj_prop(g, style_obj, name) {
            if let Some(path) = resolve_static_material_path(g, m) {
                return Some(path);
            }
        }
    }
    // General fallback: scan UStruct ObjectProperties with "material" in name on style_obj.
    if let Some(m) = find_obj_prop_by_substrings(g, style_obj, &["material"]) {
        if let Some(path) = resolve_static_material_path(g, m) {
            return Some(path);
        }
    }
    None
}

unsafe fn sample_held_material_overrides(
    g: &EngineGlobals,
    comp: Option<*mut UObject>,
    style_obj: Option<*mut UObject>,
    mesh_path: Option<&str>,
) -> Vec<(u8, String)> {
    let mesh_asset = mesh_path.and_then(|mp| {
        let obj = static_find_object(
            g,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            mp,
            false,
        );
        (!obj.is_null() && is_readable_range(obj as usize, size_of::<UObject>())).then_some(obj)
    });

    let mut comp_slots: Vec<(u8, Option<String>, Option<String>)> =
        Vec::with_capacity(MAX_HELD_MAT_OVERRIDES);
    if let Some(c) = comp {
        if !c.is_null() && is_readable_range(c as usize, size_of::<UObject>()) {
            if let Some(get_mat) = ue_ui::find_fn_on_obj(g, c, "GetMaterial") {
                let num_mats = ue_ui::find_fn_on_obj(g, c, "GetNumMaterials")
                    .and_then(|f| {
                        with_mod_call_guard(|| {
                            let mut p = ue_ui::DynParams::new();
                            p.call(g, c, f).ok()?;
                            p.read_prop::<i32>(g, f, "ReturnValue")
                        })
                    })
                    .unwrap_or(1)
                    .clamp(0, MAX_HELD_MAT_OVERRIDES as i32);
                for slot in 0..num_mats {
                    let active = with_mod_call_guard(|| {
                        let mut gp = ue_ui::DynParams::new();
                        let _ = gp.write_prop(g, get_mat, "ElementIndex", slot);
                        gp.call(g, c, get_mat).ok()?;
                        gp.read_prop::<*mut UObject>(g, get_mat, "ReturnValue").filter(|ptr| {
                            !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>())
                        })
                    })
                    .and_then(|m| resolve_static_material_path(g, m));
                    let default_mat = mesh_asset
                        .and_then(|ma| sample_default_mesh_slot_material(g, ma, slot));
                    comp_slots.push((slot as u8, active, default_mat));
                }
            }
        }
    }

    let style_override = style_obj.and_then(|so| find_style_material_override(g, so));
    select_held_mat_overrides(&comp_slots, style_override)
}

unsafe fn extract_soft_object_mesh_path(
    g: &EngineGlobals,
    addr: usize,
    elem_size: usize,
) -> Option<String> {
    if elem_size < 24 || elem_size > 80 || !is_readable_range(addr, elem_size) {
        return None;
    }
    // 1. Check live weak pointer at +0 (TPersistentObjectPtr::WeakPtr).
    let weak = core::ptr::read_unaligned(addr as *const FWeakObjectPtr);
    if let Some(obj) = ue_ui::resolve_weak(g, weak) {
        if is_static_mesh_asset(g, obj) || is_skeletal_mesh_asset(g, obj) {
            if let Some(path) = get_object_path_name(g, obj).and_then(|r| normalize_held_mesh_path(&r)) {
                if !is_helper_or_collision_mesh_path(&path) {
                    return Some(path);
                }
            }
        }
    }
    // 2. Read FTopLevelAssetPath (PackageName + AssetName FName pair) inside FSoftObjectPtr.
    let pool = global_name_pool(g)?;
    for off in [12usize, 16usize, 8usize] {
        if off + 2 * size_of::<FName>() > elem_size {
            continue;
        }
        let pkg_fnm = core::ptr::read_unaligned((addr + off) as *const FName);
        let asset_fnm = core::ptr::read_unaligned((addr + off + size_of::<FName>()) as *const FName);
        let Some(pkg) = pool.resolve_name(pkg_fnm) else {
            continue;
        };
        if !pkg.starts_with("/Game/") {
            continue;
        }
        let cand = match pool.resolve_name(asset_fnm) {
            Some(asset) if !asset.is_empty() && !asset.eq_ignore_ascii_case("None") => {
                format!("{pkg}.{asset}")
            }
            _ => pkg,
        };
        let Some(norm) = normalize_held_mesh_path(&cand) else {
            continue;
        };
        if is_helper_or_collision_mesh_path(&norm) {
            continue;
        }
        if let Some(obj) = with_mod_call_guard(|| load_asset(g, &norm)) {
            if is_static_mesh_asset(g, obj) || is_skeletal_mesh_asset(g, obj) {
                return Some(norm);
            }
        }
    }
    None
}

/// Scans `UStruct` properties (single `ObjectProperty`, `SoftObjectProperty`, and `ArrayProperty`
/// such as `DA_DecStyle_*::Spawned Mesh(s)`) to discover a valid `UStaticMesh` / `USkeletalMesh`.
unsafe fn find_mesh_asset_in_uobject_props(
    g: &EngineGlobals,
    owner: *mut UObject,
) -> Option<String> {
    if owner.is_null() || !is_readable_range(owner as usize, size_of::<UObject>()) {
        return None;
    }
    let cls = (*owner).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UStruct>()) {
        return None;
    }
    let pool = global_name_pool(g)?;

    let check_obj = |val: *mut UObject| -> Option<String> {
        if val.is_null()
            || !is_readable_range(val as usize, size_of::<UObject>())
            || (*val).is_being_destroyed()
        {
            return None;
        }
        if is_static_mesh_asset(g, val) || is_skeletal_mesh_asset(g, val) {
            if let Some(path) = get_object_path_name(g, val).and_then(|r| normalize_held_mesh_path(&r)) {
                if !is_helper_or_collision_mesh_path(&path) {
                    return Some(path);
                }
            }
        }
        None
    };

    let check_struct_instance = |st: *const UStruct, base_addr: usize| -> Option<String> {
        if st.is_null() || !is_readable_range(st as usize, size_of::<UStruct>()) {
            return None;
        }
        let mut fld = (*st).child_properties;
        let mut steps = 0usize;
        while !fld.is_null()
            && steps < 64
            && is_readable_range(fld as usize, size_of::<FProperty>())
        {
            steps += 1;
            let p = &*(fld as *const FProperty);
            let pcls = if !p.base.class_private.is_null()
                && is_readable_range(p.base.class_private as usize, 64)
            {
                pool.resolve_name((*p.base.class_private).name).unwrap_or_default()
            } else {
                String::new()
            };
            let off = p.offset_internal.max(0) as usize;
            let addr = base_addr.saturating_add(off);
            if matches!(pcls.as_str(), "ObjectProperty" | "ObjectPropertyBase")
                && is_readable_range(addr, size_of::<*mut UObject>())
            {
                let val = core::ptr::read_unaligned(addr as *const *mut UObject);
                if let Some(path) = check_obj(val) {
                    return Some(path);
                }
            } else if pcls == "SoftObjectProperty" {
                if let Some(path) = extract_soft_object_mesh_path(g, addr, p.element_size.max(0) as usize) {
                    return Some(path);
                }
            }
            fld = (*fld).next;
        }
        None
    };

    let mut cur_struct: *const UStruct = &(*cls).base;
    for _ in 0..10 {
        if cur_struct.is_null() || !is_readable_range(cur_struct as usize, size_of::<UStruct>()) {
            break;
        }
        let mut field = (*cur_struct).child_properties;
        let mut steps = 0usize;
        while !field.is_null()
            && steps < 256
            && is_readable_range(field as usize, size_of::<FProperty>())
        {
            steps += 1;
            let prop_ptr = field as *const FProperty;
            let prop = &*prop_ptr;
            let pcls = if !prop.base.class_private.is_null()
                && is_readable_range(prop.base.class_private as usize, 64)
            {
                pool.resolve_name((*prop.base.class_private).name).unwrap_or_default()
            } else {
                String::new()
            };
            let off = prop.offset_internal.max(0) as usize;
            let addr = (owner as usize).saturating_add(off);

            if matches!(pcls.as_str(), "ObjectProperty" | "ObjectPropertyBase") {
                if is_readable_range(addr, size_of::<*mut UObject>()) {
                    let val = core::ptr::read_unaligned(addr as *const *mut UObject);
                    if let Some(path) = check_obj(val) {
                        return Some(path);
                    }
                }
            } else if pcls == "SoftObjectProperty" {
                if let Some(path) = extract_soft_object_mesh_path(g, addr, prop.element_size.max(0) as usize) {
                    return Some(path);
                }
            } else if pcls == "ArrayProperty" {
                let pname = pool.resolve_name(prop.base.name_private).unwrap_or_default();
                let lower = pname.to_ascii_lowercase();
                if lower.contains("mesh") {
                    let arr_prop = &*(prop_ptr as *const FArrayProperty);
                    if !arr_prop.inner.is_null()
                        && is_readable_range(arr_prop.inner as usize, size_of::<FProperty>())
                    {
                        let inner = &*arr_prop.inner;
                        let inner_cls = if !inner.base.class_private.is_null()
                            && is_readable_range(inner.base.class_private as usize, 64)
                        {
                            pool.resolve_name((*inner.base.class_private).name).unwrap_or_default()
                        } else {
                            String::new()
                        };
                        let elem_sz = inner.element_size.max(0) as usize;
                        if is_readable_range(addr, size_of::<TArray<u8>>()) {
                            let raw_arr = &*(addr as *const TArray<u8>);
                            let len = raw_arr.len().min(8);
                            if len > 0
                                && elem_sz > 0
                                && !raw_arr.data.is_null()
                                && is_readable_range(raw_arr.data as usize, len * elem_sz)
                            {
                                if matches!(inner_cls.as_str(), "ObjectProperty" | "ObjectPropertyBase")
                                    && elem_sz == size_of::<*mut UObject>()
                                {
                                    for idx in 0..len {
                                        let ptr_addr = (raw_arr.data as usize) + idx * elem_sz;
                                        let val = core::ptr::read_unaligned(ptr_addr as *const *mut UObject);
                                        if let Some(path) = check_obj(val) {
                                            return Some(path);
                                        }
                                    }
                                } else if inner_cls == "SoftObjectProperty" {
                                    for idx in 0..len {
                                        let elem_addr = (raw_arr.data as usize) + idx * elem_sz;
                                        if let Some(path) = extract_soft_object_mesh_path(g, elem_addr, elem_sz) {
                                            return Some(path);
                                        }
                                    }
                                } else if inner_cls == "StructProperty"
                                    && is_readable_range(arr_prop.inner as usize, size_of::<FStructProperty>())
                                {
                                    let sp = &*(arr_prop.inner as *const FStructProperty);
                                    for idx in 0..len.min(4) {
                                        let elem_addr = (raw_arr.data as usize) + idx * elem_sz;
                                        if let Some(path) =
                                            check_struct_instance(sp.struct_type as *const UStruct, elem_addr)
                                        {
                                            return Some(path);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            field = (*field).next;
        }
        cur_struct = (*cur_struct).super_struct;
    }
    None
}

unsafe fn extract_static_mesh_path_from_component(
    g: &EngineGlobals,
    comp: *mut UObject,
) -> Option<String> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let mesh_obj = ue_ui::read_obj_prop(g, comp, "StaticMesh").or_else(|| {
        let f = ue_ui::find_fn_on_obj(g, comp, "GetStaticMesh")?;
        with_mod_call_guard(|| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, comp, f).ok()?;
            p.read_prop::<*mut UObject>(g, f, "ReturnValue")
                .filter(|ptr| !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>()))
        })
    })?;
    if !is_static_mesh_asset(g, mesh_obj) {
        return None;
    }
    let raw = get_object_path_name(g, mesh_obj)?;
    normalize_held_mesh_path(&raw)
}

unsafe fn extract_skeletal_mesh_path_from_component(
    g: &EngineGlobals,
    comp: *mut UObject,
) -> Option<String> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let mesh_obj = ue_ui::read_obj_prop(g, comp, "SkeletalMesh")
        .or_else(|| ue_ui::read_obj_prop(g, comp, "SkinnedAsset"))
        .or_else(|| {
            let f = ue_ui::find_fn_on_obj(g, comp, "GetSkeletalMeshAsset")
                .or_else(|| ue_ui::find_fn_on_obj(g, comp, "GetSkinnedAsset"))?;
            with_mod_call_guard(|| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, comp, f).ok()?;
                p.read_prop::<*mut UObject>(g, f, "ReturnValue")
                    .filter(|ptr| !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>()))
            })
        })?;
    if !is_skeletal_mesh_asset(g, mesh_obj) {
        return None;
    }
    let raw = get_object_path_name(g, mesh_obj)?;
    normalize_held_mesh_path(&raw)
}

unsafe fn resolve_held_static_mesh_path_and_comp(
    g: &EngineGlobals,
    eq: *mut UObject,
    style_obj: Option<*mut UObject>,
    comps: &[*mut UObject],
) -> Option<(String, Option<*mut UObject>)> {
    let mut hidden_fallback: Option<(String, Option<*mut UObject>)> = None;
    for &comp in comps {
        if is_static_mesh_asset(g, comp) || is_skeletal_mesh_asset(g, comp) {
            if let Some(path) = get_object_path_name(g, comp).and_then(|r| normalize_held_mesh_path(&r)) {
                if !is_helper_or_collision_mesh_path(&path) {
                    return Some((path, None));
                }
            }
        } else if let Some(path) = extract_static_mesh_path_from_component(g, comp)
            .or_else(|| extract_skeletal_mesh_path_from_component(g, comp))
        {
            if is_helper_or_collision_mesh_path(&path) {
                continue;
            }
            if is_component_visible_ue(g, comp) {
                return Some((path, Some(comp)));
            }
            if hidden_fallback.is_none() {
                hidden_fallback = Some((path, Some(comp)));
            }
        }
    }
    if let Some(fb) = hidden_fallback {
        return Some(fb);
    }
    const MESH_PROPS: &[&str] = &[
        "OrnamentMesh",
        "PropMesh",
        "DecorationMesh",
        "DecStaticMesh",
        "StaticMesh",
        "Mesh",
        "ItemMesh",
        "PreviewMesh",
    ];
    for owner in [Some(eq), style_obj].into_iter().flatten() {
        for name in MESH_PROPS {
            if let Some(cand) = ue_ui::read_obj_prop(g, owner, name) {
                if is_static_mesh_asset(g, cand) || is_skeletal_mesh_asset(g, cand) {
                    if let Some(path) =
                        get_object_path_name(g, cand).and_then(|r| normalize_held_mesh_path(&r))
                    {
                        if !is_helper_or_collision_mesh_path(&path) {
                            return Some((path, None));
                        }
                    }
                } else if let Some(path) = extract_static_mesh_path_from_component(g, cand)
                    .or_else(|| extract_skeletal_mesh_path_from_component(g, cand))
                {
                    if !is_helper_or_collision_mesh_path(&path) {
                        return Some((path, Some(cand)));
                    }
                }
            }
        }
    }
    // Also query `BP_Decoration_C::GetDecorationStaticMesh` (out param `StaticMesh`) if available.
    if let Some(f) = ue_ui::find_fn_on_obj(g, eq, "GetDecorationStaticMesh") {
        let maybe_sm = with_mod_call_guard(|| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, eq, f).ok()?;
            p.read_prop::<*mut UObject>(g, f, "StaticMesh")
                .or_else(|| p.read_prop::<*mut UObject>(g, f, "ReturnValue"))
                .filter(|ptr| !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>()))
        });
        if let Some(cand) = maybe_sm {
            if is_static_mesh_asset(g, cand) || is_skeletal_mesh_asset(g, cand) {
                if let Some(path) =
                    get_object_path_name(g, cand).and_then(|r| normalize_held_mesh_path(&r))
                {
                    if !is_helper_or_collision_mesh_path(&path) {
                        return Some((path, None));
                    }
                }
            } else if let Some(path) = extract_static_mesh_path_from_component(g, cand)
                .or_else(|| extract_skeletal_mesh_path_from_component(g, cand))
            {
                if !is_helper_or_collision_mesh_path(&path) {
                    return Some((path, Some(cand)));
                }
            }
        }
    }
    for owner in [style_obj, Some(eq)].into_iter().flatten() {
        if let Some(path) = find_mesh_asset_in_uobject_props(g, owner) {
            return Some((path, None));
        }
    }
    None
}

unsafe fn read_colors_from_uobject_props(
    g: &EngineGlobals,
    owner: *mut UObject,
    out: &mut Vec<[f32; 3]>,
) {
    if owner.is_null() || !is_readable_range(owner as usize, size_of::<UObject>()) {
        return;
    }
    let cls = (*owner).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UStruct>()) {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };

    const COLOR_PROP_CANDIDATES: &[&str] = &[
        "LightColors",
        "BulbColors",
        "Colors",
        "ColorPalette",
        "LightColor",
        "BulbColor",
        "BaseColor",
        "EmissiveColor",
        "GlowColor",
        "TintColor",
    ];

    let read_color_prop = |prop_ptr: *const FProperty, out: &mut Vec<[f32; 3]>| {
        if prop_ptr.is_null() || !is_readable_range(prop_ptr as usize, size_of::<FProperty>()) {
            return;
        }
        let prop = &*prop_ptr;
        let prop_class = if !prop.base.class_private.is_null()
            && is_readable_range(prop.base.class_private as usize, 64)
        {
            pool.resolve_name((*prop.base.class_private).name)
                .unwrap_or_default()
        } else {
            return;
        };
        let off = prop.offset_internal.max(0) as usize;

        if prop_class == "ArrayProperty" {
            let arr_prop = &*(prop_ptr as *const FArrayProperty);
            if arr_prop.inner.is_null()
                || !is_readable_range(arr_prop.inner as usize, size_of::<FStructProperty>())
            {
                return;
            }
            let inner = &*arr_prop.inner;
            let inner_cls = if !inner.base.class_private.is_null()
                && is_readable_range(inner.base.class_private as usize, 64)
            {
                pool.resolve_name((*inner.base.class_private).name)
                    .unwrap_or_default()
            } else {
                return;
            };
            if inner_cls != "StructProperty" {
                return;
            }
            let sp = &*(arr_prop.inner as *const FStructProperty);
            let sname = if !sp.struct_type.is_null()
                && is_readable_range(sp.struct_type as usize, size_of::<UObject>())
            {
                pool.resolve_name((*(sp.struct_type as *const UObject)).name_private)
                    .unwrap_or_default()
            } else {
                return;
            };
            let arr_addr = (owner as usize).saturating_add(off);
            if sname == "LinearColor" && inner.element_size == size_of::<FLinearColor>() as i32 {
                if !is_readable_range(arr_addr, size_of::<TArray<FLinearColor>>()) {
                    return;
                }
                let arr = &*(arr_addr as *const TArray<FLinearColor>);
                let len = arr.len().min(6);
                if len > 0
                    && !arr.data.is_null()
                    && is_readable_range(arr.data as usize, len * size_of::<FLinearColor>())
                {
                    for idx in 0..len {
                        let c = core::ptr::read_unaligned(arr.data.add(idx));
                        out.push([c.r, c.g, c.b]);
                    }
                }
            } else if sname == "Color" && inner.element_size == 4 {
                if !is_readable_range(arr_addr, size_of::<TArray<[u8; 4]>>()) {
                    return;
                }
                let arr = &*(arr_addr as *const TArray<[u8; 4]>);
                let len = arr.len().min(6);
                if len > 0
                    && !arr.data.is_null()
                    && is_readable_range(arr.data as usize, len * 4)
                {
                    for idx in 0..len {
                        let bgra = core::ptr::read_unaligned(arr.data.add(idx));
                        out.push([
                            bgra[2] as f32 / 255.0,
                            bgra[1] as f32 / 255.0,
                            bgra[0] as f32 / 255.0,
                        ]);
                    }
                }
            }
        } else if prop_class == "StructProperty"
            && is_readable_range(prop_ptr as usize, size_of::<FStructProperty>())
        {
            let sp = &*(prop_ptr as *const FStructProperty);
            let sname = if !sp.struct_type.is_null()
                && is_readable_range(sp.struct_type as usize, size_of::<UObject>())
            {
                pool.resolve_name((*(sp.struct_type as *const UObject)).name_private)
                    .unwrap_or_default()
            } else {
                return;
            };
            let val_addr = (owner as usize).saturating_add(off);
            if sname == "LinearColor"
                && prop.element_size == size_of::<FLinearColor>() as i32
                && is_readable_range(val_addr, size_of::<FLinearColor>())
            {
                let c = core::ptr::read_unaligned(val_addr as *const FLinearColor);
                out.push([c.r, c.g, c.b]);
            } else if sname == "Color"
                && prop.element_size == 4
                && is_readable_range(val_addr, 4)
            {
                let bgra = core::ptr::read_unaligned(val_addr as *const [u8; 4]);
                out.push([
                    bgra[2] as f32 / 255.0,
                    bgra[1] as f32 / 255.0,
                    bgra[0] as f32 / 255.0,
                ]);
            }
        }
    };

    for &name in COLOR_PROP_CANDIDATES {
        if out.len() >= 6 {
            return;
        }
        if let Some(prop_ptr) = find_property(&(*cls).base, pool, name) {
            read_color_prop(prop_ptr, out);
        }
    }
    if !out.is_empty() {
        return;
    }

    // Fallback: scan UStruct hierarchy for Blueprint GUID-suffixed color properties (e.g. `LightColors_12_...`).
    let mut cur_struct: *const UStruct = &(*cls).base;
    for _ in 0..8 {
        if cur_struct.is_null()
            || out.len() >= 6
            || !is_readable_range(cur_struct as usize, size_of::<UStruct>())
        {
            break;
        }
        let mut field = (*cur_struct).child_properties;
        let mut steps = 0usize;
        while !field.is_null()
            && steps < 256
            && out.len() < 6
            && is_readable_range(field as usize, size_of::<FProperty>())
        {
            steps += 1;
            let prop_ptr = field as *const FProperty;
            if let Some(pname) = pool.resolve_name((*prop_ptr).base.name_private) {
                let lower = pname.to_ascii_lowercase();
                if lower.contains("color") {
                    read_color_prop(prop_ptr, out);
                }
            }
            field = (*field).next;
        }
        cur_struct = (*cur_struct).super_struct;
    }
}

unsafe fn read_live_held_colors(
    g: &EngineGlobals,
    eq: *mut UObject,
    style_obj: Option<*mut UObject>,
    comps: &[*mut UObject],
) -> Vec<[f32; 3]> {
    let mut colors = Vec::with_capacity(6);
    // 1. Prefer the live MID `Color01..Color06` vector params on the equipped skeletal mesh:
    //    `BP_Item_Cable_StringLight_C::SetLightMeshColors` writes exact HDR linear radiance
    //    (`style.Colors * style.LightIntensity`, e.g. `15.0..=30.0`) directly onto slot 1.
    with_mod_call_guard(|| {
        for &comp in comps {
            if !colors.is_empty() {
                break;
            }
            let Some(get_mat) = ue_ui::find_fn_on_obj(g, comp, "GetMaterial") else {
                continue;
            };
            for elem_idx in [1i32, 0i32] {
                let mut gp = ue_ui::DynParams::new();
                let _ = gp.write_prop(g, get_mat, "ElementIndex", elem_idx);
                if gp.call(g, comp, get_mat).is_err() {
                    continue;
                }
                let Some(mat) = gp
                    .read_prop::<*mut UObject>(g, get_mat, "ReturnValue")
                    .filter(|p| !p.is_null() && is_readable_range(*p as usize, size_of::<UObject>()))
                else {
                    continue;
                };
                let Some(get_vec) = ue_ui::find_fn_on_obj(g, mat, "K2_GetVectorParameterValue") else {
                    continue;
                };
                for pname in ["Color01", "Color02", "Color03", "Color04", "Color05", "Color06"] {
                    if let Ok(fnm) = fname_from_str(g, pname, EFindName::Find) {
                        if fnm.comparison_index != 0 {
                            let mut vp = ue_ui::DynParams::new();
                            let _ = vp.write_prop::<FName>(g, get_vec, "ParameterName", fnm);
                            if vp.call(g, mat, get_vec).is_ok() {
                                if let Some(c) = vp.read_prop::<FLinearColor>(g, get_vec, "ReturnValue") {
                                    if c.r.is_finite()
                                        && c.g.is_finite()
                                        && c.b.is_finite()
                                        && (c.r + c.g + c.b) > 0.001
                                    {
                                        colors.push([c.r, c.g, c.b]);
                                    }
                                }
                            }
                        }
                    }
                }
                if !colors.is_empty() {
                    break;
                }
            }
        }
    });
    // 2. Fallback to `style_obj` `Colors` multiplied by `style_obj.LightIntensity` (matching vanilla).
    if colors.is_empty() {
        if let Some(so) = style_obj {
            read_colors_from_uobject_props(g, so, &mut colors);
            if !colors.is_empty() {
                let mut light_int = HELD_STRINGLIGHT_DEFAULT_HDR_BOOST;
                if let Some(pool) = global_name_pool(g) {
                    let scls = (*so).class_private;
                    if !scls.is_null() {
                        if let Some(fp) = find_property(&(*scls).base, pool, "LightIntensity") {
                            let addr = (so as usize).saturating_add((*fp).offset_internal.max(0) as usize);
                            let raw = match (*fp).element_size {
                                8 if is_readable_range(addr, 8) => {
                                    core::ptr::read_unaligned(addr as *const f64) as f32
                                }
                                4 if is_readable_range(addr, 4) => {
                                    core::ptr::read_unaligned(addr as *const f32)
                                }
                                _ => 0.0,
                            };
                            if raw.is_finite() && raw > 0.5 {
                                light_int = raw.clamp(1.0, HELD_BULB_HDR_MAX_CHANNEL);
                            }
                        }
                    }
                }
                let max_c = colors
                    .iter()
                    .flat_map(|c| c.iter())
                    .copied()
                    .fold(0.0f32, f32::max);
                if max_c <= 1.05 {
                    for c in &mut colors {
                        c[0] = (c[0] * light_int).clamp(0.0, HELD_BULB_HDR_MAX_CHANNEL);
                        c[1] = (c[1] * light_int).clamp(0.0, HELD_BULB_HDR_MAX_CHANNEL);
                        c[2] = (c[2] * light_int).clamp(0.0, HELD_BULB_HDR_MAX_CHANNEL);
                    }
                }
            }
        }
    }
    if colors.is_empty() {
        read_colors_from_uobject_props(g, eq, &mut colors);
    }
    colors
}

unsafe fn log_dialogue_trace(
    g: &EngineGlobals,
    obj: *mut UObject,
    func_name: &str,
    parms: *mut c_void,
    suppressed: bool,
) {
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let obj_name = if !obj.is_null() && is_readable_range(obj as usize, size_of::<UObject>()) {
        pool.resolve_name((*obj).name_private).unwrap_or_default()
    } else {
        String::new()
    };
    let cls_name = if !obj.is_null()
        && is_readable_range(obj as usize, size_of::<UObject>())
        && !(*obj).class_private.is_null()
        && is_readable_range((*obj).class_private as usize, size_of::<UObject>())
    {
        pool.resolve_name((*(*obj).class_private).base.base.base.name_private)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let outer_desc = if !obj.is_null()
        && is_readable_range(obj as usize, size_of::<UObject>())
        && !(*obj).outer_private.is_null()
        && is_readable_range((*obj).outer_private as usize, size_of::<UObject>())
    {
        let outer = (*obj).outer_private;
        let on = pool.resolve_name((*outer).name_private).unwrap_or_default();
        let oc = if !(*outer).class_private.is_null()
            && is_readable_range((*outer).class_private as usize, size_of::<UObject>())
        {
            pool.resolve_name((*(*outer).class_private).base.base.base.name_private)
                .unwrap_or_default()
        } else {
            String::new()
        };
        format!("{oc}:{on}")
    } else {
        "none".to_string()
    };
    let dialogue_id = if func_name == "PlayDialogueFromID"
        && !parms.is_null()
        && is_readable_range(parms as usize, size_of::<FName>())
    {
        let fnm = core::ptr::read_unaligned(parms as *const FName);
        pool.resolve_name(fnm).unwrap_or_else(|| "none".to_string())
    } else {
        "n/a".to_string()
    };
    logger::info(
        "PROXY_SYNC",
        &format!(
            "[proxies] {func_name} suppressed={suppressed} cls={cls_name} obj={obj_name} outer={outer_desc} id={dialogue_id}"
        ),
    );
}

unsafe fn poll_local_active_montage(
    g: &EngineGlobals,
    pawn: *mut UObject,
) -> Option<(AnimMontageId, f32)> {
    let mesh = ue_ui::read_obj_prop(g, pawn, "Mesh")
        .or_else(|| ue_ui::read_obj_prop(g, pawn, "CharacterMesh0"))?;
    let get_ai = ue_ui::find_fn_on_obj(g, mesh, "GetAnimInstance")?;
    let anim_inst = with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        p.call(g, mesh, get_ai).ok()?;
        p.read_prop::<*mut UObject>(g, get_ai, "ReturnValue")
    })?;
    if anim_inst.is_null() || !is_readable_range(anim_inst as usize, size_of::<UObject>()) {
        return None;
    }
    let get_active = ue_ui::find_fn_on_obj(g, anim_inst, "GetCurrentActiveMontage")?;
    let montage_ptr = with_mod_call_guard(|| {
        let mut p = ue_ui::DynParams::new();
        p.call(g, anim_inst, get_active).ok()?;
        p.read_prop::<*mut UObject>(g, get_active, "ReturnValue")
    })?;
    if montage_ptr.is_null() || !is_readable_range(montage_ptr as usize, size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let mname = pool.resolve_name((*montage_ptr).name_private)?;
    let id = montage_from_asset_name(&mname)?;
    let mut pos = 0.0f32;
    if let Some(get_pos) = ue_ui::find_fn_on_obj(g, anim_inst, "Montage_GetPosition") {
        let _ = with_mod_call_guard(|| {
            let mut p = ue_ui::DynParams::new();
            let _ = write_obj_any(&mut p, g, get_pos, &["Montage", "AnimMontage"], montage_ptr);
            if p.call(g, anim_inst, get_pos).is_ok() {
                if let Some(v) = p.read_prop::<f32>(g, get_pos, "ReturnValue") {
                    if v.is_finite() {
                        pos = v;
                    }
                }
            }
        });
    }
    Some((id, pos))
}

unsafe fn get_actor_location(g: &EngineGlobals, actor: *mut UObject) -> Option<FVector> {
    let func = ue_ui::find_fn_on_obj(g, actor, "K2_GetActorLocation")?;
    let mut p = ue_ui::DynParams::new();
    p.call(g, actor, func).ok()?;
    p.read_prop::<FVector>(g, func, "ReturnValue")
}

unsafe fn get_actor_rotation(g: &EngineGlobals, actor: *mut UObject) -> Option<FRotator> {
    let func = ue_ui::find_fn_on_obj(g, actor, "K2_GetActorRotation")?;
    let mut p = ue_ui::DynParams::new();
    p.call(g, actor, func).ok()?;
    p.read_prop::<FRotator>(g, func, "ReturnValue")
}

unsafe fn set_actor_location_and_yaw(
    g: &EngineGlobals,
    actor: *mut UObject,
    pos: [f32; 3],
    yaw_deg: f32,
) {
    set_actor_location_and_yaw_mode(g, actor, pos, yaw_deg, true);
}

unsafe fn set_actor_location_and_yaw_mode(
    g: &EngineGlobals,
    actor: *mut UObject,
    pos: [f32; 3],
    yaw_deg: f32,
    b_teleport: bool,
) {
    let loc = FVector {
        x: pos[0] as f64,
        y: pos[1] as f64,
        z: pos[2] as f64,
    };
    let rot = FRotator {
        pitch: 0.0,
        yaw: yaw_deg as f64,
        roll: 0.0,
    };
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_SetActorLocationAndRotation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(g, f, "NewLocation", loc);
        let _ = p.write_prop(g, f, "NewRotation", rot);
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", b_teleport);
        if p.call(g, actor, f).is_ok() {
            return;
        }
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_TeleportTo") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(g, f, "DestLocation", loc);
        let _ = p.write_prop(g, f, "DestRotation", rot);
        let _ = p.call(g, actor, f);
    }
}

unsafe fn set_actor_relative_location_rot_scale(
    g: &EngineGlobals,
    actor: *mut UObject,
    rel_pos: [f32; 3],
    rel_rot: [f32; 3],
    rel_scale: [f32; 3],
) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_SetActorRelativeLocation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewRelativeLocation",
            FVector {
                x: rel_pos[0] as f64,
                y: rel_pos[1] as f64,
                z: rel_pos[2] as f64,
            },
        );
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", true);
        let _ = p.call(g, actor, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_SetActorRelativeRotation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewRelativeRotation",
            FRotator {
                pitch: rel_rot[0] as f64,
                yaw: rel_rot[1] as f64,
                roll: rel_rot[2] as f64,
            },
        );
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", true);
        let _ = p.call(g, actor, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorRelativeScale3D") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewRelativeScale",
            FVector {
                x: rel_scale[0] as f64,
                y: rel_scale[1] as f64,
                z: rel_scale[2] as f64,
            },
        );
        let _ = p.call(g, actor, f);
    }
}

unsafe fn read_char_move_velocity(g: &EngineGlobals, actor: *mut UObject) -> Option<[f32; 3]> {
    let comp = ue_ui::read_obj_prop(g, actor, "CharMoveComp")
        .or_else(|| ue_ui::read_obj_prop(g, actor, "CharacterMovement"))?;
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*comp).class_private).base, pool, "Velocity")?;
    let v = core::ptr::read_unaligned((comp as *const u8).add(info.offset) as *const FVector);
    Some([v.x as f32, v.y as f32, v.z as f32])
}

unsafe fn write_char_move_velocity(g: &EngineGlobals, actor: *mut UObject, vel: [f32; 3]) {
    let Some(comp) = ue_ui::read_obj_prop(g, actor, "CharMoveComp")
        .or_else(|| ue_ui::read_obj_prop(g, actor, "CharacterMovement"))
    else {
        return;
    };
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    if let Some(info) = resolve_property_offset(&(*(*comp).class_private).base, pool, "Velocity") {
        let v = FVector {
            x: vel[0] as f64,
            y: vel[1] as f64,
            z: vel[2] as f64,
        };
        core::ptr::write_unaligned((comp as *mut u8).add(info.offset) as *mut FVector, v);
    }
}

unsafe fn read_char_move_is_falling(g: &EngineGlobals, actor: *mut UObject) -> bool {
    let Some(comp) = ue_ui::read_obj_prop(g, actor, "CharMoveComp")
        .or_else(|| ue_ui::read_obj_prop(g, actor, "CharacterMovement"))
    else {
        return false;
    };
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "IsFalling") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, comp, f).is_ok() {
            if let Some(v) = p.read_prop::<u8>(g, f, "ReturnValue") {
                return v != 0;
            }
        }
    }
    false
}

unsafe fn launch_character_z(g: &EngineGlobals, pawn: *mut UObject, launch_vz: f64) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, pawn, "LaunchCharacter") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "LaunchVelocity",
            FVector {
                x: 0.0,
                y: 0.0,
                z: launch_vz,
            },
        );
        let _ = p.write_bool(g, f, "bXYOverride", false);
        let _ = p.write_bool(g, f, "bZOverride", true);
        let _ = p.call(g, pawn, f);
    }
}

/// Computes scaled `BP_HolidayCharacter_C` movement fields and `MaxThrowDistance` for sandbox mode:
/// `(DefaultWalkSpeed, DefaultRunSpeed, DefaultAirControlWalkSpeed, MaxWalkSpeed, MaxThrowDistance)`.
#[inline]
pub fn compute_sandbox_pawn_speeds(
    move_speed_pct: u16,
    is_running: bool,
    unlimited_lights: bool,
) -> (f64, f64, f32, f32, f64) {
    let clamped = clamp_move_speed_pct(move_speed_pct);
    let mul = clamped as f64 / 100.0;
    let walk = BASE_DEFAULT_WALK_SPEED_CM_S * mul;
    let run = BASE_DEFAULT_RUN_SPEED_CM_S * mul;
    let air = (BASE_DEFAULT_AIR_CONTROL_WALK_SPEED_CM_S as f64 * mul) as f32;
    let active_max_walk = (if is_running { run } else { walk }) as f32;
    let max_throw = if unlimited_lights {
        UNLIMITED_MAX_THROW_DISTANCE_CM
    } else {
        BASE_MAX_THROW_DISTANCE_CM
    };
    (walk, run, air, active_max_walk, max_throw)
}

unsafe fn write_reflected_float_or_double(
    g: &EngineGlobals,
    obj: *mut UObject,
    prop_name: &str,
    value: f64,
) -> bool {
    if obj.is_null() || (*obj).class_private.is_null() || !value.is_finite() {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name) else {
        return false;
    };
    let addr = (obj as usize).saturating_add(info.offset);
    if info.element_size == 8 && is_readable_range(addr, 8) {
        core::ptr::write_unaligned(addr as *mut f64, value);
        return true;
    }
    if info.element_size == 4 && is_readable_range(addr, 4) {
        core::ptr::write_unaligned(addr as *mut f32, value as f32);
        return true;
    }
    false
}

/// Applies sandbox movement speed (`DefaultWalkSpeed`, `DefaultRunSpeed`,
/// `DefaultAirControlWalkSpeed`, `CharacterMovement->MaxWalkSpeed`) and `MaxThrowDistance`
/// to the live local `BP_HolidayCharacter_C` pawn via dynamic UE5 reflection.
/// Passing `(100, false)` cleanly restores exact vanilla baselines `(200, 500, 400, 3500)`.
pub fn apply_local_sandbox_pawn_mods(
    g: &EngineGlobals,
    move_speed_pct: u16,
    unlimited_lights: bool,
) -> bool {
    unsafe {
        let Some(pawn) = resolve_local_pawn(g) else {
            return false;
        };
        let is_running = read_bool_prop_any(g, pawn, &["IsRunning"]).unwrap_or(false);
        let (walk, run, air, max_walk, max_throw) =
            compute_sandbox_pawn_speeds(move_speed_pct, is_running, unlimited_lights);

        let mut wrote = false;
        wrote |= write_reflected_float_or_double(g, pawn, "DefaultWalkSpeed", walk);
        wrote |= write_reflected_float_or_double(g, pawn, "DefaultRunSpeed", run);
        wrote |= write_reflected_float_or_double(g, pawn, "DefaultAirControlWalkSpeed", air as f64);
        wrote |= write_reflected_float_or_double(g, pawn, "MaxThrowDistance", max_throw);

        if let Some(comp) = ue_ui::read_obj_prop(g, pawn, "CharMoveComp")
            .or_else(|| ue_ui::read_obj_prop(g, pawn, "CharacterMovement"))
        {
            wrote |= write_reflected_float_or_double(g, comp, "MaxWalkSpeed", max_walk as f64);
        }
        wrote
    }
}

/// Reads the live local player pawn's world location and yaw angle (degrees).
pub fn local_pawn_pos_and_yaw(g: &EngineGlobals) -> Option<([f32; 3], f32)> {
    unsafe {
        let pawn = resolve_local_pawn(g)?;
        let loc = get_actor_location(g, pawn)?;
        let pos = [loc.x as f32, loc.y as f32, loc.z as f32];
        if !is_valid_world_pos(pos) {
            return None;
        }
        let yaw = get_actor_rotation(g, pawn)
            .map(|r| normalize_angle_deg(r.yaw as f32))
            .unwrap_or(0.0);
        Some((pos, yaw))
    }
}

/// Computes a safe `+120cm` lateral offset position around `(pos, yaw)` so summoned peers
/// never stack inside the sender or each other.
pub fn compute_summon_offset_pos(pos: [f32; 3], yaw: f32, peer_id: PeerId) -> Option<[f32; 3]> {
    if !is_valid_world_pos(pos) || !yaw.is_finite() {
        return None;
    }
    let slot = peer_id.saturating_sub(1) as f32;
    let angle = yaw.to_radians()
        + core::f32::consts::FRAC_PI_2
        + slot * (core::f32::consts::TAU / 7.0);
    let offset = [
        pos[0] + angle.cos() * SUMMON_LATERAL_OFFSET_CM,
        pos[1] + angle.sin() * SUMMON_LATERAL_OFFSET_CM,
        pos[2],
    ];
    is_valid_world_pos(offset).then_some(offset)
}

/// Teleports the live local player pawn to `(pos, yaw)` with a safe `+120cm` lateral offset
/// via `K2_SetActorLocationAndRotation` / `K2_TeleportTo` (reusing the verified `WarpToPeer` path).
pub fn teleport_local_pawn_to(g: &EngineGlobals, pos: [f32; 3], yaw: f32) -> bool {
    teleport_local_pawn_with_peer_offset(g, pos, yaw, 1)
}

/// Teleports the live local player pawn to a peer-indexed `+120cm` ring offset around `(pos, yaw)`.
pub fn teleport_local_pawn_with_peer_offset(
    g: &EngineGlobals,
    pos: [f32; 3],
    yaw: f32,
    peer_id: PeerId,
) -> bool {
    let Some(dest) = compute_summon_offset_pos(pos, yaw, peer_id) else {
        return false;
    };
    let clean_yaw = normalize_angle_deg(yaw);
    unsafe {
        let Some(pawn) = resolve_local_pawn(g) else {
            return false;
        };
        with_mod_call_guard(|| {
            set_actor_location_and_yaw(g, pawn, dest, clean_yaw);
            write_char_move_velocity(g, pawn, [0.0, 0.0, 0.0]);
        });
        true
    }
}

unsafe fn set_movement_mode(g: &EngineGlobals, move_comp: *mut UObject, mode: u8) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, move_comp, "SetMovementMode") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop::<u8>(g, f, "NewMovementMode", mode);
        let _ = p.write_prop::<u8>(g, f, "NewCustomMode", 0u8);
        let _ = p.call(g, move_comp, f);
    }
}

unsafe fn set_actor_enable_collision(g: &EngineGlobals, actor: *mut UObject, enabled: bool) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorEnableCollision") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bNewActorEnableCollision", enabled);
        let _ = p.call(g, actor, f);
    }
}

unsafe fn set_actor_hidden_in_game(g: &EngineGlobals, actor: *mut UObject, hidden: bool) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorHiddenInGame") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bNewHidden", hidden);
        let _ = p.call(g, actor, f);
    }
}

unsafe fn set_actor_tick_enabled(g: &EngineGlobals, actor: *mut UObject, enabled: bool) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorTickEnabled") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bEnabled", enabled);
        let _ = p.call(g, actor, f);
    }
}

unsafe fn set_component_tick_enabled(g: &EngineGlobals, comp: *mut UObject, enabled: bool) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetComponentTickEnabled") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bEnabled", enabled);
        let _ = p.call(g, comp, f);
    }
}

unsafe fn deactivate_component(g: &EngineGlobals, comp: *mut UObject) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "Deactivate") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.call(g, comp, f);
    }
}

unsafe fn disable_component_collision_and_overlap(g: &EngineGlobals, comp: *mut UObject) {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return;
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetCollisionEnabled") {
        let mut p = ue_ui::DynParams::new();
        let _ = write_u8_any(&mut p, g, f, &["NewType", "NewCollisionEnabled"], 0u8);
        let _ = p.call(g, comp, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "SetGenerateOverlapEvents") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bInGenerateOverlapEvents", false);
        let _ = p.call(g, comp, f);
    }
    let _ = ue_ui::write_bool_prop(g, comp, "InteractionEnabled", false);
}

unsafe fn destroy_actor(g: &EngineGlobals, actor: *mut UObject) {
    with_mod_call_guard(|| {
        if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_DestroyActor") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.call(g, actor, f);
        }
    });
}

unsafe fn write_u8_prop(g: &EngineGlobals, obj: *mut UObject, prop_name: &str, val: u8) {
    if obj.is_null() || (*obj).class_private.is_null() {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    if let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name) {
        core::ptr::write_unaligned((obj as *mut u8).add(info.offset), val);
    }
}

unsafe fn write_f32_prop_any(g: &EngineGlobals, obj: *mut UObject, names: &[&str], val: f32) {
    if obj.is_null() || (*obj).class_private.is_null() {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    for name in names {
        if let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, name) {
            if info.element_size == 8 {
                core::ptr::write_unaligned((obj as *mut u8).add(info.offset) as *mut f64, val as f64);
            } else {
                core::ptr::write_unaligned((obj as *mut u8).add(info.offset) as *mut f32, val);
            }
            return;
        }
    }
}

unsafe fn read_bool_prop_any(g: &EngineGlobals, obj: *mut UObject, names: &[&str]) -> Option<bool> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    for name in names {
        if let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, name) {
            if let Some(b) = lutt_ue5::read_bool_property(obj as *const u8, &info) {
                return Some(b);
            }
        }
    }
    None
}

unsafe fn write_u8_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: u8,
) -> bool {
    for name in names {
        if p.write_prop::<u8>(g, func, name, val) {
            return true;
        }
    }
    false
}

unsafe fn write_f32_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: f32,
) -> bool {
    for name in names {
        if p.write_prop::<f32>(g, func, name, val) {
            return true;
        }
    }
    false
}

unsafe fn write_obj_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: *mut UObject,
) -> bool {
    for name in names {
        if p.write_prop::<*mut UObject>(g, func, name, val) {
            return true;
        }
    }
    false
}

unsafe fn write_transform_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: FTransform,
) -> bool {
    for name in names {
        if p.write_prop::<FTransform>(g, func, name, val) {
            return true;
        }
    }
    false
}

unsafe fn read_obj_any(
    p: &ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
) -> Option<*mut UObject> {
    for name in names {
        if let Some(v) = p.read_prop::<*mut UObject>(g, func, name) {
            return Some(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_10_montages_roundtrip_and_paths_valid() {
        assert_eq!(ALL_PLAYER_MONTAGES.len(), 10);
        for &(id, path) in ALL_PLAYER_MONTAGES {
            assert!(path.starts_with("/Game/Blueprints/Player/Animation/"));
            assert_eq!(montage_asset_path(id), path);
            assert_eq!(montage_from_asset_name(path), Some(id));
            let leaf = path.rsplit('.').next().unwrap();
            assert_eq!(montage_from_asset_name(leaf), Some(id));
        }
        assert!(is_throw_montage(AnimMontageId::Throw01));
        assert!(is_throw_montage(AnimMontageId::ThrowVar2));
        assert!(is_throw_montage(AnimMontageId::ThrowVar3));
        assert!(!is_throw_montage(AnimMontageId::Jump));
    }

    #[test]
    fn quantization_angle_wrap_and_idle_clamp() {
        for deg in [-179.5f32, -90.0, 0.0, 45.25, 179.0] {
            let q = yaw_deg_to_i16(deg);
            let back = yaw_i16_to_deg(q);
            assert!((back - deg).abs() < 0.02, "deg={deg} back={back}");
        }
        // Shortest arc across +-180 seam: 170 -> -170 halfway is -180 (or 180)
        let mid = lerp_angle_deg(170.0, -170.0, 0.5);
        assert!(mid.abs() >= 179.9, "expected wrap across 180, got {mid}");

        // Idle horizontal velocity < 15 cm/s clamps to 0 while preserving vz
        assert_eq!(clamp_idle_horizontal_vel([10.0, 10.0, -120.0]), [0.0, 0.0, -120.0]);
        assert_eq!(clamp_idle_horizontal_vel([20.0, 0.0, 50.0]), [20.0, 0.0, 50.0]);
    }

    #[test]
    fn interp_buffer_smooths_within_70_to_100ms_and_snaps_over_1500cm() {
        let mut buf = PoseInterpBuffer::default();
        let make_pose = |pos: [f32; 3], yaw: f32| PlayerPose {
            peer_id: 2,
            location_id_hash: hash_location_id("Suburb01"),
            pos,
            yaw_i16: yaw_deg_to_i16(yaw),
            vel: [100, 0, 0],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        };
        buf.push(1.00, &make_pose([0.0, 0.0, 100.0], 0.0));
        buf.push(1.04, &make_pose([100.0, 0.0, 100.0], 90.0));
        buf.push(1.08, &make_pose([200.0, 0.0, 100.0], 180.0));

        assert!(buf.interp_delay_secs >= INTERP_DELAY_MIN_SECS - 1e-6);
        assert!(buf.interp_delay_secs <= INTERP_DELAY_MAX_SECS + 1e-6);

        // At now = 1.04 + delay, render_t == 1.04 -> pos ~ [100, 0, 100]
        let (pos, yaw, _, _, _, snapped0) = buf.evaluate(1.04 + buf.interp_delay_secs).unwrap();
        assert!(!snapped0);
        assert!((pos[0] - 100.0).abs() < 1.0, "pos={pos:?}");
        assert!((yaw - 90.0).abs() < 1.0, "yaw={yaw}");

        // Teleport > 1500 cm triggers immediate snap
        buf.push(1.12, &make_pose([3000.0, 0.0, 100.0], 0.0));
        let (snap_pos, _, _, _, _, snapped1) = buf.evaluate(1.10 + buf.interp_delay_secs).unwrap();
        assert!(snapped1);
        assert_eq!(snap_pos[0], 3000.0);
        assert_eq!(buf.snap_count, 1);
    }

    #[test]
    fn interp_buffer_dejitters_burst_arrivals_and_stays_monotonic() {
        let mut buf = PoseInterpBuffer::default();
        let make_sprint = |x: f32| PlayerPose {
            peer_id: 2,
            location_id_hash: hash_location_id("Downtown"),
            pos: [x, 0.0, 100.0],
            yaw_i16: yaw_deg_to_i16(0.0),
            vel: [500, 0, 0],
            flags: pose_flags::IS_SPRINTING,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        };
        // Simulate real 30 Hz sprint (16.67 cm/pkt) arriving with harsh OS/frame jitter + same-tick burst!
        let arrivals = [
            (1.000, 0.0),
            (1.052, 16.67), // delayed +19ms
            (1.052, 33.33), // same-tick burst (dt=0ms!)
            (1.115, 50.00), // delayed +30ms
            (1.120, 66.67), // burst 5ms later
            (1.167, 83.33),
            (1.200, 100.00),
            (1.233, 116.67),
        ];
        for &(t, x) in &arrivals {
            buf.push(t, &make_sprint(x));
        }
        // Sample at 60 Hz across the burst window and verify smooth forward motion (0 backward steps, 0 >1.5x surges)
        let mut prev_x: Option<f32> = None;
        let mut now = 1.090;
        while now <= 1.250 {
            let (pos, _, vel, _, _, _) = buf.evaluate(now).unwrap();
            if let Some(px) = prev_x {
                let dx = pos[0] - px;
                assert!(dx >= -0.05, "backward twitch at now={now:.3}: dx={dx}");
                // At 500 cm/s and 1/60s = 8.33 cm/frame; allow gentle PLL band [5.0..12.5] cm/frame
                assert!(dx <= 13.0, "velocity surge at now={now:.3}: dx={dx}");
            }
            assert!(vel[0] > 350.0 && vel[0] < 650.0, "anim vel mismatch: {vel:?}");
            prev_x = Some(pos[0]);
            now += 1.0 / 60.0;
        }
    }

    #[test]
    fn interp_buffer_hermite_no_overshoot_on_stop_and_smooth_extrapolation() {
        let mut buf = PoseInterpBuffer::default();
        let mk = |x: f32, vx: i16| PlayerPose {
            peer_id: 2,
            location_id_hash: hash_location_id("Downtown"),
            pos: [x, 0.0, 100.0],
            yaw_i16: 0,
            vel: [vx, 0, 0],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        };
        buf.push(1.00, &mk(0.0, 500));
        buf.push(1.033, &mk(16.5, 500));
        buf.push(1.066, &mk(20.0, 0)); // abrupt stop
        buf.push(1.100, &mk(20.0, 0));
        for step in 0..20 {
            let t = 1.08 + step as f64 * 0.010;
            let (pos, _, _, _, _, _) = buf.evaluate(t).unwrap();
            assert!(pos[0] <= 21.5, "stop overshoot at t={t:.3}: x={}", pos[0]);
        }
        // Smooth exponentially-damped extrapolation decays monotonically without a cliff
        let mut buf2 = PoseInterpBuffer::default();
        buf2.push(2.00, &mk(0.0, 500));
        buf2.push(2.033, &mk(16.5, 500));
        let (_, _, v_near, _, _, _) = buf2.evaluate(2.14).unwrap();
        let (_, _, v_mid, _, _, _) = buf2.evaluate(2.22).unwrap();
        let (_, _, v_far, _, _, _) = buf2.evaluate(2.35).unwrap();
        assert!(v_near[0] > v_mid[0] && v_mid[0] >= v_far[0], "v={v_near:?} -> {v_mid:?} -> {v_far:?}");
    }

    #[test]
    fn emit_local_pose_preserves_30fps_cadence_and_emits_stop_immediately() {
        let mut mgr = ProxySyncManager::default();
        mgr.set_session(true, HOST_PEER_ID, true, None);
        mgr.set_local_zone_state("Downtown", true, false, false, None);
        mgr.local_pos = Some([0.0, 0.0, 100.0]);
        mgr.local_vel = [200.0, 0.0, 0.0];
        let mut out = Vec::new();
        // Simulate 10 frames at 30 FPS (dt = 1/30s = 33.33ms): every frame should emit a pose!
        for i in 0..10 {
            mgr.local_pos = Some([i as f32 * 6.67, 0.0, 100.0]);
            mgr.emit_local_pose_if_due(1.0 / 30.0, &mut out);
        }
        assert!(out.len() >= 9, "30 FPS sender aliased: only {} poses in 10 frames", out.len());
        out.clear();
        // Abruptly stop walking (vel -> 0, pos unchanged, flags unchanged): must emit immediately on next active tick (NOT wait 500ms!)
        mgr.local_vel = [0.0, 0.0, 0.0];
        mgr.emit_local_pose_if_due(1.0 / 30.0, &mut out);
        assert_eq!(out.len(), 1, "stop packet was delayed to 500ms idle heartbeat!");
    }

    #[test]
    fn head_bounce_cylinder_and_spring_sway_behave_accurately() {
        assert!(check_head_bounce_collision(
            [10.0, 10.0, 170.0],
            [0.0, 0.0, -150.0],
            [0.0, 0.0, 100.0]
        ));
        // Too high (>95cm)
        assert!(!check_head_bounce_collision(
            [0.0, 0.0, 210.0],
            [0.0, 0.0, -150.0],
            [0.0, 0.0, 100.0]
        ));
        // Too wide (>=45cm)
        assert!(!check_head_bounce_collision(
            [50.0, 0.0, 170.0],
            [0.0, 0.0, -150.0],
            [0.0, 0.0, 100.0]
        ));
        // Moving upward (vz >= -80)
        assert!(!check_head_bounce_collision(
            [0.0, 0.0, 170.0],
            [0.0, 0.0, 20.0],
            [0.0, 0.0, 100.0]
        ));

        // Damped spring stays bounded and converges cleanly
        let mut spring = HeldItemSpringState::default();
        for _ in 0..40 {
            let a = spring.step(0.02, [350.0, 0.0, 0.0], true);
            assert!(a.is_finite() && a.abs() <= 35.0);
        }
        for _ in 0..80 {
            spring.step(0.02, [0.0, 0.0, 0.0], false);
        }
        assert!(spring.angle_deg.abs() < 0.5);
    }

    #[test]
    fn held_item_whitelist_and_socket_normalization() {
        assert!(is_valid_held_mesh_path(PATH_HELD_CABLE_SK));
        assert!(is_valid_held_mesh_path(PATH_SCISSORS_MESH));
        assert!(!is_valid_held_mesh_path("/Engine/BasicShapes/Cube"));
        assert!(!is_valid_held_mesh_path("/Game/../Secret"));
        assert_eq!(normalize_hand_socket("ObjectLeft"), "LeftHand");
        assert_eq!(normalize_hand_socket("ObjectRight"), "RightHand");
        assert_eq!(normalize_hand_socket("LeftHand"), "LeftHand");
        assert_eq!(normalize_hand_socket(""), "RightHand");
    }

    #[test]
    fn manager_lifecycle_nametags_air_montages_rpc_and_head_bounce() {
        let mut mgr = ProxySyncManager::default();
        let mut outfits = OutfitSyncManager::default();
        let mut out = Vec::new();

        mgr.set_session(true, 0, true, None);
        mgr.set_local_zone_state("Suburb01", true, false, false, None);
        mgr.set_peer_zone(1, "Suburb01", true, None);
        mgr.set_peer_zone(2, "Midtown", true, None);

        // Peer 1 pose in matching zone
        let sub_hash = hash_location_id("Suburb01");
        assert!(mgr.on_net_message(
            None,
            1,
            &NetMessage::PlayerPose(PlayerPose {
                peer_id: 1,
                location_id_hash: sub_hash,
                pos: [100.0, 200.0, 50.0],
                yaw_i16: yaw_deg_to_i16(45.0),
                vel: [0, 0, 0],
                flags: 0,
                aim_pitch_i8: 0,
                flight_sparkle: 0,
            }),
        ));

        // Peer 2 pose in different zone is filtered (still handled = true)
        assert!(mgr.on_net_message(
            None,
            2,
            &NetMessage::PlayerPose(PlayerPose {
                peer_id: 2,
                location_id_hash: hash_location_id("Midtown"),
                pos: [999.0, 999.0, 999.0],
                yaw_i16: 0,
                vel: [0, 0, 0],
                flags: 0,
                aim_pitch_i8: 0,
                flight_sparkle: 0,
            }),
        ));

        // Peer 1 held item + bounce pad
        assert!(mgr.on_net_message(
            None,
            1,
            &NetMessage::PlayerHeldItem {
                peer_id: 1,
                kind: HeldItemKind::Neon,
                mesh_path: Some(PATH_HELD_CABLE_SK.to_string()),
                socket_name: "ObjectRight".to_string(),
                rel_pos: [0.0; 3],
                rel_rot: [0.0; 3],
                rel_scale: HELD_CABLE_REL_SCALE,
                bulb_palette: None,
                is_neon: true,
                mat_overrides: Vec::new(),
            },
        ));
        assert!(mgr.on_net_message(
            None,
            1,
            &NetMessage::WorldBouncePad {
                location_id_hash: sub_hash,
                pad_pos_cm: [100, 200, 50],
            },
        ));

        mgr.tick(None, 0.05, &mut outfits, &mut out);

        // Nametags: peer 1 visible with +115cm Z head offset; peer 2 off-zone -> hidden
        let tags = mgr.live_nametag_positions();
        assert_eq!(tags.len(), 2);
        let t1 = tags.iter().find(|t| t.peer_id == 1).unwrap();
        assert!(t1.visible);
        assert_eq!(t1.world_pos, [100.0, 200.0, 50.0 + HEAD_NAMETAG_Z_OFFSET_CM]);
        let t2 = tags.iter().find(|t| t.peer_id == 2).unwrap();
        assert!(!t2.visible);

        // Cutscene hides nametags
        mgr.set_local_zone_state("Suburb01", true, true, false, None);
        assert!(!mgr.live_nametag_positions().iter().find(|t| t.peer_id == 1).unwrap().visible);
        mgr.set_local_zone_state("Suburb01", true, false, false, None);

        // Air transition triggers Jump montage when vz > 0 and no recent throw
        mgr.on_net_message(
            None,
            1,
            &NetMessage::PlayerPose(PlayerPose {
                peer_id: 1,
                location_id_hash: sub_hash,
                pos: [100.0, 200.0, 120.0],
                yaw_i16: 0,
                vel: [0, 0, 320],
                flags: pose_flags::IS_FALLING | pose_flags::IS_IN_BIKE,
                aim_pitch_i8: 0,
                flight_sparkle: 0,
            }),
        );
        mgr.tick(None, 0.12, &mut outfits, &mut out);
        let snap = mgr.snapshot();
        let p1 = snap.peers.iter().find(|p| p.peer_id == 1).unwrap();
        assert_eq!(p1.last_montage, Some(AnimMontageId::Jump));
        assert!(p1.bike_attached);
        assert_eq!(p1.held_socket, "RightHand");

        // Head-bounce via local pawn falling onto peer 1's head
        out.clear();
        let rpc_res = mgr
            .rpc_drive_local_pawn(
                None,
                None,
                Some([100.0, 200.0, p1.pos[2] + 70.0]),
                Some(90.0),
                Some([0.0, 0.0, -200.0]),
                Some(AnimMontageId::Throw01),
                Some((HeldItemKind::Scissors, None)),
                true,
                false,
                &mut out,
            )
            .unwrap();
        assert_eq!(rpc_res["held_kind"], "Scissors");
        assert!(out.iter().any(|(_, m)| matches!(m, NetMessage::PlayerPose(_))));
        assert!(out.iter().any(|(_, m)| matches!(m, NetMessage::PlayerAnimEvent { .. })));
        assert!(out.iter().any(|(_, m)| matches!(m, NetMessage::PlayerHeldItem { .. })));
        assert!(out.iter().any(|(_, m)| matches!(m, NetMessage::WorldBouncePad { .. })));

        // Next tick detects natural local-over-proxy head-bounce!
        out.clear();
        mgr.tick(None, 0.02, &mut outfits, &mut out);
        assert_eq!(mgr.snapshot().head_bounces_triggered, 1);

        // Safe proxy invariant returns None on invalid weak ptr
        let g = EngineGlobals::default();
        assert!(unsafe { is_safe_proxy(&g, FWeakObjectPtr::INVALID, None) }.is_none());

        mgr.on_peer_disconnected(1, None);
        assert_eq!(mgr.live_nametag_positions().len(), 1);
    }

    #[test]
    fn held_item_default_poses_and_override_latch_hold() {
        let (c_sock, c_pos, c_rot, c_scl) = default_held_item_pose(HeldItemKind::StringLight);
        assert_eq!(c_sock, "LeftHand");
        assert_eq!(c_scl, HELD_CABLE_REL_SCALE);
        assert!(c_rot[0] < -70.0);
        assert!(c_pos[0] < 0.0);

        let (s_sock, _, _, s_scl) = default_held_item_pose(HeldItemKind::Scissors);
        assert_eq!(s_sock, "RightHand");
        assert!(s_scl[0] < 1.0);

        let mut mgr = ProxySyncManager::default();
        let mut out = Vec::new();
        mgr.set_session(true, 0, true, None);
        mgr.rpc_drive_local_pawn(
            None,
            None,
            None,
            None,
            None,
            None,
            Some((HeldItemKind::Scissors, None)),
            false,
            false,
            &mut out,
        )
        .unwrap();
        assert!(mgr.local_held_override);
        assert_eq!(mgr.local_held_item.kind, HeldItemKind::Scissors);
        assert_eq!(mgr.local_held_item.socket_name, "RightHand");
    }

    #[test]
    fn reset_pre_clear_despawns_tracked_peers_and_reconnect_reemits_pose_and_held_item() {
        let mut mgr = ProxySyncManager::default();
        let mut out = Vec::new();
        mgr.set_session(true, 1, true, None);
        mgr.set_local_zone_state("Suburb01", true, false, false, None);
        mgr.set_peer_zone(0, "Suburb01", true, None);
        mgr.on_net_message(
            None,
            0,
            &NetMessage::PlayerPose(PlayerPose {
                peer_id: 0,
                location_id_hash: hash_location_id("Suburb01"),
                pos: [10.0, 20.0, 30.0],
                yaw_i16: 0,
                vel: [0, 0, 0],
                flags: 0,
                aim_pitch_i8: 0,
                flight_sparkle: 0,
            }),
        );
        assert_eq!(mgr.snapshot().active_proxy_count, 1);

        // Reset MUST see and process tracked peers before clearing the map.
        let despawned = mgr.reset(None);
        assert_eq!(despawned, 1);
        assert_eq!(mgr.snapshot().active_proxy_count, 0);

        // Direct set_session(false, ...) also clears peers safely without leaking.
        mgr.set_session(true, 0, true, None);
        mgr.set_local_zone_state("Suburb01", true, false, false, None);
        mgr.set_peer_zone(1, "Suburb01", true, None);
        assert_eq!(mgr.snapshot().active_proxy_count, 1);
        mgr.set_session(false, 0, true, None);
        assert_eq!(mgr.snapshot().active_proxy_count, 0);

        // On peer reconnect, on_peer_connected immediately re-emits local pose + held item.
        mgr.set_session(true, 0, true, None);
        mgr.set_local_zone_state("Suburb01", true, false, false, None);
        mgr.rpc_drive_local_pawn(
            None,
            None,
            Some([100.0, 200.0, 50.0]),
            Some(45.0),
            None,
            None,
            Some((HeldItemKind::StringLight, None)),
            false,
            false,
            &mut out,
        )
        .unwrap();
        out.clear();
        mgr.on_peer_connected(1, &mut out);
        assert!(out.iter().any(|(t, m)| *t == Some(1) && matches!(m, NetMessage::PlayerPose(_))));
        assert!(out.iter().any(|(t, m)| *t == Some(1) && matches!(m, NetMessage::PlayerHeldItem { kind: HeldItemKind::StringLight, .. })));
    }

    #[test]
    fn bug_live_01_object_array_guard_rejects_map_property_and_accepts_object_array() {
        // `BP_ConversationManager1_C::Characters` is a `MapProperty` and must be rejected.
        assert!(!is_object_array_property_type("MapProperty", Some("ObjectProperty"), 8));
        assert!(!is_object_array_property_type("SetProperty", Some("ObjectProperty"), 8));
        assert!(!is_object_array_property_type("ArrayProperty", Some("StructProperty"), 24));
        assert!(!is_object_array_property_type("ArrayProperty", Some("ObjectProperty"), 4));
        assert!(!is_object_array_property_type("ArrayProperty", None, 8));
        // `BP_GlobalClothingManager_C::ClothingManagerComponents` is `ArrayProperty<ObjectProperty>` (8B).
        assert!(is_object_array_property_type("ArrayProperty", Some("ObjectProperty"), 8));
        assert!(is_object_array_property_type("ArrayProperty", Some("ObjectPropertyBase"), 8));
        assert!(is_object_array_property_type("ArrayProperty", Some("ClassProperty"), 8));
    }

    #[test]
    fn audit_3p4p_01_guest_relayed_pose_anim_held_items_key_on_payload_peer_id() {
        let mut guest = ProxySyncManager::default();
        guest.set_session(true, 1, true, None);
        guest.set_local_zone_state("Suburb01", true, false, false, None);
        let sub_hash = hash_location_id("Suburb01");

        // All packets arrive on Guest 1 from Host transport (`from == HOST_PEER_ID (0)`):
        // Host (peer 0), relayed Peer 2, relayed Peer 3, plus a hypothetical echoed self (peer 1).
        for (pid, x, held, montage) in [
            (0u8, 100.0, HeldItemKind::StringLight, AnimMontageId::Throw01),
            (2u8, 250.0, HeldItemKind::Neon, AnimMontageId::ThrowVar2),
            (3u8, 400.0, HeldItemKind::Scissors, AnimMontageId::ThrowVar3),
        ] {
            guest.set_peer_zone(pid, "Suburb01", true, None);
            assert!(guest.on_net_message(
                None,
                HOST_PEER_ID,
                &NetMessage::PlayerPose(PlayerPose {
                    peer_id: pid,
                    location_id_hash: sub_hash,
                    pos: [x, 50.0, 10.0],
                    yaw_i16: 0,
                    vel: [0, 0, 0],
                    flags: 0,
                    aim_pitch_i8: 0,
                    flight_sparkle: 0,
                }),
            ));
            assert!(guest.on_net_message(
                None,
                HOST_PEER_ID,
                &NetMessage::PlayerAnimEvent {
                    peer_id: pid,
                    location_id_hash: sub_hash,
                    montage,
                    play_rate: 1.0,
                },
            ));
            assert!(guest.on_net_message(
                None,
                HOST_PEER_ID,
                &NetMessage::PlayerHeldItem {
                    peer_id: pid,
                    kind: held,
                    mesh_path: None,
                    socket_name: String::new(),
                    rel_pos: [0.0; 3],
                    rel_rot: [0.0; 3],
                    rel_scale: [0.0; 3],
                    bulb_palette: None,
                    is_neon: held == HeldItemKind::Neon,
                    mat_overrides: Vec::new(),
                },
            ));
        }

        // Echoed self pose from Host (`from == 0, peer_id == 1`) MUST be ignored (no self-proxy).
        assert!(!guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerPose(PlayerPose {
                peer_id: 1,
                location_id_hash: sub_hash,
                pos: [999.0, 999.0, 999.0],
                yaw_i16: 0,
                vel: [0, 0, 0],
                flags: 0,
                aim_pitch_i8: 0,
                flight_sparkle: 0,
            }),
        ));

        let snap = guest.snapshot();
        assert_eq!(snap.active_proxy_count, 3, "Guest 1 must track 3 distinct remote proxies (0,2,3)");
        let p0 = snap.peers.iter().find(|p| p.peer_id == 0).expect("peer 0");
        let p2 = snap.peers.iter().find(|p| p.peer_id == 2).expect("peer 2");
        let p3 = snap.peers.iter().find(|p| p.peer_id == 3).expect("peer 3");
        assert!(snap.peers.iter().all(|p| p.peer_id != 1), "must never create self-proxy");
        assert_eq!(p0.pos[0], 100.0);
        assert_eq!(p0.held_kind, "StringLight");
        assert_eq!(p0.last_montage, Some(AnimMontageId::Throw01));
        assert_eq!(p2.pos[0], 250.0);
        assert_eq!(p2.held_kind, "Neon");
        assert_eq!(p2.last_montage, Some(AnimMontageId::ThrowVar2));
        assert_eq!(p3.pos[0], 400.0);
        assert_eq!(p3.held_kind, "Scissors");
        assert_eq!(p3.last_montage, Some(AnimMontageId::ThrowVar3));
    }

    #[test]
    fn held_item_sway_jitter_does_not_flood_or_respawn_remote_proxy() {
        let mut host = ProxySyncManager::default();
        host.set_session(true, HOST_PEER_ID, true, None);
        host.set_local_zone_state("Suburb01", true, false, false, None);
        let mut outfits = OutfitSyncManager::default();
        let mut out = Vec::new();

        host.local_held_item = HeldItemVisualState {
            kind: HeldItemKind::StringLight,
            mesh_path: Some(PATH_HELD_CABLE_SK.to_string()),
            socket_name: "LeftHand".to_string(),
            rel_pos: [0.0, 0.0, 0.0],
            rel_rot: [0.0, 0.0, 0.0],
            rel_scale: [1.0, 1.0, 1.0],
            bulb_palette: Some(DEFAULT_STRING_LIGHT_PALETTE),
            is_neon: false,
            mat_overrides: Vec::new(),
        };
        host.tick(None, 0.05, &mut outfits, &mut out);
        assert_eq!(host.snapshot().held_items_sent, 1);

        // Sub-3cm / sub-10deg hand-sway jitter must NOT emit spam packets.
        for step in 1..=10 {
            out.clear();
            host.local_held_item.rel_pos = [(step as f32) * 0.2, -0.5, 0.8];
            host.local_held_item.rel_rot = [2.5, -4.0, 3.0];
            host.tick(None, 0.15, &mut outfits, &mut out);
            assert!(
                !out.iter().any(|(_, m)| matches!(m, NetMessage::PlayerHeldItem { .. })),
                "idle sway must not emit PlayerHeldItem spam"
            );
        }
        assert_eq!(host.snapshot().held_items_sent, 1);

        // Receiver: minor rel_pos/rel_rot update must NOT mark held_dirty for actor destroy/respawn.
        let mut guest = ProxySyncManager::default();
        guest.set_session(true, 1, true, None);
        guest.set_local_zone_state("Suburb01", true, false, false, None);
        assert!(guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerHeldItem {
                peer_id: HOST_PEER_ID,
                kind: HeldItemKind::StringLight,
                mesh_path: Some(PATH_HELD_CABLE_SK.to_string()),
                socket_name: "LeftHand".to_string(),
                rel_pos: [0.0, 0.0, 0.0],
                rel_rot: [0.0, 0.0, 0.0],
                rel_scale: HELD_CABLE_REL_SCALE,
                bulb_palette: Some(DEFAULT_STRING_LIGHT_PALETTE),
                is_neon: false,
                mat_overrides: Vec::new(),
            },
        ));
        assert_eq!(guest.peer_held_dirty_and_delay(HOST_PEER_ID), Some((true, None)));
        guest.peers.get_mut(&HOST_PEER_ID).unwrap().held_dirty = false;

        assert!(guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerHeldItem {
                peer_id: HOST_PEER_ID,
                kind: HeldItemKind::StringLight,
                mesh_path: Some(PATH_HELD_CABLE_SK.to_string()),
                socket_name: "LeftHand".to_string(),
                rel_pos: [1.0, -1.5, 0.5],
                rel_rot: [4.0, -6.0, 2.0],
                rel_scale: HELD_CABLE_REL_SCALE,
                bulb_palette: Some(DEFAULT_STRING_LIGHT_PALETTE),
                is_neon: false,
                mat_overrides: Vec::new(),
            },
        ));
        assert_eq!(
            guest.peer_held_dirty_and_delay(HOST_PEER_ID),
            Some((false, None)),
            "same cosmetic item with small sway must not trigger destroy/respawn"
        );

        // Switching to Scissors MUST mark held_dirty = true.
        assert!(guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerHeldItem {
                peer_id: HOST_PEER_ID,
                kind: HeldItemKind::Scissors,
                mesh_path: Some(PATH_SCISSORS_MESH.to_string()),
                socket_name: "RightHand".to_string(),
                rel_pos: [0.0, 0.0, 0.0],
                rel_rot: [0.0, 0.0, 0.0],
                rel_scale: HELD_SCISSORS_REL_SCALE,
                bulb_palette: None,
                is_neon: false,
                mat_overrides: Vec::new(),
            },
        ));
        assert_eq!(guest.peer_held_dirty_and_delay(HOST_PEER_ID), Some((true, None)));
    }

    #[test]
    fn polled_montage_detects_throw_restart_and_dedups_process_event() {
        // Fresh Throw01 starts -> emit.
        assert_eq!(
            should_emit_polled_montage(None, 0.0, Some((AnimMontageId::Throw01, 0.02)), None, 1.0),
            Some(AnimMontageId::Throw01)
        );
        // Continuing same montage forward -> do not re-emit.
        assert_eq!(
            should_emit_polled_montage(
                Some(AnimMontageId::Throw01),
                0.02,
                Some((AnimMontageId::Throw01, 0.25)),
                Some((AnimMontageId::Throw01, 1.0)),
                1.23,
            ),
            None
        );
        // Back-to-back restart of same Throw01 (position wrapped from 0.45 -> 0.03) -> emit!
        assert_eq!(
            should_emit_polled_montage(
                Some(AnimMontageId::Throw01),
                0.45,
                Some((AnimMontageId::Throw01, 0.03)),
                Some((AnimMontageId::Throw01, 1.0)),
                1.50,
            ),
            Some(AnimMontageId::Throw01)
        );
        // Dedup within 150ms of ProcessEvent emission -> suppressed.
        assert_eq!(
            should_emit_polled_montage(
                None,
                0.0,
                Some((AnimMontageId::Throw01, 0.02)),
                Some((AnimMontageId::Throw01, 2.00)),
                2.08,
            ),
            None
        );
    }

    #[test]
    fn bug_bs_05_classify_held_style_uses_decoration_style_and_materials() {
        // Generic BP_Decoration_Cable_C classified accurately via DecorationStyle asset path.
        assert_eq!(
            classify_held_style(
                "BP_Decoration_Cable_C",
                "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon",
                &[],
            ),
            HeldItemKind::Neon
        );
        assert_eq!(
            classify_held_style(
                "BP_Decoration_Cable_C",
                "/Game/Blueprints/DecorationData/Cables/DS_Cable_Tinsel.DS_Cable_Tinsel",
                &[],
            ),
            HeldItemKind::Tinsel
        );
        assert_eq!(
            classify_held_style(
                "BP_Decoration_Cable_C",
                "/Game/Blueprints/DecorationData/Cables/DS_Cable_Garland.DS_Cable_Garland",
                &[],
            ),
            HeldItemKind::Garland
        );
        assert_eq!(
            classify_held_style(
                "BP_Decoration_Cable_C",
                "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_LanternLarge.DS_StringLight_LanternLarge",
                &[],
            ),
            HeldItemKind::StringLight
        );

        // Material-slot fallback when DecorationStyle is unreadable.
        assert_eq!(
            classify_held_style(
                "BP_Decoration_Cable_C",
                "",
                &[
                    "M_Cable_Neon01".to_string(),
                    "M_Shader_SimpleTranslucent_Invis".to_string(),
                ],
            ),
            HeldItemKind::Neon
        );
        assert_eq!(
            classify_held_style("BP_Decoration_Cable_C", "", &["MI_Cable_Tinsel_Gold".to_string()]),
            HeldItemKind::Tinsel
        );
        assert_eq!(
            classify_held_style("BP_Decoration_Cable_C", "", &["M_Cable_Garland".to_string()]),
            HeldItemKind::Garland
        );

        // Props & Ornaments with overlapping keywords (NeonHeart, BigOrnament, LunarLantern) stay Prop/Ornament.
        assert_eq!(
            classify_held_style(
                "BP_Decoration_Prop_C",
                "/Game/Meshes/Decorations/ValentinesLunar/NeonHeart/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
                &["M_Cable_Neon01".to_string()],
            ),
            HeldItemKind::Prop
        );
        assert_eq!(
            classify_held_style(
                "BP_Decoration_Prop_C",
                "/Game/Blueprints/Decorations/Props/BigOrnament/DS_Prop_BigOrnament.DS_Prop_BigOrnament",
                &[],
            ),
            HeldItemKind::Prop
        );
        assert_eq!(
            classify_held_style(
                "BP_Decoration_Ornament_C",
                "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern",
                &[],
            ),
            HeldItemKind::Ornament
        );
        assert_eq!(
            classify_held_style("BP_Decoration_C", "DS_Ornament_Red", &[]),
            HeldItemKind::Ornament
        );
        assert_eq!(
            classify_held_style("BP_Decoration_C", "DS_Prop_CandyCane", &[]),
            HeldItemKind::Prop
        );
        assert_eq!(
            classify_held_style("BP_Scissors_C", "", &[]),
            HeldItemKind::Scissors
        );
    }

    #[test]
    fn bug_bs_05_held_prop_ornament_mesh_path_normalization_and_network_sync() {
        assert_eq!(
            normalize_held_mesh_path("/Game/Meshes/Decorations/Props/CandyCane/SM_CandyCane.SM_CandyCane").as_deref(),
            Some("/Game/Meshes/Decorations/Props/CandyCane/SM_CandyCane.SM_CandyCane")
        );
        assert_eq!(
            normalize_held_mesh_path("StaticMesh'/Game/Meshes/Decorations/Ornaments/SM_Ornament_Red.SM_Ornament_Red'").as_deref(),
            Some("/Game/Meshes/Decorations/Ornaments/SM_Ornament_Red.SM_Ornament_Red")
        );
        assert_eq!(
            normalize_held_mesh_path("/Game/Meshes/Decorations/Props/Wreath/SM_Wreath").as_deref(),
            Some("/Game/Meshes/Decorations/Props/Wreath/SM_Wreath.SM_Wreath")
        );
        assert_eq!(normalize_held_mesh_path("/Engine/BasicShapes/Sphere.Sphere"), None);
        assert_eq!(normalize_held_mesh_path("/Game/../Secret/Bad.Bad"), None);
        assert_eq!(normalize_held_mesh_path(""), None);

        // Receiver keeps Prop/Ornament mesh_path and marks held_dirty for spawning.
        let mut guest = ProxySyncManager::default();
        guest.set_session(true, 1, true, None);
        guest.set_local_zone_state("Suburb01", true, false, false, None);
        let prop_mesh = "/Game/Meshes/Decorations/Props/CandyCane/SM_CandyCane.SM_CandyCane";
        assert!(guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::PlayerHeldItem {
                peer_id: HOST_PEER_ID,
                kind: HeldItemKind::Prop,
                mesh_path: Some(prop_mesh.to_string()),
                socket_name: "RightHand".to_string(),
                rel_pos: [2.0, 0.0, -1.0],
                rel_rot: [0.0, 15.0, 0.0],
                rel_scale: [0.5, 0.5, 0.5],
                bulb_palette: None,
                is_neon: false,
                mat_overrides: Vec::new(),
            },
        ));
        let snap = guest.snapshot();
        let host_peer = snap.peers.iter().find(|p| p.peer_id == HOST_PEER_ID).unwrap();
        assert_eq!(host_peer.held_kind, "Prop");
        assert_eq!(host_peer.held_mesh_path.as_deref(), Some(prop_mesh));
        assert_eq!(host_peer.held_scale, [0.5, 0.5, 0.5]);
        assert_eq!(guest.peer_held_dirty_and_delay(HOST_PEER_ID), Some((true, None)));
    }

    #[test]
    fn bug_bs_05_bulb_palette_derives_warm_white_blue_neon_and_live_colors() {
        let warm_white = derive_held_bulb_palette(
            HeldItemKind::StringLight,
            &[],
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite",
            &[],
        )
        .expect("WarmWhite palette");
        let blue = derive_held_bulb_palette(
            HeldItemKind::StringLight,
            &[],
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Blue.DS_StringLight_Blue",
            &[],
        )
        .expect("Blue palette");
        let neon = derive_held_bulb_palette(
            HeldItemKind::Neon,
            &[],
            "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon",
            &[],
        )
        .expect("Neon palette");
        let red_green = derive_held_bulb_palette(
            HeldItemKind::StringLight,
            &[],
            "DS_StringLight_RedGreen",
            &[],
        )
        .expect("RedGreen palette");

        assert_ne!(warm_white, DEFAULT_STRING_LIGHT_PALETTE);
        assert_ne!(blue, DEFAULT_STRING_LIGHT_PALETTE);
        assert_ne!(neon, DEFAULT_STRING_LIGHT_PALETTE);
        assert_ne!(warm_white, blue);
        assert_ne!(blue, neon);
        // WarmWhite should be warm (R > B), Blue should be blue-dominant (B > R).
        assert!(warm_white[0][0] > warm_white[0][2]);
        assert!(blue[0][2] > blue[0][0]);
        // RedGreen alternates red and green.
        assert!(red_green[0][0] > red_green[0][1]);
        assert!(red_green[1][1] > red_green[1][0]);

        // Live HDR colors take precedence over style name and preserve hue when normalized.
        let live_hdr = derive_held_bulb_palette(
            HeldItemKind::StringLight,
            &[[0.0, 0.0, 0.0], [4.0, 1.0, 2.0]],
            "DS_StringLight_Blue",
            &[],
        )
        .expect("live HDR palette");
        assert!((live_hdr[0][0] - 1.0).abs() < 1e-4);
        assert!((live_hdr[0][1] - 0.25).abs() < 1e-4);
        assert!((live_hdr[0][2] - 0.5).abs() < 1e-4);
        assert_eq!(live_hdr[0], live_hdr[5]);

        // Pure-black live colors fall through to style palette.
        assert_eq!(
            derive_held_bulb_palette(
                HeldItemKind::StringLight,
                &[[0.0, 0.0, 0.0]],
                "DS_StringLight_Blue",
                &[],
            ),
            Some(blue)
        );
        // Unknown style falls back to DEFAULT_STRING_LIGHT_PALETTE; Props/Ornaments return None.
        assert_eq!(
            derive_held_bulb_palette(HeldItemKind::StringLight, &[], "", &[]),
            Some(DEFAULT_STRING_LIGHT_PALETTE)
        );
        assert_eq!(
            derive_held_bulb_palette(HeldItemKind::Prop, &[[1.0, 0.0, 0.0]], "DS_Prop_CandyCane", &[]),
            None
        );
        assert_eq!(
            derive_held_bulb_palette(HeldItemKind::Ornament, &[], "DS_Ornament_Red", &[]),
            None
        );
    }

    #[test]
    fn bug_bs_09_local_pose_flags_and_outgoing_pose_emit_hidden_in_scene() {
        let base = pose_flags::IS_SPRINTING | pose_flags::IS_AIMING;
        assert_eq!(compute_local_pose_flags(base, false, false), base);
        assert_eq!(
            compute_local_pose_flags(base, true, false),
            base | pose_flags::IS_HIDDEN_IN_SCENE
        );
        assert_eq!(
            compute_local_pose_flags(base, false, true),
            base | pose_flags::IS_HIDDEN_IN_SCENE
        );
        assert_eq!(
            compute_local_pose_flags(base, true, true),
            base | pose_flags::IS_HIDDEN_IN_SCENE
        );
        // Previously-set IS_HIDDEN_IN_SCENE bit must clear cleanly once both flags are false.
        assert_eq!(
            compute_local_pose_flags(base | pose_flags::IS_HIDDEN_IN_SCENE, false, false),
            base
        );

        // Verify ProxySyncManager emits IS_HIDDEN_IN_SCENE on outgoing PlayerPose during
        // personal scene / cutscene / wardrobe and clears it immediately upon exit.
        let mut mgr = ProxySyncManager::default();
        let mut outfits = OutfitSyncManager::default();
        let mut out = Vec::new();
        mgr.set_session(true, HOST_PEER_ID, true, None);
        mgr.set_local_zone_state("Suburb01", true, false, false, None);
        mgr.local_pos = Some([100.0, 200.0, 50.0]);
        mgr.tick(None, 0.05, &mut outfits, &mut out);
        let first_pose = out
            .iter()
            .find_map(|(_, m)| match m {
                NetMessage::PlayerPose(p) => Some(p.clone()),
                _ => None,
            })
            .expect("initial pose emitted");
        assert_eq!(first_pose.flags & pose_flags::IS_HIDDEN_IN_SCENE, 0);

        // Entering personal scene (cutscene_hidden = true) sets IS_HIDDEN_IN_SCENE immediately.
        out.clear();
        mgr.set_local_zone_state("Suburb01", true, true, false, None);
        mgr.tick(None, 0.05, &mut outfits, &mut out);
        let hidden_pose = out
            .iter()
            .find_map(|(_, m)| match m {
                NetMessage::PlayerPose(p) => Some(p.clone()),
                _ => None,
            })
            .expect("hidden pose emitted on flag change");
        assert_ne!(hidden_pose.flags & pose_flags::IS_HIDDEN_IN_SCENE, 0);

        // Exiting personal scene clears IS_HIDDEN_IN_SCENE immediately.
        out.clear();
        mgr.set_local_zone_state("Suburb01", true, false, false, None);
        mgr.tick(None, 0.05, &mut outfits, &mut out);
        let visible_pose = out
            .iter()
            .find_map(|(_, m)| match m {
                NetMessage::PlayerPose(p) => Some(p.clone()),
                _ => None,
            })
            .expect("visible pose emitted on exit");
        assert_eq!(visible_pose.flags & pose_flags::IS_HIDDEN_IN_SCENE, 0);

        // Wardrobe preview also sets IS_HIDDEN_IN_SCENE.
        out.clear();
        mgr.set_local_zone_state("Suburb01", true, false, true, None);
        mgr.tick(None, 0.05, &mut outfits, &mut out);
        let wardrobe_pose = out
            .iter()
            .find_map(|(_, m)| match m {
                NetMessage::PlayerPose(p) => Some(p.clone()),
                _ => None,
            })
            .expect("wardrobe hidden pose emitted");
        assert_ne!(wardrobe_pose.flags & pose_flags::IS_HIDDEN_IN_SCENE, 0);
    }

    #[test]
    fn check_bean_hi_trigger_proxy_dialogue_guard_and_neutralized_components() {
        for required in [
            "DialogueComponent",
            "CharacterVoiceComponent",
            "CharacterInteractionTrigger",
            "InteractionTrigger",
            "BP_InteractionTrigger",
        ] {
            assert!(
                PROXY_NEUTRALIZED_COMPONENTS.contains(&required),
                "PROXY_NEUTRALIZED_COMPONENTS must neutralize {required}"
            );
        }
        // Skeletal mesh & clothing manager MUST NEVER be neutralized (AnimBP_Holiday throw montages depend on them).
        for preserved in ["CharacterMesh0", "Mesh", "CustomClothingManager"] {
            assert!(
                !PROXY_NEUTRALIZED_COMPONENTS.contains(&preserved),
                "PROXY_NEUTRALIZED_COMPONENTS must NOT disable {preserved}"
            );
        }

        let proxy_actor = 0x1000_0100usize;
        let proxy_dlg = 0x1000_0200usize;
        let proxy_voice = 0x1000_0300usize;
        let local_bean = 0x2000_0100usize;
        let local_voice = 0x2000_0200usize;
        let npc_chuck = 0x3000_0100usize;
        let npc_voice = 0x3000_0200usize;
        let proxy_child_comp = 0x1000_0400usize;
        let proxy_addrs = [proxy_actor, proxy_dlg, proxy_voice];

        // Suppress PlayDialogueFromID & CharacterInteracted on proxy actor, proxy dialogue/voice comp, or child component.
        assert!(should_suppress_proxy_dialogue_event(
            "PlayDialogueFromID",
            proxy_dlg,
            &[proxy_actor],
            &proxy_addrs
        ));
        assert!(should_suppress_proxy_dialogue_event(
            "PlayDialogueFromID",
            proxy_voice,
            &[proxy_actor],
            &proxy_addrs
        ));
        assert!(should_suppress_proxy_dialogue_event(
            "PlayDialogueFromID",
            proxy_child_comp,
            &[proxy_actor],
            &proxy_addrs
        ));
        assert!(should_suppress_proxy_dialogue_event(
            "CharacterInteracted",
            proxy_actor,
            &[],
            &proxy_addrs
        ));
        assert!(should_suppress_proxy_dialogue_event(
            "CharacterInteracted",
            proxy_child_comp,
            &[0x9999, proxy_actor],
            &proxy_addrs
        ));

        // Allow local Bean intentional greetings & NPC spatial dialogue.
        assert!(!should_suppress_proxy_dialogue_event(
            "PlayDialogueFromID",
            local_voice,
            &[local_bean],
            &proxy_addrs
        ));
        assert!(!should_suppress_proxy_dialogue_event(
            "PlayDialogueFromID",
            npc_voice,
            &[npc_chuck],
            &proxy_addrs
        ));
        assert!(!should_suppress_proxy_dialogue_event(
            "CharacterInteracted",
            npc_chuck,
            &[],
            &proxy_addrs
        ));
        // Unrelated function names are never suppressed by this guard.
        assert!(!should_suppress_proxy_dialogue_event(
            "Montage_Play",
            proxy_actor,
            &[],
            &proxy_addrs
        ));
    }

    #[test]
    fn held_mesh_uclass_guards_reject_non_mesh_and_type_confusion() {
        // Strict positive matches for skeletal & static mesh asset classes.
        for sk in ["SkeletalMesh", "USkeletalMesh", "/Script/Engine.SkeletalMesh"] {
            assert!(is_skeletal_mesh_class_name(sk), "{sk} must match SkeletalMesh");
            assert!(!is_static_mesh_class_name(sk), "{sk} must not match StaticMesh");
        }
        for sm in ["StaticMesh", "UStaticMesh", "/Script/Engine.StaticMesh"] {
            assert!(is_static_mesh_class_name(sm), "{sm} must match StaticMesh");
            assert!(!is_skeletal_mesh_class_name(sm), "{sm} must not match SkeletalMesh");
        }

        // Strict negative matches for DataAssets, materials, blueprints, components, and actors.
        for bad in [
            "UDA_DecorationStyle",
            "DA_DecorationStyle",
            "DA_DecorationStyle_C",
            "DataAsset",
            "PrimaryDataAsset",
            "MaterialInstanceConstant",
            "Material",
            "BlueprintGeneratedClass",
            "Blueprint",
            "SkeletalMeshComponent",
            "USkeletalMeshComponent",
            "SkeletalMeshActor",
            "StaticMeshComponent",
            "UStaticMeshComponent",
            "StaticMeshActor",
            "StaticMeshSocket",
            "None",
            "",
        ] {
            assert!(
                !is_skeletal_mesh_class_name(bad),
                "{bad} must NOT match is_skeletal_mesh_class_name"
            );
            assert!(
                !is_static_mesh_class_name(bad),
                "{bad} must NOT match is_static_mesh_class_name"
            );
            // Rejected on BOTH uses_sway=true (FallbackCableSk) and uses_sway=false (RejectInvalid).
            assert_eq!(
                classify_loaded_held_mesh_asset(true, Some(bad)),
                HeldMeshResolution::FallbackCableSk,
                "uses_sway=true with non-mesh {bad} must fall back to HeldCableSK"
            );
            assert_eq!(
                classify_loaded_held_mesh_asset(false, Some(bad)),
                HeldMeshResolution::RejectInvalid,
                "uses_sway=false with non-mesh {bad} must RejectInvalid"
            );
        }

        // Missing loaded asset also falls back for sway items and rejects for non-sway items.
        assert_eq!(
            classify_loaded_held_mesh_asset(true, None),
            HeldMeshResolution::FallbackCableSk
        );
        assert_eq!(
            classify_loaded_held_mesh_asset(false, None),
            HeldMeshResolution::RejectInvalid
        );

        // StaticMesh sent with uses_sway=true (StringLight/Neon/Garland/Tinsel) MUST fall back
        // to HeldCableSK instead of misrouting into SetSkeletalMeshAsset.
        assert_eq!(
            classify_loaded_held_mesh_asset(true, Some("StaticMesh")),
            HeldMeshResolution::FallbackCableSk
        );
        assert_eq!(
            classify_loaded_held_mesh_asset(true, Some("UStaticMesh")),
            HeldMeshResolution::FallbackCableSk
        );

        // Valid SkeletalMesh (HeldCableSK) -> UseSkeletal; valid StaticMesh (SM_Icicles01 /
        // Icicle1Fix) with uses_sway=false -> UseStatic; explicit SkeletalMesh on non-sway -> UseSkeletal.
        assert_eq!(
            classify_loaded_held_mesh_asset(true, Some("SkeletalMesh")),
            HeldMeshResolution::UseSkeletal
        );
        assert_eq!(
            classify_loaded_held_mesh_asset(true, Some("USkeletalMesh")),
            HeldMeshResolution::UseSkeletal
        );
        assert_eq!(
            classify_loaded_held_mesh_asset(false, Some("StaticMesh")),
            HeldMeshResolution::UseStatic
        );
        assert_eq!(
            classify_loaded_held_mesh_asset(false, Some("UStaticMesh")),
            HeldMeshResolution::UseStatic
        );
        assert_eq!(
            classify_loaded_held_mesh_asset(false, Some("SkeletalMesh")),
            HeldMeshResolution::UseSkeletal
        );

        // Component class helpers strictly match only their respective mesh component classes.
        assert!(is_skeletal_mesh_component_class_name("SkeletalMeshComponent"));
        assert!(is_skeletal_mesh_component_class_name("USkeletalMeshComponent"));
        assert!(!is_skeletal_mesh_component_class_name("StaticMeshComponent"));
        assert!(!is_skeletal_mesh_component_class_name("SkeletalMesh"));
        assert!(is_static_mesh_component_class_name("StaticMeshComponent"));
        assert!(is_static_mesh_component_class_name("UStaticMeshComponent"));
        assert!(!is_static_mesh_component_class_name("SkeletalMeshComponent"));
        assert!(!is_static_mesh_component_class_name("StaticMesh"));

        // Diagnostic counter initializes to zero on ProxySyncManager snapshot.
        let mgr = ProxySyncManager::default();
        assert_eq!(mgr.snapshot().rejected_invalid_held_meshes, 0);
    }

    #[test]
    fn bug_manual_01_held_item_rel_scale_wire_sync_and_root_child_composition() {
        // 1. Root * child mesh scale composition (e.g. BP_Decoration_Prop_C root 0.5 * DecStaticMesh 0.5 -> 0.26 quantized,
        //    and root 0.5 alone -> 0.50; Lollipop_Heart 1.15 -> 1.16 quantized; out-of-range clamped to [0.05, 3.0]).
        let composed = compose_held_rel_scale(&[[0.5, 0.5, 0.5], [0.5, 0.5, 0.5]], [1.0; 3]);
        assert_eq!(composed, [0.25, 0.25, 0.25]);
        assert_eq!(
            compose_held_rel_scale(&[[0.5, 0.5, 0.5]], [1.0; 3]),
            [0.5, 0.5, 0.5]
        );
        let lolli = compose_held_rel_scale(&[[1.15, 1.15, 1.15]], [1.0; 3]);
        assert_eq!(lolli, [1.15, 1.15, 1.15]);
        assert_eq!(
            compose_held_rel_scale(&[[10.0, 0.01, 2.0]], [1.0; 3]),
            [HELD_SCALE_MAX, HELD_SCALE_MIN, 2.0]
        );

        // 2. World-scale-to-socket ratio handles non-unit hand socket scale identically.
        let ratio = ratio_world_scale_to_socket([0.4, 0.4, 0.4], [0.8, 0.8, 0.8]).unwrap();
        assert_eq!(ratio, [0.5, 0.5, 0.5]);
        assert!(ratio_world_scale_to_socket([f32::NAN, 1.0, 1.0], [1.0; 3]).is_none());
        assert!(ratio_world_scale_to_socket([0.5; 3], [0.0, 1.0, 1.0]).is_none());

        // 3. Sender emits rel_scale and re-emits when rel_scale changes meaningfully; receiver applies
        //    exact transmitted rel_scale instead of hardcoding [1.0, 1.0, 1.0].
        let mut host = ProxySyncManager::default();
        host.set_session(true, HOST_PEER_ID, true, None);
        host.set_local_zone_state("School", true, false, false, None);
        let mut outfits = OutfitSyncManager::default();
        let mut out = Vec::new();
        let prop_mesh = "/Game/Meshes/Decorations/Props/TreeLight/SM_TreeLight.SM_TreeLight";
        host.local_held_item = HeldItemVisualState {
            kind: HeldItemKind::Prop,
            mesh_path: Some(prop_mesh.to_string()),
            socket_name: "RightHand".to_string(),
            rel_pos: [0.0, -1.0, -22.0],
            rel_rot: [0.0, 0.0, -45.0],
            rel_scale: [0.5, 0.5, 0.5],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        };
        host.tick(None, 0.05, &mut outfits, &mut out);
        let sent_msg = out
            .iter()
            .find_map(|(_, m)| matches!(m, NetMessage::PlayerHeldItem { .. }).then(|| m.clone()))
            .expect("host must emit PlayerHeldItem");
        match &sent_msg {
            NetMessage::PlayerHeldItem { rel_scale, .. } => {
                assert_eq!(*rel_scale, [0.5, 0.5, 0.5]);
            }
            _ => unreachable!(),
        }

        let mut guest = ProxySyncManager::default();
        guest.set_session(true, 1, true, None);
        guest.set_local_zone_state("School", true, false, false, None);
        assert!(guest.on_net_message(None, HOST_PEER_ID, &sent_msg));
        let host_peer = guest
            .snapshot()
            .peers
            .into_iter()
            .find(|p| p.peer_id == HOST_PEER_ID)
            .unwrap();
        assert_eq!(host_peer.held_scale, [0.5, 0.5, 0.5]);

        // Scale change from 0.5 -> 0.35 triggers re-emit & receiver update without respawn churn.
        out.clear();
        host.local_held_item.rel_scale = [0.35, 0.35, 0.35];
        host.tick(None, 0.05, &mut outfits, &mut out);
        let sent2 = out
            .iter()
            .find_map(|(_, m)| matches!(m, NetMessage::PlayerHeldItem { .. }).then(|| m.clone()))
            .expect("scale change must trigger PlayerHeldItem update");
        guest.peers.get_mut(&HOST_PEER_ID).unwrap().held_dirty = false;
        assert!(guest.on_net_message(None, HOST_PEER_ID, &sent2));
        assert_eq!(
            guest.peer_held_dirty_and_delay(HOST_PEER_ID),
            Some((false, None)),
            "scale-only update on same mesh should update transform in-place"
        );
        let host_peer2 = guest
            .snapshot()
            .peers
            .into_iter()
            .find(|p| p.peer_id == HOST_PEER_ID)
            .unwrap();
        assert_eq!(host_peer2.held_scale, [0.35, 0.35, 0.35]);

        // Zero sentinel [0,0,0] falls back safely to default_held_item_pose scale; hostile scales rejected.
        assert_eq!(sanitize_held_scale([0.0; 3], HELD_CABLE_REL_SCALE), HELD_CABLE_REL_SCALE);
        assert!(!is_valid_held_scale([-0.5, 0.5, 0.5]));
        assert!(!is_valid_held_scale([f32::NAN, 0.5, 0.5]));
        // Helper/collision attach spheres must be excluded from remote proxy held visuals.
        assert!(is_helper_or_collision_mesh_path(
            "/Game/Meshes/Decorations/Ornaments/OrnamentAttachSphere.OrnamentAttachSphere"
        ));
        assert!(!is_helper_or_collision_mesh_path(
            "/Game/Meshes/Decorations/Props/TreeLight/SM_TreeLight.SM_TreeLight"
        ));
        assert_eq!(
            classify_held_style(
                "Item_NeonHeart_C",
                "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
                &[]
            ),
            HeldItemKind::Prop
        );
    }

    #[test]
    fn held_prop_star_mesh_candidates_and_material_override_replication() {
        // 1. DS_Prop_Star candidate selection skips helper/collision meshes and normalizes `/Game/` paths.
        let star_mesh = choose_held_mesh_from_candidates(&[
            "/Game/Meshes/Decorations/Ornaments/OrnamentAttachSphere.OrnamentAttachSphere",
            "StaticMesh'/Game/Meshes/Decorations/Star/Star.Star'",
        ]);
        assert_eq!(
            star_mesh.as_deref(),
            Some("/Game/Meshes/Decorations/Star/Star.Star")
        );
        assert_eq!(
            choose_held_mesh_from_candidates(&["/Engine/BasicShapes/Cube.Cube"]),
            None
        );
        assert_eq!(
            should_repair_null_style_mesh(PATH_PROP_STAR_STYLE),
            Some(PATH_PROP_STAR_MESH)
        );
        assert_eq!(should_repair_null_style_mesh("DS_Prop_Star"), Some(PATH_PROP_STAR_MESH));
        assert_eq!(should_repair_null_style_mesh("DS_Prop_Starlight"), None);
        assert_eq!(should_repair_null_style_mesh("DS_StringLight_Stars"), None);

        // 2. Material interface class recognition & override validation.
        assert!(is_material_interface_class_name("MaterialInstanceConstant"));
        assert!(is_material_interface_class_name("/Script/Engine.Material"));
        assert!(is_material_instance_dynamic_class_name("MaterialInstanceDynamic"));
        assert!(!is_material_interface_class_name("StaticMesh"));

        let red = "/Game/Meshes/Decorations/Ornaments/MI_OrnamentSimple_Red.MI_OrnamentSimple_Red";
        let gold = "/Game/Meshes/Decorations/Ornaments/MI_OrnamentSimple_Gold.MI_OrnamentSimple_Gold";
        let def0 = "/Game/Meshes/Decorations/Ornaments/MI_Ornament01.MI_Ornament01";

        assert!(is_valid_held_mat_overrides(&[(0, red.to_string())]));
        assert!(!is_valid_held_mat_overrides(&[(3, red.to_string())]));
        assert!(!is_valid_held_mat_overrides(&[(0, "/Game/../Engine/Evil.Evil".to_string())]));
        assert!(!is_valid_held_mat_overrides(&[
            (0, red.to_string()),
            (0, gold.to_string()),
        ]));

        // Component override differing from default is selected; matching default is omitted;
        // DataAsset `(Style) Material Override` only fills slot 0 when live component had no slot-0 material
        // (preventing unused inherited DataAsset defaults from overwriting LunarLantern's mesh material).
        assert_eq!(
            select_held_mat_overrides(
                &[(0, Some(red.to_string()), Some(def0.to_string()))],
                Some(gold.to_string()),
            ),
            vec![(0, red.to_string())]
        );
        assert!(select_held_mat_overrides(
            &[(0, Some(def0.to_string()), Some(def0.to_string()))],
            Some(gold.to_string()),
        )
        .is_empty());
        assert_eq!(
            select_held_mat_overrides(
                &[],
                Some(gold.to_string()),
            ),
            vec![(0, gold.to_string())]
        );

        // 3. End-to-end ProxySyncManager: switching Ornament Red -> Gold on same Ornament01_HiRes
        //    mesh emits a new PlayerHeldItem and marks remote proxy held_dirty = true.
        let mut host = ProxySyncManager::default();
        host.set_session(true, HOST_PEER_ID, true, None);
        host.set_local_zone_state("School", true, false, false, None);
        let mut outfits = OutfitSyncManager::default();
        let mut out = Vec::new();
        let orn_mesh = "/Game/Meshes/Decorations/Ornaments/Ornament01_HiRes.Ornament01_HiRes";
        host.local_held_item = HeldItemVisualState {
            kind: HeldItemKind::Ornament,
            mesh_path: Some(orn_mesh.to_string()),
            socket_name: "RightHand".to_string(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.15, 0.15, 0.15],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: vec![(0, red.to_string())],
        };
        host.tick(None, 0.05, &mut outfits, &mut out);
        let msg_red = out
            .iter()
            .find_map(|(_, m)| matches!(m, NetMessage::PlayerHeldItem { .. }).then(|| m.clone()))
            .expect("host must emit ornament red held item");

        let mut guest = ProxySyncManager::default();
        guest.set_session(true, 1, true, None);
        guest.set_local_zone_state("School", true, false, false, None);
        assert!(guest.on_net_message(None, HOST_PEER_ID, &msg_red));
        assert_eq!(
            guest.snapshot().peers[0].held_mat_overrides,
            vec![(0, red.to_string())]
        );
        guest.peers.get_mut(&HOST_PEER_ID).unwrap().held_dirty = false;

        out.clear();
        host.local_held_item.mat_overrides = vec![(0, gold.to_string())];
        host.tick(None, 0.05, &mut outfits, &mut out);
        let msg_gold = out
            .iter()
            .find_map(|(_, m)| matches!(m, NetMessage::PlayerHeldItem { .. }).then(|| m.clone()))
            .expect("material override change must re-emit PlayerHeldItem");
        assert!(guest.on_net_message(None, HOST_PEER_ID, &msg_gold));
        assert_eq!(
            guest.peer_held_dirty_and_delay(HOST_PEER_ID),
            Some((true, None)),
            "material override change must rebuild/reapply remote held cosmetic"
        );
        assert_eq!(
            guest.snapshot().peers[0].held_mat_overrides,
            vec![(0, gold.to_string())]
        );
    }

    #[test]
    fn remote_held_light_hdr_bloom_palette_and_point_light_glow_spec() {
        // 1. Live HDR linear radiance (15..30 from MID_M_Light_VertexColor) is preserved verbatim.
        let live_hdr = pack_hdr_palette_from_colors(&[[30.0, 16.58, 1.09], [0.0, 0.0, 0.0]])
            .expect("HDR palette");
        assert!((live_hdr[0][0] - 30.0).abs() < 1e-3);
        assert!((live_hdr[0][1] - 16.58).abs() < 1e-3);
        let eff_hdr = effective_hdr_bulb_palette(&live_hdr);
        assert_eq!(eff_hdr, live_hdr);

        // 2. Normalized LDR palettes (e.g. bots or style-name fallback) get boosted to vanilla HDR bloom.
        let ldr = [[1.0, 0.78, 0.42]; 6];
        let boosted = effective_hdr_bulb_palette(&ldr);
        assert!((boosted[0][0] - HELD_STRINGLIGHT_DEFAULT_HDR_BOOST).abs() < 1e-3);
        assert!(boosted[0][1] > 15.0 && boosted[0][2] > 8.0);

        // 3. StringLight & Neon derive exact vanilla PointLight (150 intensity, 1000 radius, 86.4 source radius).
        let sl_glow = derive_held_glow_light_spec(
            HeldItemKind::StringLight,
            Some(PATH_HELD_CABLE_SK),
            Some(&live_hdr),
            false,
        )
        .expect("StringLight must emit PointLight glow");
        assert_eq!(sl_glow.intensity, HELD_CABLE_POINT_LIGHT_INTENSITY);
        assert_eq!(sl_glow.attenuation_radius, HELD_CABLE_POINT_LIGHT_RADIUS);
        assert_eq!(sl_glow.source_radius, HELD_CABLE_POINT_LIGHT_SOURCE_RADIUS);
        assert!((sl_glow.color[0] - 1.0).abs() < 1e-3);
        assert!(sl_glow.color[1] > 0.5 && sl_glow.color[2] < 0.1);

        let neon_glow = derive_held_glow_light_spec(
            HeldItemKind::Neon,
            Some(PATH_HELD_CABLE_SK),
            None,
            true,
        )
        .expect("Neon must emit magenta-pink PointLight glow");
        assert_eq!(neon_glow.intensity, HELD_CABLE_POINT_LIGHT_INTENSITY);
        assert!(neon_glow.color[0] > 0.9 && neon_glow.color[1] < 0.25 && neon_glow.color[2] > 0.8);

        // 4. Emissive props emit colored PointLight glow; non-emissive props/Garland/Tinsel/Scissors/Empty stay OFF.
        for em_mesh in [
            "/Game/Meshes/Decorations/ValentinesLunar/HeartNeon.HeartNeon",
            "/Game/Blueprints/Decorations/Props/TreeLight02/SM_TreeLight.SM_TreeLight",
            "/Game/ChristmasMarket/Meshes/SM_TreeLight.SM_TreeLight",
            "/Game/Blueprints/Decorations/Props/CandyCane/CandyCaneGlow.CandyCaneGlow",
            "/Game/ChristmasMarket/Meshes/SM_StarLight.SM_StarLight",
            "/Game/ChristmasMarket/Meshes/SM_Snowflake.SM_Snowflake",
            "/Game/Meshes/SM_OrnamentLight.SM_OrnamentLight",
            "/Game/Blueprints/Decorations/Props/Lantern/LanternFix.LanternFix",
            "/Game/Meshes/Decorations/Star/Star.Star",
            "/Game/Meshes/Meshes/menorah.menorah",
        ] {
            let g = derive_held_glow_light_spec(HeldItemKind::Prop, Some(em_mesh), None, false)
                .unwrap_or_else(|| panic!("expected glow for {em_mesh}"));
            assert_eq!(g.intensity, HELD_PROP_POINT_LIGHT_INTENSITY);
        }
        // LanternLarge (used by DS_StringLight_LanternLarge & DS_Ornament_LunarLantern) classifies as Prop
        // and emits full cable-strength warm lantern glow (150.0 / 1000.0).
        assert_eq!(
            classify_held_style(
                "Item_LanternLarge_C",
                "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_LanternLarge.DS_StringLight_LanternLarge",
                &[],
            ),
            HeldItemKind::Prop
        );
        let ll_glow = derive_held_glow_light_spec(
            HeldItemKind::Prop,
            Some("/Game/Meshes/Decorations/ValentinesLunar/Lantern/LanternLarge.LanternLarge"),
            None,
            false,
        )
        .expect("LanternLarge glow");
        assert_eq!(ll_glow.intensity, HELD_CABLE_POINT_LIGHT_INTENSITY);
        assert!(derive_held_glow_light_spec(HeldItemKind::Garland, Some(PATH_ITEM_MESH_TINSEL), None, false).is_none());
        assert!(derive_held_glow_light_spec(HeldItemKind::Tinsel, Some(PATH_ITEM_MESH_TINSEL), None, false).is_none());
        assert!(derive_held_glow_light_spec(HeldItemKind::Scissors, Some(PATH_SCISSORS_MESH), None, false).is_none());
        assert!(derive_held_glow_light_spec(HeldItemKind::Empty, None, None, false).is_none());
        assert!(derive_held_glow_light_spec(
            HeldItemKind::Prop,
            Some("/Game/Meshes/SM_Snowman_02.SM_Snowman_02"),
            None,
            false,
        ).is_none());

        // 5. Wire reception preserves HDR bulb_palette (> 1.0) and reports held_glow_active = true.
        let mut guest = ProxySyncManager::default();
        guest.set_session(true, 1, true, None);
        guest.set_local_zone_state("School", true, false, false, None);
        let msg = NetMessage::PlayerHeldItem {
            peer_id: HOST_PEER_ID,
            kind: HeldItemKind::StringLight,
            mesh_path: Some(PATH_HELD_CABLE_SK.to_string()),
            socket_name: "LeftHand".to_string(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.64, 0.64, 0.64],
            bulb_palette: Some(live_hdr),
            is_neon: false,
            mat_overrides: Vec::new(),
        };
        assert!(guest.on_net_message(None, HOST_PEER_ID, &msg));
        let peer_hdr = guest.peers.get(&HOST_PEER_ID).unwrap().held_item.bulb_palette.unwrap();
        assert!((peer_hdr[0][0] - 30.0).abs() < 1e-3, "wire receive must preserve HDR radiance");
        assert!(guest.snapshot().peers[0].held_glow_active);
        assert!(PATH_MAT_INVIS.starts_with("/Engine/Engine_MI_Shaders/"));
    }

    #[test]
    fn held_garland_tinsel_and_glow_off_transitions() {
        let mut guest = ProxySyncManager::default();
        guest.set_session(true, 1, true, None);
        guest.set_local_zone_state("School", true, false, false, None);

        // Garland uses ItemMesh_Tinsel + M_Garland and keeps PointLight glow OFF.
        assert_eq!(
            default_garland_or_tinsel_material(
                HeldItemKind::Garland,
                "BP_Item_Cable_Garland_C",
                "/Game/Blueprints/DecorationData/Cables/DS_Cable_Garland.DS_Cable_Garland",
                &[],
            ),
            PATH_MAT_GARLAND
        );
        assert_eq!(
            default_garland_or_tinsel_material(
                HeldItemKind::Tinsel,
                "BP_Item_Cable_Tinsel_C",
                "/Game/Blueprints/DecorationData/Cables/DS_Cable_Tinsel.DS_Cable_Tinsel",
                &[],
            ),
            PATH_MAT_TINSEL
        );
        assert_eq!(
            default_garland_or_tinsel_material(
                HeldItemKind::Tinsel,
                "BP_Item_Cable_Tinsel_Gold_C",
                "/Game/Blueprints/DecorationData/Cables/DS_Cable_TinselGold.DS_Cable_TinselGold",
                &[],
            ),
            PATH_MAT_TINSEL_GOLD
        );
        assert_eq!(
            classify_held_style(
                "BP_Item_Cable_Tinsel_Gold_C",
                "/Game/Blueprints/DecorationData/Cables/DS_Cable_TinselGold.DS_Cable_TinselGold",
                &[],
            ),
            HeldItemKind::Tinsel
        );
        let garland_msg = NetMessage::PlayerHeldItem {
            peer_id: HOST_PEER_ID,
            kind: HeldItemKind::Garland,
            mesh_path: Some(PATH_ITEM_MESH_TINSEL.to_string()),
            socket_name: "LeftHand".to_string(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.6, 0.6, 0.6],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: vec![
                (0, PATH_MAT_GARLAND.to_string()),
                (1, PATH_MAT_GARLAND.to_string()),
            ],
        };
        assert!(guest.on_net_message(None, HOST_PEER_ID, &garland_msg));
        let p = &guest.snapshot().peers[0];
        assert_eq!(p.held_mesh_path.as_deref(), Some(PATH_ITEM_MESH_TINSEL));
        assert!(!p.held_glow_active);

        // Switching to emissive NeonHeart turns held_glow_active ON; switching to Empty turns it OFF.
        let heart_msg = NetMessage::PlayerHeldItem {
            peer_id: HOST_PEER_ID,
            kind: HeldItemKind::Prop,
            mesh_path: Some("/Game/Meshes/Decorations/ValentinesLunar/HeartNeon.HeartNeon".to_string()),
            socket_name: "RightHand".to_string(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.5, 0.5, 0.5],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        };
        assert!(guest.on_net_message(None, HOST_PEER_ID, &heart_msg));
        assert!(guest.snapshot().peers[0].held_glow_active);

        let empty_msg = NetMessage::PlayerHeldItem {
            peer_id: HOST_PEER_ID,
            kind: HeldItemKind::Empty,
            mesh_path: None,
            socket_name: "RightHand".to_string(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [1.0, 1.0, 1.0],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        };
        assert!(guest.on_net_message(None, HOST_PEER_ID, &empty_msg));
        assert!(!guest.snapshot().peers[0].held_glow_active);
    }

    #[test]
    fn held_lantern_large_skips_unattached_world_transform_rotation() {
        // Unattached physics-constrained `Item_LanternLarge_C` (`GetAttachSocketName == None`)
        // must NOT leak world-space Euler angles into hand-local `rel_rot`.
        assert!(!should_sample_root_relative_transform(None));
        assert!(!should_sample_root_relative_transform(Some("")));
        assert!(!should_sample_root_relative_transform(Some("None")));
        assert!(!should_sample_root_relative_transform(Some(" none ")));
        assert!(should_sample_root_relative_transform(Some("RightHand")));
        assert!(should_sample_root_relative_transform(Some("LeftHand")));
        let ll_glow = derive_held_glow_light_spec(
            HeldItemKind::Prop,
            Some("/Game/Meshes/Decorations/ValentinesLunar/Lantern/LanternLarge.LanternLarge"),
            None,
            false,
        )
        .expect("LanternLarge must keep full cable-strength glow");
        assert_eq!(ll_glow.intensity, HELD_CABLE_POINT_LIGHT_INTENSITY);
    }

    #[test]
    fn held_snowflake_prefers_right_hand_mesh_and_emissive_street_led() {
        // `DS_Prop_Snowflake` must prefer RightHand-pivoted `SnowFlake.SnowFlake` over
        // LeftHand marketplace `SM_Snowflake.SM_Snowflake` while keeping `eq_found` for other props.
        let sf_style =
            "/Game/Blueprints/Decorations/Props/Snowflake/DS_Prop_Snowflake.DS_Prop_Snowflake";
        let sf_eq = "/Game/ChristmasMarket/Meshes/SM_Snowflake.SM_Snowflake";
        let sf_hand = "/Game/Blueprints/Decorations/Props/Snowflake/SnowFlake.SnowFlake";
        assert!(should_prefer_hand_decoration_mesh(
            sf_style,
            Some(sf_eq),
            Some(sf_hand),
        ));
        assert!(!should_prefer_hand_decoration_mesh(
            sf_style,
            Some(sf_eq),
            None,
        ));
        assert!(!should_prefer_hand_decoration_mesh(
            "/Game/Blueprints/Decorations/Props/TreeLight02/DS_Prop_TreeLight02.DS_Prop_TreeLight02",
            Some("/Game/Blueprints/Decorations/Props/TreeLight02/SM_TreeLight.SM_TreeLight"),
            Some("/Game/Blueprints/Decorations/Props/TreeLight02/SM_TreeLight.SM_TreeLight"),
        ));
        assert!(!should_prefer_hand_decoration_mesh(
            "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern",
            Some("/Game/Meshes/Decorations/ValentinesLunar/Lantern/LanternLarge.LanternLarge"),
            Some("/Game/Meshes/Decorations/ValentinesLunar/Lantern/LanternLarge.LanternLarge"),
        ));

        // `SnowFlake.SnowFlake` + `MI_StreetLED` retains cyan-blue PointLight glow and valid override.
        let sf_glow = derive_held_glow_light_spec(HeldItemKind::Prop, Some(sf_hand), None, false)
            .expect("SnowFlake.SnowFlake must emit cyan-blue PointLight glow");
        assert_eq!(sf_glow.intensity, HELD_PROP_POINT_LIGHT_INTENSITY);
        assert!(sf_glow.color[2] > 0.9 && sf_glow.color[1] > 0.8);
        assert!(is_valid_held_mat_overrides(&[(
            0,
            PATH_MAT_STREET_LED.to_string(),
        )]));
    }

    #[test]
    fn proxy_tether_hand_origin_prefers_live_socket_and_uses_waist_fallback() {
        // Cables / Neon anchor to RightHand (matching live vanilla `EndSphere` @ 0.13 cm).
        assert_eq!(
            preferred_tether_hand_socket("LeftHand", HeldItemKind::Neon),
            "RightHand"
        );
        assert_eq!(
            preferred_tether_hand_socket("", HeldItemKind::StringLight),
            "RightHand"
        );
        assert_eq!(
            preferred_tether_hand_socket("RightHand", HeldItemKind::StringLight),
            "RightHand"
        );
        assert_eq!(
            preferred_tether_hand_socket("RightHand", HeldItemKind::Prop),
            "RightHand"
        );
        assert_eq!(
            preferred_tether_hand_socket("LeftHand", HeldItemKind::Prop),
            "LeftHand"
        );

        let mut proxies = ProxySyncManager::default();
        proxies.set_session(true, HOST_PEER_ID, true, None);
        proxies.set_local_zone_state("School", true, false, false, None);
        let mut out = Vec::new();
        proxies.on_peer_connected(1, &mut out);
        proxies.set_peer_zone(1, "School", true, None);
        let pose = NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: hash_location_id("School"),
            pos: [-2752.0, 810.0, -105.0],
            yaw_i16: yaw_deg_to_i16(0.0),
            vel: [0; 3],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        });
        assert!(proxies.on_net_message(None, 1, &pose));
        let mut outfits = crate::sync::outfits::OutfitSyncManager::default();
        proxies.tick(None, 0.05, &mut outfits, &mut out);

        // Without live skeletal socket, fallback sits at waist height (z - 10), never above head (+58).
        let fb = proxies
            .peer_throw_hand_origin(1, "School")
            .expect("waist fallback hand origin");
        assert!((fb[0] - (-2724.0)).abs() < 0.5, "fb x={}", fb[0]);
        assert!((fb[1] - 810.0).abs() < 0.5, "fb y={}", fb[1]);
        assert!((fb[2] - (-115.0)).abs() < 0.5, "fb z={}", fb[2]);

        // Valid live skeletal socket position overrides fallback directly.
        let sock = [-2790.0, 835.0, -115.3];
        proxies.set_peer_cached_hand_world_pos_for_test(1, Some(sock));
        assert_eq!(proxies.peer_throw_hand_origin(1, "School"), Some(sock));

        // Implausibly distant or origin socket position falls back safely to waist height.
        proxies.set_peer_cached_hand_world_pos_for_test(1, Some([0.0, 0.0, 0.0]));
        assert_eq!(proxies.peer_throw_hand_origin(1, "School"), Some(fb));
        proxies.set_peer_cached_hand_world_pos_for_test(1, Some([-2000.0, 810.0, -115.0]));
        assert_eq!(proxies.peer_throw_hand_origin(1, "School"), Some(fb));
    }

    #[test]
    fn effective_remote_held_pose_applies_compact_draped_coil_only_to_skeletal_cables() {
        let neon = HeldItemVisualState {
            kind: HeldItemKind::Neon,
            mesh_path: Some(PATH_HELD_CABLE_SK.to_string()),
            socket_name: "LeftHand".to_string(),
            rel_pos: [0.0; 3],
            rel_rot: [0.0; 3],
            rel_scale: [0.639, 0.639, 0.639],
            bulb_palette: None,
            is_neon: true,
            mat_overrides: Vec::new(),
        };
        let (pos, rot, scl) = effective_remote_held_pose(true, &neon, 10.0);
        assert_eq!(pos, [-19.0, -16.0, -7.0]);
        assert_eq!(scl, [0.34, 0.34, 0.60]);
        assert_eq!(pos, HELD_CABLE_REL_POS);
        assert_eq!(scl, HELD_CABLE_REL_SCALE);
        assert!(scl[0] < scl[2] && scl[1] < scl[2], "draped coil must narrow X/Y relative to vertical hang Z");
        assert!((rot[0] - (HELD_CABLE_REL_ROT[0] + 3.5)).abs() < 1e-4);

        let sl = HeldItemVisualState { kind: HeldItemKind::StringLight, is_neon: false, ..neon.clone() };
        let (sl_pos, _, sl_scl) = effective_remote_held_pose(true, &sl, 0.0);
        assert_eq!(sl_pos, HELD_CABLE_REL_POS);
        assert_eq!(sl_scl, HELD_CABLE_REL_SCALE);

        // Static meshes (Tinsel, Props, Ornaments, Scissors) preserve their exact sampled transforms.
        let prop = HeldItemVisualState {
            kind: HeldItemKind::Prop,
            mesh_path: Some(PATH_PROP_STAR_MESH.to_string()),
            socket_name: "RightHand".to_string(),
            rel_pos: [1.0, 2.0, 3.0],
            rel_rot: [4.0, 5.0, 6.0],
            rel_scale: [0.6, 0.6, 0.6],
            bulb_palette: None,
            is_neon: false,
            mat_overrides: Vec::new(),
        };
        let (p_pos, p_rot, p_scl) = effective_remote_held_pose(false, &prop, 10.0);
        assert_eq!(p_pos, [1.0, 2.0, 3.0]);
        assert_eq!(p_rot, [4.0, 5.0, 6.0]);
        assert_eq!(p_scl, [0.6, 0.6, 0.6]);
    }

    #[test]
    fn offhand_bulb_spec_and_primary_hdr_color_selection() {
        assert_eq!(
            derive_offhand_bulb_spec(HeldItemKind::StringLight, false, true),
            OffhandBulbSpec::StringLight
        );
        assert_eq!(
            derive_offhand_bulb_spec(HeldItemKind::Neon, true, true),
            OffhandBulbSpec::Neon
        );
        assert_eq!(
            derive_offhand_bulb_spec(HeldItemKind::StringLight, true, true),
            OffhandBulbSpec::Neon
        );
        // Static lanterns and non-cable items omit the RightHand piece.
        assert_eq!(
            derive_offhand_bulb_spec(HeldItemKind::StringLight, false, false),
            OffhandBulbSpec::None
        );
        for kind in [
            HeldItemKind::Empty,
            HeldItemKind::Scissors,
            HeldItemKind::Garland,
            HeldItemKind::Tinsel,
            HeldItemKind::Prop,
            HeldItemKind::Ornament,
        ] {
            assert_eq!(derive_offhand_bulb_spec(kind, false, true), OffhandBulbSpec::None);
            assert_eq!(derive_offhand_bulb_spec(kind, false, false), OffhandBulbSpec::None);
        }

        let live_hdr = [
            [25.0, 0.0076, 0.9551],
            [16.67, 15.64, 5.83],
            [0.0, 18.82, 3.63],
            [0.0, 17.07, 20.18],
            [24.78, 2.06, 0.10],
            [25.0, 0.0, 0.0],
        ];
        let prim = primary_offhand_bulb_hdr_color(None, Some(&live_hdr));
        assert!((prim[0] - 25.0).abs() < 1e-3);
        assert!((prim[1] - 0.0076).abs() < 1e-3);

        // LDR / missing palette is boosted to vanilla HDR radiance.
        let fallback_prim = primary_offhand_bulb_hdr_color(None, None);
        assert!(fallback_prim[0] >= 10.0);

        // Scaled to match vanilla held ISM bulb and neon cable sphere dimensions.
        assert_eq!(offhand_bulb_rel_scale(OffhandBulbSpec::StringLight), [0.42, 0.42, 0.42]);
        assert_eq!(offhand_bulb_rel_scale(OffhandBulbSpec::Neon), [0.60, 0.60, 0.60]);
        assert_eq!(offhand_bulb_rel_scale(OffhandBulbSpec::None), [1.0, 1.0, 1.0]);
    }

    #[test]
    fn local_flight_mode_persists_across_reset_and_drives_pose_and_sparkles() {
        let mut mgr = ProxySyncManager::default();
        let mut outfits = crate::sync::outfits::OutfitSyncManager::default();
        let mut out = Vec::new();

        // Off mode blocks toggle.
        assert!(!mgr.request_toggle_local_flight(Some(true)));
        mgr.tick(None, 0.05, &mut outfits, &mut out);
        assert!(!mgr.is_local_flying());

        // Gold mode persists across session reset/leave and emits pose flight_sparkle.
        mgr.set_local_flight_mode(FlightMode::Gold, None);
        mgr.set_session(true, 1, true, None);
        mgr.set_local_zone_state("TutHome", true, false, false, None);
        mgr.local_pos = Some([100.0, 200.0, 300.0]);
        assert!(mgr.request_toggle_local_flight(Some(true)));
        for _ in 0..8 {
            mgr.tick(None, 0.08, &mut outfits, &mut out);
        }
        let (flying, boosting, sparkles) = mgr.local_flight_stats();
        assert!(flying);
        assert!(!boosting);
        assert!(sparkles > 0 && sparkles <= flight::LOCAL_SPARKLE_POOL_SIZE);

        let pose = mgr.build_local_pose([100.0, 200.0, 300.0]);
        assert_ne!(pose.flags & pose_flags::IS_FLYING, 0);
        assert_eq!(pose.flight_sparkle, FlightMode::Gold.to_pose_sparkle_u8());

        // Switching to Silver while hovering triggers an immediate pose emit.
        out.clear();
        mgr.set_local_flight_mode(FlightMode::Silver, None);
        mgr.tick(None, 0.05, &mut outfits, &mut out);
        assert!(mgr.is_local_flying());
        let silver_pose = out.iter().find_map(|(_, m)| match m {
            NetMessage::PlayerPose(p) => Some(p),
            _ => None,
        });
        assert_eq!(
            silver_pose.map(|p| p.flight_sparkle),
            Some(FlightMode::Silver.to_pose_sparkle_u8())
        );

        // Plain mode keeps flying but clears active sparkles.
        mgr.set_local_flight_mode(FlightMode::Plain, None);
        mgr.tick(None, 0.05, &mut outfits, &mut out);
        let (flying, _, sparkles) = mgr.local_flight_stats();
        assert!(flying);
        assert_eq!(sparkles, 0);

        // Reset preserves personal flight_mode preference while disengaging active flight.
        mgr.reset(None);
        assert!(!mgr.is_local_flying());
        assert_eq!(mgr.local_flight_mode(), FlightMode::Plain);
        assert_eq!(mgr.local_flight_stats().2, 0);

        // Off mode immediately disengages.
        mgr.set_local_flight_mode(FlightMode::Off, None);
        assert!(!mgr.is_local_flying());
        assert!(!mgr.request_toggle_local_flight(None));
    }

    #[test]
    fn remote_pose_flight_sparkle_drives_remote_pool_and_clears_on_land_or_hide() {
        let mut mgr = ProxySyncManager::default();
        let mut outfits = crate::sync::outfits::OutfitSyncManager::default();
        let mut out = Vec::new();
        let zone_hash = hash_location_id("TutHome");

        mgr.set_session(true, 0, true, None);
        mgr.set_local_zone_state("TutHome", true, false, false, None);
        mgr.set_peer_zone(1, "TutHome", true, None);

        let rgb_pose = NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: zone_hash,
            pos: [50.0, 50.0, 220.0],
            yaw_i16: 0,
            vel: [300, 0, 0],
            flags: pose_flags::IS_FLYING | pose_flags::IS_FLIGHT_BOOST,
            aim_pitch_i8: 0,
            flight_sparkle: FlightMode::Rgb.to_pose_sparkle_u8(),
        });
        assert!(mgr.on_net_message(None, 1, &rgb_pose));
        for _ in 0..8 {
            mgr.tick(None, 0.08, &mut outfits, &mut out);
        }
        let remote_count = mgr.peers.get(&1).unwrap().flight_sparkles.active_count();
        assert!(remote_count > 0 && remote_count <= flight::REMOTE_SPARKLE_POOL_SIZE);

        // Switching remote peer sparkle mode to Plain clears its pool immediately.
        let plain_pose = NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: zone_hash,
            pos: [50.0, 50.0, 220.0],
            yaw_i16: 0,
            vel: [300, 0, 0],
            flags: pose_flags::IS_FLYING,
            aim_pitch_i8: 0,
            flight_sparkle: FlightMode::Plain.to_pose_sparkle_u8(),
        });
        assert!(mgr.on_net_message(None, 1, &plain_pose));
        mgr.tick(None, 0.12, &mut outfits, &mut out);
        assert_eq!(mgr.peers.get(&1).unwrap().flight_sparkles.active_count(), 0);

        // Re-enable Gold, then hide proxy in scene -> pool clears immediately.
        let gold_pose = NetMessage::PlayerPose(PlayerPose {
            peer_id: 1,
            location_id_hash: zone_hash,
            pos: [50.0, 50.0, 220.0],
            yaw_i16: 0,
            vel: [0, 0, 0],
            flags: pose_flags::IS_FLYING,
            aim_pitch_i8: 0,
            flight_sparkle: FlightMode::Gold.to_pose_sparkle_u8(),
        });
        assert!(mgr.on_net_message(None, 1, &gold_pose));
        for _ in 0..6 {
            mgr.tick(None, 0.10, &mut outfits, &mut out);
        }
        assert!(mgr.peers.get(&1).unwrap().flight_sparkles.active_count() > 0);

        mgr.set_local_zone_state("TutHome", true, true, false, None);
        mgr.tick(None, 0.05, &mut outfits, &mut out);
        assert_eq!(mgr.peers.get(&1).unwrap().flight_sparkles.active_count(), 0);
    }
}
