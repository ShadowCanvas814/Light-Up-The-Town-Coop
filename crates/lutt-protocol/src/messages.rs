//! Complete `NetMessage` enum and domain payloads for 2..8-player *Light Up The Town* co-op.

use crate::wire::Channel;
use crate::{Guid, PeerId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Lobby visibility matching Steam `ELobbyType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LobbyPrivacy {
    Private = 0,
    FriendsOnly = 1,
    Public = 2,
}

impl Default for LobbyPrivacy {
    fn default() -> Self {
        Self::FriendsOnly
    }
}

/// Party zone-travel policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TravelMode {
    FreeRoam,
    FollowHost,
}

impl Default for TravelMode {
    fn default() -> Self {
        Self::FreeRoam
    }
}

/// Cutscene Vote-to-Skip consensus mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CutsceneSkipMode {
    Unanimous,
    Majority,
    HostOnly,
    Anyone,
}

impl Default for CutsceneSkipMode {
    fn default() -> Self {
        Self::Unanimous
    }
}

/// Host-controlled synced time-of-day lighting preset (`Auto` = neighborhood default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TimeOfDayPreset {
    Auto,
    Day,
    Evening,
    Night,
    Snowy,
}

impl Default for TimeOfDayPreset {
    fn default() -> Self {
        Self::Auto
    }
}

impl TimeOfDayPreset {
    /// Ordered pill list for the Pause `SANDBOX` tab selector.
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Day,
        Self::Evening,
        Self::Night,
        Self::Snowy,
    ];

    /// Uppercase pill label shown in the Pause `SANDBOX` tab.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::Day => "DAY",
            Self::Evening => "EVENING",
            Self::Night => "NIGHT",
            Self::Snowy => "SNOWY",
        }
    }

    /// Human-readable title-case name used in HUD toasts and status banners.
    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Day => "Day",
            Self::Evening => "Evening",
            Self::Night => "Night",
            Self::Snowy => "Snowy",
        }
    }

    /// Canonical lowercase wire/RPC string.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Day => "day",
            Self::Evening => "evening",
            Self::Night => "night",
            Self::Snowy => "snowy",
        }
    }

    /// Parses a case-insensitive preset string (from RPC or UI).
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" | "zone_default" | "zone-default" => Some(Self::Auto),
            "day" | "morning" | "daytime" => Some(Self::Day),
            "evening" | "dusk" | "sunset" => Some(Self::Evening),
            "night" | "nighttime" => Some(Self::Night),
            "snowy" | "snow" | "foggy" => Some(Self::Snowy),
            _ => None,
        }
    }
}

/// Host-authoritative session settings synced live from Pause Menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionConfig {
    pub max_players: u8,
    pub privacy: LobbyPrivacy,
    pub travel_mode: TravelMode,
    pub cutscene_skip_mode: CutsceneSkipMode,
    pub allow_drop_in: bool,
    pub head_bounce_enabled: bool,
    pub free_shopping: bool,
    pub unlimited_lights: bool,
    pub move_speed_pct: u16,
    pub time_of_day: TimeOfDayPreset,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            max_players: 4,
            privacy: LobbyPrivacy::FriendsOnly,
            travel_mode: TravelMode::FreeRoam,
            cutscene_skip_mode: CutsceneSkipMode::Unanimous,
            allow_drop_in: true,
            head_bounce_enabled: true,
            free_shopping: false,
            unlimited_lights: false,
            move_speed_pct: crate::MIN_MOVE_SPEED_PCT,
            time_of_day: TimeOfDayPreset::Auto,
        }
    }
}

impl SessionConfig {
    /// Returns `move_speed_pct` clamped to `MIN_MOVE_SPEED_PCT..=MAX_MOVE_SPEED_PCT` (`100..=200`).
    #[inline]
    pub const fn sanitized_move_speed_pct(&self) -> u16 {
        crate::clamp_move_speed_pct(self.move_speed_pct)
    }
}

/// Per-player local Starlight Flight setting persisted in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FlightMode {
    Off,
    Gold,
    Silver,
    Rgb,
    Plain,
}

impl Default for FlightMode {
    fn default() -> Self {
        Self::Off
    }
}

impl FlightMode {
    pub const ALL: [Self; 5] = [Self::Off, Self::Gold, Self::Silver, Self::Rgb, Self::Plain];

    #[inline]
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    #[inline]
    pub const fn has_sparkles(self) -> bool {
        matches!(self, Self::Gold | Self::Silver | Self::Rgb)
    }

    /// Encodes sparkle style into `PlayerPose::flight_sparkle` (`0`=Plain/Off, `1`=Gold, `2`=Silver, `3`=Rgb).
    #[inline]
    pub const fn to_pose_sparkle_u8(self) -> u8 {
        match self {
            Self::Gold => 1,
            Self::Silver => 2,
            Self::Rgb => 3,
            Self::Off | Self::Plain => 0,
        }
    }

    /// Decodes `PlayerPose::flight_sparkle` into its matching trail mode.
    #[inline]
    pub const fn from_pose_sparkle_u8(code: u8) -> Self {
        match code {
            1 => Self::Gold,
            2 => Self::Silver,
            3 => Self::Rgb,
            _ => Self::Plain,
        }
    }

    /// Cycles `Off -> Gold -> Silver -> Rgb -> Plain -> Off`.
    #[inline]
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::Gold,
            Self::Gold => Self::Silver,
            Self::Silver => Self::Rgb,
            Self::Rgb => Self::Plain,
            Self::Plain => Self::Off,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Gold => "GOLD",
            Self::Silver => "SILVER",
            Self::Rgb => "RGB",
            Self::Plain => "PLAIN",
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Gold => "gold",
            Self::Silver => "silver",
            Self::Rgb => "rgb",
            Self::Plain => "plain",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "false" | "0" => Some(Self::Off),
            "gold" | "on" | "true" | "warm" | "amber" | "1" => Some(Self::Gold),
            "silver" | "ice" | "frost" | "2" => Some(Self::Silver),
            "rgb" | "rainbow" | "chromatic" | "3" => Some(Self::Rgb),
            "plain" | "none" | "clean" | "no_sparkles" | "nosparkles" | "4" => Some(Self::Plain),
            _ => None,
        }
    }
}

/// Host- and moderator-authorized co-op sandbox action requested via `NetMessage::CheatActionReq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheatAction {
    GrantCoins { amount: u32 },
    UnlockAllDecorations,
    UnlockAllOutfits,
    UnlockAllLocations,
    FillCurrentZoneCheer,
    SetFreeShopping { enabled: bool },
    SetUnlimitedLights { enabled: bool },
    SetMoveSpeedMultiplier { scale_pct: u16 },
    SummonAllToSender,
    SetTimeOfDay(TimeOfDayPreset),
}

/// Peer summary synced in `Welcome` and `PeerJoined`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub peer_id: PeerId,
    pub steam_id: u64,
    pub display_name: String,
    pub location_id: String,
    pub load_state: PeerLoadState,
}

/// Streaming state for a peer in `00_MasterLevel1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeerLoadState {
    Loading,
    Settled,
}

/// Packed bitflags for high-frequency `PlayerPose` packets.
pub mod pose_flags {
    pub const IS_FALLING: u8 = 1 << 0;
    pub const IS_SPRINTING: u8 = 1 << 1;
    pub const IS_IN_BIKE: u8 = 1 << 2;
    pub const IS_SCISSOR_MODE: u8 = 1 << 3;
    pub const IS_AIMING: u8 = 1 << 4;
    pub const IS_HIDDEN_IN_SCENE: u8 = 1 << 5;
    pub const IS_FLYING: u8 = 1 << 6;
    pub const IS_FLIGHT_BOOST: u8 = 1 << 7;
}

/// 20-30 Hz character transform/velocity/AnimBP snapshot (Ch 2 unreliable).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerPose {
    pub peer_id: PeerId,
    pub location_id_hash: u32,
    pub pos: [f32; 3],
    pub yaw_i16: i16,
    pub vel: [i16; 3],
    pub flags: u8,
    pub aim_pitch_i8: i8,
    pub flight_sparkle: u8,
}

/// Verified `AnimBP_Holiday` montages replicated on trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnimMontageId {
    Jump,
    FallStart,
    Throw01,
    ThrowVar2,
    ThrowVar3,
    Reload,
    GrabFromBag,
    BumpFwd,
    RunChangeDir180,
    RunStop,
}

/// Held-item classification for cosmetic hand-socket attachment on remote proxies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeldItemKind {
    Empty,
    Scissors,
    StringLight,
    Neon,
    Prop,
    Ornament,
    Garland,
    Tinsel,
}

/// Single clothing slot (`Body = 0`, `Neck = 1`, `Head = 2`) with 3 custom linear RGB colors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutfitSlot {
    pub asset_path: String,
    pub colors: [[f32; 3]; 3],
}

/// Exact non-contiguous UE `Enum_UserAdjustmentType` byte discriminants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum UserAdjustmentType {
    Tension = 0,
    Size = 1,
    Rotation = 2,
    Spacing = 5,
    HangingMeshOrientation = 6,
}

impl UserAdjustmentType {
    pub const fn from_ue_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(Self::Tension),
            1 => Some(Self::Size),
            2 => Some(Self::Rotation),
            5 => Some(Self::Spacing),
            6 => Some(Self::HangingMeshOrientation),
            _ => None,
        }
    }

    pub fn from_ue_enum_name(name: &str) -> Option<Self> {
        let leaf = name.rsplit("::").next().unwrap_or(name);
        match leaf {
            "NewEnumerator0" => Some(Self::Tension),
            "NewEnumerator1" => Some(Self::Size),
            "NewEnumerator2" => Some(Self::Rotation),
            "NewEnumerator5" => Some(Self::Spacing),
            "NewEnumerator6" => Some(Self::HangingMeshOrientation),
            _ => None,
        }
    }

    pub const fn ue_enum_name(self) -> &'static str {
        match self {
            Self::Tension => "Enum_UserAdjustmentType::NewEnumerator0",
            Self::Size => "Enum_UserAdjustmentType::NewEnumerator1",
            Self::Rotation => "Enum_UserAdjustmentType::NewEnumerator2",
            Self::Spacing => "Enum_UserAdjustmentType::NewEnumerator5",
            Self::HangingMeshOrientation => "Enum_UserAdjustmentType::NewEnumerator6",
        }
    }
}

/// Verified `Struct_AdjustmentRawData` payload (6 fields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdjustmentRawData {
    pub float_val: f64,
    pub bool_val: bool,
    pub int_val: i32,
    pub string_val: String,
    pub vector_val: [f64; 3],
    pub validated: bool,
}

/// Wire representation of `Struct_DecorationSaveInfo` (omitting local-only `ActorRef`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecorationRecord {
    pub guid: Guid,
    pub class_path: String,
    pub start_rotation_quat: [f64; 4],
    pub start_translation: [f64; 3],
    pub start_scale: [f64; 3],
    pub end_location: [f64; 3],
    pub length: f64,
    pub parent_guid: Guid,
    pub style_path: String,
    pub adjustments: BTreeMap<UserAdjustmentType, AdjustmentRawData>,
    pub particle_positions: Vec<[f64; 3]>,
    pub rendered_mesh_scale: [f32; 3],
    pub icicle_variant: Option<u8>,
}

/// Decoration mutation operation applied through `ZoneDecDag`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DecEditOp {
    Upsert { record: DecorationRecord, is_throw: bool },
    Delete { cascade_children: bool },
    RefineCurve { particle_positions: Vec<[f64; 3]> },
    ApplyAdjustment { kind: UserAdjustmentType, data: AdjustmentRawData },
}

/// Shop unlock category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PurchaseKind {
    Decoration,
    Clothing,
}

/// Reasons Host may deny a client shop purchase request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PurchaseDenyReason {
    InsufficientCoins,
    AlreadyOwned,
    InvalidAssetPath,
}

/// Tutorial barn progression stages (`TutHome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TutBarnStageKind {
    Confirmed,
    Leaving,
    Walk,
}

/// Complete co-op wire message enum across Channels 0, 1, and 2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum NetMessage {
    // --- Session & Control (Ch 0) ---
    Hello { protocol_version: u16, mod_version: String, steam_id: u64, display_name: String },
    Welcome {
        assigned_peer_id: PeerId,
        campaign_id: String,
        host_location_id: String,
        config: SessionConfig,
        peers: Vec<PeerInfo>,
    },
    SessionConfigSync(SessionConfig),
    PeerJoined(PeerInfo),
    PeerLeft { peer_id: PeerId, reason: String },
    Kicked { banned: bool, reason: String },
    Ping { seq: u32, client_time_ms: u64 },
    Pong { seq: u32, client_time_ms: u64, host_time_ms: u64 },
    HostMigrated { new_host_peer_id: PeerId, new_host_steam_id: u64 },
    AdminPermissionsSync { admin_peers: Vec<PeerId> },
    CheatActionReq { action: CheatAction },

    // --- Save Bootstrap Transfer (Ch 1) ---
    SaveBundleChunk {
        transfer_id: u32,
        campaign_id: String,
        file_name: String,
        chunk_index: u16,
        total_chunks: u16,
        compressed_bytes: Vec<u8>,
    },

    // --- Player Kinematics, Cosmetics & Bounce Pads ---
    PlayerPose(PlayerPose),
    PlayerAnimEvent { peer_id: PeerId, location_id_hash: u32, montage: AnimMontageId, play_rate: f32 },
    PlayerHeldItem {
        peer_id: PeerId,
        kind: HeldItemKind,
        mesh_path: Option<String>,
        socket_name: String,
        rel_pos: [f32; 3],
        rel_rot: [f32; 3],
        rel_scale: [f32; 3],
        bulb_palette: Option<[[f32; 3]; 6]>,
        is_neon: bool,
        mat_overrides: Vec<(u8, String)>,
    },
    PlayerOutfit { peer_id: PeerId, slots: [Option<OutfitSlot>; 3] },
    WorldBouncePad { location_id_hash: u32, pad_pos_cm: [i32; 3] },
    PlayerHeldTether {
        peer_id: PeerId,
        active: bool,
        zone_id: String,
        style_asset_path: String,
        anchor_pos: [f32; 3],
        palette: [u32; 6],
    },

    // --- Decorations & Zone Catch-Up (Ch 1) ---
    DecHeldLock { peer_id: PeerId, location_id: String, held_guid: Option<Guid> },
    DecEditReq { location_id: String, guid: Guid, op: DecEditOp },
    DecEditCommit { location_id: String, zone_rev: u64, author_peer: PeerId, guid: Guid, op: DecEditOp },
    ZoneSnapshotBegin { transfer_id: u32, location_id: String, zone_rev: u64, total_records: u32, total_chunks: u16 },
    ZoneSnapshotChunk { transfer_id: u32, chunk_index: u16, data: Vec<u8> },
    ZoneSnapshotEnd { transfer_id: u32, location_id: String, zone_rev: u64 },

    // --- Cheer, Coins, Shops & Campaign Flags (Ch 0) ---
    CheerSync { location_id: String, fraction: f32, visible: bool },
    ZoneCheerCompleted { location_id: String, unlocked_location_id: Option<String> },
    CoinCollected { peer_id: PeerId, coin_guid: Guid },
    CoinLedgerSync { collected: Vec<Guid>, spent: Vec<Guid> },
    PurchaseReq { req_id: u32, item_asset_path: String, kind: PurchaseKind, cost: u32 },
    PurchaseCommit { req_id: u32, buyer_peer: PeerId, item_asset_path: String, kind: PurchaseKind, spent_guids: Vec<Guid> },
    PurchaseDenied { req_id: u32, reason: PurchaseDenyReason },
    CampaignFlagsSync { completed_flags: Vec<String>, unlocked_locations: Vec<String> },

    // --- Streaming & World Triggers (Ch 0) ---
    PeerLocation { peer_id: PeerId, location_id: String, state: PeerLoadState },
    FollowHostWarp { target_location_id: String },
    TutBarnStage { stage: TutBarnStageKind },
    GarageDoorSync { location_id: String, z_cm: f32, open: bool },
    SummonWarp {
        target_location_id: String,
        target_pos: [f32; 3],
        target_yaw: f32,
        sender_peer_id: PeerId,
    },

    // --- Spatial Dialogue & Cutscenes (Ch 0 / Ch 1) ---
    NpcVoiceLine {
        location_id: String,
        seq: u32,
        npc_class: String,
        speaker_is_bean: bool,
        peer_id: PeerId,
        npc_pos: [f32; 3],
        line_id: String,
    },
    CutsceneStart { location_id: String, seq_name: String, skippable: bool },
    CutsceneReady { peer_id: PeerId, seq_name: String },
    CutsceneClock { seq_name: String, time_sec: f32 },
    CutsceneSkipVote { seq_name: String, peer_id: PeerId, voted: bool },
    CutsceneSkipVoteUpdate { seq_name: String, votes_cast: u8, votes_required: u8, voter_peers: Vec<PeerId> },
    CutsceneSkipCommit { seq_name: String },
    CutsceneEnded { seq_name: String },
}

impl NetMessage {
    /// Returns the default delivery channel for this message variant.
    pub fn default_channel(&self) -> Channel {
        match self {
            Self::PlayerPose(_) | Self::WorldBouncePad { .. } | Self::CutsceneClock { .. } => {
                Channel::UnreliableNoDelay
            }
            Self::PlayerHeldTether { active, .. } => {
                if *active {
                    Channel::UnreliableNoDelay
                } else {
                    Channel::ReliableNoNagle
                }
            }
            Self::SaveBundleChunk { .. }
            | Self::PlayerAnimEvent { .. }
            | Self::PlayerHeldItem { .. }
            | Self::PlayerOutfit { .. }
            | Self::DecHeldLock { .. }
            | Self::DecEditReq { .. }
            | Self::DecEditCommit { .. }
            | Self::ZoneSnapshotBegin { .. }
            | Self::ZoneSnapshotChunk { .. }
            | Self::ZoneSnapshotEnd { .. }
            | Self::NpcVoiceLine { .. } => Channel::Reliable,
            _ => Channel::ReliableNoNagle,
        }
    }

    /// Stable 1-byte message type tag written in the 4-byte `FrameHeader`.
    pub fn msg_type_id(&self) -> u8 {
        match self {
            Self::Hello { .. } => 1,
            Self::Welcome { .. } => 2,
            Self::SessionConfigSync(_) => 3,
            Self::PeerJoined(_) => 4,
            Self::PeerLeft { .. } => 5,
            Self::Kicked { .. } => 6,
            Self::Ping { .. } => 7,
            Self::Pong { .. } => 8,
            Self::HostMigrated { .. } => 9,
            Self::SaveBundleChunk { .. } => 10,
            Self::AdminPermissionsSync { .. } => 11,
            Self::CheatActionReq { .. } => 12,
            Self::PlayerPose(_) => 20,
            Self::PlayerAnimEvent { .. } => 21,
            Self::PlayerHeldItem { .. } => 22,
            Self::PlayerOutfit { .. } => 23,
            Self::WorldBouncePad { .. } => 24,
            Self::PlayerHeldTether { .. } => 25,
            Self::DecHeldLock { .. } => 30,
            Self::DecEditReq { .. } => 31,
            Self::DecEditCommit { .. } => 32,
            Self::ZoneSnapshotBegin { .. } => 33,
            Self::ZoneSnapshotChunk { .. } => 34,
            Self::ZoneSnapshotEnd { .. } => 35,
            Self::CheerSync { .. } => 40,
            Self::ZoneCheerCompleted { .. } => 41,
            Self::CoinCollected { .. } => 42,
            Self::CoinLedgerSync { .. } => 43,
            Self::PurchaseReq { .. } => 44,
            Self::PurchaseCommit { .. } => 45,
            Self::PurchaseDenied { .. } => 46,
            Self::CampaignFlagsSync { .. } => 47,
            Self::PeerLocation { .. } => 50,
            Self::FollowHostWarp { .. } => 51,
            Self::TutBarnStage { .. } => 52,
            Self::GarageDoorSync { .. } => 53,
            Self::SummonWarp { .. } => 54,
            Self::NpcVoiceLine { .. } => 60,
            Self::CutsceneStart { .. } => 61,
            Self::CutsceneReady { .. } => 62,
            Self::CutsceneClock { .. } => 63,
            Self::CutsceneSkipVote { .. } => 64,
            Self::CutsceneSkipVoteUpdate { .. } => 65,
            Self::CutsceneSkipCommit { .. } => 66,
            Self::CutsceneEnded { .. } => 67,
        }
    }
}
