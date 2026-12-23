//! Unified Night-Sky Constellation theme tokens, `CoopUiRegistry` (`FWeakObjectPtr` zero-delegate
//! event routing + `LUTT_COOP_*` Save-Pollution Guard), pure-Rust RGBA -> PNG avatar encoder,
//! and UE 5.4.4 UMG / CommonUI bridge helpers for the Co-op UI.

use core::ffi::c_void;
use core::mem::size_of;
use core::sync::atomic::{AtomicU32, Ordering};
use std::collections::HashMap;

use lutt_assets::{COLOR_CONFLICT_CORAL, COLOR_LISTEN_AMBER, COLOR_SUCCESS_MINT};
use lutt_protocol::messages::{CutsceneSkipMode, LobbyPrivacy, TravelMode};
use lutt_protocol::PeerId;
use lutt_ue5::{FLinearColor, FWeakObjectPtr, UObject};
use serde::Serialize;

// ---------------------------------------------------------------------------
// Verified LUTT Asset Paths, Wwise UI SFX & Night-Sky Constellation Palette
// ---------------------------------------------------------------------------

pub const COOP_OPTION_ROW_PREFIX: &str = "LUTT_COOP_";
pub const MOD_OPTION_ROW_PREFIX: &str = "LUTT_MOD_";

pub const PATH_BUTTON_GENERIC: &str =
    "/Game/UserInterface/CommonUI/UI_LUTT_Button_Generic.UI_LUTT_Button_Generic_C";
pub const PATH_ROW_LINE: &str = "/Game/UserInterface/Options/Rows/UI_RowLine.UI_RowLine_C";
pub const PATH_PROMPT_GENERIC: &str =
    "/Game/UserInterface/CommonUI/UI_PromptGeneric.UI_PromptGeneric_C";
pub const PATH_QUICK_MESSAGE: &str =
    "/Game/UserInterface/Misc/UI_QuickMessage.UI_QuickMessage_C";
pub const PATH_SKIP_CUTSCENE_OVERLAY: &str =
    "/Game/UserInterface/Cinematics/UI_SkipCutsceneOverlay.UI_SkipCutsceneOverlay_C";
pub const PATH_MAT_BORDER_TEXTBG: &str =
    "/Game/UserInterface/Materials/M_UI_Border_TextBG.M_UI_Border_TextBG";
pub const PATH_MAT_BORDER_MAPNAME: &str =
    "/Game/UserInterface/Materials/M_UI_Border_MapName.M_UI_Border_MapName";
pub const PATH_FONT_PALLY_BOLD: &str =
    "/Game/UserInterface/Fonts/Pally-Bold_Font.Pally-Bold_Font";
pub const PATH_FONT_PALLY_MEDIUM: &str =
    "/Game/UserInterface/Fonts/Pally-Medium_Font.Pally-Medium_Font";
/// UE5 built-in composite font (`Roboto` + `DroidSansFallback` CJK + `NotoNaskhArabicUI` RTL + `NotoSansThai`).
pub const PATH_FONT_ENGINE_ROBOTO: &str = "/Engine/EngineFonts/Roboto.Roboto";

/// Returns `true` when `text` contains non-Latin script characters (CJK, Kana, Hangul,
/// Arabic, Hebrew, Cyrillic, Greek, Thai, symbols/emoji, etc.) that `Pally-Bold_Font` lacks
/// and that require UE5's built-in composite `/Engine/EngineFonts/Roboto.Roboto` fallback font.
pub fn text_needs_unicode_font(text: &str) -> bool {
    text.chars().any(|c| {
        let u = c as u32;
        u > 0x00FF
            && !matches!(
                c,
                '\u{2013}'
                    | '\u{2014}'
                    | '\u{2018}'
                    | '\u{2019}'
                    | '\u{201C}'
                    | '\u{201D}'
                    | '\u{2022}'
                    | '\u{2026}'
            )
    })
}

fn transliterate_arabic_char(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{0621}' => "'",
        '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0627}' | '\u{0671}' => "a",
        '\u{0624}' | '\u{0648}' => "w",
        '\u{0626}' | '\u{0649}' | '\u{064A}' => "y",
        '\u{0628}' => "b",
        '\u{0629}' | '\u{0647}' => "h",
        '\u{062A}' | '\u{0637}' => "t",
        '\u{062B}' => "th",
        '\u{062C}' => "j",
        '\u{062D}' => "h",
        '\u{062E}' => "kh",
        '\u{062F}' | '\u{0636}' => "d",
        '\u{0630}' => "dh",
        '\u{0631}' => "r",
        '\u{0632}' | '\u{0638}' => "z",
        '\u{0633}' | '\u{0635}' => "s",
        '\u{0634}' => "sh",
        '\u{0639}' => "a",
        '\u{063A}' => "gh",
        '\u{0641}' => "f",
        '\u{0642}' => "q",
        '\u{0643}' => "k",
        '\u{0644}' => "l",
        '\u{0645}' => "m",
        '\u{0646}' => "n",
        '\u{0660}' | '\u{06F0}' => "0",
        '\u{0661}' | '\u{06F1}' => "1",
        '\u{0662}' | '\u{06F2}' => "2",
        '\u{0663}' | '\u{06F3}' => "3",
        '\u{0664}' | '\u{06F4}' => "4",
        '\u{0665}' | '\u{06F5}' => "5",
        '\u{0666}' | '\u{06F6}' => "6",
        '\u{0667}' | '\u{06F7}' => "7",
        '\u{0668}' | '\u{06F8}' => "8",
        '\u{0669}' | '\u{06F9}' => "9",
        // Skip Arabic harakat/diacritics & tatweel cleanly.
        '\u{0640}' | '\u{064B}'..='\u{065F}' | '\u{0670}' => "",
        '\u{0600}'..='\u{06FF}' | '\u{0750}'..='\u{077F}' | '\u{08A0}'..='\u{08FF}'
        | '\u{FB50}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}' => "",
        _ => return None,
    })
}

fn transliterate_hebrew_char(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{05D0}' => "a",
        '\u{05D1}' => "b",
        '\u{05D2}' => "g",
        '\u{05D3}' => "d",
        '\u{05D4}' => "h",
        '\u{05D5}' => "v",
        '\u{05D6}' => "z",
        '\u{05D7}' => "ch",
        '\u{05D8}' | '\u{05EA}' => "t",
        '\u{05D9}' => "y",
        '\u{05DA}' | '\u{05DB}' => "k",
        '\u{05DC}' => "l",
        '\u{05DD}' | '\u{05DE}' => "m",
        '\u{05DF}' | '\u{05E0}' => "n",
        '\u{05E1}' => "s",
        '\u{05E2}' => "a",
        '\u{05E3}' | '\u{05E4}' => "p",
        '\u{05E5}' | '\u{05E6}' => "ts",
        '\u{05E7}' => "q",
        '\u{05E8}' => "r",
        '\u{05E9}' => "sh",
        '\u{0590}'..='\u{05FF}' => "",
        _ => return None,
    })
}

/// Converts text for UE5 Slate `UTextBlock` rendering so glyphs absent from Light Up The Town's
/// cooked `Roboto.uasset` (`Roboto` + `DroidSansFallback`), specifically color Emoji (`U+1F000+`),
/// Emoji dingbats (`✨`), and uncooked RTL scripts (Arabic/Hebrew), so they do not draw missing-glyph
/// replacement diamonds (`U+FFFD`), while keeping Latin, Greek, Cyrillic, and CJK/Kana/Hangul intact.
pub fn format_slate_display_text(raw: &str) -> String {
    if raw.is_ascii() {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for c in raw.chars() {
        let u = c as u32;
        if matches!(c, '\u{1F31F}' | '\u{2728}' | '\u{2B50}' | '\u{1F320}' | '\u{1F4AB}') {
            // JIS X 0208 black star (`U+2605`) is covered by `DroidSansFallback.ufont`.
            out.push('\u{2605}');
            prev_space = false;
            continue;
        }
        if let Some(tr) = transliterate_arabic_char(c).or_else(|| transliterate_hebrew_char(c)) {
            if !tr.is_empty() {
                out.push_str(tr);
                prev_space = false;
            }
            continue;
        }
        // Elide supplementary-plane color emojis, variation selectors, ZWJ, keycap combiners,
        // and unsupported BMP emoji dingbats so Slate never draws `U+FFFD` tofu diamonds.
        if u >= 0x10000
            || matches!(
                c,
                '\u{200D}' | '\u{20E3}' | '\u{FE0E}' | '\u{FE0F}'
            )
            || ((0x2600..=0x27BF).contains(&u) && !matches!(c, '\u{2605}' | '\u{2606}'))
        {
            continue;
        }
        if c == ' ' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        out.push(c);
        prev_space = false;
    }
    out.trim().to_string()
}

pub const SFX_HOVER: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_Hover_TinySnow01.Play_Hover_TinySnow01";
pub const SFX_CLICK: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_Bubble01.Play_UI_Bubble01";
pub const SFX_POP: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_Pop_Tiny.Play_UI_Pop_Tiny";
pub const SFX_OPEN: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_WhooshLight01.Play_UI_WhooshLight01";
pub const SFX_CLOSE: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_WhooshLight02.Play_UI_WhooshLight02";
pub const SFX_TAB: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_PageFlip1.Play_UI_PageFlip1";
pub const SFX_TRASH: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_SnapTrash.Play_UI_SnapTrash";

// Night-Sky Constellation modal geometry (1920x1080 design space, garland-safe insets >=92T/>=78S/>=82B).
pub const MODAL_X: f64 = 70.0;
pub const MODAL_Y: f64 = 40.0;
pub const MODAL_W: f64 = 1780.0;
pub const MODAL_H: f64 = 1000.0;

pub const SAFE_LEFT: f64 = 166.0;
pub const SAFE_RIGHT: f64 = 1632.0;
pub const SAFE_WIDTH: f64 = SAFE_RIGHT - SAFE_LEFT; // 1466.0
pub const SAFE_TOP: f64 = 122.0;
pub const SAFE_BOTTOM: f64 = 890.0;

// Shared Night-Sky linear FLinearColor palette (matching `remap_ui.rs`).
pub const COLOR_SCRIM: FLinearColor = FLinearColor { r: 0.0035, g: 0.0060, b: 0.0135, a: 1.0 };
pub const COLOR_TWILIGHT_CARD: FLinearColor =
    FLinearColor { r: 0.0108, g: 0.0194, b: 0.0423, a: 0.84 };
pub const COLOR_CARD_ELEVATED: FLinearColor =
    FLinearColor { r: 0.0176, g: 0.0319, b: 0.0742, a: 0.88 };
pub const COLOR_ROW_EVEN: FLinearColor =
    FLinearColor { r: 0.0108, g: 0.0194, b: 0.0423, a: 0.78 };
pub const COLOR_ROW_ODD: FLinearColor =
    FLinearColor { r: 0.0176, g: 0.0319, b: 0.0742, a: 0.78 };
pub const COLOR_PILL_INACTIVE: FLinearColor =
    FLinearColor { r: 0.0176, g: 0.0319, b: 0.0742, a: 0.86 };
pub const COLOR_PILL_ACTIVE_DARK: FLinearColor =
    FLinearColor { r: 0.0262, g: 0.0595, b: 0.1384, a: 0.95 };
pub const COLOR_INPUT_BG: FLinearColor =
    FLinearColor { r: 0.0110, g: 0.0220, b: 0.0520, a: 0.96 };
pub const COLOR_DIVIDER: FLinearColor = FLinearColor { r: 1.0, g: 0.672, b: 0.195, a: 0.30 };

pub const COLOR_TEXT_ESPRESSO: FLinearColor =
    FLinearColor { r: 0.0437, g: 0.0242, b: 0.0168, a: 1.0 };
pub const COLOR_TEXT_SUBTITLE: FLinearColor =
    FLinearColor { r: 0.480, g: 0.591, b: 0.776, a: 1.0 };
pub const COLOR_TEXT_CREAM: FLinearColor =
    FLinearColor { r: 1.0, g: 0.941, b: 0.800, a: 1.0 };
pub const COLOR_TEXT_WARM_GOLD: FLinearColor =
    FLinearColor { r: 1.0, g: 0.672, b: 0.195, a: 1.0 };
pub const COLOR_TEXT_STARLIGHT: FLinearColor =
    FLinearColor { r: 1.0, g: 0.922, b: 0.784, a: 1.0 };

pub const COLOR_SKY_BLUE: FLinearColor =
    FLinearColor { r: 0.155, g: 0.564, b: 1.0, a: 0.94 };
pub const COLOR_LILAC: FLinearColor =
    FLinearColor { r: 0.585, g: 0.386, b: 1.0, a: 0.92 };

#[inline]
pub fn linear_from_rgba(rgba: [f32; 4], alpha_override: Option<f32>) -> FLinearColor {
    FLinearColor {
        r: rgba[0],
        g: rgba[1],
        b: rgba[2],
        a: alpha_override.unwrap_or(rgba[3]),
    }
}

#[inline]
pub fn color_mint(alpha: f32) -> FLinearColor {
    linear_from_rgba(COLOR_SUCCESS_MINT, Some(alpha))
}

#[inline]
pub fn color_amber(alpha: f32) -> FLinearColor {
    linear_from_rgba(COLOR_LISTEN_AMBER, Some(alpha))
}

#[inline]
pub fn color_coral(alpha: f32) -> FLinearColor {
    linear_from_rgba(COLOR_CONFLICT_CORAL, Some(alpha))
}

#[inline]
pub fn darken_linear(c: FLinearColor, factor: f32) -> FLinearColor {
    FLinearColor {
        r: (c.r * factor).clamp(0.0, 1.0),
        g: (c.g * factor).clamp(0.0, 1.0),
        b: (c.b * factor).clamp(0.0, 1.0),
        a: c.a,
    }
}

/// Returns `true` iff `(x, y, w, h)` sits strictly inside the garland-safe interior of the
/// 1780x1000 Night-Sky Constellation modal backdrop.
pub const fn is_within_garland_safe_bounds(x: f64, y: f64, w: f64, h: f64) -> bool {
    x >= SAFE_LEFT
        && y >= SAFE_TOP
        && w > 0.0
        && h > 0.0
        && (x + w) <= SAFE_RIGHT + 0.01
        && (y + h) <= SAFE_BOTTOM + 0.01
}

/// Human-friendly spaced label for `LobbyPrivacy` (never raw Debug `FriendsOnly`).
pub const fn format_lobby_privacy(privacy: LobbyPrivacy) -> &'static str {
    match privacy {
        LobbyPrivacy::Private => "Private",
        LobbyPrivacy::FriendsOnly => "Friends Only",
        LobbyPrivacy::Public => "Public",
    }
}

/// Human-friendly spaced label for `TravelMode` (never raw Debug `FollowHost` / `FreeRoam`).
pub const fn format_travel_mode(mode: TravelMode) -> &'static str {
    match mode {
        TravelMode::FreeRoam => "Free Roam",
        TravelMode::FollowHost => "Follow Host",
    }
}

/// Human-friendly spaced label for `CutsceneSkipMode` (never raw Debug `HostOnly`).
pub const fn format_cutscene_skip_mode(mode: CutsceneSkipMode) -> &'static str {
    match mode {
        CutsceneSkipMode::Unanimous => "Unanimous",
        CutsceneSkipMode::Majority => "Majority",
        CutsceneSkipMode::HostOnly => "Host Only",
        CutsceneSkipMode::Anyone => "Anyone",
    }
}

/// Human-friendly spaced label for a serialized cutscene skip mode string from Steam Lobby metadata
/// (e.g. `"host_only"` / `"HostOnly"` -> `"Host Only"`, `"unanimous"` -> `"Unanimous"`).
pub fn format_cutscene_skip_mode_str(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "unanimous" => "Unanimous",
        "majority" => "Majority",
        "host_only" | "hostonly" | "host only" | "host" => "Host Only",
        "anyone" | "any" => "Anyone",
        _ => "Unanimous",
    }
}

/// Human-friendly display name for an internal UE map / streaming location ID
/// (e.g. `"Home_Int_MENU"` -> `"Main Menu"`, `"TutHome"` -> `"Home"`,
/// `"Suburb01"` / `"Suburb01Edit"` -> `"Yellowwood Dr."`, `"00_MasterLevel1"` -> `"Town Hub"`).
pub fn format_map_display_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Town Hub".to_string();
    }
    if let Some(canon) = crate::sync::streaming::normalize_location_id(trimmed) {
        return crate::sync::streaming::display_name_for_location(canon).to_string();
    }
    let clean = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .trim();
    if clean.eq_ignore_ascii_case("00_MasterLevel1")
        || clean.eq_ignore_ascii_case("MasterLevel1")
        || clean.eq_ignore_ascii_case("00_MasterLevel")
    {
        return "Town Hub".to_string();
    }
    if clean.eq_ignore_ascii_case("Home_Int_MENU") || clean.eq_ignore_ascii_case("MainMenu") {
        return "Main Menu".to_string();
    }
    if clean.is_empty() {
        "Town Hub".to_string()
    } else {
        clean.to_string()
    }
}

// ---------------------------------------------------------------------------
// Views, Tabs, Widget Roles, Registry & Save-Pollution Guard
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MainMenuView {
    Home,
    HostSetup,
    Lobby,
    JoinBrowse,
}

impl MainMenuView {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "home" => Some(Self::Home),
            "host" | "host_setup" | "hostsetup" => Some(Self::HostSetup),
            "lobby" | "waiting" | "waiting_room" => Some(Self::Lobby),
            "join" | "browse" | "join_browse" | "joinbrowse" => Some(Self::JoinBrowse),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "HOME",
            Self::HostSetup => "HOST SETUP",
            Self::Lobby => "LOBBY",
            Self::JoinBrowse => "JOIN / BROWSE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseCoopTab {
    Session,
    Settings,
    Players,
    Sandbox,
}

impl PauseCoopTab {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "session" => Some(Self::Session),
            "settings" | "config" => Some(Self::Settings),
            "players" | "roster" => Some(Self::Players),
            "sandbox" | "cheats" => Some(Self::Sandbox),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "SESSION",
            Self::Settings => "SETTINGS",
            Self::Players => "PLAYERS",
            Self::Sandbox => "SANDBOX",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmPromptAction {
    DeleteCoopSlot(String),
    LeaveSession,
    LeaveAndMigrateHost,
    DisbandSession,
    KickPeer { peer_id: PeerId, name: String, ban: bool },
    JoinWarmInvite {
        lobby_id: u64,
        friend_steam_id: u64,
        friend_name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoopWidgetRole {
    // Native game menu button injections
    MainMenuMultiplayerButton,
    PauseMultiplayerButton,

    // Main Menu Multiplayer Modal (Night-Sky)
    MainTab(MainMenuView),
    MainClose,
    MainOpenCoopSettings,
    MainSelectSlot(String),
    MainCreateSlot,
    MainCloneSoloSlot,
    MainDeleteSlot(String),
    MainCycleMaxPlayers,
    MainCyclePrivacy,
    MainCycleSkipMode,
    MainCycleTransport,
    MainLanPortInput,
    MainCreateLobby,
    MainCopyCode,
    MainInviteSteamFriend,
    MainStartGame,
    MainLeaveLobby,
    MainRefreshLobbies,
    MainJoinCodeInput,
    MainJoinSubmit,
    MainJoinLobbyId(u64),
    MainJoinLanAddr(String),
    MainKickLobbyPeer(PeerId),

    // Pause Co-op Modal (Night-Sky)
    PauseTab(PauseCoopTab),
    PauseClose,
    PauseInviteFriends,
    PauseCopyCode,
    PauseSaveWorld,
    PauseLeaveSession,
    PauseLeaveOrMigrate,
    PauseDisband,
    PauseMaxPlayersDec,
    PauseMaxPlayersInc,
    PauseCyclePrivacy,
    PauseCycleTravelMode,
    PauseToggleWarp,
    PauseCycleSkipMode,
    PauseToggleHeadBounce,
    PauseToggleNametags,
    PauseCycleFlightMode,
    PauseToggleDropIn,
    PauseToggleMod(PeerId),
    PauseKickPeer(PeerId),
    PauseBanPeer(PeerId),
    PauseWarpToPeer(PeerId),
    SandboxGrantCoins(u32),
    SandboxUnlockAllDecorations,
    SandboxUnlockAllOutfits,
    SandboxUnlockAllLocations,
    SandboxFillZoneCheer,
    SandboxSummonAll,
    SandboxToggleFreeShopping,
    SandboxToggleUnlimitedLights,
    SandboxCycleMoveSpeed,
    SandboxSetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset),

    // Shared / guarded widgets
    ModOptionRow(String),
    ConfirmPrompt,
    ConfirmPromptYes,
    ConfirmPromptNo,
}

impl CoopWidgetRole {
    pub fn is_main_modal_role(&self) -> bool {
        matches!(
            self,
            Self::MainTab(_)
                | Self::MainClose
                | Self::MainOpenCoopSettings
                | Self::MainSelectSlot(_)
                | Self::MainCreateSlot
                | Self::MainCloneSoloSlot
                | Self::MainDeleteSlot(_)
                | Self::MainCycleMaxPlayers
                | Self::MainCyclePrivacy
                | Self::MainCycleSkipMode
                | Self::MainCycleTransport
                | Self::MainLanPortInput
                | Self::MainCreateLobby
                | Self::MainCopyCode
                | Self::MainInviteSteamFriend
                | Self::MainStartGame
                | Self::MainLeaveLobby
                | Self::MainRefreshLobbies
                | Self::MainJoinCodeInput
                | Self::MainJoinSubmit
                | Self::MainJoinLobbyId(_)
                | Self::MainJoinLanAddr(_)
                | Self::MainKickLobbyPeer(_)
        )
    }

    pub fn is_pause_modal_role(&self) -> bool {
        matches!(
            self,
            Self::PauseTab(_)
                | Self::PauseClose
                | Self::PauseInviteFriends
                | Self::PauseCopyCode
                | Self::PauseSaveWorld
                | Self::PauseLeaveSession
                | Self::PauseLeaveOrMigrate
                | Self::PauseDisband
                | Self::PauseMaxPlayersDec
                | Self::PauseMaxPlayersInc
                | Self::PauseCyclePrivacy
                | Self::PauseCycleTravelMode
                | Self::PauseToggleWarp
                | Self::PauseCycleSkipMode
                | Self::PauseToggleHeadBounce
                | Self::PauseToggleNametags
                | Self::PauseCycleFlightMode
                | Self::PauseToggleDropIn
                | Self::PauseToggleMod(_)
                | Self::PauseKickPeer(_)
                | Self::PauseBanPeer(_)
                | Self::PauseWarpToPeer(_)
                | Self::SandboxGrantCoins(_)
                | Self::SandboxUnlockAllDecorations
                | Self::SandboxUnlockAllOutfits
                | Self::SandboxUnlockAllLocations
                | Self::SandboxFillZoneCheer
                | Self::SandboxSummonAll
                | Self::SandboxToggleFreeShopping
                | Self::SandboxToggleUnlimitedLights
                | Self::SandboxCycleMoveSpeed
                | Self::SandboxSetTimeOfDay(_)
        )
    }
}

#[derive(Default)]
pub struct CoopUiRegistry {
    pub entries: Vec<(FWeakObjectPtr, CoopWidgetRole)>,
    pub injected_main_menus: Vec<FWeakObjectPtr>,
    pub injected_pause_menus: Vec<FWeakObjectPtr>,
    pub augmented_skip_overlays: Vec<FWeakObjectPtr>,
    pub mounted_hud_roots: Vec<FWeakObjectPtr>,
}

impl CoopUiRegistry {
    pub fn register(&mut self, weak: FWeakObjectPtr, role: CoopWidgetRole) {
        if weak.is_explicitly_null() {
            return;
        }
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|(w, _)| w.object_index == weak.object_index)
        {
            existing.0 = weak;
            existing.1 = role;
        } else {
            self.entries.push((weak, role));
        }
    }

    pub fn lookup_raw(&self, obj: *mut UObject) -> Option<&CoopWidgetRole> {
        if obj.is_null() {
            return None;
        }
        let idx = unsafe { (*obj).internal_index };
        self.entries
            .iter()
            .find(|(w, _)| w.object_index == idx)
            .map(|(_, r)| r)
    }

    /// Resolves `obj` against registered `FWeakObjectPtr` entries, checking the serial
    /// number so recycled `GUObjectArray` slots after GC never match a stale role.
    pub unsafe fn lookup_live(
        &self,
        g: &lutt_ue5::EngineGlobals,
        obj: *mut UObject,
    ) -> Option<&CoopWidgetRole> {
        if obj.is_null() {
            return None;
        }
        let idx = (*obj).internal_index;
        let (weak, role) = self.entries.iter().find(|(w, _)| w.object_index == idx)?;
        if ue_ui::resolve_weak(g, *weak) == Some(obj) {
            Some(role)
        } else {
            None
        }
    }

    pub fn lookup_index(&self, internal_index: i32) -> Option<&CoopWidgetRole> {
        self.entries
            .iter()
            .find(|(w, _)| w.object_index == internal_index)
            .map(|(_, r)| r)
    }

    pub fn contains_index(&self, internal_index: i32) -> bool {
        self.entries.iter().any(|(w, _)| w.object_index == internal_index)
    }

    pub fn clear_main_modal_entries(&mut self) {
        self.entries.retain(|(_, r)| !r.is_main_modal_role());
    }

    pub fn clear_pause_modal_entries(&mut self) {
        self.entries.retain(|(_, r)| !r.is_pause_modal_role());
    }

    pub fn clear_confirm_prompt(&mut self) {
        self.entries.retain(|(_, r)| {
            !matches!(
                r,
                CoopWidgetRole::ConfirmPrompt
                    | CoopWidgetRole::ConfirmPromptYes
                    | CoopWidgetRole::ConfirmPromptNo
            )
        });
    }
}

/// Minimum interval (ms) between accepted clicks on the same widget instance.
/// `UCommonButtonBase` invokes both `HandleButtonClicked` and `BP_OnClicked` on a
/// single mouse click, so deduplicating per-object clicks prevents double actions.
pub const CLICK_DEDUP_WINDOW_MS: u64 = 80;

#[derive(Debug, Default, Clone)]
pub struct ClickDeduplicator {
    last_obj_index: Option<i32>,
    last_tick: u64,
    last_unix_ms: u64,
}

impl ClickDeduplicator {
    pub fn should_accept(&mut self, obj_index: i32, tick: u64, now_ms: u64) -> bool {
        if let Some(prev_idx) = self.last_obj_index {
            if prev_idx == obj_index {
                let same_tick = tick == self.last_tick;
                let within_window = now_ms.saturating_sub(self.last_unix_ms) < CLICK_DEDUP_WINDOW_MS;
                if same_tick || within_window {
                    return false;
                }
            }
        }
        self.last_obj_index = Some(obj_index);
        self.last_tick = tick;
        self.last_unix_ms = now_ms;
        true
    }

    pub fn reset(&mut self) {
        self.last_obj_index = None;
        self.last_tick = 0;
        self.last_unix_ms = 0;
    }
}

/// Pure Save-Pollution Guard predicate: suppresses `UpdateUserOptionWithNewValue` /
/// `ApplyAndSaveResult` when triggered by a mod-owned Co-op row or tagged with `LUTT_COOP_` / `LUTT_MOD_`.
pub fn should_suppress_coop_user_option_save(
    func_name: &str,
    obj_is_mod_registered: bool,
    mod_row_interaction_active: bool,
    option_key_hint: Option<&str>,
) -> bool {
    if !matches!(
        func_name,
        "UpdateUserOptionWithNewValue" | "ApplyAndSaveResult"
    ) {
        return false;
    }
    if obj_is_mod_registered || mod_row_interaction_active {
        return true;
    }
    if let Some(hint) = option_key_hint {
        if hint.starts_with(COOP_OPTION_ROW_PREFIX)
            || hint.starts_with(MOD_OPTION_ROW_PREFIX)
            || hint.contains("CoopMod")
            || hint.contains("LUTT_COOP")
        {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Pure-Rust RGBA8 -> PNG Encoder & Cozy Bean Silhouette Fallback Avatars
// ---------------------------------------------------------------------------

fn png_crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for part in parts {
        for &b in *part {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    !crc
}

fn png_adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(ctype);
    out.extend_from_slice(data);
    let crc = png_crc32(&[ctype, data]);
    out.extend_from_slice(&crc.to_be_bytes());
}

const BEAN_SEED_TEXT_PREFIX: &[u8] = b"lutt_bean_seed\0";

fn encode_rgba_to_png_with_text(
    width: u32,
    height: u32,
    rgba: &[u8],
    text_chunk: Option<&[u8]>,
) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || rgba.len() != (width as usize) * (height as usize) * 4 {
        return None;
    }
    let stride = (width as usize) * 4;
    let mut raw = Vec::with_capacity((stride + 1) * (height as usize));
    for y in 0..height as usize {
        raw.push(0u8); // Filter type 0 (None)
        raw.extend_from_slice(&rgba[y * stride..(y + 1) * stride]);
    }

    // Wrap raw scanlines in valid zlib stream using uncompressed DEFLATE stored blocks.
    let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65535 + 1) * 5 + 6);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_last = offset + chunk_len >= raw.len();
        zlib.push(if is_last { 0x01 } else { 0x00 });
        let len16 = chunk_len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&png_adler32(&raw).to_be_bytes());

    let extra = text_chunk.map_or(0, |t| t.len() + 12);
    let mut out = Vec::with_capacity(zlib.len() + 64 + extra);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    push_png_chunk(&mut out, b"IDAT", &zlib);
    if let Some(text) = text_chunk {
        push_png_chunk(&mut out, b"tEXt", text);
    }
    push_png_chunk(&mut out, b"IEND", &[]);
    Some(out)
}

/// Encodes tight RGBA8 pixels (`width * height * 4` bytes) into a standard lossless PNG
/// suitable for `UKismetRenderingLibrary::ImportBufferAsTexture2D`.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    encode_rgba_to_png_with_text(width, height, rgba, None)
}

/// Extracts the embedded `lutt_bean_seed` PNG `tEXt` ancillary chunk if present so
/// `ue_ui::ensure_rooted_texture` can auto-upgrade 32x32 Bean avatar fallbacks to 128x128 in VRAM.
pub fn extract_bean_avatar_seed(png_bytes: &[u8]) -> Option<u64> {
    if !png_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut pos = 8usize;
    while pos + 12 <= png_bytes.len() {
        let len = u32::from_be_bytes([
            png_bytes[pos],
            png_bytes[pos + 1],
            png_bytes[pos + 2],
            png_bytes[pos + 3],
        ]) as usize;
        let ctype = &png_bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        let next_pos = data_end.checked_add(4)?;
        if next_pos > png_bytes.len() {
            return None;
        }
        if ctype == b"tEXt" {
            let data = &png_bytes[data_start..data_end];
            if let Some(rest) = data.strip_prefix(BEAN_SEED_TEXT_PREFIX) {
                if let Ok(hex_str) = core::str::from_utf8(rest) {
                    if let Ok(seed) = u64::from_str_radix(hex_str.trim(), 16) {
                        return Some(seed);
                    }
                }
            }
        } else if ctype == b"IEND" {
            break;
        }
        pos = next_pos;
    }
    None
}

/// Deterministic pastel scarf/coat palette for LAN / offline Bean avatar silhouettes.
pub fn peer_avatar_rgb(seed: u64) -> [u8; 3] {
    const PALETTE: [[u8; 3]; 8] = [
        [124, 232, 181], // Mint fairy-light
        [110, 198, 255], // Winter sky blue
        [255, 209, 102], // Warm gold bulb
        [255, 140, 122], // Cozy coral scarf
        [201, 167, 255], // Twilight lilac
        [142, 227, 239], // Frost aqua
        [255, 183, 197], // Berry blossom
        [205, 234, 146], // Pine bud
    ];
    PALETTE[(seed as usize) % PALETTE.len()]
}

fn generate_bean_avatar_png_inner(seed: u64, size: usize, embed_seed_chunk: bool) -> Vec<u8> {
    if size == 0 || size > 1024 {
        return Vec::new();
    }
    let [cr, cg, cb] = peer_avatar_rgb(seed);
    let mut rgba = vec![0u8; size * size * 4];
    let scale = size as f32 / 32.0;
    let px_step = 1.0 / scale;
    let cov = |sd: f32| ((-sd) / px_step + 0.5).clamp(0.0, 1.0);
    let blend = |dst: &mut [f32; 3], src: [f32; 3], alpha: f32| {
        if alpha > 0.0 {
            let inv = 1.0 - alpha;
            dst[0] = dst[0] * inv + src[0] * alpha;
            dst[1] = dst[1] * inv + src[1] * alpha;
            dst[2] = dst[2] * inv + src[2] * alpha;
        }
    };

    for y in 0..size {
        for x in 0..size {
            let fx = (x as f32 + 0.5) / scale;
            let fy = (y as f32 + 0.5) / scale;
            let dx = fx - 16.0;
            let dy = fy - 16.0;
            let r = (dx * dx + dy * dy).sqrt();
            let edge_cov = ((15.2 - r) / px_step).clamp(0.0, 1.0);
            if edge_cov <= 0.0 {
                continue;
            }
            let edge_a = (edge_cov * 255.0).round() as u8;
            let mut rgb = [24.0f32, 36.0, 58.0]; // Twilight circle background

            // Bean head (upper oval) + cozy sweater body (lower rounded mound)
            let head_sd = (((fx - 16.0) / 5.4).hypot((fy - 12.2) / 5.2) - 1.0) * 5.3;
            let body_sd = (((fx - 16.0) / 8.2).hypot((fy - 24.5) / 7.5) - 1.0) * 7.85;
            blend(&mut rgb, [cr as f32, cg as f32, cb as f32], cov(head_sd.min(body_sd)));

            // Cozy rounded scarf
            let sx = (fx - 16.0).abs() - 5.6;
            let sy = (fy - 17.8).abs() - 1.0;
            let scarf_sd = sx.max(0.0).hypot(sy.max(0.0)) + sx.max(sy).min(0.0) - 0.8;
            blend(&mut rgb, [255.0, 244.0, 214.0], cov(scarf_sd));

            // Espresso eyes
            let left_eye_sd = (fx - 14.1).hypot(fy - 11.8) - 1.15;
            let right_eye_sd = (fx - 17.9).hypot(fy - 11.8) - 1.15;
            blend(&mut rgb, [42.0, 30.0, 24.0], cov(left_eye_sd.min(right_eye_sd)));

            // Warm fairy-gold outer rim
            blend(&mut rgb, [255.0, 214.0, 122.0], cov(13.6 - r));

            let idx = (y * size + x) * 4;
            rgba[idx] = rgb[0].round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = rgb[2].round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = edge_a;
        }
    }

    if embed_seed_chunk {
        let mut tag = Vec::with_capacity(BEAN_SEED_TEXT_PREFIX.len() + 16);
        tag.extend_from_slice(BEAN_SEED_TEXT_PREFIX);
        tag.extend_from_slice(format!("{seed:016x}").as_bytes());
        encode_rgba_to_png_with_text(size as u32, size as u32, &rgba, Some(&tag))
            .unwrap_or_default()
    } else {
        encode_rgba_to_png(size as u32, size as u32, &rgba).unwrap_or_default()
    }
}

/// Renders a smooth SDF-antialiased cozy Night-Sky circular Bean silhouette avatar at `size x size`.
pub fn generate_bean_avatar_png_sized(seed: u64, size: usize) -> Vec<u8> {
    generate_bean_avatar_png_inner(seed, size, false)
}

/// Renders a 32x32 cozy Night-Sky circular Bean silhouette avatar as lossless RGBA8 PNG bytes,
/// embedding a spec-compliant `tEXt` (`lutt_bean_seed`) chunk before `IEND` so live VRAM uploads
/// automatically upgrade to crisp 128x128 while preserving 32x32 caller compatibility.
pub fn generate_bean_avatar_png(seed: u64) -> Vec<u8> {
    generate_bean_avatar_png_inner(seed, 32, true)
}

// ---------------------------------------------------------------------------
// Live HiDPI Viewport & VRAM Texture Telemetry + ScaleToFit Layout Math
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HiDpiTelemetryState {
    viewport_size: Option<[f32; 2]>,
    viewport_scale: Option<f32>,
    vram_textures: std::collections::BTreeMap<String, (i32, i32)>,
}

static HIDPI_TELEMETRY: std::sync::OnceLock<std::sync::Mutex<HiDpiTelemetryState>> =
    std::sync::OnceLock::new();

fn hidpi_telemetry() -> &'static std::sync::Mutex<HiDpiTelemetryState> {
    HIDPI_TELEMETRY.get_or_init(|| std::sync::Mutex::new(HiDpiTelemetryState::default()))
}

/// Records the live GPU/VRAM dimensions of an uploaded `UTexture2D` (from `Blueprint_GetSizeX/Y`).
pub fn record_vram_texture_size(key: &str, w: i32, h: i32) {
    if key.is_empty() || w <= 0 || h <= 0 {
        return;
    }
    if let Ok(mut st) = hidpi_telemetry().lock() {
        if st.vram_textures.contains_key(key) || st.vram_textures.len() < 512 {
            st.vram_textures.insert(key.to_string(), (w, h));
        }
    }
}

/// Records live physical viewport dimensions (`GetViewportSize`) and UMG DPI scale (`GetViewportScale`).
pub fn record_viewport_metrics(w: f32, h: f32, scale: f32) {
    if let Ok(mut st) = hidpi_telemetry().lock() {
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            st.viewport_size = Some([w, h]);
        }
        if scale.is_finite() && scale > 0.1 && scale <= 8.5 {
            st.viewport_scale = Some(scale);
        }
    }
}

/// Snapshots live HiDPI telemetry: `(viewport_size, viewport_scale, sorted_vram_textures)`.
pub fn snapshot_hidpi_telemetry() -> (Option<[f32; 2]>, Option<f32>, Vec<(String, i32, i32)>) {
    match hidpi_telemetry().lock() {
        Ok(st) => (
            st.viewport_size,
            st.viewport_scale,
            st.vram_textures
                .iter()
                .map(|(k, &(w, h))| (k.clone(), w, h))
                .collect(),
        ),
        Err(_) => (None, None, Vec::new()),
    }
}

/// Pure mathematical model of `UScaleBox(ScaleToFit)` -> `USizeBox(1920, 1080)` -> centered modal
/// `(MODAL_X, MODAL_Y, MODAL_W, MODAL_H)` inside any logical viewport `(logical_w, logical_h)`.
/// Returns `(scale, modal_x, modal_y, modal_w, modal_h)` in logical viewport coordinates.
pub fn compute_scale_to_fit_modal_rect(logical_w: f64, logical_h: f64) -> (f64, f64, f64, f64, f64) {
    let scale = (logical_w / 1920.0).min(logical_h / 1080.0).max(0.0);
    let fitted_w = 1920.0 * scale;
    let fitted_h = 1080.0 * scale;
    let origin_x = (logical_w - fitted_w) * 0.5;
    let origin_y = (logical_h - fitted_h) * 0.5;
    (
        scale,
        origin_x + MODAL_X * scale,
        origin_y + MODAL_Y * scale,
        MODAL_W * scale,
        MODAL_H * scale,
    )
}

// ---------------------------------------------------------------------------
// Object Liveness Predicate & Injected Button Style Dirty Cache
// ---------------------------------------------------------------------------

pub const RF_CLASS_DEFAULT_OBJECT: u32 = 0x0000_0010;
pub const RF_ARCHETYPE_OBJECT: u32 = 0x0000_0020;

/// Returns `true` when `UObject::object_flags` represents a live, non-template instance
/// (neither CDO/Archetype nor `RF_BEGIN_DESTROYED` / `RF_FINISH_DESTROYED`).
#[inline]
pub const fn is_live_non_template_object_flags(flags: u32) -> bool {
    (flags
        & (RF_CLASS_DEFAULT_OBJECT
            | RF_ARCHETYPE_OBJECT
            | lutt_ue5::object_flags::RF_DESTROYED_MASK))
        == 0
}

#[inline]
fn linear_color_bits(c: FLinearColor) -> [u32; 4] {
    [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
}

/// Per-button dirty-tracking cache for injected native buttons (`UI_LUTT_Button_Generic_C`) so
/// periodic scans only invoke `SetText` / `SetColorAndOpacity` / `SetButtonColors` when the
/// button pointer, label text, or colors actually change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ButtonStyleCache {
    last_btn_ptr: usize,
    last_label: String,
    last_base_rgba_bits: Option<[u32; 4]>,
    last_shadow_rgba_bits: Option<[u32; 4]>,
    last_text_rgba_bits: Option<[u32; 4]>,
}

impl ButtonStyleCache {
    /// Constructs a cache pre-populated with an already-applied button style.
    pub fn recorded(
        btn_ptr: usize,
        label: &str,
        base: FLinearColor,
        shadow: FLinearColor,
        text_color: Option<FLinearColor>,
    ) -> Self {
        let mut cache = Self::default();
        cache.record(btn_ptr, label, base, shadow, text_color);
        cache
    }

    /// Clears cached button state (called when a weak pointer becomes invalid or changes).
    pub fn reset(&mut self) {
        self.last_btn_ptr = 0;
        self.last_label.clear();
        self.last_base_rgba_bits = None;
        self.last_shadow_rgba_bits = None;
        self.last_text_rgba_bits = None;
    }

    /// Returns `true` when any of `(btn_ptr, label, base, shadow, text_color)` differs from the
    /// last recorded style, or when `btn_ptr == 0` / cache is empty.
    pub fn needs_update(
        &self,
        btn_ptr: usize,
        label: &str,
        base: FLinearColor,
        shadow: FLinearColor,
        text_color: Option<FLinearColor>,
    ) -> bool {
        if btn_ptr == 0 || self.last_btn_ptr != btn_ptr {
            return true;
        }
        if self.last_label != label {
            return true;
        }
        if self.last_base_rgba_bits != Some(linear_color_bits(base)) {
            return true;
        }
        if self.last_shadow_rgba_bits != Some(linear_color_bits(shadow)) {
            return true;
        }
        if self.last_text_rgba_bits != text_color.map(linear_color_bits) {
            return true;
        }
        false
    }

    /// Stores the latest applied style for `btn_ptr`. Resets the cache if `btn_ptr == 0`.
    pub fn record(
        &mut self,
        btn_ptr: usize,
        label: &str,
        base: FLinearColor,
        shadow: FLinearColor,
        text_color: Option<FLinearColor>,
    ) {
        if btn_ptr == 0 {
            self.reset();
            return;
        }
        self.last_btn_ptr = btn_ptr;
        self.last_label.clear();
        self.last_label.push_str(label);
        self.last_base_rgba_bits = Some(linear_color_bits(base));
        self.last_shadow_rgba_bits = Some(linear_color_bits(shadow));
        self.last_text_rgba_bits = text_color.map(linear_color_bits);
    }

    /// Returns `true` and records the new style when `(btn_ptr, label, base, shadow, text_color)`
    /// changed since the last apply. Resets the cache and returns `false` when `btn_ptr == 0`.
    pub fn mark_if_dirty(
        &mut self,
        btn_ptr: usize,
        label: &str,
        base: FLinearColor,
        shadow: FLinearColor,
        text_color: Option<FLinearColor>,
    ) -> bool {
        if btn_ptr == 0 {
            self.reset();
            return false;
        }
        if !self.needs_update(btn_ptr, label, base, shadow, text_color) {
            return false;
        }
        self.record(btn_ptr, label, base, shadow, text_color);
        true
    }
}

// ---------------------------------------------------------------------------
// Zero-Allocation ProcessEvent FName Cache & UE 5.4.4 UMG / CommonUI Bridge
// ---------------------------------------------------------------------------

pub struct CoopFNameIds {
    pub update_user_option: AtomicU32,
    pub apply_and_save: AtomicU32,
    pub handle_btn_clicked: AtomicU32,
    pub bp_on_clicked: AtomicU32,
    pub bp_on_hovered: AtomicU32,
    pub on_clicked: AtomicU32,
    pub on_hovered: AtomicU32,
    pub on_text_changed: AtomicU32,
    pub on_text_committed: AtomicU32,
    pub selection_changed: AtomicU32,
    pub prompt_answered: AtomicU32,
    pub remove_from_stack: AtomicU32,
    pub play_cinematic_sequence: AtomicU32,
    pub skip_cutscene: AtomicU32,
    pub skip: AtomicU32,
    pub on_cutscene_finished: AtomicU32,
    pub check_sleep_timer: AtomicU32,
    pub w_main_menu_cls: AtomicU32,
}

pub static COOP_FNAME_IDS: CoopFNameIds = CoopFNameIds {
    update_user_option: AtomicU32::new(0),
    apply_and_save: AtomicU32::new(0),
    handle_btn_clicked: AtomicU32::new(0),
    bp_on_clicked: AtomicU32::new(0),
    bp_on_hovered: AtomicU32::new(0),
    on_clicked: AtomicU32::new(0),
    on_hovered: AtomicU32::new(0),
    on_text_changed: AtomicU32::new(0),
    on_text_committed: AtomicU32::new(0),
    selection_changed: AtomicU32::new(0),
    prompt_answered: AtomicU32::new(0),
    remove_from_stack: AtomicU32::new(0),
    play_cinematic_sequence: AtomicU32::new(0),
    skip_cutscene: AtomicU32::new(0),
    skip: AtomicU32::new(0),
    on_cutscene_finished: AtomicU32::new(0),
    check_sleep_timer: AtomicU32::new(0),
    w_main_menu_cls: AtomicU32::new(0),
};

pub mod ue_ui {
    use super::*;
    use lutt_ue5::types::{FAnchors, FMargin};
    use lutt_ue5::{
        field_cast_flags, find_function_on_class, find_property, fname_from_str, global_name_pool,
        import_buffer_as_rooted_texture2d, invoke_process_event,
        invoke_process_event_with_filter, is_readable_range,
        read_bool_property, resolve_property_offset, slate_visibility, static_construct_object,
        static_find_object, static_find_object_fast_safe, static_load_object, text_justify,
        write_bool_property, EFindName, EngineGlobals, FChunkedFixedUObjectArray, FKey,
        FLinearColor, FMemory, FName, FProperty, FSlateColor, FSlateFontInfo, FString,
        FStructProperty, FText, FUObjectArray, FUObjectItem, FVector, FVector2D, FWeakObjectPtr,
        PropertyInfo, TArray, UClass, UFunction, UObject, UStruct, UeFString,
    };
    use std::sync::{Mutex, OnceLock};

    static CLASS_FNAME_CACHE: OnceLock<Mutex<HashMap<String, FName>>> = OnceLock::new();
    static OBJECT_WEAK_CACHE: OnceLock<Mutex<HashMap<String, FWeakObjectPtr>>> = OnceLock::new();

    pub fn clear_object_cache() {
        if let Some(m) = OBJECT_WEAK_CACHE.get() {
            if let Ok(mut map) = m.lock() {
                map.clear();
            }
        }
    }

    #[inline]
    fn is_finite_color(c: FLinearColor) -> bool {
        c.r.is_finite() && c.g.is_finite() && c.b.is_finite() && c.a.is_finite()
    }

    /// GC-safe cached UObject resolver:
    /// 1. O(1) `FWeakObjectPtr` cache hit (zero UObject hash lock).
    /// 2. Two-step `StaticFindObjectFastSafe` (`Package` -> `Object`) avoiding Incremental GC assertions.
    /// 3. Cold-load fallback to `StaticFindObject` / `StaticLoadObject`, immediately cached.
    pub unsafe fn find_object_cached_safe(
        g: &EngineGlobals,
        path: &str,
        allow_load: bool,
    ) -> *mut UObject {
        let cache = OBJECT_WEAK_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(map) = cache.lock() {
            if let Some(&weak) = map.get(path) {
                if let Some(ptr) = resolve_weak(g, weak) {
                    return ptr;
                }
            }
        }

        let mut obj = core::ptr::null_mut();
        if let Some((pkg_path, obj_name)) = path.split_once('.') {
            if !obj_name.contains('.') && !obj_name.contains(':') {
                if let (Ok(pkg_fn), Ok(obj_fn)) = (
                    fname_from_str(g, pkg_path, EFindName::Find),
                    fname_from_str(g, obj_name, EFindName::Find),
                ) {
                    if !pkg_fn.is_none() && !obj_fn.is_none() {
                        let pkg = static_find_object_fast_safe(
                            g,
                            core::ptr::null_mut(),
                            core::ptr::null_mut(),
                            pkg_fn,
                            false,
                        );
                        if !pkg.is_null() {
                            obj = static_find_object_fast_safe(
                                g,
                                core::ptr::null_mut(),
                                pkg,
                                obj_fn,
                                false,
                            );
                        }
                    }
                }
            }
        }

        if obj.is_null() {
            obj = static_find_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path, false);
        }
        if obj.is_null() && allow_load {
            obj = static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path);
        }

        if !obj.is_null() {
            let weak = make_weak(g, obj);
            if !weak.is_explicitly_null() {
                if let Ok(mut map) = cache.lock() {
                    if map.len() >= 256 {
                        map.clear();
                    }
                    map.insert(path.to_string(), weak);
                }
            }
        }
        obj
    }

    /// Invokes `APlayerController::FlushPressedKeys()` on the primary local player controller
    /// so closing Pause / Co-op / Remapper modals clears any `Pressed:Held` Enhanced Input keys
    /// (works around UE-203642 stuck keys).
    pub unsafe fn flush_player_pressed_keys(g: &EngineGlobals) -> bool {
        let Some(world) = get_live_gworld(g) else {
            return false;
        };
        let Some(pc) = get_primary_player_controller(g, world) else {
            return false;
        };
        let Some(func) = find_fn_on_obj(g, pc, "FlushPressedKeys") else {
            return false;
        };
        let mut p = DynParams::new();
        p.call(g, pc, func).is_ok()
    }

    #[inline]
    pub fn is_plausible_user_ptr(addr: usize) -> bool {
        addr >= 0x10000 && addr < 0x0000_7FFF_FFFF_0000 && (addr & 0x7) == 0
    }

    pub unsafe fn resolve_cached_class_fname(g: &EngineGlobals, class_name: &str) -> Option<FName> {
        let cache = CLASS_FNAME_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(map) = cache.lock() {
            if let Some(&cached) = map.get(class_name) {
                return Some(cached);
            }
        }
        let fnm = fname_from_str(g, class_name, EFindName::Find).ok()?;
        if fnm.comparison_index == 0 {
            return None;
        }
        if let Ok(mut map) = cache.lock() {
            map.insert(class_name.to_string(), fnm);
        }
        Some(fnm)
    }

    const CPF_PARM: u64 = 0x0000_0000_0000_0080;
    const CPF_RETURN_PARM: u64 = 0x0000_0000_0000_0400;

    pub unsafe fn refresh_fname_cache(g: &EngineGlobals) {
        let try_cache = |slot: &AtomicU32, name: &str| {
            if slot.load(Ordering::Relaxed) == 0 {
                if let Ok(fnm) = fname_from_str(g, name, EFindName::Find) {
                    if fnm.comparison_index != 0 {
                        slot.store(fnm.comparison_index, Ordering::Release);
                    }
                }
            }
        };
        try_cache(&COOP_FNAME_IDS.update_user_option, "UpdateUserOptionWithNewValue");
        try_cache(&COOP_FNAME_IDS.apply_and_save, "ApplyAndSaveResult");
        try_cache(&COOP_FNAME_IDS.handle_btn_clicked, "HandleButtonClicked");
        try_cache(&COOP_FNAME_IDS.bp_on_clicked, "BP_OnClicked");
        try_cache(&COOP_FNAME_IDS.bp_on_hovered, "BP_OnHovered");
        try_cache(&COOP_FNAME_IDS.on_clicked, "OnClicked");
        try_cache(&COOP_FNAME_IDS.on_hovered, "OnHovered");
        try_cache(&COOP_FNAME_IDS.on_text_changed, "OnTextChanged");
        try_cache(&COOP_FNAME_IDS.on_text_committed, "OnTextCommitted");
        try_cache(&COOP_FNAME_IDS.selection_changed, "SelectionChanged");
        try_cache(&COOP_FNAME_IDS.prompt_answered, "PromptAnsweredDispatcher");
        try_cache(&COOP_FNAME_IDS.remove_from_stack, "RemoveSelfWidgetFromStack");
        try_cache(&COOP_FNAME_IDS.play_cinematic_sequence, "PlayCinematicSequence");
        try_cache(&COOP_FNAME_IDS.skip_cutscene, "SkipCutscene");
        try_cache(&COOP_FNAME_IDS.skip, "Skip");
        try_cache(&COOP_FNAME_IDS.on_cutscene_finished, "OnCutsceneFinished");
        try_cache(&COOP_FNAME_IDS.check_sleep_timer, "CheckSleepTimer");
        try_cache(&COOP_FNAME_IDS.w_main_menu_cls, "W_MainMenu_C");
    }

    #[repr(C, align(16))]
    pub struct DynParams {
        buf: [u8; 512],
    }

    impl DynParams {
        pub fn new() -> Self {
            Self { buf: [0u8; 512] }
        }

        pub unsafe fn write_prop<T: Copy>(
            &mut self,
            g: &EngineGlobals,
            func: *mut UFunction,
            prop_name: &str,
            value: T,
        ) -> bool {
            let Some(pool) = global_name_pool(g) else { return false };
            let Some(info) = resolve_property_offset(&(*func).base, pool, prop_name) else {
                return false;
            };
            if info.element_size > 0 {
                let cap = (info.element_size as usize).saturating_mul(info.array_dim.max(1) as usize);
                if size_of::<T>() > cap {
                    return false;
                }
            }
            if info.offset + size_of::<T>() > self.buf.len() {
                return false;
            }
            core::ptr::write_unaligned(self.buf.as_mut_ptr().add(info.offset) as *mut T, value);
            true
        }

        pub unsafe fn write_bool(
            &mut self,
            g: &EngineGlobals,
            func: *mut UFunction,
            prop_name: &str,
            value: bool,
        ) -> bool {
            let Some(pool) = global_name_pool(g) else { return false };
            let Some(info) = resolve_property_offset(&(*func).base, pool, prop_name) else {
                return false;
            };
            if info.offset + 4 > self.buf.len() {
                return false;
            }
            write_bool_property(self.buf.as_mut_ptr(), &info, value)
        }

        pub unsafe fn read_prop<T: Copy>(
            &self,
            g: &EngineGlobals,
            func: *mut UFunction,
            prop_name: &str,
        ) -> Option<T> {
            let pool = global_name_pool(g)?;
            let info = resolve_property_offset(&(*func).base, pool, prop_name)?;
            if info.element_size > 0 {
                let cap = (info.element_size as usize).saturating_mul(info.array_dim.max(1) as usize);
                if size_of::<T>() > cap {
                    return None;
                }
            }
            if info.offset + size_of::<T>() > self.buf.len() {
                return None;
            }
            Some(core::ptr::read_unaligned(self.buf.as_ptr().add(info.offset) as *const T))
        }

        pub unsafe fn read_bool(
            &self,
            g: &EngineGlobals,
            func: *mut UFunction,
            prop_name: &str,
        ) -> Option<bool> {
            let pool = global_name_pool(g)?;
            let info = resolve_property_offset(&(*func).base, pool, prop_name)?;
            if info.offset >= self.buf.len() {
                return None;
            }
            if let Some(meta) = info.bool_meta {
                let byte_idx = info.offset.saturating_add(meta.byte_offset as usize);
                if byte_idx < self.buf.len() {
                    return read_bool_property(self.buf.as_ptr(), &info);
                }
                return None;
            }
            Some(self.buf[info.offset] != 0)
        }

        pub unsafe fn call(
            &mut self,
            g: &EngineGlobals,
            target: *mut UObject,
            func: *mut UFunction,
        ) -> Result<(), String> {
            if target.is_null() || func.is_null() {
                return Err("null ProcessEvent target or func".to_string());
            }
            let psize = (*func).parms_size as usize;
            if psize > self.buf.len() {
                return Err(format!("ParmsSize {psize:#x} exceeds DynParams buffer"));
            }
            invoke_process_event(
                g,
                target as *mut c_void,
                func as *mut c_void,
                self.buf.as_mut_ptr() as *mut c_void,
            )
        }

        pub unsafe fn call_with_filter(
            &mut self,
            g: &EngineGlobals,
            target: *mut UObject,
            func: *mut UFunction,
            filter: lutt_ue5::ProcessEventCallback,
        ) -> Result<(), String> {
            if target.is_null() || func.is_null() {
                return Err("null ProcessEvent target or func".to_string());
            }
            let psize = (*func).parms_size as usize;
            if psize > self.buf.len() {
                return Err(format!("ParmsSize {psize:#x} exceeds DynParams buffer"));
            }
            invoke_process_event_with_filter(
                g,
                target as *mut c_void,
                func as *mut c_void,
                self.buf.as_mut_ptr() as *mut c_void,
                filter,
            )
        }
    }

    pub unsafe fn guobject_array(g: &EngineGlobals) -> Option<&'static FUObjectArray> {
        if g.guobject_array == 0 || !is_readable_range(g.guobject_array, size_of::<FUObjectArray>()) {
            return None;
        }
        Some(&*(g.guobject_array as *const FUObjectArray))
    }

    pub unsafe fn resolve_weak(g: &EngineGlobals, weak: FWeakObjectPtr) -> Option<*mut UObject> {
        let arr = guobject_array(g)?;
        arr.resolve_weak(weak)
    }

    pub unsafe fn make_weak(g: &EngineGlobals, obj: *mut UObject) -> FWeakObjectPtr {
        if obj.is_null() {
            return FWeakObjectPtr::INVALID;
        }
        let Some(arr) = guobject_array(g) else { return FWeakObjectPtr::INVALID };
        (*obj).to_weak(arr)
    }

    pub unsafe fn get_live_gworld(g: &EngineGlobals) -> Option<*mut UObject> {
        let slot = if g.gworld != 0 { g.gworld } else { g.gworld_alt };
        if slot == 0 || !is_readable_range(slot, size_of::<usize>()) {
            return None;
        }
        let ptr = *(slot as *const *mut UObject);
        if ptr.is_null() || !is_readable_range(ptr as usize, size_of::<UObject>()) {
            return None;
        }
        Some(ptr)
    }

    pub unsafe fn find_fn_on_obj(
        g: &EngineGlobals,
        obj: *mut UObject,
        name: &str,
    ) -> Option<*mut UFunction> {
        if obj.is_null() || (*obj).class_private.is_null() {
            return None;
        }
        let pool = global_name_pool(g)?;
        find_function_on_class((*obj).class_private, pool, name)
    }

    pub unsafe fn read_obj_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
    ) -> Option<*mut UObject> {
        if obj.is_null() || (*obj).class_private.is_null() {
            return None;
        }
        let pool = global_name_pool(g)?;
        let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)?;
        let ptr = *((obj as *const u8).add(info.offset) as *const *mut UObject);
        if ptr.is_null() || !is_readable_range(ptr as usize, size_of::<UObject>()) {
            None
        } else {
            Some(ptr)
        }
    }

    pub unsafe fn write_obj_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
        value: *mut UObject,
    ) -> bool {
        if obj.is_null() || (*obj).class_private.is_null() {
            return false;
        }
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)
        else {
            return false;
        };
        core::ptr::write_unaligned((obj as *mut u8).add(info.offset) as *mut *mut UObject, value);
        true
    }

    pub unsafe fn read_bool_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
    ) -> Option<bool> {
        if obj.is_null() || (*obj).class_private.is_null() {
            return None;
        }
        let pool = global_name_pool(g)?;
        let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)?;
        read_bool_property(obj as *const u8, &info)
    }

    pub unsafe fn write_bool_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
        value: bool,
    ) -> bool {
        if obj.is_null() || (*obj).class_private.is_null() {
            return false;
        }
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)
        else {
            return false;
        };
        write_bool_property(obj as *mut u8, &info, value)
    }

    pub unsafe fn stop_widget_animation(
        g: &EngineGlobals,
        widget: *mut UObject,
        anim: *mut UObject,
    ) -> bool {
        if widget.is_null() || anim.is_null() {
            return false;
        }
        let Some(func) = find_fn_on_obj(g, widget, "StopAnimation") else {
            return false;
        };
        let mut p = DynParams::new();
        let wrote = p.write_prop(g, func, "InAnimation", anim)
            || p.write_prop(g, func, "Animation", anim);
        wrote && p.call(g, widget, func).is_ok()
    }

    pub unsafe fn write_ftext_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
        text: &str,
    ) -> bool {
        if obj.is_null() || (*obj).class_private.is_null() {
            return false;
        }
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)
        else {
            return false;
        };
        if info.element_size as usize != size_of::<FText>() {
            return false;
        }
        let Some(ftext) = make_ftext(g, text) else { return false };
        if !ftext.is_valid() {
            return false;
        }
        let dst = (obj as usize).saturating_add(info.offset);
        if !is_readable_range(dst, size_of::<FText>()) {
            return false;
        }
        core::ptr::write_unaligned(dst as *mut FText, ftext);
        true
    }

    pub unsafe fn write_linear_color_prop(
        g: &EngineGlobals,
        obj: *mut UObject,
        prop_name: &str,
        col: FLinearColor,
    ) -> bool {
        if obj.is_null() || (*obj).class_private.is_null() {
            return false;
        }
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop_name)
        else {
            return false;
        };
        core::ptr::write_unaligned((obj as *mut u8).add(info.offset) as *mut FLinearColor, col);
        true
    }

    pub unsafe fn find_live_objects_by_class(
        g: &EngineGlobals,
        class_name: &str,
    ) -> Vec<*mut UObject> {
        find_live_objects_by_classes(g, &[class_name])
    }

    pub unsafe fn find_live_objects_by_classes(
        g: &EngineGlobals,
        class_names: &[&str],
    ) -> Vec<*mut UObject> {
        let mut out = Vec::new();
        let mut target_fnames: Vec<FName> = Vec::with_capacity(class_names.len());
        for &class_name in class_names {
            if let Some(fname) = resolve_cached_class_fname(g, class_name) {
                if !target_fnames.iter().any(|tf| {
                    tf.comparison_index == fname.comparison_index && tf.number == fname.number
                }) {
                    target_fnames.push(fname);
                }
            }
        }
        if target_fnames.is_empty() {
            return out;
        }
        let Some(arr) = guobject_array(g) else { return out };
        let total = arr.num_elements().max(0) as usize;
        if total == 0 {
            return out;
        }
        let objects = arr.obj_objects.objects;
        let num_chunks = arr.obj_objects.num_chunks.max(0) as usize;
        if objects.is_null()
            || num_chunks == 0
            || !is_readable_range(objects as usize, num_chunks * size_of::<usize>())
        {
            return out;
        }
        let chunk_cap = FChunkedFixedUObjectArray::ELEMENTS_PER_CHUNK;
        let item_sz = size_of::<FUObjectItem>();
        let mut remaining = total;
        for chunk_idx in 0..num_chunks {
            if remaining == 0 {
                break;
            }
            let count = remaining.min(chunk_cap);
            remaining -= count;
            let chunk = *objects.add(chunk_idx);
            if !is_plausible_user_ptr(chunk as usize)
                || !is_readable_range(chunk as usize, count * item_sz)
            {
                continue;
            }
            let slice = core::slice::from_raw_parts(chunk, count);
            for item in slice {
                if item.is_unreachable_or_garbage() {
                    continue;
                }
                let obj = item.object;
                if !is_plausible_user_ptr(obj as usize) {
                    continue;
                }
                if (*obj).is_being_destroyed()
                    || !is_live_non_template_object_flags((*obj).object_flags)
                {
                    continue;
                }
                let cls = (*obj).class_private;
                if !is_plausible_user_ptr(cls as usize) {
                    continue;
                }
                let cls_fname = (*cls).base.base.base.name_private;
                if target_fnames.iter().any(|tf| {
                    cls_fname.comparison_index == tf.comparison_index
                        && cls_fname.number == tf.number
                }) && is_readable_range(obj as usize, size_of::<UObject>())
                    && is_readable_range(cls as usize, size_of::<UObject>())
                {
                    out.push(obj);
                }
            }
        }
        out
    }

    /// Returns `true` iff `widget` is live (non-null, readable, not being destroyed) and
    /// `UUserWidget::IsInViewport()` returns `true`. Returns `false` if `IsInViewport` is
    /// unavailable, fails to invoke, or returns `false`.
    pub unsafe fn is_widget_in_viewport(g: &EngineGlobals, widget: *mut UObject) -> bool {
        if widget.is_null()
            || !is_plausible_user_ptr(widget as usize)
            || !is_readable_range(widget as usize, size_of::<UObject>())
            || (*widget).is_being_destroyed()
        {
            return false;
        }
        find_fn_on_obj(g, widget, "IsInViewport")
            .and_then(|func| {
                let mut p = DynParams::new();
                p.call(g, widget, func).ok()?;
                p.read_bool(g, func, "ReturnValue")
            })
            .unwrap_or(false)
    }

    unsafe fn widget_has_non_null_parent(g: &EngineGlobals, widget: *mut UObject) -> bool {
        find_fn_on_obj(g, widget, "GetParent")
            .and_then(|func| {
                let mut p = DynParams::new();
                p.call(g, widget, func).ok()?;
                p.read_prop::<*mut UObject>(g, func, "ReturnValue")
                    .map(|ptr| !ptr.is_null() && is_plausible_user_ptr(ptr as usize))
            })
            .unwrap_or(false)
    }

    /// Returns `true` if `widget` is live and mounted on screen, either directly via
    /// `UUserWidget::IsInViewport()` or as the active child of a live `OwningStack` widget
    /// (`OwningStack.ActiveStackableWidget == widget` with a non-null parent), filtering out
    /// retired or destroying un-GC'd menu widgets.
    pub unsafe fn is_widget_active_in_viewport(g: &EngineGlobals, widget: *mut UObject) -> bool {
        if widget.is_null()
            || !is_plausible_user_ptr(widget as usize)
            || !is_readable_range(widget as usize, size_of::<UObject>())
            || (*widget).is_being_destroyed()
        {
            return false;
        }
        if is_widget_in_viewport(g, widget) {
            return true;
        }
        let Some(stack) = read_obj_prop(g, widget, "OwningStack") else {
            return false;
        };
        if !is_plausible_user_ptr(stack as usize)
            || !is_readable_range(stack as usize, size_of::<UObject>())
            || (*stack).is_being_destroyed()
        {
            return false;
        }
        let is_active_on_stack = read_obj_prop(g, stack, "ActiveStackableWidget")
            .is_some_and(|active| active == widget);
        if !is_active_on_stack || !widget_has_non_null_parent(g, widget) {
            return false;
        }
        is_widget_in_viewport(g, stack) || widget_has_non_null_parent(g, stack)
    }

    pub unsafe fn get_primary_player_controller(
        g: &EngineGlobals,
        world: *mut UObject,
    ) -> Option<*mut UObject> {
        let cdo = find_object_cached_safe(g, "/Script/Engine.Default__GameplayStatics", false);
        if !cdo.is_null() {
            if let Some(func) = find_fn_on_obj(g, cdo, "GetPlayerController") {
                let mut p = DynParams::new();
                p.write_prop(g, func, "WorldContextObject", world);
                p.write_prop(g, func, "PlayerIndex", 0i32);
                if p.call(g, cdo, func).is_ok() {
                    if let Some(pc) = p.read_prop::<*mut UObject>(g, func, "ReturnValue") {
                        if !pc.is_null() {
                            return Some(pc);
                        }
                    }
                }
            }
        }
        find_live_objects_by_class(g, "PlayerController_HolidayDefault_C")
            .into_iter()
            .next()
            .or_else(|| find_live_objects_by_class(g, "PC_Holiday_C").into_iter().next())
            .or_else(|| find_live_objects_by_class(g, "PlayerController").into_iter().next())
    }

    pub unsafe fn find_or_load_class(g: &EngineGlobals, path: &str) -> *mut UClass {
        find_object_cached_safe(g, path, true) as *mut UClass
    }

    pub unsafe fn create_user_widget(
        g: &EngineGlobals,
        world: *mut UObject,
        widget_class: *mut UClass,
        pc: *mut UObject,
    ) -> Option<*mut UObject> {
        if widget_class.is_null() {
            return None;
        }
        let cdo = find_object_cached_safe(g, "/Script/UMG.Default__WidgetBlueprintLibrary", false);
        if cdo.is_null() {
            return None;
        }
        let func = find_fn_on_obj(g, cdo, "Create")?;
        let mut p = DynParams::new();
        p.write_prop(g, func, "WorldContextObject", world);
        p.write_prop(g, func, "WidgetType", widget_class as *mut UObject);
        p.write_prop(g, func, "OwningPlayer", pc);
        p.call(g, cdo, func).ok()?;
        let ret = p.read_prop::<*mut UObject>(g, func, "ReturnValue")?;
        (!ret.is_null()).then_some(ret)
    }

    pub unsafe fn ensure_widget_tree(
        g: &EngineGlobals,
        user_widget: *mut UObject,
    ) -> Option<*mut UObject> {
        if let Some(wt) = read_obj_prop(g, user_widget, "WidgetTree") {
            return Some(wt);
        }
        let wt_cls = find_or_load_class(g, "/Script/UMG.WidgetTree");
        if wt_cls.is_null() {
            return None;
        }
        let wt = static_construct_object(g, wt_cls, user_widget, FName::NONE).ok()?;
        let _ = write_obj_prop(g, user_widget, "WidgetTree", wt);
        Some(wt)
    }

    pub unsafe fn construct_widget_in_tree(
        g: &EngineGlobals,
        widget_tree: *mut UObject,
        class_path: &str,
    ) -> Option<*mut UObject> {
        let cls = find_or_load_class(g, class_path);
        if cls.is_null() {
            return None;
        }
        static_construct_object(g, cls, widget_tree, FName::NONE).ok()
    }

    pub unsafe fn make_ftext(g: &EngineGlobals, text: &str) -> Option<FText> {
        let cdo = find_object_cached_safe(g, "/Script/Engine.Default__KismetTextLibrary", false);
        if cdo.is_null() {
            return None;
        }
        let func = find_fn_on_obj(g, cdo, "Conv_StringToText")?;
        let fmem = FMemory::from_globals(g);
        let ue_str = UeFString::from_str(fmem, text).ok()?;
        let mut p = DynParams::new();
        let wrote = p.write_prop(g, func, "InString", *ue_str.as_raw())
            || p.write_prop(g, func, "inString", *ue_str.as_raw());
        if !wrote {
            return None;
        }
        p.call(g, cdo, func).ok()?;
        let ret = p.read_prop::<FText>(g, func, "ReturnValue")?;
        drop(ue_str);
        ret.is_valid().then_some(ret)
    }

    pub unsafe fn ftext_to_string(g: &EngineGlobals, ftext: FText) -> Option<String> {
        if !ftext.is_valid() {
            return None;
        }
        let cdo = find_object_cached_safe(g, "/Script/Engine.Default__KismetTextLibrary", false);
        if cdo.is_null() {
            return None;
        }
        let func = find_fn_on_obj(g, cdo, "Conv_TextToString")?;
        let mut p = DynParams::new();
        if !p.write_prop(g, func, "InText", ftext) {
            return None;
        }
        p.call(g, cdo, func).ok()?;
        let raw = p.read_prop::<FString>(g, func, "ReturnValue")?;
        let n = (raw.data.num.max(0) as usize).min(4096);
        let s = if !raw.data.data.is_null()
            && n > 0
            && is_readable_range(raw.data.data as usize, n * size_of::<u16>())
        {
            let slice = core::slice::from_raw_parts(raw.data.data, n);
            let trimmed = slice.strip_suffix(&[0u16]).unwrap_or(slice);
            String::from_utf16_lossy(trimmed)
        } else {
            String::new()
        };
        if !raw.data.data.is_null() {
            let fmem = FMemory::from_globals(g);
            fmem.free(raw.data.data as *mut c_void);
        }
        Some(s)
    }

    pub unsafe fn set_text_block(g: &EngineGlobals, widget: *mut UObject, text: &str) -> bool {
        let display = crate::ui::registry::format_slate_display_text(text);
        let render_str = if display.is_empty() && !text.trim().is_empty() {
            text
        } else {
            &display
        };
        let Some(ftext) = make_ftext(g, render_str) else { return false };
        let Some(func) = find_fn_on_obj(g, widget, "SetText") else { return false };
        let mut p = DynParams::new();
        if !p.write_prop(g, func, "InText", ftext) {
            return false;
        }
        p.call(g, widget, func).is_ok()
    }

    pub unsafe fn set_text_color(g: &EngineGlobals, widget: *mut UObject, col: FLinearColor) {
        if widget.is_null()
            || !is_readable_range(widget as usize, size_of::<UObject>())
            || !is_finite_color(col)
            || crate::sync::is_local_loading_screen()
        {
            return;
        }
        if let Some(func) = find_fn_on_obj(g, widget, "SetColorAndOpacity") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InColorAndOpacity", FSlateColor::specified(col));
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn set_text_justification(g: &EngineGlobals, widget: *mut UObject, justify: u8) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetJustification") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InJustification", justify);
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn set_text_autowrap(g: &EngineGlobals, widget: *mut UObject, wrap: bool) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetAutoWrapText") {
            let mut p = DynParams::new();
            p.write_bool(g, func, "InAutoTextWrap", wrap);
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn resolve_lutt_font(g: &EngineGlobals, bold: bool) -> *const c_void {
        let path = if bold { PATH_FONT_PALLY_BOLD } else { PATH_FONT_PALLY_MEDIUM };
        find_object_cached_safe(g, path, true) as *const c_void
    }

    pub unsafe fn resolve_unicode_font(g: &EngineGlobals) -> *const c_void {
        let roboto = find_object_cached_safe(g, PATH_FONT_ENGINE_ROBOTO, true) as *const c_void;
        if !roboto.is_null() {
            roboto
        } else {
            resolve_lutt_font(g, true)
        }
    }

    unsafe fn apply_font_object(
        g: &EngineGlobals,
        widget: *mut UObject,
        font_obj: *const c_void,
        size: f32,
        bold: bool,
    ) {
        if font_obj.is_null() {
            return;
        }
        let Some(func) = find_fn_on_obj(g, widget, "SetFont") else { return };
        let typeface = fname_from_str(
            g,
            if bold { "Bold" } else { "Regular" },
            EFindName::Find,
        )
        .unwrap_or(FName::NONE);
        let mut info = FSlateFontInfo::with_font_and_size(font_obj, size);
        info.typeface_font_name = typeface;
        info.outline_settings.outline_size = 0;
        let mut p = DynParams::new();
        p.write_prop(g, func, "InFontInfo", info);
        let _ = p.call(g, widget, func);
    }

    pub unsafe fn set_text_font(g: &EngineGlobals, widget: *mut UObject, size: f32, bold: bool) {
        let font_obj = resolve_lutt_font(g, bold);
        apply_font_object(g, widget, font_obj, size, bold);
    }

    /// Selects UE5's composite `Roboto` fallback font (`DroidSansFallback` + `NotoNaskhArabicUI`)
    /// whenever `text` contains non-Latin characters, preserving `Pally` for Latin UI copy.
    pub unsafe fn set_text_font_for_text(
        g: &EngineGlobals,
        widget: *mut UObject,
        text: &str,
        size: f32,
        bold: bool,
    ) {
        let font_obj = if crate::ui::registry::text_needs_unicode_font(text) {
            resolve_unicode_font(g)
        } else {
            resolve_lutt_font(g, bold)
        };
        apply_font_object(g, widget, font_obj, size, bold);
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn style_text_block(
        g: &EngineGlobals,
        widget: *mut UObject,
        text: &str,
        color: FLinearColor,
        size: f32,
        bold: bool,
        justify: u8,
        autowrap: bool,
    ) {
        let display = crate::ui::registry::format_slate_display_text(text);
        let render_str = if display.is_empty() && !text.trim().is_empty() {
            text
        } else {
            &display
        };
        let _ = set_text_block(g, widget, render_str);
        set_text_color(g, widget, color);
        set_text_font_for_text(g, widget, render_str, size, bold);
        set_text_justification(g, widget, justify);
        set_text_autowrap(g, widget, autowrap);
    }

    pub unsafe fn set_widget_visibility(g: &EngineGlobals, widget: *mut UObject, vis: u8) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetVisibility") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InVisibility", vis);
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn get_widget_visibility(g: &EngineGlobals, widget: *mut UObject) -> Option<u8> {
        let func = find_fn_on_obj(g, widget, "GetVisibility")?;
        let mut p = DynParams::new();
        p.call(g, widget, func).ok()?;
        p.read_prop::<u8>(g, func, "ReturnValue")
    }

    pub unsafe fn set_widget_render_opacity(g: &EngineGlobals, widget: *mut UObject, opacity: f32) {
        if let Some(func) = find_fn_on_obj(g, widget, "SetRenderOpacity") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InOpacity", opacity);
            let _ = p.call(g, widget, func);
        }
    }

    pub unsafe fn get_widget_render_opacity(g: &EngineGlobals, widget: *mut UObject) -> Option<f32> {
        let func = find_fn_on_obj(g, widget, "GetRenderOpacity")?;
        let mut p = DynParams::new();
        p.call(g, widget, func).ok()?;
        p.read_prop::<f32>(g, func, "ReturnValue")
    }

    pub unsafe fn set_widget_render_transform_angle(
        g: &EngineGlobals,
        widget: *mut UObject,
        angle: f32,
    ) -> bool {
        let Some(func) = find_fn_on_obj(g, widget, "SetRenderTransformAngle") else {
            return false;
        };
        let mut p = DynParams::new();
        if !write_first_float_param(g, func, &["Angle", "InAngle"], &mut p, angle) {
            return false;
        }
        p.call(g, widget, func).is_ok()
    }

    pub unsafe fn set_button_transparent(g: &EngineGlobals, btn: *mut UObject) {
        let clear = FLinearColor { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
        if let Some(f) = find_fn_on_obj(g, btn, "SetBackgroundColor") {
            let mut p = DynParams::new();
            p.write_prop(g, f, "InBackgroundColor", clear);
            let _ = p.call(g, btn, f);
        }
        if let Some(f) = find_fn_on_obj(g, btn, "SetColorAndOpacity") {
            let mut p = DynParams::new();
            p.write_prop(g, f, "InColorAndOpacity", clear);
            let _ = p.call(g, btn, f);
        }
    }

    /// Recursively walks a `UUserWidget`'s `WidgetTree -> RootWidget` via UE 5.4's
    /// `UPanelWidget::GetChildrenCount`/`GetChildAt` and `UContentWidget::GetContent`,
    /// returning `(widget_name, widget_ptr)` for every descendant `UTextBlock`-like widget.
    pub unsafe fn collect_widget_tree_text_blocks(
        g: &EngineGlobals,
        widget: *mut UObject,
    ) -> Vec<(String, *mut UObject)> {
        let mut out = Vec::new();
        let Some(wt) = read_obj_prop(g, widget, "WidgetTree") else { return out };
        let Some(pool) = global_name_pool(g) else { return out };
        let mut visited = std::collections::HashSet::<usize>::new();
        let mut stack: Vec<(*mut UObject, usize)> = Vec::new();

        if let Some(root) = read_obj_prop(g, wt, "RootWidget") {
            stack.push((root, 0));
        }

        // Fallback: also seed from `AllWidgets` if present on this build.
        if !(*wt).class_private.is_null() {
            if let Some(info) = resolve_property_offset(&(*(*wt).class_private).base, pool, "AllWidgets") {
                let arr = &*((wt as *const u8).add(info.offset) as *const TArray<*mut UObject>);
                let n = (arr.num.max(0) as usize).min(64);
                if !arr.data.is_null()
                    && n > 0
                    && is_readable_range(arr.data as usize, n * size_of::<usize>())
                {
                    for i in 0..n {
                        let child = *arr.data.add(i);
                        if is_plausible_user_ptr(child as usize) {
                            stack.push((child, 0));
                        }
                    }
                }
            }
        }

        while let Some((node, depth)) = stack.pop() {
            if depth > 16 || visited.len() >= 128 {
                continue;
            }
            if !is_plausible_user_ptr(node as usize)
                || !visited.insert(node as usize)
                || !is_readable_range(node as usize, size_of::<UObject>())
            {
                continue;
            }
            if find_fn_on_obj(g, node, "SetText").is_some()
                && find_fn_on_obj(g, node, "SetColorAndOpacity").is_some()
            {
                let nm = pool.resolve_name((*node).name_private).unwrap_or_default();
                out.push((nm, node));
            }
            if let Some(cnt_fn) = find_fn_on_obj(g, node, "GetChildrenCount") {
                if let Some(at_fn) = find_fn_on_obj(g, node, "GetChildAt") {
                    let mut cp = DynParams::new();
                    if cp.call(g, node, cnt_fn).is_ok() {
                        let count = cp
                            .read_prop::<i32>(g, cnt_fn, "ReturnValue")
                            .unwrap_or(0)
                            .clamp(0, 64);
                        for idx in (0..count).rev() {
                            let mut ap = DynParams::new();
                            ap.write_prop::<i32>(g, at_fn, "Index", idx);
                            if ap.call(g, node, at_fn).is_ok() {
                                if let Some(ch) = ap.read_prop::<*mut UObject>(g, at_fn, "ReturnValue") {
                                    if is_plausible_user_ptr(ch as usize) {
                                        stack.push((ch, depth + 1));
                                    }
                                }
                            }
                        }
                    }
                }
            } else if let Some(get_c) = find_fn_on_obj(g, node, "GetContent") {
                let mut gp = DynParams::new();
                if gp.call(g, node, get_c).is_ok() {
                    if let Some(ch) = gp.read_prop::<*mut UObject>(g, get_c, "ReturnValue") {
                        if is_plausible_user_ptr(ch as usize) {
                            stack.push((ch, depth + 1));
                        }
                    }
                }
            }
        }
        out
    }

    unsafe fn walk_widget_tree_text_blocks(g: &EngineGlobals, widget: *mut UObject) -> Vec<*mut UObject> {
        collect_widget_tree_text_blocks(g, widget)
            .into_iter()
            .map(|(_, ptr)| ptr)
            .collect()
    }

    pub unsafe fn suppress_generic_button_internal_text(g: &EngineGlobals, btn: *mut UObject) {
        for prop_nm in ["ButtonText", "Button Text"] {
            let _ = write_ftext_prop(g, btn, prop_nm, "");
        }
        if let Some(txt_widget) = read_obj_prop(g, btn, "TextWidget") {
            let _ = set_text_block(g, txt_widget, "");
            set_widget_visibility(g, txt_widget, slate_visibility::COLLAPSED);
        }
        for tb in walk_widget_tree_text_blocks(g, btn) {
            let _ = set_text_block(g, tb, "");
            set_widget_visibility(g, tb, slate_visibility::COLLAPSED);
        }
    }

    pub unsafe fn set_button_label(
        g: &EngineGlobals,
        btn: *mut UObject,
        text: &str,
        text_color: Option<FLinearColor>,
    ) -> bool {
        let mut any = false;
        for prop_nm in ["ButtonText", "Button Text"] {
            if write_ftext_prop(g, btn, prop_nm, text) {
                any = true;
            }
        }
        if let Some(txt_widget) = read_obj_prop(g, btn, "TextWidget") {
            if set_text_block(g, txt_widget, text) {
                any = true;
            }
            if let Some(c) = text_color {
                set_text_color(g, txt_widget, c);
            }
        }
        for tb in walk_widget_tree_text_blocks(g, btn) {
            if set_text_block(g, tb, text) {
                any = true;
            }
            if let Some(c) = text_color {
                set_text_color(g, tb, c);
            }
        }
        any
    }

    pub unsafe fn set_button_colors(
        g: &EngineGlobals,
        btn: *mut UObject,
        base: FLinearColor,
        shadow: FLinearColor,
    ) {
        let _ = write_linear_color_prop(g, btn, "Color_Base", base);
        let _ = write_linear_color_prop(g, btn, "Color_Shadow", shadow);
        if let Some(func) = find_fn_on_obj(g, btn, "SetButtonColors") {
            let mut p = DynParams::new();
            let b_ok = p.write_prop(g, func, "Color_Base", base)
                || p.write_prop(g, func, "BaseColor", base)
                || p.write_prop(g, func, "Base", base);
            let s_ok = p.write_prop(g, func, "Color_Shadow", shadow)
                || p.write_prop(g, func, "ShadowColor", shadow)
                || p.write_prop(g, func, "Shadow", shadow);
            if b_ok || s_ok {
                let _ = p.call(g, btn, func);
            }
        }
    }

    pub unsafe fn set_image_texture(g: &EngineGlobals, img: *mut UObject, tex: *mut UObject) {
        if let Some(func) = find_fn_on_obj(g, img, "SetBrushFromTexture") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "Texture", tex);
            p.write_bool(g, func, "bMatchSize", false);
            let _ = p.call(g, img, func);
        }
    }

    pub unsafe fn set_image_color(g: &EngineGlobals, img: *mut UObject, col: FLinearColor) {
        if let Some(func) = find_fn_on_obj(g, img, "SetColorAndOpacity") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InColorAndOpacity", col);
            let _ = p.call(g, img, func);
        }
    }

    pub unsafe fn set_border_color(g: &EngineGlobals, border: *mut UObject, col: FLinearColor) {
        if border.is_null()
            || !is_readable_range(border as usize, size_of::<UObject>())
            || !is_finite_color(col)
            || crate::sync::is_local_loading_screen()
        {
            return;
        }
        if let Some(func) = find_fn_on_obj(g, border, "SetBrushColor") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "InBrushColor", col);
            let _ = p.call(g, border, func);
        }
    }

    pub unsafe fn set_border_material(g: &EngineGlobals, border: *mut UObject, mat_path: &str) {
        let mat = find_object_cached_safe(g, mat_path, true);
        if !mat.is_null() {
            if let Some(func) = find_fn_on_obj(g, border, "SetBrushFromMaterial") {
                let mut p = DynParams::new();
                p.write_prop(g, func, "Material", mat);
                let _ = p.call(g, border, func);
            }
        }
    }

    pub unsafe fn add_child_to_panel(
        g: &EngineGlobals,
        panel: *mut UObject,
        child: *mut UObject,
    ) -> Option<*mut UObject> {
        let func = find_fn_on_obj(g, panel, "AddChild")?;
        let mut p = DynParams::new();
        p.write_prop(g, func, "Content", child);
        p.call(g, panel, func).ok()?;
        p.read_prop::<*mut UObject>(g, func, "ReturnValue")
    }

    pub unsafe fn clear_panel_children(g: &EngineGlobals, panel: *mut UObject) {
        if let Some(func) = find_fn_on_obj(g, panel, "ClearChildren") {
            let mut p = DynParams::new();
            let _ = p.call(g, panel, func);
        }
    }

    pub unsafe fn add_child_to_canvas(
        g: &EngineGlobals,
        canvas: *mut UObject,
        child: *mut UObject,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    ) -> Option<*mut UObject> {
        let func = find_fn_on_obj(g, canvas, "AddChildToCanvas")?;
        let mut p = DynParams::new();
        p.write_prop(g, func, "Content", child);
        p.call(g, canvas, func).ok()?;
        let slot = p.read_prop::<*mut UObject>(g, func, "ReturnValue")?;
        if !slot.is_null() {
            set_canvas_slot_pos_size(g, slot, x, y, w, h);
        }
        Some(slot)
    }

    unsafe fn resolve_first_input_param(
        g: &EngineGlobals,
        func: *mut UFunction,
        preferred_names: &[&str],
    ) -> Option<PropertyInfo> {
        let pool = global_name_pool(g)?;
        for &nm in preferred_names {
            if let Some(info) = resolve_property_offset(&(*func).base, pool, nm) {
                return Some(info);
            }
        }
        let mut field = (*func).base.child_properties;
        while !field.is_null() {
            let is_prop = (*field).class_private.is_null()
                || ((*(*field).class_private).cast_flags & field_cast_flags::CASTCLASS_FPROPERTY)
                    != 0;
            if is_prop {
                let prop = &*(field as *const FProperty);
                if (prop.property_flags & CPF_PARM) != 0
                    && (prop.property_flags & CPF_RETURN_PARM) == 0
                {
                    if let Some(nm) = pool.resolve_name((*field).name_private) {
                        if let Some(info) = resolve_property_offset(&(*func).base, pool, &nm) {
                            return Some(info);
                        }
                    }
                }
            }
            field = (*field).next;
        }
        None
    }

    unsafe fn copy_getter_return_to_setter(
        g: &EngineGlobals,
        src_obj: *mut UObject,
        get_fn_name: &str,
        dst_obj: *mut UObject,
        set_fn_name: &str,
        preferred_param_names: &[&str],
    ) -> bool {
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(get_fn) = find_fn_on_obj(g, src_obj, get_fn_name) else { return false };
        let Some(set_fn) = find_fn_on_obj(g, dst_obj, set_fn_name) else { return false };
        let Some(ret_info) = resolve_property_offset(&(*get_fn).base, pool, "ReturnValue") else {
            return false;
        };
        let Some(param_info) = resolve_first_input_param(g, set_fn, preferred_param_names) else {
            return false;
        };

        let mut gp = DynParams::new();
        if gp.call(g, src_obj, get_fn).is_err() {
            return false;
        }

        let mut sp = DynParams::new();
        if ret_info.bool_meta.is_some() && param_info.bool_meta.is_some() {
            if ret_info.offset + 4 > gp.buf.len() || param_info.offset + 4 > sp.buf.len() {
                return false;
            }
            let Some(val) = read_bool_property(gp.buf.as_ptr(), &ret_info) else {
                return false;
            };
            if !write_bool_property(sp.buf.as_mut_ptr(), &param_info, val) {
                return false;
            }
        } else {
            let sz = ret_info.element_size.max(0) as usize;
            if sz == 0
                || ret_info.element_size != param_info.element_size
                || ret_info.offset + sz > gp.buf.len()
                || param_info.offset + sz > sp.buf.len()
            {
                return false;
            }
            core::ptr::copy_nonoverlapping(
                gp.buf.as_ptr().add(ret_info.offset),
                sp.buf.as_mut_ptr().add(param_info.offset),
                sz,
            );
        }
        sp.call(g, dst_obj, set_fn).is_ok()
    }

    /// Copies `UCanvasPanelSlot` layout metadata (`LayoutData`, `Anchors`, `Alignment`,
    /// `AutoSize`, and `ZOrder`) from `src_slot` to `dst_slot` via dynamic UFunction reflection.
    pub unsafe fn copy_canvas_slot_layout(
        g: &EngineGlobals,
        src_slot: *mut UObject,
        dst_slot: *mut UObject,
    ) -> bool {
        if src_slot.is_null() || dst_slot.is_null() {
            return false;
        }
        let mut any = false;
        any |= copy_getter_return_to_setter(
            g,
            src_slot,
            "GetLayout",
            dst_slot,
            "SetLayout",
            &["InLayoutData", "LayoutData"],
        );
        any |= copy_getter_return_to_setter(
            g,
            src_slot,
            "GetAnchors",
            dst_slot,
            "SetAnchors",
            &["InAnchors", "Anchors"],
        );
        any |= copy_getter_return_to_setter(
            g,
            src_slot,
            "GetAlignment",
            dst_slot,
            "SetAlignment",
            &["InAlignment", "Alignment"],
        );
        any |= copy_getter_return_to_setter(
            g,
            src_slot,
            "GetAutoSize",
            dst_slot,
            "SetAutoSize",
            &["InbAutoSize", "bAutoSize", "InAutoSize"],
        );
        any |= copy_getter_return_to_setter(
            g,
            src_slot,
            "GetZOrder",
            dst_slot,
            "SetZOrder",
            &["InZOrder", "ZOrder"],
        );
        any
    }

    /// Adds `child` to `canvas`, copies `ref_slot`'s `Anchors`, `Alignment`, `AutoSize`,
    /// and `ZOrder`, then applies the requested `(x, y, w, h)` position & size in `ref_slot`'s
    /// anchor coordinate space.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn add_child_to_canvas_matching_slot(
        g: &EngineGlobals,
        canvas: *mut UObject,
        child: *mut UObject,
        ref_slot: *mut UObject,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    ) -> Option<*mut UObject> {
        let func = find_fn_on_obj(g, canvas, "AddChildToCanvas")?;
        let mut p = DynParams::new();
        p.write_prop(g, func, "Content", child);
        p.call(g, canvas, func).ok()?;
        let slot = p.read_prop::<*mut UObject>(g, func, "ReturnValue")?;
        if !slot.is_null() {
            let _ = copy_canvas_slot_layout(g, ref_slot, slot);
            set_canvas_slot_pos_size(g, slot, x, y, w, h);
        }
        Some(slot)
    }

    pub unsafe fn set_canvas_slot_pos_size(
        g: &EngineGlobals,
        slot: *mut UObject,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    ) {
        if let Some(fpos) = find_fn_on_obj(g, slot, "SetPosition") {
            let mut sp = DynParams::new();
            sp.write_prop(g, fpos, "InPosition", FVector2D { x, y });
            let _ = sp.call(g, slot, fpos);
        }
        if let Some(fsz) = find_fn_on_obj(g, slot, "SetSize") {
            let mut sp = DynParams::new();
            sp.write_prop(g, fsz, "InSize", FVector2D { x: w, y: h });
            let _ = sp.call(g, slot, fsz);
        }
    }

    unsafe fn write_first_input_param<T: Copy>(
        g: &EngineGlobals,
        func: *mut UFunction,
        preferred_names: &[&str],
        p: &mut DynParams,
        value: T,
    ) -> bool {
        let Some(info) = resolve_first_input_param(g, func, preferred_names) else {
            return false;
        };
        let sz = size_of::<T>();
        if info.element_size as usize != sz || info.offset + sz > p.buf.len() {
            return false;
        }
        core::ptr::write_unaligned(p.buf.as_mut_ptr().add(info.offset) as *mut T, value);
        true
    }

    unsafe fn write_first_enum_param(
        g: &EngineGlobals,
        func: *mut UFunction,
        preferred_names: &[&str],
        p: &mut DynParams,
        value: u8,
    ) -> bool {
        let Some(info) = resolve_first_input_param(g, func, preferred_names) else {
            return false;
        };
        match info.element_size {
            1 if info.offset + 1 <= p.buf.len() => {
                p.buf[info.offset] = value;
                true
            }
            4 if info.offset + 4 <= p.buf.len() => {
                core::ptr::write_unaligned(
                    p.buf.as_mut_ptr().add(info.offset) as *mut u32,
                    value as u32,
                );
                true
            }
            _ => false,
        }
    }

    unsafe fn write_first_float_param(
        g: &EngineGlobals,
        func: *mut UFunction,
        preferred_names: &[&str],
        p: &mut DynParams,
        value: f32,
    ) -> bool {
        let Some(info) = resolve_first_input_param(g, func, preferred_names) else {
            return false;
        };
        match info.element_size {
            4 if info.offset + 4 <= p.buf.len() => {
                core::ptr::write_unaligned(p.buf.as_mut_ptr().add(info.offset) as *mut f32, value);
                true
            }
            8 if info.offset + 8 <= p.buf.len() => {
                core::ptr::write_unaligned(
                    p.buf.as_mut_ptr().add(info.offset) as *mut f64,
                    value as f64,
                );
                true
            }
            _ => false,
        }
    }

    /// Applies `UCanvasPanelSlot::SetAnchors` (`FAnchors`) and `SetOffsets` (`FMargin`) via
    /// verified dynamic UFunction reflection.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn set_canvas_slot_anchors_offsets(
        g: &EngineGlobals,
        slot: *mut UObject,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
    ) -> bool {
        if slot.is_null() || !is_readable_range(slot as usize, size_of::<UObject>()) {
            return false;
        }
        let anchors_ok = if let Some(fa) = find_fn_on_obj(g, slot, "SetAnchors") {
            let mut sp = DynParams::new();
            let anchors = FAnchors {
                minimum: FVector2D { x: min_x, y: min_y },
                maximum: FVector2D { x: max_x, y: max_y },
            };
            write_first_input_param(g, fa, &["InAnchors", "Anchors"], &mut sp, anchors)
                && sp.call(g, slot, fa).is_ok()
        } else {
            false
        };
        let offsets_ok = if let Some(fo) = find_fn_on_obj(g, slot, "SetOffsets") {
            let mut sp = DynParams::new();
            let margin = FMargin { left, top, right, bottom };
            write_first_input_param(
                g,
                fo,
                &["InOffset", "InOffsets", "Offsets"],
                &mut sp,
                margin,
            ) && sp.call(g, slot, fo).is_ok()
        } else {
            false
        };
        anchors_ok && offsets_ok
    }

    /// Applies `UCanvasPanelSlot::SetAlignment` (`FVector2D`) via dynamic UFunction reflection.
    pub unsafe fn set_canvas_slot_alignment(
        g: &EngineGlobals,
        slot: *mut UObject,
        ax: f64,
        ay: f64,
    ) -> bool {
        if slot.is_null() || !is_readable_range(slot as usize, size_of::<UObject>()) {
            return false;
        }
        let Some(fa) = find_fn_on_obj(g, slot, "SetAlignment") else {
            return false;
        };
        let mut sp = DynParams::new();
        write_first_input_param(
            g,
            fa,
            &["InAlignment", "Alignment"],
            &mut sp,
            FVector2D { x: ax, y: ay },
        ) && sp.call(g, slot, fa).is_ok()
    }

    /// Stretches a `UCanvasPanelSlot` to fill 100% of its parent canvas (`Anchors(0,0)-(1,1)`,
    /// `Offsets(0,0,0,0)`).
    pub unsafe fn set_canvas_slot_full_stretch(g: &EngineGlobals, slot: *mut UObject) -> bool {
        let ok = set_canvas_slot_anchors_offsets(g, slot, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0);
        let _ = set_canvas_slot_alignment(g, slot, 0.0, 0.0);
        ok
    }

    /// Wraps a `1920x1080` design `UCanvasPanel` inside `UScaleBox(ScaleToFit)` ->
    /// `USizeBox(1920, 1080)` full-stretched onto `root_canvas` so modals stay pixel-identical on
    /// 16:9, fit cleanly with 0px clipping on 16:10, and stay centered on 21:9/32:9.
    /// Falls back cleanly to `root_canvas` if any reflected UMG class/setter is unavailable.
    pub unsafe fn wrap_design_canvas_scale_to_fit(
        g: &EngineGlobals,
        wt: *mut UObject,
        root_canvas: *mut UObject,
    ) -> *mut UObject {
        let Some(scale_box) = construct_widget_in_tree(g, wt, "/Script/UMG.ScaleBox") else {
            return root_canvas;
        };
        let Some(size_box) = construct_widget_in_tree(g, wt, "/Script/UMG.SizeBox") else {
            return root_canvas;
        };
        let Some(design_canvas) = construct_widget_in_tree(g, wt, "/Script/UMG.CanvasPanel") else {
            return root_canvas;
        };

        let stretch_ok = if let Some(fs) = find_fn_on_obj(g, scale_box, "SetStretch") {
            let mut sp = DynParams::new();
            // EStretch::ScaleToFit = 2
            write_first_enum_param(g, fs, &["InStretch", "Stretch"], &mut sp, 2u8)
                && sp.call(g, scale_box, fs).is_ok()
        } else {
            false
        };
        if let Some(fd) = find_fn_on_obj(g, scale_box, "SetStretchDirection") {
            let mut sp = DynParams::new();
            // EStretchDirection::Both = 0
            if write_first_enum_param(
                g,
                fd,
                &["InStretchDirection", "StretchDirection"],
                &mut sp,
                0u8,
            ) {
                let _ = sp.call(g, scale_box, fd);
            }
        }
        let width_ok = if let Some(fw) = find_fn_on_obj(g, size_box, "SetWidthOverride") {
            let mut sp = DynParams::new();
            write_first_float_param(g, fw, &["InWidthOverride", "WidthOverride"], &mut sp, 1920.0)
                && sp.call(g, size_box, fw).is_ok()
        } else {
            false
        };
        let height_ok = if let Some(fh) = find_fn_on_obj(g, size_box, "SetHeightOverride") {
            let mut sp = DynParams::new();
            write_first_float_param(
                g,
                fh,
                &["InHeightOverride", "HeightOverride"],
                &mut sp,
                1080.0,
            ) && sp.call(g, size_box, fh).is_ok()
        } else {
            false
        };

        if !stretch_ok || !width_ok || !height_ok {
            return root_canvas;
        }

        set_widget_visibility(g, scale_box, slate_visibility::SELF_HIT_TEST_INVISIBLE);
        set_widget_visibility(g, size_box, slate_visibility::SELF_HIT_TEST_INVISIBLE);
        set_widget_visibility(g, design_canvas, slate_visibility::SELF_HIT_TEST_INVISIBLE);

        if add_child_to_panel(g, size_box, design_canvas).is_none() {
            return root_canvas;
        }
        if add_child_to_panel(g, scale_box, size_box).is_none() {
            return root_canvas;
        }
        let Some(slot) = add_child_to_canvas(g, root_canvas, scale_box, 0.0, 0.0, 1920.0, 1080.0)
        else {
            return root_canvas;
        };
        let _ = set_canvas_slot_full_stretch(g, slot);
        design_canvas
    }

    /// Queries the live GPU/VRAM dimensions of a `UTexture2D` via `Blueprint_GetSizeX/Y`.
    pub unsafe fn query_texture2d_size(g: &EngineGlobals, tex: *mut UObject) -> Option<(i32, i32)> {
        if tex.is_null() || !is_readable_range(tex as usize, size_of::<UObject>()) {
            return None;
        }
        let fx = find_fn_on_obj(g, tex, "Blueprint_GetSizeX")?;
        let fy = find_fn_on_obj(g, tex, "Blueprint_GetSizeY")?;
        let mut px = DynParams::new();
        px.call(g, tex, fx).ok()?;
        let w = px.read_prop::<i32>(g, fx, "ReturnValue")?;
        let mut py = DynParams::new();
        py.call(g, tex, fy).ok()?;
        let h = py.read_prop::<i32>(g, fy, "ReturnValue")?;
        if w > 0 && h > 0 { Some((w, h)) } else { None }
    }

    pub unsafe fn get_canvas_slot_pos_size(
        g: &EngineGlobals,
        widget: *mut UObject,
    ) -> Option<(*mut UObject, FVector2D, FVector2D)> {
        let slot = read_obj_prop(g, widget, "Slot")?;
        let fpos = find_fn_on_obj(g, slot, "GetPosition")?;
        let fsz = find_fn_on_obj(g, slot, "GetSize")?;
        let mut p1 = DynParams::new();
        p1.call(g, slot, fpos).ok()?;
        let pos = p1.read_prop::<FVector2D>(g, fpos, "ReturnValue")?;
        let mut p2 = DynParams::new();
        p2.call(g, slot, fsz).ok()?;
        let sz = p2.read_prop::<FVector2D>(g, fsz, "ReturnValue")?;
        Some((slot, pos, sz))
    }

    pub unsafe fn add_to_viewport(g: &EngineGlobals, widget: *mut UObject, z_order: i32) -> bool {
        let Some(add_fn) = find_fn_on_obj(g, widget, "AddToViewport") else {
            return false;
        };
        let mut p = DynParams::new();
        p.write_prop(g, add_fn, "ZOrder", z_order);
        p.call(g, widget, add_fn).is_ok()
    }

    pub unsafe fn remove_from_parent(g: &EngineGlobals, widget: *mut UObject) -> bool {
        let Some(rm_fn) = find_fn_on_obj(g, widget, "RemoveFromParent") else {
            return false;
        };
        let mut p = DynParams::new();
        p.call(g, widget, rm_fn).is_ok()
    }

    pub unsafe fn ensure_rooted_texture(
        g: &EngineGlobals,
        world: *mut UObject,
        cache: &mut HashMap<String, FWeakObjectPtr>,
        key: &str,
        png_bytes: &[u8],
    ) -> Option<*mut UObject> {
        if let Some(&weak) = cache.get(key) {
            if let Some(ptr) = resolve_weak(g, weak) {
                return Some(ptr);
            }
        }
        let upgraded_avatar = if key.starts_with("avatar:") {
            extract_bean_avatar_seed(png_bytes)
                .map(|seed| generate_bean_avatar_png_sized(seed, 128))
        } else {
            None
        };
        let upload_bytes = upgraded_avatar.as_deref().unwrap_or(png_bytes);
        let tex = import_buffer_as_rooted_texture2d(g, world as *mut c_void, upload_bytes).ok()?;
        if let Some((w, h)) = query_texture2d_size(g, tex) {
            record_vram_texture_size(key, w, h);
        }
        let weak = make_weak(g, tex);
        cache.insert(key.to_string(), weak);
        Some(tex)
    }

    pub unsafe fn play_wwise_sfx(g: &EngineGlobals, world: *mut UObject, event_path: &str) {
        let cdo = find_object_cached_safe(g, "/Script/AkAudio.Default__AkGameplayStatics", false);
        if cdo.is_null() {
            return;
        }
        let event = find_object_cached_safe(g, event_path, false);
        if event.is_null() {
            return;
        }
        if let Some(func) = find_fn_on_obj(g, cdo, "PostEvent") {
            let mut p = DynParams::new();
            p.write_prop(g, func, "AkEvent", event);
            p.write_prop(g, func, "Actor", world);
            let _ = p.call(g, cdo, func);
        }
    }

    pub unsafe fn set_editable_text_box_text(
        g: &EngineGlobals,
        box_widget: *mut UObject,
        text: &str,
    ) -> bool {
        let Some(ftext) = make_ftext(g, text) else { return false };
        let Some(func) = find_fn_on_obj(g, box_widget, "SetText") else { return false };
        let mut p = DynParams::new();
        if !p.write_prop(g, func, "InText", ftext) {
            return false;
        }
        p.call(g, box_widget, func).is_ok()
    }

    pub unsafe fn set_editable_text_box_hint(
        g: &EngineGlobals,
        box_widget: *mut UObject,
        hint: &str,
    ) -> bool {
        let Some(ftext) = make_ftext(g, hint) else { return false };
        let Some(func) = find_fn_on_obj(g, box_widget, "SetHintText") else { return false };
        let Some(param) = resolve_first_input_param(g, func, &["InText", "InHintText", "Text"])
        else {
            return false;
        };
        if param.element_size as usize != size_of::<FText>()
            || param.offset + size_of::<FText>() > 512
        {
            return false;
        }
        let mut p = DynParams::new();
        core::ptr::write_unaligned(p.buf.as_mut_ptr().add(param.offset) as *mut FText, ftext);
        p.call(g, box_widget, func).is_ok()
    }

    pub unsafe fn set_editable_text_box_foreground_color(
        g: &EngineGlobals,
        box_widget: *mut UObject,
        col: FLinearColor,
    ) -> bool {
        let Some(func) = find_fn_on_obj(g, box_widget, "SetForegroundColor") else { return false };
        let Some(param) = resolve_first_input_param(g, func, &["Color", "InColor"]) else {
            return false;
        };
        let mut p = DynParams::new();
        if param.element_size as usize == size_of::<FLinearColor>()
            && param.offset + size_of::<FLinearColor>() <= p.buf.len()
        {
            core::ptr::write_unaligned(
                p.buf.as_mut_ptr().add(param.offset) as *mut FLinearColor,
                col,
            );
            p.call(g, box_widget, func).is_ok()
        } else if param.element_size as usize == size_of::<FSlateColor>()
            && param.offset + size_of::<FSlateColor>() <= p.buf.len()
        {
            core::ptr::write_unaligned(
                p.buf.as_mut_ptr().add(param.offset) as *mut FSlateColor,
                FSlateColor::specified(col),
            );
            p.call(g, box_widget, func).is_ok()
        } else {
            false
        }
    }

    unsafe fn find_nested_struct_field(
        g: &EngineGlobals,
        struct_ptr: *const UStruct,
        instance_ptr: *mut u8,
        prop_name: &str,
    ) -> Option<(*const UStruct, *mut u8)> {
        if struct_ptr.is_null() || instance_ptr.is_null() {
            return None;
        }
        let pool = global_name_pool(g)?;
        let prop = find_property(struct_ptr, pool, prop_name)?;
        let cls = (*prop).base.class_private;
        let is_struct = !cls.is_null()
            && pool.resolve_name((*cls).name).as_deref() == Some("StructProperty");
        if !is_struct {
            return None;
        }
        let sp = &*(prop as *const FStructProperty);
        if sp.struct_type.is_null()
            || !is_readable_range(sp.struct_type as usize, size_of::<UStruct>())
        {
            return None;
        }
        let off = (*prop).offset_internal.max(0) as usize;
        Some((&(*sp.struct_type).base as *const UStruct, instance_ptr.add(off)))
    }

    unsafe fn write_struct_slate_color(
        g: &EngineGlobals,
        struct_ptr: *const UStruct,
        instance_ptr: *mut u8,
        prop_name: &str,
        col: FLinearColor,
    ) -> bool {
        let Some(pool) = global_name_pool(g) else { return false };
        let Some(info) = resolve_property_offset(struct_ptr, pool, prop_name) else {
            return false;
        };
        if info.element_size as usize != size_of::<FSlateColor>() {
            return false;
        }
        let dst = instance_ptr.add(info.offset);
        if !is_readable_range(dst as usize, size_of::<FSlateColor>()) {
            return false;
        }
        core::ptr::write_unaligned(dst as *mut FSlateColor, FSlateColor::specified(col));
        true
    }

    /// Styles a `UEditableTextBox` with high-contrast Night-Sky midnight-glass background and
    /// warm starlight text (normal + focused) by reflecting `WidgetStyle` (`FEditableTextBoxStyle`).
    /// Call BEFORE `add_child_to_canvas` so Slate builds `SEditableTextBox` with the styled brush.
    pub unsafe fn style_editable_text_box(
        g: &EngineGlobals,
        box_widget: *mut UObject,
        bg_col: FLinearColor,
        text_col: FLinearColor,
        hint_text: &str,
    ) {
        if box_widget.is_null() || (*box_widget).class_private.is_null() {
            return;
        }
        let root_struct = &(*(*box_widget).class_private).base as *const UStruct;
        if let Some((style_struct, style_ptr)) =
            find_nested_struct_field(g, root_struct, box_widget as *mut u8, "WidgetStyle")
        {
            let _ = write_struct_slate_color(g, style_struct, style_ptr, "BackgroundColor", bg_col);
            let _ =
                write_struct_slate_color(g, style_struct, style_ptr, "ForegroundColor", text_col);
            let _ = write_struct_slate_color(
                g,
                style_struct,
                style_ptr,
                "FocusedForegroundColor",
                text_col,
            );
            let _ = write_struct_slate_color(
                g,
                style_struct,
                style_ptr,
                "ReadOnlyForegroundColor",
                COLOR_TEXT_SUBTITLE,
            );
            let white = FLinearColor { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
            for brush_name in [
                "BackgroundImageNormal",
                "BackgroundImageHovered",
                "BackgroundImageFocused",
                "BackgroundImageReadOnly",
            ] {
                if let Some((brush_struct, brush_ptr)) =
                    find_nested_struct_field(g, style_struct, style_ptr, brush_name)
                {
                    let _ = write_struct_slate_color(g, brush_struct, brush_ptr, "TintColor", white);
                }
            }
            if let Some((ts_struct, ts_ptr)) =
                find_nested_struct_field(g, style_struct, style_ptr, "TextStyle")
            {
                let _ = write_struct_slate_color(g, ts_struct, ts_ptr, "ColorAndOpacity", text_col);
                if let Some((font_struct, font_ptr)) =
                    find_nested_struct_field(g, ts_struct, ts_ptr, "Font")
                {
                    if let Some(pool) = global_name_pool(g) {
                        if let Some(sz_info) = resolve_property_offset(font_struct, pool, "Size") {
                            if sz_info.element_size == 4 {
                                let dst = font_ptr.add(sz_info.offset);
                                if is_readable_range(dst as usize, 4) {
                                    core::ptr::write_unaligned(dst as *mut f32, 15.0f32);
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = set_editable_text_box_foreground_color(g, box_widget, text_col);
        if !hint_text.is_empty() {
            let _ = set_editable_text_box_hint(g, box_widget, hint_text);
        }
    }

    pub unsafe fn get_editable_text_box_text(
        g: &EngineGlobals,
        box_widget: *mut UObject,
    ) -> Option<String> {
        let func = find_fn_on_obj(g, box_widget, "GetText")?;
        let mut p = DynParams::new();
        p.call(g, box_widget, func).ok()?;
        let ftext = p.read_prop::<FText>(g, func, "ReturnValue")?;
        ftext_to_string(g, ftext)
    }

    pub unsafe fn project_world_to_screen(
        g: &EngineGlobals,
        pc: *mut UObject,
        world_loc: [f32; 3],
    ) -> Option<[f32; 2]> {
        let func = find_fn_on_obj(g, pc, "ProjectWorldLocationToScreen")?;
        let mut p = DynParams::new();
        p.write_prop(
            g,
            func,
            "WorldLocation",
            FVector {
                x: world_loc[0] as f64,
                y: world_loc[1] as f64,
                z: world_loc[2] as f64,
            },
        );
        p.write_bool(g, func, "bPlayerViewportRelative", true);
        p.call(g, pc, func).ok()?;
        let ok = p.read_prop::<u8>(g, func, "ReturnValue").unwrap_or(0) != 0;
        if !ok {
            return None;
        }
        let scr = p.read_prop::<FVector2D>(g, func, "ScreenLocation")?;
        if scr.x.is_finite() && scr.y.is_finite() {
            Some([scr.x as f32, scr.y as f32])
        } else {
            None
        }
    }

    /// Queries UE5's UMG DPI scale (`UWidgetLayoutLibrary::GetViewportScale`), converting physical
    /// `ProjectWorldLocationToScreen` pixels (e.g. `1280x720`, scale `0.666`) into logical UMG
    /// Canvas coordinates (`1920x1080`).
    pub unsafe fn get_viewport_scale(g: &EngineGlobals, world: *mut UObject) -> f32 {
        let cdo = find_object_cached_safe(g, "/Script/UMG.Default__WidgetLayoutLibrary", false);
        if !cdo.is_null() {
            if let Some(f) = find_fn_on_obj(g, cdo, "GetViewportScale") {
                let mut p = DynParams::new();
                p.write_prop::<*mut UObject>(g, f, "WorldContextObject", world);
                if p.call(g, cdo, f).is_ok() {
                    if let Some(scale) = p.read_prop::<f32>(g, f, "ReturnValue") {
                        if scale.is_finite() && scale > 0.1 && scale <= 8.5 {
                            return scale;
                        }
                    }
                }
            }
        }
        1.0
    }

    /// Queries the live physical viewport dimensions (`APlayerController::GetViewportSize`).
    pub unsafe fn get_viewport_size(g: &EngineGlobals, pc: *mut UObject) -> Option<[f32; 2]> {
        let f = find_fn_on_obj(g, pc, "GetViewportSize")?;
        let mut p = DynParams::new();
        p.call(g, pc, f).ok()?;
        let sx = p.read_prop::<i32>(g, f, "SizeX")?;
        let sy = p.read_prop::<i32>(g, f, "SizeY")?;
        if sx > 0 && sy > 0 {
            Some([sx as f32, sy as f32])
        } else {
            None
        }
    }

    /// Queries `APlayerController::IsInputKeyDown(Key)` without Win32 foreground hooks.
    pub unsafe fn is_input_key_down(
        g: &EngineGlobals,
        pc: *mut UObject,
        key_name: &str,
    ) -> bool {
        let Ok(fname) = fname_from_str(g, key_name, EFindName::Find) else {
            return false;
        };
        if fname.is_none() {
            return false;
        }
        let Some(func) = find_fn_on_obj(g, pc, "IsInputKeyDown") else {
            return false;
        };
        let mut p = DynParams::new();
        if !p.write_prop(g, func, "Key", FKey { key_name: fname, ..FKey::default() }) {
            return false;
        }
        if p.call(g, pc, func).is_err() {
            return false;
        }
        p.read_bool(g, func, "ReturnValue").unwrap_or(false)
    }

    /// Mounted handles for a self-contained Night-Sky confirmation overlay (`AddToViewport(135)`).
    #[derive(Clone, Copy)]
    pub struct NightSkyConfirmDialog {
        pub root: FWeakObjectPtr,
        pub yes_btn: FWeakObjectPtr,
        pub no_btn: FWeakObjectPtr,
    }

    /// Mounts a standalone Night-Sky confirmation modal via plain `/Script/UMG.UserWidget`
    /// and `AddToViewport(135)` with a full-screen hit-testable scrim, warm-gold header,
    /// wrapped subtitle, and native `UI_LUTT_Button_Generic_C` confirm/cancel buttons.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn mount_night_sky_confirm_dialog(
        g: &EngineGlobals,
        world: *mut UObject,
        pc: *mut UObject,
        prompt_text: &str,
        sub_text: &str,
        confirm_label: &str,
        cancel_label: &str,
        destructive: bool,
    ) -> Option<NightSkyConfirmDialog> {
        let plain_cls = find_or_load_class(g, "/Script/UMG.UserWidget");
        let modal = create_user_widget(g, world, plain_cls, pc)?;
        let wt = ensure_widget_tree(g, modal)?;
        let root_canvas = construct_widget_in_tree(g, wt, "/Script/UMG.CanvasPanel")?;
        if let Some(existing_root) = read_obj_prop(g, wt, "RootWidget") {
            if add_child_to_panel(g, existing_root, root_canvas).is_none() {
                let _ = write_obj_prop(g, wt, "RootWidget", root_canvas);
            }
        } else {
            let _ = write_obj_prop(g, wt, "RootWidget", root_canvas);
        }

        // Full-screen hit-testable scrim blocks clicks from reaching widgets behind the prompt.
        if let Some(scrim) = construct_widget_in_tree(g, wt, "/Script/UMG.Border") {
            set_border_color(
                g,
                scrim,
                FLinearColor { r: 0.012, g: 0.018, b: 0.048, a: 0.72 },
            );
            set_widget_visibility(g, scrim, slate_visibility::VISIBLE);
            if let Some(slot) = add_child_to_canvas(g, root_canvas, scrim, 0.0, 0.0, 1920.0, 1080.0)
            {
                let _ = set_canvas_slot_full_stretch(g, slot);
            }
        }

        let design_canvas = wrap_design_canvas_scale_to_fit(g, wt, root_canvas);

        // Centered midnight-glass confirmation card (720 x 304 in 1920x1080 logical space).
        let (card_x, card_y, card_w, card_h) = (600.0, 388.0, 720.0, 304.0);
        if let Some(frame) = construct_widget_in_tree(g, wt, "/Script/UMG.Border") {
            set_border_color(g, frame, COLOR_DIVIDER);
            set_widget_visibility(g, frame, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = add_child_to_canvas(
                g,
                design_canvas,
                frame,
                card_x - 2.0,
                card_y - 2.0,
                card_w + 4.0,
                card_h + 4.0,
            );
        }
        add_night_sky_card(
            g,
            wt,
            design_canvas,
            card_x,
            card_y,
            card_w,
            card_h,
            FLinearColor { r: 0.032, g: 0.055, b: 0.135, a: 0.96 },
            true,
        );

        let _ = add_wrapped_label(
            g,
            wt,
            design_canvas,
            prompt_text,
            card_x + 36.0,
            card_y + 30.0,
            card_w - 72.0,
            52.0,
            COLOR_TEXT_WARM_GOLD,
            21.0,
            true,
            text_justify::CENTER,
        );
        let _ = add_wrapped_label(
            g,
            wt,
            design_canvas,
            sub_text,
            card_x + 42.0,
            card_y + 92.0,
            card_w - 84.0,
            66.0,
            COLOR_TEXT_STARLIGHT,
            14.5,
            false,
            text_justify::CENTER,
        );

        let (confirm_bg, confirm_fg) = if destructive {
            (color_coral(0.92), COLOR_TEXT_CREAM)
        } else {
            (color_mint(0.92), COLOR_TEXT_ESPRESSO)
        };
        let yes_vis = add_night_sky_button(
            g,
            world,
            pc,
            wt,
            design_canvas,
            confirm_label,
            card_x + 68.0,
            card_y + 186.0,
            274.0,
            50.0,
            confirm_bg,
            confirm_fg,
            15.0,
        )?;
        let no_vis = add_night_sky_button(
            g,
            world,
            pc,
            wt,
            design_canvas,
            cancel_label,
            card_x + 378.0,
            card_y + 186.0,
            274.0,
            50.0,
            COLOR_PILL_INACTIVE,
            COLOR_TEXT_STARLIGHT,
            15.0,
        )?;

        let _ = add_label(
            g,
            wt,
            design_canvas,
            "Press Esc or click Cancel to go back",
            card_x + 36.0,
            card_y + 256.0,
            card_w - 72.0,
            26.0,
            COLOR_TEXT_SUBTITLE,
            12.0,
            false,
            text_justify::CENTER,
        );

        if !add_to_viewport(g, modal, 135) {
            return None;
        }
        Some(NightSkyConfirmDialog {
            root: make_weak(g, modal),
            yes_btn: yes_vis.btn,
            no_btn: no_vis.btn,
        })
    }

    /// Safe wrapper around LUTT's stock `UI_PromptGeneric_C` when callers need the native widget.
    /// `SetPromptInfo` expects `Text` (not `PromptText`); never invoke it with an unwritten `FText`.
    #[allow(dead_code)]
    pub unsafe fn push_prompt_generic(
        g: &EngineGlobals,
        world: *mut UObject,
        pc: *mut UObject,
        prompt_text: &str,
        sub_text: &str,
    ) -> Option<*mut UObject> {
        let cls = find_or_load_class(g, PATH_PROMPT_GENERIC);
        if cls.is_null() {
            return None;
        }
        let prompt = create_user_widget(g, world, cls, pc)?;
        let t1 = make_ftext(g, prompt_text)?;
        if let Some(set_info) = find_fn_on_obj(g, prompt, "SetPromptInfo") {
            let mut p = DynParams::new();
            let wrote = p.write_prop(g, set_info, "Text", t1)
                || p.write_prop(g, set_info, "PromptText", t1);
            if wrote {
                let _ = p.call(g, prompt, set_info);
            }
        } else {
            let _ = write_ftext_prop(g, prompt, "PromptText", prompt_text);
        }
        let _ = write_ftext_prop(g, prompt, "SubText", sub_text);
        if let Some(sub_tb) = read_obj_prop(g, prompt, "Text_SubText") {
            let _ = set_text_block(g, sub_tb, sub_text);
        }

        let mut pushed = false;
        for base in find_live_objects_by_class(g, "UI_Base_C") {
            if let Some(push_fn) = find_fn_on_obj(g, base, "PushMenuF") {
                let mut p = DynParams::new();
                let wrote = p.write_prop(g, push_fn, "StackableWidget", prompt)
                    || p.write_prop(g, push_fn, "Widget", prompt);
                p.write_prop(g, push_fn, "Type", 1u8);
                p.write_bool(g, push_fn, "FillScreen", false);
                if wrote && p.call(g, base, push_fn).is_ok() {
                    pushed = true;
                    break;
                }
            }
        }
        if !pushed {
            for mgr in find_live_objects_by_class(g, "BP_UI_Manager_C") {
                if let Some(push_fn) = find_fn_on_obj(g, mgr, "Push Menu")
                    .or_else(|| find_fn_on_obj(g, mgr, "PushMenuF"))
                {
                    let mut p = DynParams::new();
                    let wrote = p.write_prop(g, push_fn, "StackableWidget", prompt)
                        || p.write_prop(g, push_fn, "Widget", prompt);
                    p.write_prop(g, push_fn, "Type", 1u8);
                    p.write_bool(g, push_fn, "FillScreen", false);
                    if wrote && p.call(g, mgr, push_fn).is_ok() {
                        pushed = true;
                        break;
                    }
                }
            }
        }
        if !pushed {
            let _ = add_to_viewport(g, prompt, 135);
        }
        Some(prompt)
    }

    /// Translucent midnight-glass pill button paired with native `UI_LUTT_Button_Generic_C`
    /// (falls back to `/Script/UMG.Button`) + centered `Pally-Bold_Font` label.
    #[derive(Clone)]
    pub struct CoopModalButton {
        pub btn: FWeakObjectPtr,
        pub pill: FWeakObjectPtr,
        pub txt: FWeakObjectPtr,
        pub is_generic: bool,
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn add_night_sky_button(
        g: &EngineGlobals,
        world: *mut UObject,
        pc: *mut UObject,
        widget_tree: *mut UObject,
        canvas: *mut UObject,
        label: &str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        base_col: FLinearColor,
        text_col: FLinearColor,
        font_size: f32,
    ) -> Option<CoopModalButton> {
        let shadow_col = darken_linear(base_col, 0.58);
        let generic_cls = find_or_load_class(g, PATH_BUTTON_GENERIC);
        let mut is_generic = false;
        let btn = if !generic_cls.is_null() {
            if let Some(b) = create_user_widget(g, world, generic_cls, pc) {
                is_generic = true;
                b
            } else {
                construct_widget_in_tree(g, widget_tree, "/Script/UMG.Button")?
            }
        } else {
            construct_widget_in_tree(g, widget_tree, "/Script/UMG.Button")?
        };

        let _ = add_child_to_canvas(g, canvas, btn, x, y, w, h);
        if is_generic {
            suppress_generic_button_internal_text(g, btn);
            set_button_colors(g, btn, base_col, shadow_col);
        } else {
            set_button_transparent(g, btn);
        }

        let mut pill_weak = FWeakObjectPtr::INVALID;
        if let Some(pill) = construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
            set_border_material(g, pill, PATH_MAT_BORDER_TEXTBG);
            set_border_color(g, pill, base_col);
            set_widget_visibility(g, pill, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = add_child_to_canvas(
                g,
                canvas,
                pill,
                x + 1.5,
                y + 1.5,
                (w - 3.0).max(8.0),
                (h - 3.0).max(8.0),
            );
            pill_weak = make_weak(g, pill);
        }

        let mut txt_weak = FWeakObjectPtr::INVALID;
        if let Some(txt) = construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock") {
            let text_h = ((font_size as f64) * 1.58).min(h - 4.0).max(16.0);
            let text_y = y + ((h - text_h) * 0.5).max(1.0);
            style_text_block(g, txt, label, text_col, font_size, true, text_justify::CENTER, false);
            set_widget_visibility(g, txt, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = add_child_to_canvas(
                g,
                canvas,
                txt,
                x + 6.0,
                text_y,
                (w - 12.0).max(12.0),
                text_h,
            );
            txt_weak = make_weak(g, txt);
        }

        Some(CoopModalButton {
            btn: make_weak(g, btn),
            pill: pill_weak,
            txt: txt_weak,
            is_generic,
        })
    }

    pub unsafe fn set_modal_button_opacity(
        g: &EngineGlobals,
        vis: &CoopModalButton,
        opacity: f32,
    ) {
        if let Some(b) = resolve_weak(g, vis.btn) {
            set_widget_render_opacity(g, b, opacity);
        }
        if let Some(p) = resolve_weak(g, vis.pill) {
            set_widget_render_opacity(g, p, opacity);
        }
        if let Some(t) = resolve_weak(g, vis.txt) {
            set_widget_render_opacity(g, t, opacity);
        }
    }

    /// Crisp 2.5px warm-gold bottom accent bar inside an active tab pill so focus/selection
    /// reads cleanly at 1080p, 1440p, 4K, 16:10, and 21:9.
    pub unsafe fn add_active_tab_accent(
        g: &EngineGlobals,
        widget_tree: *mut UObject,
        canvas: *mut UObject,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    ) {
        if let Some(bar) = construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
            set_border_color(g, bar, COLOR_TEXT_WARM_GOLD);
            set_widget_visibility(g, bar, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = add_child_to_canvas(
                g,
                canvas,
                bar,
                x + 12.0,
                y + h - 3.5,
                (w - 24.0).max(12.0),
                2.5,
            );
        }
    }

    /// Crisp midnight-glass version badge pill (`v1.0.0`) with warm-gold typography.
    pub unsafe fn add_version_badge(
        g: &EngineGlobals,
        widget_tree: *mut UObject,
        canvas: *mut UObject,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        text: &str,
    ) {
        if let Some(bg) = construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
            set_border_material(g, bg, PATH_MAT_BORDER_TEXTBG);
            set_border_color(g, bg, COLOR_PILL_ACTIVE_DARK);
            set_widget_visibility(g, bg, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = add_child_to_canvas(g, canvas, bg, x, y, w, h);
        }
        let text_h = (h - 6.0).max(16.0);
        let text_y = y + ((h - text_h) * 0.5).max(1.0);
        let _ = add_label(
            g,
            widget_tree,
            canvas,
            text,
            x + 6.0,
            text_y,
            (w - 12.0).max(12.0),
            text_h,
            COLOR_TEXT_WARM_GOLD,
            12.0,
            true,
            text_justify::CENTER,
        );
    }

    pub unsafe fn add_night_sky_card(
        g: &EngineGlobals,
        widget_tree: *mut UObject,
        canvas: *mut UObject,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        fill: FLinearColor,
        with_gold_rim: bool,
    ) {
        if let Some(bg) = construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
            set_border_color(g, bg, fill);
            set_widget_visibility(g, bg, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = add_child_to_canvas(g, canvas, bg, x, y, w, h);
        }
        if with_gold_rim {
            if let Some(rim) = construct_widget_in_tree(g, widget_tree, "/Script/UMG.Border") {
                set_border_color(g, rim, COLOR_DIVIDER);
                set_widget_visibility(g, rim, slate_visibility::HIT_TEST_INVISIBLE);
                let _ = add_child_to_canvas(g, canvas, rim, x, y, w, 1.5);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn add_label(
        g: &EngineGlobals,
        widget_tree: *mut UObject,
        canvas: *mut UObject,
        text: &str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        color: FLinearColor,
        size: f32,
        bold: bool,
        justify: u8,
    ) -> Option<*mut UObject> {
        let tb = construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock")?;
        style_text_block(g, tb, text, color, size, bold, justify, false);
        set_widget_visibility(g, tb, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = add_child_to_canvas(g, canvas, tb, x, y, w, h);
        Some(tb)
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn add_wrapped_label(
        g: &EngineGlobals,
        widget_tree: *mut UObject,
        canvas: *mut UObject,
        text: &str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        color: FLinearColor,
        size: f32,
        bold: bool,
        justify: u8,
    ) -> Option<*mut UObject> {
        let tb = construct_widget_in_tree(g, widget_tree, "/Script/UMG.TextBlock")?;
        style_text_block(g, tb, text, color, size, bold, justify, true);
        set_widget_visibility(g, tb, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = add_child_to_canvas(g, canvas, tb, x, y, w, h);
        Some(tb)
    }

    /// Mounts a plain `/Script/UMG.UserWidget` with the unified Night-Sky Constellation backdrop
    /// (`menu_night_sky_bg_png`) + garland-safe inner `CanvasPanel` via `AddToViewport(z_order)`
    /// (bypassing `PushMenuF` so `W_MainMenu_C` / `Widget_Pause_C` stay 100% intact post-close).
    pub unsafe fn mount_night_sky_shell(
        g: &EngineGlobals,
        world: *mut UObject,
        pc: *mut UObject,
        textures: &mut HashMap<String, FWeakObjectPtr>,
        z_order: i32,
    ) -> Option<(*mut UObject, *mut UObject, *mut UObject)> {
        let plain_cls = find_or_load_class(g, "/Script/UMG.UserWidget");
        let modal = create_user_widget(g, world, plain_cls, pc)?;
        let wt = ensure_widget_tree(g, modal)?;
        let root_canvas = construct_widget_in_tree(g, wt, "/Script/UMG.CanvasPanel")?;
        if let Some(existing_root) = read_obj_prop(g, wt, "RootWidget") {
            if add_child_to_panel(g, existing_root, root_canvas).is_none() {
                let _ = write_obj_prop(g, wt, "RootWidget", root_canvas);
            }
        } else {
            let _ = write_obj_prop(g, wt, "RootWidget", root_canvas);
        }

        // Full-screen winter-night scrim (full-stretch across 16:9, 16:10, 21:9, 32:9)
        if let Some(scrim) = construct_widget_in_tree(g, wt, "/Script/UMG.Border") {
            set_border_color(g, scrim, COLOR_SCRIM);
            if let Some(slot) = add_child_to_canvas(g, root_canvas, scrim, 0.0, 0.0, 1920.0, 1080.0)
            {
                let _ = set_canvas_slot_full_stretch(g, slot);
            }
        }

        // Aspect-safe UScaleBox(ScaleToFit) -> USizeBox(1920x1080) -> design_canvas shell
        let design_canvas = wrap_design_canvas_scale_to_fit(g, wt, root_canvas);

        // Rooted Starry Night-Sky Constellation PNG framed cleanly at 1780x1000 inside design_canvas
        if let Some(bg_img) = construct_widget_in_tree(g, wt, "/Script/UMG.Image") {
            if let Some(tex) = ensure_rooted_texture(
                g,
                world,
                textures,
                "ui:menu_night_sky_bg",
                lutt_assets::menu_night_sky_bg_png(),
            ) {
                set_image_texture(g, bg_img, tex);
            }
            set_widget_visibility(g, bg_img, slate_visibility::HIT_TEST_INVISIBLE);
            let _ =
                add_child_to_canvas(g, design_canvas, bg_img, MODAL_X, MODAL_Y, MODAL_W, MODAL_H);
        }

        let inner = construct_widget_in_tree(g, wt, "/Script/UMG.CanvasPanel")?;
        let _ = add_child_to_canvas(g, design_canvas, inner, MODAL_X, MODAL_Y, MODAL_W, MODAL_H);
        if let Some(sz) = get_viewport_size(g, pc) {
            let sc = get_viewport_scale(g, world);
            record_viewport_metrics(sz[0], sz[1], sc);
        }
        let _ = add_to_viewport(g, modal, z_order);
        Some((modal, wt, inner))
    }

    /// Copies UTF-16 text to Windows clipboard with zero window activation or focus steal.
    pub fn copy_text_to_clipboard(text: &str) -> bool {
        #[link(name = "user32")]
        extern "system" {
            fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
            fn EmptyClipboard() -> i32;
            fn SetClipboardData(format: u32, hmem: *mut c_void) -> *mut c_void;
            fn CloseClipboard() -> i32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
            fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
            fn GlobalUnlock(hmem: *mut c_void) -> i32;
            fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
        }
        const CF_UNICODETEXT: u32 = 13;
        const GMEM_MOVEABLE: u32 = 0x0002;

        let wide: Vec<u16> = text.encode_utf16().chain(core::iter::once(0)).collect();
        let byte_len = wide.len() * 2;
        unsafe {
            if OpenClipboard(core::ptr::null_mut()) == 0 {
                return false;
            }
            let _ = EmptyClipboard();
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if hmem.is_null() {
                let _ = CloseClipboard();
                return false;
            }
            let dst = GlobalLock(hmem) as *mut u16;
            if dst.is_null() {
                let _ = GlobalFree(hmem);
                let _ = CloseClipboard();
                return false;
            }
            core::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
            let _ = GlobalUnlock(hmem);
            let ok = !SetClipboardData(CF_UNICODETEXT, hmem).is_null();
            if !ok {
                let _ = GlobalFree(hmem);
            }
            let _ = CloseClipboard();
            ok
        }
    }
}

// ---------------------------------------------------------------------------
// Shared Render Model Types for Main Menu & Pause Co-op Modals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostTransportChoice {
    SteamP2p,
    LanDirectIp,
}

impl HostTransportChoice {
    pub const fn label(self) -> &'static str {
        match self {
            Self::SteamP2p => "Steam P2P SDR",
            Self::LanDirectIp => "LAN & Direct IP",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::SteamP2p => Self::LanDirectIp,
            Self::LanDirectIp => Self::SteamP2p,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RosterPlayerView {
    pub peer_id: PeerId,
    pub steam_id: u64,
    pub display_name: String,
    pub is_host: bool,
    pub is_local: bool,
    pub is_mod: bool,
    pub ping_ms: Option<u32>,
    pub zone: String,
    pub ready: bool,
    pub avatar_rgba: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LanHostView {
    pub addr: String,
    pub host_name: String,
    pub zone_name: String,
    pub player_count: u8,
    pub max_players: u8,
    pub in_progress: bool,
}

#[derive(Debug, Clone)]
pub struct CoopRenderModel {
    pub config: lutt_protocol::config::CoopConfig,
    pub warp_enabled: bool,
    pub host_transport: HostTransportChoice,
    pub steam_bound: bool,
    pub steam_persona: String,
    pub relay_status: String,
    pub in_session: bool,
    pub is_host: bool,
    pub active_transport_label: String,
    pub active_join_code: Option<String>,
    pub active_lan_endpoint: Option<String>,
    pub current_zone: String,
    pub selected_slot_id: Option<String>,
    pub active_coop_slot_id: Option<String>,
    pub save_iso_active: bool,
    pub save_iso_prefix: Option<String>,
    pub slots: Vec<crate::sync::CoopSlotMeta>,
    pub roster: Vec<RosterPlayerView>,
    pub public_lobbies: Vec<lutt_transport::LobbySummary>,
    pub lan_hosts: Vec<LanHostView>,
    pub join_input: String,
    pub lan_port_input: String,
    pub status_banner: String,
    pub admin_peers: Vec<PeerId>,
    pub local_is_sandbox_authorized: bool,
    pub free_shopping: bool,
    pub unlimited_lights: bool,
    pub move_speed_pct: u16,
    pub time_of_day: lutt_protocol::messages::TimeOfDayPreset,
}

impl CoopRenderModel {
    /// Returns the human-friendly `display_name` for the active or selected co-op save slot,
    /// falling back to the raw `campaign_id` only if no local catalog entry matches.
    pub fn active_or_selected_slot_display_name(&self) -> Option<&str> {
        let cid = self
            .active_coop_slot_id
            .as_deref()
            .or(self.selected_slot_id.as_deref())?;
        if let Some(meta) = self.slots.iter().find(|s| s.campaign_id == cid) {
            let trimmed = meta.display_name.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        Some(cid)
    }
}

#[cfg(test)]
mod tests {
    use super::{format_map_display_name, format_slate_display_text, text_needs_unicode_font};

    #[test]
    fn format_map_display_name_maps_internal_ue_ids() {
        assert_eq!(format_map_display_name("Home_Int_MENU"), "Main Menu");
        assert_eq!(format_map_display_name("/Game/Maps/Home_Int_MENU.Home_Int_MENU"), "Main Menu");
        assert_eq!(format_map_display_name("MainMenu"), "Main Menu");
        assert_eq!(format_map_display_name("TutHome"), "Home");
        assert_eq!(format_map_display_name("Tutorial_Home"), "Home");
        assert_eq!(format_map_display_name("Suburb01"), "Yellowwood Dr.");
        assert_eq!(format_map_display_name("Suburb01Edit"), "Yellowwood Dr.");
        assert_eq!(format_map_display_name("Downtown"), "Downtown");
        assert_eq!(format_map_display_name("00_MasterLevel1"), "Town Hub");
        assert_eq!(format_map_display_name(""), "Town Hub");
        assert_eq!(format_map_display_name("Cozy Custom Town"), "Cozy Custom Town");
    }

    #[test]
    fn text_needs_unicode_font_selects_composite_fallback_for_non_latin() {
        // Pure Latin + cozy punctuation stays on Pally.
        assert!(!text_needs_unicode_font("[HOST] CozyHost"));
        assert!(!text_needs_unicode_font("Saved to CoopMod • Solo user_0.sav untouched — OK"));
        assert!(!text_needs_unicode_font("Café Noël"));
        // CJK, Arabic RTL, Cyrillic, and Emoji route to UE5 composite Roboto.
        assert!(text_needs_unicode_font("[HOST] 雪だるま"));
        assert!(text_needs_unicode_font("مصباح✨ライト"));
        assert!(text_needs_unicode_font("🎅Coopライト🎁"));
        assert!(text_needs_unicode_font("Привет"));
    }

    #[test]
    fn format_slate_display_text_preserves_cjk_and_eliminates_uncooked_tofu() {
        assert_eq!(format_slate_display_text("Plain ASCII"), "Plain ASCII");
        assert_eq!(format_slate_display_text("🌟雪だるま🎄"), "★雪だるま");
        assert_eq!(format_slate_display_text("مصباح✨ライト"), "msbah★ライト");
        assert_eq!(format_slate_display_text("🎅Coopライト🎁"), "Coopライト");
        assert_eq!(
            format_slate_display_text("🌟雪だるま🎄 joined مصباح✨ライト 🎅ライト🎁"),
            "★雪だるま joined msbah★ライト ライト"
        );
        // Pure unmapped color emoji produces empty so callers can substitute a readable fallback.
        assert_eq!(format_slate_display_text("🎄🎅🎁"), "");
    }

    #[test]
    fn fanchors_and_fmargin_abi_and_bean_avatar_128_seed_roundtrip() {
        use core::mem::{offset_of, size_of};
        use lutt_ue5::types::{FAnchors, FMargin};

        assert_eq!(size_of::<FAnchors>(), 0x20);
        assert_eq!(offset_of!(FAnchors, minimum), 0x00);
        assert_eq!(offset_of!(FAnchors, maximum), 0x10);
        assert_eq!(size_of::<FMargin>(), 0x10);
        assert_eq!(offset_of!(FMargin, left), 0x00);
        assert_eq!(offset_of!(FMargin, top), 0x04);
        assert_eq!(offset_of!(FMargin, right), 0x08);
        assert_eq!(offset_of!(FMargin, bottom), 0x0C);

        let seed = 0x7656_1198_0000_0042_u64;
        let png32 = super::generate_bean_avatar_png(seed);
        assert_eq!(super::extract_bean_avatar_seed(&png32), Some(seed));
        let (w32, h32, rgba32) =
            lutt_assets::decode_png_rgba(&png32).expect("32x32 bean avatar PNG must decode");
        assert_eq!((w32, h32), (32, 32));
        assert_eq!(rgba32[3], 0);
        assert_eq!(rgba32[(16 * 32 + 16) * 4 + 3], 255);

        let png128 = super::generate_bean_avatar_png_sized(seed, 128);
        assert_eq!(super::extract_bean_avatar_seed(&png128), None);
        let (w128, h128, rgba128) =
            lutt_assets::decode_png_rgba(&png128).expect("128x128 bean avatar PNG must decode");
        assert_eq!((w128, h128), (128, 128));
        assert_eq!(rgba128.len(), 128 * 128 * 4);
        assert_eq!(rgba128[3], 0, "outer corner of 128x128 circular badge must be transparent");
        assert_eq!(
            rgba128[(64 * 128 + 64) * 4 + 3],
            255,
            "center of 128x128 bean avatar must be opaque"
        );
    }

    #[test]
    fn scale_to_fit_modal_layout_fits_16_9_16_10_21_9_and_32_9_with_zero_clipping() {
        // 16:9 baseline (1920x1080 logical): scale = 1.0, exact (70, 40, 1780, 1000)
        let (s169, x169, y169, w169, h169) = super::compute_scale_to_fit_modal_rect(1920.0, 1080.0);
        assert!((s169 - 1.0).abs() < 1e-6);
        assert!((x169 - 70.0).abs() < 1e-6);
        assert!((y169 - 40.0).abs() < 1e-6);
        assert!((w169 - 1780.0).abs() < 1e-6);
        assert!((h169 - 1000.0).abs() < 1e-6);

        // 16:10 (1280x800 / 1920x1200 / 2560x1600 -> 1728x1080 logical): scale = 0.90, 0px clipping!
        let (s1610, x1610, y1610, w1610, h1610) =
            super::compute_scale_to_fit_modal_rect(1728.0, 1080.0);
        assert!((s1610 - 0.90).abs() < 1e-6);
        assert!(x1610 > 0.0 && x1610 + w1610 < 1728.0);
        assert!(y1610 > 0.0 && y1610 + h1610 < 1080.0);
        assert!(((x1610 + w1610 * 0.5) - 1728.0 * 0.5).abs() < 1e-6);

        // 21:9 (3440x1440 -> 2580x1080 logical): scale = 1.0, centered horizontally!
        let (s219, x219, y219, w219, h219) = super::compute_scale_to_fit_modal_rect(2580.0, 1080.0);
        assert!((s219 - 1.0).abs() < 1e-6);
        assert!(((x219 + w219 * 0.5) - 2580.0 * 0.5).abs() < 1e-6);
        assert!((y219 - 40.0).abs() < 1e-6);
        assert!((w219 - 1780.0).abs() < 1e-6);
        assert!((h219 - 1000.0).abs() < 1e-6);

        // 32:9 (5120x1440 -> 3840x1080 logical): scale = 1.0, centered horizontally!
        let (s329, x329, _, w329, _) = super::compute_scale_to_fit_modal_rect(3840.0, 1080.0);
        assert!((s329 - 1.0).abs() < 1e-6);
        assert!(((x329 + w329 * 0.5) - 3840.0 * 0.5).abs() < 1e-6);
    }

    #[test]
    fn hidpi_telemetry_records_viewport_and_vram_textures() {
        super::record_viewport_metrics(3840.0, 2160.0, 2.0);
        super::record_vram_texture_size("ui:menu_night_sky_bg", 3840, 2160);
        super::record_vram_texture_size("diagram:kbm_ansi", 2560, 1280);
        // Invalid values are ignored safely.
        super::record_viewport_metrics(f32::NAN, -1.0, 99.0);
        super::record_vram_texture_size("invalid:zero", 0, 128);

        let (vp, sc, texs) = super::snapshot_hidpi_telemetry();
        assert_eq!(vp, Some([3840.0, 2160.0]));
        assert_eq!(sc, Some(2.0));
        assert!(texs.iter().any(|(k, w, h)| k == "ui:menu_night_sky_bg" && *w == 3840 && *h == 2160));
        assert!(texs.iter().any(|(k, w, h)| k == "diagram:kbm_ansi" && *w == 2560 && *h == 1280));
        assert!(!texs.iter().any(|(k, _, _)| k == "invalid:zero"));
    }

    #[test]
    fn live_non_template_object_flags_rejects_destroyed_and_templates() {
        use lutt_ue5::object_flags::{RF_BEGIN_DESTROYED, RF_DESTROYED_MASK, RF_FINISH_DESTROYED};
        use super::{
            is_live_non_template_object_flags, RF_ARCHETYPE_OBJECT, RF_CLASS_DEFAULT_OBJECT,
        };

        // Live runtime object flags pass.
        assert!(is_live_non_template_object_flags(0));
        assert!(is_live_non_template_object_flags(0x0000_0001)); // RF_Public
        assert!(is_live_non_template_object_flags(0x0000_0008)); // RF_Transactional

        // Destroyed and template objects are strictly rejected.
        assert!(!is_live_non_template_object_flags(RF_BEGIN_DESTROYED));
        assert!(!is_live_non_template_object_flags(RF_FINISH_DESTROYED));
        assert!(!is_live_non_template_object_flags(RF_DESTROYED_MASK));
        assert!(!is_live_non_template_object_flags(0x0000_0001 | RF_BEGIN_DESTROYED));
        assert!(!is_live_non_template_object_flags(0x0000_0001 | RF_FINISH_DESTROYED));
        assert!(!is_live_non_template_object_flags(RF_CLASS_DEFAULT_OBJECT));
        assert!(!is_live_non_template_object_flags(RF_ARCHETYPE_OBJECT));
    }

    #[test]
    fn button_style_cache_skips_unchanged_and_reapplies_on_change_or_reset() {
        use super::{
            darken_linear, ButtonStyleCache, COLOR_LILAC, COLOR_SKY_BLUE, COLOR_TEXT_CREAM,
            COLOR_TEXT_ESPRESSO,
        };

        let base = COLOR_SKY_BLUE;
        let shadow = darken_linear(base, 0.56);
        let text = Some(COLOR_TEXT_ESPRESSO);
        let ptr_a = 0x1000_2000usize;
        let ptr_b = 0x1000_4000usize;

        let mut cache = ButtonStyleCache::default();
        assert!(cache.mark_if_dirty(ptr_a, "multiplayer", base, shadow, text));
        // Unchanged tuple skips redundant updates.
        assert!(!cache.mark_if_dirty(ptr_a, "multiplayer", base, shadow, text));
        assert!(!cache.needs_update(ptr_a, "multiplayer", base, shadow, text));

        // Label change triggers re-apply once, then skips again.
        assert!(cache.mark_if_dirty(ptr_a, "multiplayer (2/4)", base, shadow, text));
        assert!(!cache.mark_if_dirty(ptr_a, "multiplayer (2/4)", base, shadow, text));

        // Base color change triggers re-apply once.
        let alt_shadow = darken_linear(COLOR_LILAC, 0.56);
        assert!(cache.mark_if_dirty(ptr_a, "multiplayer (2/4)", COLOR_LILAC, alt_shadow, text));
        assert!(!cache.mark_if_dirty(ptr_a, "multiplayer (2/4)", COLOR_LILAC, alt_shadow, text));

        // Text color change triggers re-apply once.
        assert!(cache.mark_if_dirty(
            ptr_a,
            "multiplayer (2/4)",
            COLOR_LILAC,
            alt_shadow,
            Some(COLOR_TEXT_CREAM),
        ));
        assert!(!cache.mark_if_dirty(
            ptr_a,
            "multiplayer (2/4)",
            COLOR_LILAC,
            alt_shadow,
            Some(COLOR_TEXT_CREAM),
        ));

        // New button pointer triggers re-apply.
        assert!(cache.mark_if_dirty(
            ptr_b,
            "multiplayer (2/4)",
            COLOR_LILAC,
            alt_shadow,
            Some(COLOR_TEXT_CREAM),
        ));
        assert!(!cache.mark_if_dirty(
            ptr_b,
            "multiplayer (2/4)",
            COLOR_LILAC,
            alt_shadow,
            Some(COLOR_TEXT_CREAM),
        ));

        // Invalid pointer / reset clears cache so next valid apply runs again.
        assert!(!cache.mark_if_dirty(0, "multiplayer (2/4)", COLOR_LILAC, alt_shadow, text));
        assert!(cache.mark_if_dirty(
            ptr_b,
            "multiplayer (2/4)",
            COLOR_LILAC,
            alt_shadow,
            Some(COLOR_TEXT_CREAM),
        ));

        // Pre-recorded cache starts clean.
        let mut pre = ButtonStyleCache::recorded(ptr_a, "multiplayer", base, shadow, text);
        assert!(!pre.mark_if_dirty(ptr_a, "multiplayer", base, shadow, text));
        pre.reset();
        assert!(pre.mark_if_dirty(ptr_a, "multiplayer", base, shadow, text));
    }
}
