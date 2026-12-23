//! TOML configuration schemas (`config.toml`, `controls.toml`) and Co-op Save Catalog.
//!
//! Defaults follow the approved autonomous plan:
//! - Co-op: `MaxPlayers=4 (2..8)`, `TravelMode=FreeRoam`, `CutsceneSkipMode=Unanimous`,
//!   `HeadBounce=On`, `Nametags=On`, `Privacy=FriendsOnly`, `LanPort=27777`, `LanBeaconPort=27778`.
//! - Controls: `Platform=Auto`, `NintendoSwapAB=Off`, 4-way Look Invert=`Off`,
//!   Toggles=`Hold/Off`, `ScissorHoldSec=0.50` (clamped `0.15..=1.0`).

use crate::messages::{CutsceneSkipMode, FlightMode, LobbyPrivacy, TravelMode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CONFIG_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_LAN_PORT: u16 = 27777;
pub const DEFAULT_LAN_BEACON_PORT: u16 = 27778;

/// Main co-op mod settings persisted at `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoopConfig {
    pub schema_version: u32,
    pub max_players: u8,
    pub lobby_privacy: LobbyPrivacy,
    pub travel_mode: TravelMode,
    pub cutscene_skip_mode: CutsceneSkipMode,
    pub head_bounce: bool,
    pub nametags: bool,
    pub allow_drop_in: bool,
    pub lan_port: u16,
    pub lan_beacon_port: u16,
    pub active_coop_slot: Option<String>,
    #[serde(default)]
    pub flight_mode: FlightMode,
}

impl Default for CoopConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            max_players: 4,
            lobby_privacy: LobbyPrivacy::FriendsOnly,
            travel_mode: TravelMode::FreeRoam,
            cutscene_skip_mode: CutsceneSkipMode::Unanimous,
            head_bounce: true,
            nametags: true,
            allow_drop_in: true,
            lan_port: DEFAULT_LAN_PORT,
            lan_beacon_port: DEFAULT_LAN_BEACON_PORT,
            active_coop_slot: None,
            flight_mode: FlightMode::Off,
        }
    }
}

impl CoopConfig {
    /// Clamps numeric fields to legal bounds (`max_players` in `2..=8`).
    pub fn sanitize(&mut self) {
        self.schema_version = CONFIG_SCHEMA_VERSION;
        self.max_players = self.max_players.clamp(2, 8);
        if self.lan_port == 0 {
            self.lan_port = DEFAULT_LAN_PORT;
        }
        if self.lan_beacon_port == 0 {
            self.lan_beacon_port = DEFAULT_LAN_BEACON_PORT;
        }
    }

    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    pub fn from_toml_str(s: &str) -> Result<Self, toml::de::Error> {
        let mut cfg: Self = toml::from_str(s)?;
        cfg.sanitize();
        Ok(cfg)
    }
}

/// Prompt icon platform selector (`Auto | KBM | Xbox | PlayStation | Nintendo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PromptPlatform {
    Auto,
    #[serde(rename = "KBM")]
    Kbm,
    Xbox,
    PlayStation,
    Nintendo,
}

impl Default for PromptPlatform {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SprintMode {
    Hold,
    Toggle,
    ToggleAutoStop,
}

impl Default for SprintMode {
    fn default() -> Self {
        Self::Hold
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoldToggleMode {
    Hold,
    Toggle,
}

impl Default for HoldToggleMode {
    fn default() -> Self {
        Self::Hold
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CutsceneSkipInputMode {
    Hold,
    SinglePress,
}

impl Default for CutsceneSkipInputMode {
    fn default() -> Self {
        Self::Hold
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptsConfig {
    pub platform: PromptPlatform,
    pub nintendo_ab_swap: bool,
}

impl Default for PromptsConfig {
    fn default() -> Self {
        Self {
            platform: PromptPlatform::Auto,
            nintendo_ab_swap: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LookConfig {
    pub mouse_invert_y: bool,
    pub mouse_invert_x: bool,
    pub controller_invert_y: bool,
    pub controller_invert_x: bool,
    pub invert_25d_stick_cursor: bool,
}

impl Default for LookConfig {
    fn default() -> Self {
        Self {
            mouse_invert_y: false,
            mouse_invert_x: false,
            controller_invert_y: false,
            controller_invert_x: false,
            invert_25d_stick_cursor: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccessibilityConfig {
    pub sprint_mode: SprintMode,
    pub aim_mode: HoldToggleMode,
    pub tips_mode: HoldToggleMode,
    pub cutscene_skip_mode: CutsceneSkipInputMode,
    pub scissor_hold_seconds: f32,
    pub throw_adjust_toggle: bool,
    pub auto_swap_conflicts: bool,
}

impl Default for AccessibilityConfig {
    fn default() -> Self {
        Self {
            sprint_mode: SprintMode::Hold,
            aim_mode: HoldToggleMode::Hold,
            tips_mode: HoldToggleMode::Hold,
            cutscene_skip_mode: CutsceneSkipInputMode::Hold,
            scissor_hold_seconds: 0.50,
            throw_adjust_toggle: false,
            auto_swap_conflicts: false,
        }
    }
}

/// Isolated controls & accessibility config (`%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\controls.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlsConfig {
    pub schema_version: u32,
    pub prompts: PromptsConfig,
    pub look: LookConfig,
    pub accessibility: AccessibilityConfig,
    /// Map of IMC name (e.g. `"IMC_HolidayDefault"`) -> (`"<ActionName>:<SlotId>"` -> UE `FKey` name).
    pub bindings: BTreeMap<String, BTreeMap<String, String>>,
}

impl Default for ControlsConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            prompts: PromptsConfig::default(),
            look: LookConfig::default(),
            accessibility: AccessibilityConfig::default(),
            bindings: BTreeMap::new(),
        }
    }
}

impl ControlsConfig {
    pub fn sanitize(&mut self) {
        self.schema_version = CONFIG_SCHEMA_VERSION;
        if !self.accessibility.scissor_hold_seconds.is_finite() {
            self.accessibility.scissor_hold_seconds = 0.50;
        }
        self.accessibility.scissor_hold_seconds =
            self.accessibility.scissor_hold_seconds.clamp(0.15, 1.0);
    }

    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    pub fn from_toml_str(s: &str) -> Result<Self, toml::de::Error> {
        let mut cfg: Self = toml::from_str(s)?;
        cfg.sanitize();
        Ok(cfg)
    }
}

/// Metadata entry for an isolated Co-op campaign slot (`SaveGames/Coop/coop_catalog.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoopSlotMeta {
    pub campaign_id: String,
    pub display_name: String,
    pub host_steam_id: u64,
    pub host_name: String,
    pub last_played_unix_sec: u64,
    pub current_location: String,
    pub unlocked_locations_count: u32,
    pub cloned_from_solo: bool,
}

/// Catalog of all local Co-op campaign slots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoopCatalog {
    pub schema_version: u32,
    pub slots: Vec<CoopSlotMeta>,
}
