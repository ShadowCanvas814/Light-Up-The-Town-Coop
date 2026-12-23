//! Native Night-Sky Co-op UI, transport wiring, toasts, HUD nametags,
//! and Cutscene Vote-to-Skip Controller.

pub mod cutscene_vote;
pub mod hud_toasts;
pub mod main_menu;
pub mod pause_config;
pub mod registry;

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use lutt_protocol::config::{CoopConfig, DEFAULT_LAN_PORT};
use lutt_protocol::messages::{
    CheatAction, CutsceneSkipMode, FlightMode, LobbyPrivacy, NetMessage, PeerInfo, PeerLoadState,
    SessionConfig, TimeOfDayPreset, TravelMode,
};
use lutt_protocol::{clamp_move_speed_pct, PeerId, HOST_PEER_ID, MIN_MOVE_SPEED_PCT};
use lutt_transport::{
    normalize_join_code, LanClientConfig, LanHostConfig, LobbySummary, TransportEvent,
    TransportManager, TransportMode, TransportStatusSnapshot,
};
use lutt_ue5::{EngineGlobals, FName, FWeakObjectPtr, UObject};
use serde::Serialize;

use crate::logger;
use crate::sync::{self, CoopSlotMeta, SaveIsolationStatus};
use crate::ui::cutscene_vote::{CutsceneVoteController, CutsceneVoteSideEffect, CutsceneVoteSnapshot};
use crate::ui::hud_toasts::{
    is_peer_session_toast, is_travel_progress_toast, sanitize_display_name, NametagEntry,
    NametagHudManager, NametagsSnapshot, ToastKind, ToastManager, ToastsSnapshot,
    MAX_NAMETAG_NAME_CHARS, MAX_TOAST_NAME_CHARS,
};
use crate::ui::main_menu::{MainMenuModalSnapshot, MainMenuUiState};
use crate::ui::pause_config::{PauseCoopModalSnapshot, PauseCoopUiState};
use crate::ui::registry::{
    should_suppress_coop_user_option_save, ue_ui, ClickDeduplicator, ConfirmPromptAction,
    CoopRenderModel, CoopUiRegistry, CoopWidgetRole, HostTransportChoice, LanHostView,
    MainMenuView, PauseCoopTab, RosterPlayerView, COOP_FNAME_IDS, SFX_CLICK, SFX_OPEN, SFX_TAB,
    SFX_TRASH,
};

pub const COOP_CONFIG_FILE_NAME: &str = "config.toml";
const MAX_HELD_PRE_BOOTSTRAP_PACKETS: usize = 512;

/// Loading-screen UI gate: avoid injecting menu buttons or rebuilding widgets
/// while a level transition or loading screen is active.
#[inline]
pub const fn should_allow_ui_mutation(loading_screen: bool) -> bool {
    !loading_screen
}

/// Resolves the currently selected co-op slot strictly against existing catalog entries so
/// a deleted slot can never linger in the UI or `config.active_coop_slot`.
pub fn resolve_selected_slot_id(
    selected: Option<&str>,
    config_active: Option<&str>,
    slots: &[CoopSlotMeta],
) -> Option<String> {
    if let Some(sel) = selected {
        if let Some(found) = slots.iter().find(|s| s.campaign_id.eq_ignore_ascii_case(sel)) {
            return Some(found.campaign_id.clone());
        }
    }
    if let Some(cfg) = config_active {
        if let Some(found) = slots.iter().find(|s| s.campaign_id.eq_ignore_ascii_case(cfg)) {
            return Some(found.campaign_id.clone());
        }
    }
    slots.first().map(|s| s.campaign_id.clone())
}

/// Returns `true` when `campaign_id` is currently loaded in an active co-op session or save
/// isolation context and must not be deleted out from under the running world.
pub fn is_slot_currently_active(
    campaign_id: &str,
    active_campaign: Option<&str>,
    save_iso_active: bool,
    in_session: bool,
) -> bool {
    if !(save_iso_active || in_session) {
        return false;
    }
    active_campaign.is_some_and(|cur| cur.eq_ignore_ascii_case(campaign_id))
}

/// Returns `true` when a widget role click should be forwarded while a confirmation prompt
/// is open. Only the prompt's own controls are clickable until it is answered or dismissed.
#[inline]
pub fn is_role_allowed_during_confirm(role: &CoopWidgetRole) -> bool {
    matches!(
        role,
        CoopWidgetRole::ConfirmPrompt
            | CoopWidgetRole::ConfirmPromptYes
            | CoopWidgetRole::ConfirmPromptNo
    )
}

static COOP_GLOBALS: OnceLock<&'static EngineGlobals> = OnceLock::new();
static COOP_STATE: OnceLock<Mutex<CoopUiState>> = OnceLock::new();
static COOP_LIVE_TICKS: AtomicU64 = AtomicU64::new(0);
static COOP_CMD_GEN: AtomicU64 = AtomicU64::new(0);
static COOP_APPLIED_GEN: AtomicU64 = AtomicU64::new(0);
static COOP_SAVE_POLLUTION_SUPPRESSED: AtomicU64 = AtomicU64::new(0);
static COOP_MOD_ROW_ACTIVE: AtomicBool = AtomicBool::new(false);
static MAIN_MODAL_OPEN_FLAG: AtomicBool = AtomicBool::new(false);
static PAUSE_MODAL_OPEN_FLAG: AtomicBool = AtomicBool::new(false);

type SimulatedClickReq = (
    String,
    Option<String>,
    std::sync::mpsc::SyncSender<Result<String, String>>,
);
static PENDING_COOP_CLICKS: OnceLock<Mutex<VecDeque<SimulatedClickReq>>> = OnceLock::new();

fn pending_coop_clicks() -> &'static Mutex<VecDeque<SimulatedClickReq>> {
    PENDING_COOP_CLICKS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn role_matches_click_query(role: &CoopWidgetRole, query: &str, arg: Option<&str>) -> bool {
    match query {
        "multiplayer_main" => matches!(role, CoopWidgetRole::MainMenuMultiplayerButton),
        "multiplayer_pause" => matches!(role, CoopWidgetRole::PauseMultiplayerButton),
        "main_close" => matches!(role, CoopWidgetRole::MainClose),
        "pause_close" => matches!(role, CoopWidgetRole::PauseClose),
        "tab_home" => matches!(role, CoopWidgetRole::MainTab(MainMenuView::Home)),
        "tab_host_setup" => matches!(role, CoopWidgetRole::MainTab(MainMenuView::HostSetup)),
        "tab_lobby" => matches!(role, CoopWidgetRole::MainTab(MainMenuView::Lobby)),
        "tab_join_browse" => matches!(role, CoopWidgetRole::MainTab(MainMenuView::JoinBrowse)),
        "open_coop_settings" => matches!(role, CoopWidgetRole::MainOpenCoopSettings),
        "new_slot" => matches!(role, CoopWidgetRole::MainCreateSlot),
        "clone_solo" => matches!(role, CoopWidgetRole::MainCloneSoloSlot),
        "delete_slot" => match (role, arg) {
            (CoopWidgetRole::MainDeleteSlot(cid), Some(a)) => cid.eq_ignore_ascii_case(a),
            (CoopWidgetRole::MainDeleteSlot(_), None) => true,
            _ => false,
        },
        "select_slot" => match (role, arg) {
            (CoopWidgetRole::MainSelectSlot(cid), Some(a)) => cid.eq_ignore_ascii_case(a),
            (CoopWidgetRole::MainSelectSlot(_), None) => true,
            _ => false,
        },
        "cycle_max_players" => matches!(role, CoopWidgetRole::MainCycleMaxPlayers),
        "cycle_privacy" => matches!(
            role,
            CoopWidgetRole::MainCyclePrivacy | CoopWidgetRole::PauseCyclePrivacy
        ),
        "cycle_skip_mode" => matches!(
            role,
            CoopWidgetRole::MainCycleSkipMode | CoopWidgetRole::PauseCycleSkipMode
        ),
        "cycle_transport" => matches!(role, CoopWidgetRole::MainCycleTransport),
        "create_lobby" => matches!(role, CoopWidgetRole::MainCreateLobby),
        "copy_code" => matches!(
            role,
            CoopWidgetRole::MainCopyCode | CoopWidgetRole::PauseCopyCode
        ),
        "start_game" => matches!(role, CoopWidgetRole::MainStartGame),
        "leave_lobby" => matches!(role, CoopWidgetRole::MainLeaveLobby),
        "refresh_lobbies" => matches!(role, CoopWidgetRole::MainRefreshLobbies),
        "join_submit" => matches!(role, CoopWidgetRole::MainJoinSubmit),
        "join_lan_addr" => match (role, arg) {
            (CoopWidgetRole::MainJoinLanAddr(addr), Some(a)) => addr.eq_ignore_ascii_case(a),
            (CoopWidgetRole::MainJoinLanAddr(_), None) => true,
            _ => false,
        },
        "join_lobby_id" => match (role, arg) {
            (CoopWidgetRole::MainJoinLobbyId(lid), Some(a)) => lid.to_string() == a,
            (CoopWidgetRole::MainJoinLobbyId(_), None) => true,
            _ => false,
        },
        "invite_friends" => matches!(
            role,
            CoopWidgetRole::MainInviteSteamFriend | CoopWidgetRole::PauseInviteFriends
        ),
        "confirm_yes" => matches!(role, CoopWidgetRole::ConfirmPromptYes),
        "confirm_no" => matches!(role, CoopWidgetRole::ConfirmPromptNo),
        "pause_tab_session" => matches!(role, CoopWidgetRole::PauseTab(PauseCoopTab::Session)),
        "pause_tab_settings" => matches!(role, CoopWidgetRole::PauseTab(PauseCoopTab::Settings)),
        "pause_tab_players" => matches!(role, CoopWidgetRole::PauseTab(PauseCoopTab::Players)),
        "pause_tab_sandbox" => matches!(role, CoopWidgetRole::PauseTab(PauseCoopTab::Sandbox)),
        "pause_save_world" => matches!(role, CoopWidgetRole::PauseSaveWorld),
        "pause_leave_session" => matches!(role, CoopWidgetRole::PauseLeaveSession),
        "pause_leave_or_migrate" => matches!(role, CoopWidgetRole::PauseLeaveOrMigrate),
        "pause_disband" => matches!(role, CoopWidgetRole::PauseDisband),
        "pause_max_players_dec" => matches!(role, CoopWidgetRole::PauseMaxPlayersDec),
        "pause_max_players_inc" => matches!(role, CoopWidgetRole::PauseMaxPlayersInc),
        "pause_cycle_travel_mode" => matches!(role, CoopWidgetRole::PauseCycleTravelMode),
        "pause_toggle_warp" => matches!(role, CoopWidgetRole::PauseToggleWarp),
        "pause_toggle_head_bounce" => matches!(role, CoopWidgetRole::PauseToggleHeadBounce),
        "pause_toggle_nametags" => matches!(role, CoopWidgetRole::PauseToggleNametags),
        "pause_flight" | "settings_flight" | "sandbox_flight" | "pause_cycle_flight_mode" => {
            matches!(role, CoopWidgetRole::PauseCycleFlightMode)
        }
        "pause_toggle_drop_in" => matches!(role, CoopWidgetRole::PauseToggleDropIn),
        "pause_toggle_mod" => match (role, arg) {
            (CoopWidgetRole::PauseToggleMod(pid), Some(a)) => pid.to_string() == a,
            (CoopWidgetRole::PauseToggleMod(_), None) => true,
            _ => false,
        },
        "pause_warp_to_peer" => match (role, arg) {
            (CoopWidgetRole::PauseWarpToPeer(pid), Some(a)) => pid.to_string() == a,
            (CoopWidgetRole::PauseWarpToPeer(_), None) => true,
            _ => false,
        },
        "pause_kick" => match (role, arg) {
            (CoopWidgetRole::PauseKickPeer(pid) | CoopWidgetRole::MainKickLobbyPeer(pid), Some(a)) => {
                pid.to_string() == a
            }
            (CoopWidgetRole::PauseKickPeer(_) | CoopWidgetRole::MainKickLobbyPeer(_), None) => true,
            _ => false,
        },
        "pause_ban" => match (role, arg) {
            (CoopWidgetRole::PauseBanPeer(pid), Some(a)) => pid.to_string() == a,
            (CoopWidgetRole::PauseBanPeer(_), None) => true,
            _ => false,
        },
        "sandbox_grant_coins" => match (role, arg) {
            (CoopWidgetRole::SandboxGrantCoins(amt), Some(a)) => amt.to_string() == a,
            (CoopWidgetRole::SandboxGrantCoins(_), None) => true,
            _ => false,
        },
        "sandbox_unlock_decorations" => matches!(role, CoopWidgetRole::SandboxUnlockAllDecorations),
        "sandbox_unlock_outfits" => matches!(role, CoopWidgetRole::SandboxUnlockAllOutfits),
        "sandbox_unlock_locations" => matches!(role, CoopWidgetRole::SandboxUnlockAllLocations),
        "sandbox_fill_cheer" => matches!(role, CoopWidgetRole::SandboxFillZoneCheer),
        "sandbox_summon_all" => matches!(role, CoopWidgetRole::SandboxSummonAll),
        "sandbox_free_shopping" => matches!(role, CoopWidgetRole::SandboxToggleFreeShopping),
        "sandbox_unlimited_lights" => matches!(role, CoopWidgetRole::SandboxToggleUnlimitedLights),
        "sandbox_move_speed" => matches!(role, CoopWidgetRole::SandboxCycleMoveSpeed),
        "sandbox_tod" => match (role, arg) {
            (CoopWidgetRole::SandboxSetTimeOfDay(preset), Some(a)) => {
                preset.label().eq_ignore_ascii_case(a)
            }
            (CoopWidgetRole::SandboxSetTimeOfDay(_), None) => true,
            _ => false,
        },
        _ => false,
    }
}

/// Invokes the live hooked `UObject::ProcessEvent` on a mounted button widget's
/// `HandleButtonClicked` (or `OnClicked`) so the click flows through the exact same
/// UE5 C++ button path and `on_process_event` hook as a real mouse click.
pub(crate) unsafe fn invoke_hooked_button_click(
    g: &EngineGlobals,
    btn: *mut UObject,
) -> Result<&'static str, String> {
    if btn.is_null() || g.process_event == 0 {
        return Err("null button or ProcessEvent address".to_string());
    }
    let (fn_name, func) = if let Some(f) = ue_ui::find_fn_on_obj(g, btn, "HandleButtonClicked") {
        ("HandleButtonClicked", f)
    } else if let Some(f) = ue_ui::find_fn_on_obj(g, btn, "OnClicked") {
        ("OnClicked", f)
    } else if let Some(f) = ue_ui::find_fn_on_obj(g, btn, "BP_OnClicked") {
        ("BP_OnClicked", f)
    } else {
        return Err("no click UFunction found on button widget".to_string());
    };
    type FnProcessEvent = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
    let pe: FnProcessEvent = core::mem::transmute(g.process_event);
    let mut parms = [0u8; 64];
    pe(
        btn as *mut c_void,
        func as *mut c_void,
        parms.as_mut_ptr() as *mut c_void,
    );
    Ok(fn_name)
}

/// Returns `true` when `W_MainMenu_C::CheckSleepTimer` (LUTT's 5s idle screensaver that plays
/// `FadeInMainMenu` in reverse & hides `bShowMouseCursor`) must be suppressed so our Night-Sky
/// modals and unfocused background playtest captures never fade out the title screen.
pub fn should_suppress_main_menu_sleep(
    main_modal_open: bool,
    remap_modal_open: bool,
    bg_playtest: bool,
) -> bool {
    main_modal_open || remap_modal_open || bg_playtest
}

/// Wakes any live `W_MainMenu_C` (via native `MouseMoved()`, plus immediate opacity restore on
/// close) and re-mirrors `button_new` onto injected `"multiplayer"` buttons on frame 0.
pub unsafe fn wake_main_menu_and_sync(g: &EngineGlobals, restore_visible_immediately: bool) {
    crate::ui::main_menu::keep_main_menu_awake(g, restore_visible_immediately);
    if let Ok(mut st) = state_lock().try_lock() {
        st.main_menu.sync_injected_buttons(g);
    }
}

#[cfg(test)]
pub static COOP_UI_TEST_MUTEX: Mutex<()> = Mutex::new(());

fn state_lock() -> &'static Mutex<CoopUiState> {
    COOP_STATE.get_or_init(|| Mutex::new(CoopUiState::default()))
}

fn wait_for_coop_ui_barrier(target_gen: u64) {
    if COOP_LIVE_TICKS.load(Ordering::Acquire) == 0 {
        return;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(180);
    while COOP_APPLIED_GEN.load(Ordering::Acquire) < target_gen
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
}

// ---------------------------------------------------------------------------
// Atomic `config.toml` Persistence (Strictly Isolated from Solo `user_0.sav`)
// ---------------------------------------------------------------------------

pub fn coop_config_path(coop_mod_dir: &Path) -> PathBuf {
    coop_mod_dir.join(COOP_CONFIG_FILE_NAME)
}

pub fn load_or_create_coop_config(path: &Path) -> CoopConfig {
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(cfg) = CoopConfig::from_toml_str(&raw) {
            return cfg;
        }
    }
    let cfg = CoopConfig::default();
    let _ = save_coop_config_atomic(path, &cfg);
    cfg
}

pub fn parse_lan_port_input(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    match trimmed.parse::<u16>() {
        Ok(port) if port >= 1 => Ok(port),
        _ => Err("enter a LAN port from 1 to 65535".to_string()),
    }
}

pub fn parse_direct_lan_target(raw: &str, default_port: u16) -> Option<SocketAddr> {
    let trimmed = raw.trim();
    trimmed
        .parse::<SocketAddr>()
        .ok()
        .or_else(|| trimmed.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, default_port)))
}

pub fn save_coop_config_atomic(path: &Path, cfg: &CoopConfig) -> Result<(), String> {
    let mut clean = cfg.clone();
    clean.sanitize();
    let toml_text = clean
        .to_toml_string()
        .map_err(|e| format!("serialize config.toml: {e}"))?;
    sync::atomic_write_bytes(path, toml_text.as_bytes()).map_err(|e| e.to_string())
}

pub fn session_config_from_coop(cfg: &CoopConfig) -> SessionConfig {
    SessionConfig {
        max_players: cfg.max_players.clamp(2, 8),
        privacy: cfg.lobby_privacy,
        travel_mode: cfg.travel_mode,
        cutscene_skip_mode: cfg.cutscene_skip_mode,
        allow_drop_in: cfg.allow_drop_in,
        head_bounce_enabled: cfg.head_bounce,
        free_shopping: false,
        unlimited_lights: false,
        move_speed_pct: MIN_MOVE_SPEED_PCT,
        time_of_day: TimeOfDayPreset::Auto,
    }
}

/// Resolves the workstation's primary outbound IPv4 address via a non-packet-sending UDP
/// route lookup, falling back cleanly to `127.0.0.1` when offline or unrouted.
pub fn detect_primary_local_ipv4() -> Ipv4Addr {
    for probe in ["192.0.2.1:80", "10.255.255.1:80", "1.1.1.1:80"] {
        if let Ok(sock) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
            if sock.connect(probe).is_ok() {
                if let Ok(SocketAddr::V4(local)) = sock.local_addr() {
                    let ip = *local.ip();
                    if !ip.is_unspecified() && !ip.is_loopback() {
                        return ip;
                    }
                }
            }
        }
    }
    Ipv4Addr::LOCALHOST
}

/// Formats a LAN bind `SocketAddr` for display/copy, replacing non-routable `0.0.0.0` / `::`
/// wildcards with a routable IPv4 address from `detect_ipv4` (or `127.0.0.1` fallback).
pub fn format_routable_lan_endpoint_with<F>(addr: SocketAddr, detect_ipv4: F) -> String
where
    F: FnOnce() -> Ipv4Addr,
{
    match addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            let mut ip = detect_ipv4();
            if ip.is_unspecified() {
                ip = Ipv4Addr::LOCALHOST;
            }
            SocketAddr::V4(SocketAddrV4::new(ip, v4.port())).to_string()
        }
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
            let mut ip = detect_ipv4();
            if ip.is_unspecified() {
                ip = Ipv4Addr::LOCALHOST;
            }
            SocketAddr::V4(SocketAddrV4::new(ip, v6.port())).to_string()
        }
        other => other.to_string(),
    }
}

/// Formats a LAN bind `SocketAddr` for display/copy using the primary local IPv4 address.
pub fn format_routable_lan_endpoint(addr: SocketAddr) -> String {
    format_routable_lan_endpoint_with(addr, detect_primary_local_ipv4)
}

// ---------------------------------------------------------------------------
// Patch & Telemetry Snapshot Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct CoopConfigPatch {
    pub max_players: Option<u8>,
    pub lobby_privacy: Option<LobbyPrivacy>,
    pub travel_mode: Option<TravelMode>,
    pub warp_enabled: Option<bool>,
    pub cutscene_skip_mode: Option<CutsceneSkipMode>,
    pub head_bounce: Option<bool>,
    pub nametags: Option<bool>,
    pub flight_mode: Option<FlightMode>,
    pub allow_drop_in: Option<bool>,
}

/// Formats the short Night-Sky toast shown when cycling personal Starlight Flight mode.
pub fn format_flight_mode_toast(mode: FlightMode) -> String {
    match mode {
        FlightMode::Off => "Starlight Flight: OFF".to_string(),
        FlightMode::Gold => "Starlight Flight: GOLD (Double-tap Space/A or F to fly)".to_string(),
        FlightMode::Silver => "Starlight Flight: SILVER (Double-tap Space/A or F to fly)".to_string(),
        FlightMode::Rgb => "Starlight Flight: RGB (Double-tap Space/A or F to fly)".to_string(),
        FlightMode::Plain => "Starlight Flight: PLAIN (Double-tap Space/A or F to fly)".to_string(),
    }
}

fn format_flight_state_json(mode: FlightMode, toggled_enabled: Option<bool>) -> String {
    let (is_flying, is_boosting, active_local_sparkles) = sync::local_flight_stats();
    match toggled_enabled {
        Some(enabled) => format!(
            r#"{{"flight_mode":"{}","enabled":{},"is_flying":{},"is_boosting":{},"active_local_sparkles":{}}}"#,
            mode.as_str(),
            enabled,
            is_flying,
            is_boosting,
            active_local_sparkles
        ),
        None => format!(
            r#"{{"flight_mode":"{}","is_flying":{},"is_boosting":{},"active_local_sparkles":{}}}"#,
            mode.as_str(),
            is_flying,
            is_boosting,
            active_local_sparkles
        ),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CoopUiStatusSnapshot {
    pub config: CoopConfig,
    pub warp_enabled: bool,
    pub host_transport: HostTransportChoice,
    pub active_join_code: Option<String>,
    pub active_lan_endpoint: Option<String>,
    pub selected_slot_id: Option<String>,
    pub current_zone: String,
    pub status_banner: String,
    pub save_pollution_suppressed: u64,
    pub live_ticks: u64,
    pub rooted_textures_count: usize,
    pub registered_widgets: usize,
    pub main_menu: MainMenuModalSnapshot,
    pub pause_modal: PauseCoopModalSnapshot,
    pub toasts: ToastsSnapshot,
    pub nametags: NametagsSnapshot,
    pub cutscene_vote: CutsceneVoteSnapshot,
    pub transport: TransportStatusSnapshot,
    pub save_isolation: SaveIsolationStatus,
    pub admin_peers: Vec<PeerId>,
    pub local_is_sandbox_authorized: bool,
    pub free_shopping: bool,
    pub unlimited_lights: bool,
    pub move_speed_pct: u16,
    pub time_of_day: TimeOfDayPreset,
    pub confirm_prompt_open: bool,
}

enum PendingCoopCmd {
    OpenMain(Option<MainMenuView>),
    CloseMain,
    OpenPause(Option<PauseCoopTab>),
    ClosePause,
    RefreshModals,
    WidgetClicked(CoopWidgetRole),
    ConfirmPromptAnswered(bool),
    ExecuteNativeCutsceneSkip,
    LeaveSession,
    ExecuteGameplayRpc(
        sync::GameplayRpcOp,
        std::sync::mpsc::SyncSender<Result<serde_json::Value, String>>,
    ),
    SetPeerMod {
        peer_id: PeerId,
        enabled: bool,
        reply: std::sync::mpsc::SyncSender<Result<(), String>>,
    },
    SandboxAction {
        action: CheatAction,
        spoof_send: bool,
        reply: std::sync::mpsc::SyncSender<Result<(), String>>,
    },
}

struct CoopUiState {
    config: CoopConfig,
    config_path: Option<PathBuf>,
    warp_enabled: bool,
    host_transport: HostTransportChoice,
    transport: TransportManager,
    steam_bind_attempted: bool,
    lan_discovery_started: bool,
    registry: CoopUiRegistry,
    rooted_textures: HashMap<String, FWeakObjectPtr>,
    main_menu: MainMenuUiState,
    pause_modal: PauseCoopUiState,
    toasts: ToastManager,
    nametags: NametagHudManager,
    cutscene_vote: CutsceneVoteController,
    selected_slot_id: Option<String>,
    public_lobbies: Vec<LobbySummary>,
    preview_roster: Option<Vec<RosterPlayerView>>,
    join_input: String,
    lan_port_input: String,
    status_banner: String,
    current_zone: String,
    photo_mode_active: bool,
    local_loading_active: bool,
    active_lan_endpoint: Option<String>,
    local_lan_name: Option<String>,
    known_peer_names: HashMap<PeerId, String>,
    peer_zones_cache: HashMap<PeerId, (String, bool)>,
    local_peer_id_override: Option<PeerId>,
    nametags_preview_active: bool,
    active_host_steam_id: u64,
    bootstrap_assembler: sync::BootstrapChunkAssembler,
    next_bootstrap_transfer_id: u32,
    bootstrap_sent_peers: HashMap<PeerId, String>,
    bootstrap_retry_cooldown_secs: f32,
    guest_bootstrap_pending: bool,
    guest_bootstrap_files_count: usize,
    pending_guest_world_entry: Option<Option<String>>,
    guest_world_entry_triggered: bool,
    held_pre_bootstrap_packets: VecDeque<(PeerId, NetMessage)>,
    was_pause_menu_detected: bool,
    pending_cold_connect_lobby: Option<u64>,
    pending_confirm: Option<ConfirmPromptAction>,
    confirm_prompt_widget: FWeakObjectPtr,
    modal_esc_was_down: bool,
    click_dedup: ClickDeduplicator,
    scan_cooldown_secs: f32,
    pending_cmds: VecDeque<PendingCoopCmd>,
    admin_peers: BTreeSet<PeerId>,
    free_shopping: bool,
    unlimited_lights: bool,
    move_speed_pct: u16,
    time_of_day: TimeOfDayPreset,
    #[cfg(test)]
    test_isolated_sync: bool,
    #[cfg(test)]
    test_save_dir: Option<PathBuf>,
    #[cfg(test)]
    test_active_campaign: Option<String>,
    #[cfg(test)]
    test_guest_cache_info: Option<sync::GuestCacheInfo>,
    #[cfg(test)]
    test_promoted_campaign: Option<String>,
}

impl Default for CoopUiState {
    fn default() -> Self {
        Self {
            config: CoopConfig::default(),
            config_path: None,
            warp_enabled: true,
            host_transport: HostTransportChoice::SteamP2p,
            transport: TransportManager::new(),
            steam_bind_attempted: false,
            lan_discovery_started: false,
            registry: CoopUiRegistry::default(),
            rooted_textures: HashMap::new(),
            main_menu: MainMenuUiState::default(),
            pause_modal: PauseCoopUiState::default(),
            toasts: ToastManager::default(),
            nametags: NametagHudManager::default(),
            cutscene_vote: CutsceneVoteController::default(),
            selected_slot_id: None,
            public_lobbies: Vec::new(),
            preview_roster: None,
            join_input: String::new(),
            lan_port_input: DEFAULT_LAN_PORT.to_string(),
            status_banner: "ready for 2-8 player co-op — solo saves stay 100% isolated".to_string(),
            current_zone: "TutHome".to_string(),
            photo_mode_active: false,
            local_loading_active: false,
            active_lan_endpoint: None,
            local_lan_name: None,
            known_peer_names: HashMap::new(),
            peer_zones_cache: HashMap::new(),
            local_peer_id_override: None,
            nametags_preview_active: false,
            active_host_steam_id: 0,
            bootstrap_assembler: sync::BootstrapChunkAssembler::new(),
            next_bootstrap_transfer_id: 1,
            bootstrap_sent_peers: HashMap::new(),
            bootstrap_retry_cooldown_secs: 0.0,
            guest_bootstrap_pending: false,
            guest_bootstrap_files_count: 0,
            pending_guest_world_entry: None,
            guest_world_entry_triggered: false,
            held_pre_bootstrap_packets: VecDeque::new(),
            was_pause_menu_detected: false,
            pending_cold_connect_lobby: None,
            pending_confirm: None,
            confirm_prompt_widget: FWeakObjectPtr::INVALID,
            modal_esc_was_down: false,
            click_dedup: ClickDeduplicator::default(),
            scan_cooldown_secs: 0.0,
            pending_cmds: VecDeque::new(),
            admin_peers: BTreeSet::new(),
            free_shopping: false,
            unlimited_lights: false,
            move_speed_pct: MIN_MOVE_SPEED_PCT,
            time_of_day: TimeOfDayPreset::Auto,
            #[cfg(test)]
            test_isolated_sync: false,
            #[cfg(test)]
            test_save_dir: None,
            #[cfg(test)]
            test_active_campaign: None,
            #[cfg(test)]
            test_guest_cache_info: None,
            #[cfg(test)]
            test_promoted_campaign: None,
        }
    }
}

/// Formats peer-connected toast text so Guests connecting to the Host see
/// `"Joined {host}'s town!"` instead of the contradictory `"{host} joined the town!"`.
pub(crate) fn format_peer_connected_toast(
    local_is_host: bool,
    peer_id: PeerId,
    shown_name: &str,
) -> String {
    if !local_is_host && peer_id == HOST_PEER_ID {
        format!("Joined {shown_name}'s town!")
    } else {
        format!("{shown_name} joined the town!")
    }
}

impl CoopUiState {
    fn persist_config(&self) {
        if let Some(ref p) = self.config_path {
            if let Err(e) = save_coop_config_atomic(p, &self.config) {
                logger::warn("COOP_UI", &format!("config_save_failed err=\"{e}\""));
            }
        }
    }

    fn resolved_local_display_name(&self) -> String {
        if let Some(ref lan_name) = self.local_lan_name {
            let clean = sanitize_display_name(lan_name, MAX_TOAST_NAME_CHARS);
            if !clean.is_empty() {
                return clean;
            }
        }
        if self.transport.is_host() {
            if let Some(host_peer) = self
                .transport
                .peers()
                .into_iter()
                .find(|p| p.is_host || p.peer_id == HOST_PEER_ID)
            {
                let clean = sanitize_display_name(&host_peer.display_name, MAX_TOAST_NAME_CHARS);
                if !clean.is_empty() {
                    return clean;
                }
            }
        }
        let steam_name = sanitize_display_name(&self.transport.steam().persona_name(), MAX_TOAST_NAME_CHARS);
        if !steam_name.is_empty() {
            return steam_name;
        }
        "Local Player".to_string()
    }

    fn effective_roster(&self) -> Vec<RosterPlayerView> {
        if let Some(ref preview) = self.preview_roster {
            return preview.clone();
        }
        let local_sid = self.transport.steam().steam_id64();
        let local_avatar = if local_sid != 0 {
            self.transport.steam().get_small_avatar_rgba(local_sid)
        } else {
            None
        };
        let in_session = self.transport.is_in_session();
        let local_is_host = self.transport.is_host() || !in_session;
        let local_name = self.resolved_local_display_name();
        let raw_peers = self.transport.peers();

        let mut remote_views = Vec::new();
        for peer in &raw_peers {
            if peer.steam_id != 0 && peer.steam_id == local_sid {
                continue;
            }
            // Deduplicate the synthetic local Host peer entry included by LanTransport/SteamSocketsCore.
            if local_is_host && (peer.is_host || peer.peer_id == HOST_PEER_ID) {
                continue;
            }
            if remote_views
                .iter()
                .any(|existing: &RosterPlayerView| existing.peer_id == peer.peer_id)
            {
                continue;
            }
            let av = if peer.steam_id != 0 {
                self.transport.steam().get_small_avatar_rgba(peer.steam_id)
            } else {
                None
            };
            remote_views.push(RosterPlayerView {
                peer_id: peer.peer_id,
                steam_id: peer.steam_id,
                display_name: if peer.display_name.trim().is_empty() {
                    if peer.is_host {
                        "Host".to_string()
                    } else {
                        format!("Player #{}", peer.peer_id)
                    }
                } else {
                    peer.display_name.clone()
                },
                is_host: peer.is_host,
                is_local: false,
                is_mod: !peer.is_host && self.admin_peers.contains(&peer.peer_id),
                ping_ms: peer.ping_ms,
                zone: self
                    .peer_zones_cache
                    .get(&peer.peer_id)
                    .map(|(z, _)| z.clone())
                    .filter(|z| !z.is_empty())
                    .unwrap_or_else(|| {
                        if peer.zone.is_empty() {
                            self.current_zone.clone()
                        } else {
                            peer.zone.clone()
                        }
                    }),
                ready: self
                    .peer_zones_cache
                    .get(&peer.peer_id)
                    .map(|(_, r)| *r)
                    .unwrap_or(peer.ready),
                avatar_rgba: av,
            });
        }

        let local_peer_id = if local_is_host {
            HOST_PEER_ID
        } else if let Some(pid) = self.local_peer_id_override {
            pid
        } else {
            (1..=u8::MAX)
                .find(|id| !remote_views.iter().any(|p| p.peer_id == *id))
                .unwrap_or(1)
        };

        let mut out = Vec::with_capacity(remote_views.len() + 1);
        out.push(RosterPlayerView {
            peer_id: local_peer_id,
            steam_id: local_sid,
            display_name: local_name,
            is_host: local_is_host,
            is_local: true,
            is_mod: !local_is_host && self.admin_peers.contains(&local_peer_id),
            ping_ms: Some(0),
            zone: self.current_zone.clone(),
            ready: true,
            avatar_rgba: local_avatar,
        });
        out.extend(remote_views);
        out.sort_by_key(|p| (!p.is_host, !p.is_local, p.peer_id));
        out
    }

    fn slot_display_name(&self, campaign_id: &str) -> String {
        if let Ok(slots) = sync::list_slots() {
            if let Some(meta) = slots.into_iter().find(|s| s.campaign_id == campaign_id) {
                let trimmed = meta.display_name.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        campaign_id.to_string()
    }

    fn resolve_peer_display_name(&self, peer_id: PeerId, steam_id: u64) -> String {
        if let Some(name) = self.known_peer_names.get(&peer_id) {
            let clean = sanitize_display_name(name, MAX_TOAST_NAME_CHARS);
            if !clean.is_empty() {
                return clean;
            }
        }
        if let Some(peer) = self.transport.peers().into_iter().find(|p| p.peer_id == peer_id) {
            let clean = sanitize_display_name(&peer.display_name, MAX_TOAST_NAME_CHARS);
            if !clean.is_empty() {
                return clean;
            }
        }
        if steam_id != 0 {
            let persona = self.transport.steam().friend_persona_name(steam_id);
            let clean = sanitize_display_name(&persona, MAX_TOAST_NAME_CHARS);
            if !clean.is_empty() && !clean.starts_with("SteamUser_") {
                return clean;
            }
        }
        if peer_id == HOST_PEER_ID {
            "Host".to_string()
        } else {
            format!("Player #{peer_id}")
        }
    }

    fn resolve_host_steam_id(&self, from: PeerId) -> u64 {
        if let Some(sid) = self
            .transport
            .peers()
            .into_iter()
            .find(|p| p.peer_id == from || p.is_host)
            .map(|p| p.steam_id)
            .filter(|&s| s != 0)
        {
            return sid;
        }
        self.active_host_steam_id
    }

    fn active_host_campaign_id(&self) -> Option<String> {
        #[cfg(test)]
        if self.test_isolated_sync {
            return self.test_active_campaign.clone();
        }
        sync::active_campaign_id().or_else(|| {
            if self.transport.is_in_session() && self.transport.is_host() {
                self.selected_slot_id.clone()
            } else {
                None
            }
        })
    }

    fn pack_active_bootstrap_bundle(&self, cid: &str) -> Result<Vec<u8>, sync::SaveIsolationError> {
        #[cfg(test)]
        if let Some(ref dir) = self.test_save_dir {
            return sync::pack_bootstrap_bundle_in(dir, cid);
        }
        sync::pack_bootstrap_bundle(cid)
    }

    fn unpack_received_bootstrap_bundle(
        &mut self,
        host_steam_id: u64,
        cid: &str,
        zstd_bytes: &[u8],
    ) -> Result<sync::GuestCacheInfo, sync::SaveIsolationError> {
        #[cfg(test)]
        if let Some(ref dir) = self.test_save_dir {
            let info = sync::unpack_bootstrap_bundle_in(dir, host_steam_id, cid, zstd_bytes, false)?;
            self.test_guest_cache_info = Some(info.clone());
            return Ok(info);
        }
        sync::unpack_bootstrap_bundle(host_steam_id, cid, zstd_bytes)
    }

    fn enter_pending_guest_isolation(
        &mut self,
        host_steam_id: u64,
    ) -> Result<String, sync::SaveIsolationError> {
        #[cfg(test)]
        if let Some(ref dir) = self.test_save_dir {
            return sync::enter_guest_pending_isolation_in(dir, host_steam_id);
        }
        sync::enter_guest_pending_isolation(host_steam_id)
    }

    fn promote_guest_cache_on_migration(
        &mut self,
        new_host_steam_id: u64,
        g: Option<&EngineGlobals>,
    ) -> Result<sync::CoopSessionTarget, sync::SaveIsolationError> {
        #[cfg(test)]
        if let Some(ref dir) = self.test_save_dir {
            return sync::promote_guest_cache_to_host_campaign_in(dir, new_host_steam_id, g);
        }
        sync::promote_guest_cache_to_host_campaign(new_host_steam_id, g)
    }

    fn is_in_world_solo(&self) -> bool {
        !self.main_menu.main_menu_detected
            || (!self.is_isolated_test_mode() && sync::is_in_playable_world())
    }

    fn maybe_stream_bootstrap_bundles(&mut self, force_peer: Option<PeerId>) {
        if !self.transport.is_host() || !self.transport.is_in_session() {
            return;
        }
        if force_peer.is_none() && self.bootstrap_retry_cooldown_secs > 0.0 {
            return;
        }
        let Some(cid) = self.active_host_campaign_id() else {
            return;
        };

        let targets: Vec<PeerId> = if let Some(pid) = force_peer {
            if pid == HOST_PEER_ID {
                return;
            }
            vec![pid]
        } else {
            self.transport
                .peers()
                .into_iter()
                .filter(|p| !p.is_host && p.peer_id != HOST_PEER_ID)
                .map(|p| p.peer_id)
                .filter(|pid| {
                    self.bootstrap_sent_peers.get(pid).map(String::as_str) != Some(cid.as_str())
                })
                .collect()
        };
        if targets.is_empty() {
            return;
        }

        let zstd_bytes = match self.pack_active_bootstrap_bundle(&cid) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.bootstrap_retry_cooldown_secs = 2.0;
                logger::warn(
                    "COOP_UI",
                    &format!("bootstrap_bundle_pack_deferred campaign_id={cid} err=\"{e}\""),
                );
                return;
            }
        };

        let transfer_id = self.next_bootstrap_transfer_id;
        self.next_bootstrap_transfer_id = transfer_id.wrapping_add(1).max(1);
        let chunks = match sync::split_bundle_into_net_chunks(
            transfer_id,
            &cid,
            &zstd_bytes,
            sync::DEFAULT_BOOTSTRAP_CHUNK_BYTES,
        ) {
            Ok(msgs) => msgs,
            Err(e) => {
                self.bootstrap_retry_cooldown_secs = 2.0;
                logger::warn(
                    "COOP_UI",
                    &format!("bootstrap_bundle_split_failed campaign_id={cid} err=\"{e}\""),
                );
                return;
            }
        };

        for pid in targets {
            let mut sent_all = true;
            for chunk_msg in &chunks {
                if let Err(e) = self.transport.send_message(pid, chunk_msg) {
                    sent_all = false;
                    self.bootstrap_retry_cooldown_secs = 1.0;
                    logger::warn(
                        "COOP_UI",
                        &format!(
                            "bootstrap_bundle_send_failed peer_id={pid} campaign_id={cid} err=\"{e}\""
                        ),
                    );
                    break;
                }
            }
            if sent_all {
                self.bootstrap_sent_peers.insert(pid, cid.clone());
                logger::info(
                    "COOP_UI",
                    &format!(
                        "bootstrap_bundle_sent peer_id={pid} campaign_id={cid} transfer_id={transfer_id} chunks={} zstd_bytes={}",
                        chunks.len(),
                        zstd_bytes.len()
                    ),
                );
            }
        }
    }

    fn build_render_model(&self) -> CoopRenderModel {
        let slots: Vec<CoopSlotMeta> = sync::list_slots().unwrap_or_default();
        let selected_slot = resolve_selected_slot_id(
            self.selected_slot_id.as_deref(),
            self.config.active_coop_slot.as_deref(),
            &slots,
        );
        let active_transport_label = match self.transport.active_mode() {
            Some(TransportMode::SteamP2p) => "Steam P2P SDR".to_string(),
            Some(TransportMode::SteamDirectIp) => "Steam Direct-IP".to_string(),
            Some(TransportMode::LanUdp) => "LAN / Direct IP (UDP)".to_string(),
            None => {
                if self.transport.is_steam_bound() {
                    "Steam P2P SDR (Ready)".to_string()
                } else {
                    "LAN / Direct IP (Offline)".to_string()
                }
            }
        };
        let (_, relay_msg) = self.transport.steam().relay_network_status();
        let lan_hosts = self
            .transport
            .discovered_lan_hosts()
            .into_iter()
            .map(|h| LanHostView {
                addr: h.addr.to_string(),
                host_name: h.beacon.host_name.clone(),
                zone_name: h.beacon.zone_name.clone(),
                player_count: h.beacon.current_players,
                max_players: h.beacon.max_players,
                in_progress: h.beacon.in_progress,
            })
            .collect();

        let is_host = self.transport.is_host()
            || self
                .preview_roster
                .as_ref()
                .is_some_and(|r| r.iter().any(|p| p.is_local && p.is_host));
        let local_is_sandbox_authorized = self.local_is_sandbox_authorized();

        CoopRenderModel {
            config: self.config.clone(),
            warp_enabled: self.warp_enabled,
            host_transport: self.host_transport,
            steam_bound: self.transport.is_steam_bound(),
            steam_persona: self.transport.steam().persona_name(),
            relay_status: relay_msg,
            in_session: self.transport.is_in_session() || self.preview_roster.is_some(),
            is_host,
            active_transport_label,
            active_join_code: self
                .transport
                .steam()
                .active_join_code()
                .map(str::to_string),
            active_lan_endpoint: self.active_lan_endpoint.clone(),
            current_zone: self.current_zone.clone(),
            selected_slot_id: selected_slot,
            active_coop_slot_id: sync::active_campaign_id(),
            save_iso_active: sync::is_coop_save_active(),
            save_iso_prefix: sync::active_rel_prefix(),
            slots,
            roster: self.effective_roster(),
            public_lobbies: self.public_lobbies.clone(),
            lan_hosts,
            join_input: self.join_input.clone(),
            lan_port_input: self.lan_port_input.clone(),
            status_banner: self.status_banner.clone(),
            admin_peers: self.admin_peers.iter().copied().collect(),
            local_is_sandbox_authorized,
            free_shopping: self.free_shopping,
            unlimited_lights: self.unlimited_lights,
            move_speed_pct: clamp_move_speed_pct(self.move_speed_pct),
            time_of_day: self.time_of_day,
        }
    }

    fn current_session_config(&self) -> SessionConfig {
        let mut scfg = session_config_from_coop(&self.config);
        scfg.free_shopping = self.free_shopping;
        scfg.unlimited_lights = self.unlimited_lights;
        scfg.move_speed_pct = clamp_move_speed_pct(self.move_speed_pct);
        scfg.time_of_day = self.time_of_day;
        scfg
    }

    fn local_is_sandbox_authorized(&self) -> bool {
        let is_host = self.transport.is_host()
            || self
                .preview_roster
                .as_ref()
                .is_some_and(|r| r.iter().any(|p| p.is_local && p.is_host));
        if is_host {
            return true;
        }
        let local_pid = self.resolve_local_peer_id();
        self.admin_peers.contains(&local_pid)
            || self
                .preview_roster
                .as_ref()
                .is_some_and(|r| r.iter().any(|p| p.is_local && p.is_mod))
    }

    fn is_pause_or_modal_active(&self) -> bool {
        self.pause_modal.pause_menu_detected
            || self.pause_modal.modal_open
            || self.main_menu.modal_open
            || crate::input::remap_ui::is_modal_open_fast()
    }

    fn reset_sandbox_state(&mut self, g: Option<&EngineGlobals>) {
        self.admin_peers.clear();
        self.free_shopping = false;
        self.unlimited_lights = false;
        self.move_speed_pct = MIN_MOVE_SPEED_PCT;
        self.time_of_day = TimeOfDayPreset::Auto;
        if !self.local_is_sandbox_authorized() && self.pause_modal.active_tab == PauseCoopTab::Sandbox
        {
            self.pause_modal.active_tab = PauseCoopTab::Session;
        }
        if !self.is_isolated_test_mode() {
            sync::sync_admin_peers(&[]);
            sync::sync_sandbox_config(g, false, false, MIN_MOVE_SPEED_PCT, TimeOfDayPreset::Auto);
        }
    }

    fn apply_admin_permissions_sync(&mut self, admin_peers: Vec<PeerId>) {
        if self.transport.is_host() {
            return;
        }
        let local_pid = self.resolve_local_peer_id();
        let was_mod = self.admin_peers.contains(&local_pid);
        self.admin_peers = admin_peers
            .into_iter()
            .filter(|&pid| pid != HOST_PEER_ID)
            .collect();
        if let Some(ref mut roster) = self.preview_roster {
            for p in roster.iter_mut() {
                p.is_mod = !p.is_host && self.admin_peers.contains(&p.peer_id);
            }
        }
        let now_mod = self.admin_peers.contains(&local_pid);
        let admins_vec: Vec<PeerId> = self.admin_peers.iter().copied().collect();
        if !self.is_isolated_test_mode() {
            sync::sync_admin_peers(&admins_vec);
        }
        if !self.local_is_sandbox_authorized() && self.pause_modal.active_tab == PauseCoopTab::Sandbox
        {
            self.pause_modal.active_tab = PauseCoopTab::Session;
        }
        if !was_mod && now_mod {
            self.status_banner = "You are now a Moderator — Sandbox tab unlocked!".to_string();
            self.toasts.push(
                "Host promoted you to Moderator — Sandbox tab unlocked!".to_string(),
                ToastKind::Success,
            );
        } else if was_mod && !now_mod {
            self.status_banner = "Moderator permissions removed by Host".to_string();
            self.toasts.push(
                "Host removed your Moderator permissions".to_string(),
                ToastKind::Info,
            );
        }
        self.mark_modals_dirty();
    }

    fn apply_host_sandbox_patch(
        &mut self,
        g: Option<&EngineGlobals>,
        patch: sync::SandboxConfigPatch,
    ) {
        if let Some(v) = patch.free_shopping {
            self.free_shopping = v;
        }
        if let Some(v) = patch.unlimited_lights {
            self.unlimited_lights = v;
        }
        if let Some(v) = patch.move_speed_pct {
            self.move_speed_pct = clamp_move_speed_pct(v);
        }
        if let Some(v) = patch.time_of_day {
            self.time_of_day = v;
        }
        if !self.is_isolated_test_mode() {
            sync::sync_sandbox_config(
                g,
                self.free_shopping,
                self.unlimited_lights,
                self.move_speed_pct,
                self.time_of_day,
            );
        }
        let scfg = self.current_session_config();
        self.transport
            .update_session_config(&scfg, &self.current_zone, self.transport.is_in_session());
        if self.transport.is_host() && self.transport.is_in_session() {
            let _ = self
                .transport
                .broadcast_message(&NetMessage::SessionConfigSync(scfg));
        }
        self.mark_modals_dirty();
    }

    fn set_peer_mod_internal(
        &mut self,
        peer_id: PeerId,
        enabled: bool,
        _g: Option<&EngineGlobals>,
    ) -> Result<(), String> {
        let can_manage = self.transport.is_host()
            || self
                .preview_roster
                .as_ref()
                .is_some_and(|r| r.iter().any(|p| p.is_local && p.is_host));
        if !can_manage {
            self.status_banner = "only the host can manage moderators".to_string();
            self.toasts.push(
                "Only the host can manage Moderators".to_string(),
                ToastKind::Warning,
            );
            self.mark_modals_dirty();
            return Err("only the host can manage moderators".to_string());
        }
        if peer_id == HOST_PEER_ID {
            return Err("host already has full moderator permissions".to_string());
        }
        if enabled {
            self.admin_peers.insert(peer_id);
        } else {
            self.admin_peers.remove(&peer_id);
        }
        if let Some(ref mut roster) = self.preview_roster {
            for p in roster.iter_mut() {
                if p.peer_id == peer_id && !p.is_host {
                    p.is_mod = enabled;
                }
            }
        }
        let admins_vec: Vec<PeerId> = self.admin_peers.iter().copied().collect();
        if !self.is_isolated_test_mode() {
            sync::sync_admin_peers(&admins_vec);
        }
        if self.transport.is_host() && self.transport.is_in_session() {
            let _ = self
                .transport
                .broadcast_message(&NetMessage::AdminPermissionsSync {
                    admin_peers: admins_vec,
                });
        }
        let peer_name = self
            .preview_roster
            .as_ref()
            .and_then(|r| r.iter().find(|p| p.peer_id == peer_id))
            .map(|p| sanitize_display_name(&p.display_name, MAX_TOAST_NAME_CHARS))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.resolve_peer_display_name(peer_id, 0));
        if enabled {
            let msg = format!("Promoted {peer_name} to Moderator!");
            self.status_banner = msg.clone();
            self.toasts.push(msg, ToastKind::Success);
        } else {
            let msg = format!("Removed Moderator from {peer_name}");
            self.status_banner = msg.clone();
            self.toasts.push(msg, ToastKind::Info);
        }
        self.mark_modals_dirty();
        Ok(())
    }

    fn execute_or_request_sandbox_action(
        &mut self,
        g: Option<&EngineGlobals>,
        action: CheatAction,
        spoof_send: bool,
    ) -> Result<(), String> {
        let is_host = self.transport.is_host()
            || self
                .preview_roster
                .as_ref()
                .is_some_and(|r| r.iter().any(|p| p.is_local && p.is_host));
        if !is_host && spoof_send && self.transport.is_in_session() {
            let _ = self
                .transport
                .send_message(HOST_PEER_ID, &NetMessage::CheatActionReq { action });
            self.mark_modals_dirty();
            return Ok(());
        }
        if !self.local_is_sandbox_authorized() {
            self.status_banner = "Sandbox requires Host or Moderator permissions".to_string();
            self.toasts.push(
                "Sandbox requires Host or Moderator permissions".to_string(),
                ToastKind::Warning,
            );
            self.mark_modals_dirty();
            return Err("unauthorized sandbox action".to_string());
        }
        if is_host {
            if self.is_isolated_test_mode() {
                let patch = match action {
                    CheatAction::SetFreeShopping { enabled } => Some(sync::SandboxConfigPatch {
                        free_shopping: Some(enabled),
                        ..Default::default()
                    }),
                    CheatAction::SetUnlimitedLights { enabled } => {
                        Some(sync::SandboxConfigPatch {
                            unlimited_lights: Some(enabled),
                            ..Default::default()
                        })
                    }
                    CheatAction::SetMoveSpeedMultiplier { scale_pct } => {
                        Some(sync::SandboxConfigPatch {
                            move_speed_pct: Some(clamp_move_speed_pct(scale_pct)),
                            ..Default::default()
                        })
                    }
                    CheatAction::SetTimeOfDay(preset) => Some(sync::SandboxConfigPatch {
                        time_of_day: Some(preset),
                        ..Default::default()
                    }),
                    _ => None,
                };
                if let Some(p) = patch {
                    self.apply_host_sandbox_patch(g, p);
                }
                self.status_banner = "sandbox action applied".to_string();
                self.mark_modals_dirty();
                return Ok(());
            }
            let from_name = self.resolved_local_display_name();
            let mut out_msgs = Vec::new();
            let mut out_toasts = Vec::new();
            let patch_opt = sync::execute_sandbox_cheat(
                g,
                HOST_PEER_ID,
                &from_name,
                action,
                &mut out_msgs,
                &mut out_toasts,
            )?;
            if let Some(patch) = patch_opt {
                self.apply_host_sandbox_patch(g, patch);
            }
            if let Some((first_toast, _)) = out_toasts.first() {
                self.status_banner = first_toast.clone();
            } else {
                self.status_banner = "sandbox action applied".to_string();
            }
            self.dispatch_sync_outbound(out_msgs, out_toasts);
            self.mark_modals_dirty();
            Ok(())
        } else if self.transport.is_in_session() {
            self.transport
                .send_message(HOST_PEER_ID, &NetMessage::CheatActionReq { action })
                .map_err(|e| e.to_string())?;
            self.status_banner = "sent sandbox action to host...".to_string();
            self.mark_modals_dirty();
            Ok(())
        } else {
            Err("not connected to a co-op session".to_string())
        }
    }

    fn handle_incoming_cheat_action_req(
        &mut self,
        g: Option<&EngineGlobals>,
        from: PeerId,
        action: CheatAction,
    ) {
        if !self.transport.is_host() {
            return;
        }
        let from_name = self.resolve_peer_display_name(from, 0);
        if self.is_isolated_test_mode() {
            if from != HOST_PEER_ID && !self.admin_peers.contains(&from) {
                return;
            }
            let patch = match action {
                CheatAction::SetFreeShopping { enabled } => Some(sync::SandboxConfigPatch {
                    free_shopping: Some(enabled),
                    ..Default::default()
                }),
                CheatAction::SetUnlimitedLights { enabled } => Some(sync::SandboxConfigPatch {
                    unlimited_lights: Some(enabled),
                    ..Default::default()
                }),
                CheatAction::SetMoveSpeedMultiplier { scale_pct } => {
                    Some(sync::SandboxConfigPatch {
                        move_speed_pct: Some(clamp_move_speed_pct(scale_pct)),
                        ..Default::default()
                    })
                }
                CheatAction::SetTimeOfDay(preset) => Some(sync::SandboxConfigPatch {
                    time_of_day: Some(preset),
                    ..Default::default()
                }),
                _ => None,
            };
            if let Some(p) = patch {
                self.apply_host_sandbox_patch(g, p);
            }
            return;
        }
        let mut out_msgs = Vec::new();
        let mut out_toasts = Vec::new();
        match sync::execute_sandbox_cheat(
            g,
            from,
            &from_name,
            action,
            &mut out_msgs,
            &mut out_toasts,
        ) {
            Ok(patch_opt) => {
                if let Some(patch) = patch_opt {
                    self.apply_host_sandbox_patch(g, patch);
                }
                self.dispatch_sync_outbound(out_msgs, out_toasts);
                self.mark_modals_dirty();
            }
            Err(e) => {
                logger::warn(
                    "COOP_UI",
                    &format!("cheat_action_req_rejected from_peer={from} err=\"{e}\""),
                );
            }
        }
    }

    fn mark_modals_dirty(&mut self) {
        if self.main_menu.modal_open {
            self.main_menu.needs_rebuild = true;
        }
        if self.pause_modal.modal_open {
            self.pause_modal.needs_rebuild = true;
        }
    }
}

impl CoopUiState {
    fn is_isolated_test_mode(&self) -> bool {
        #[cfg(test)]
        {
            self.test_isolated_sync
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    fn resolve_local_peer_id(&self) -> PeerId {
        if self.transport.is_host() || !self.transport.is_in_session() {
            return HOST_PEER_ID;
        }
        if let Some(pid) = self.local_peer_id_override {
            return pid;
        }
        self.effective_roster()
            .into_iter()
            .find(|p| p.is_local)
            .map(|p| p.peer_id)
            .unwrap_or(1)
    }

    fn dispatch_sync_outbound(
        &mut self,
        out_msgs: Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: Vec<(String, &'static str)>,
    ) {
        if self.transport.is_in_session() {
            for (target, msg) in out_msgs {
                match target {
                    Some(pid) => {
                        let _ = self.transport.send_message(pid, &msg);
                    }
                    None => {
                        let _ = self.transport.broadcast_message(&msg);
                    }
                }
            }
        }
        for (text, kind) in out_toasts {
            self.toasts.push(text, ToastKind::parse(kind));
        }
    }

    fn push_gameplay_session_state(&mut self, g: Option<&EngineGlobals>) {
        if self.is_isolated_test_mode() {
            return;
        }
        let raw_in_session = self.transport.is_in_session();
        let is_host = self.transport.is_host() || !raw_in_session;
        // Keep `GAMEPLAY_IN_SESSION` disabled for a Guest while
        // pre-bootstrap isolation is still waiting for the host's save bundle to unpack
        // (or if `COOP_SAVE_ACTIVE` failed to engage).
        let in_session = if !is_host && (self.guest_bootstrap_pending || !sync::is_coop_save_active())
        {
            false
        } else {
            raw_in_session
        };
        let local_peer = self.resolve_local_peer_id();
        self.cutscene_vote.set_local_peer(local_peer);
        let mut out_msgs = Vec::new();
        let session_changed = sync::sync_session_state(
            g,
            in_session,
            is_host,
            local_peer,
            self.config.travel_mode,
            self.config.head_bounce,
            &mut out_msgs,
        );
        if session_changed && in_session {
            // Re-announce every live transport peer whenever `sync_session_state` resets/transitions
            // into an active session (Guest post-bootstrap activation, Welcome `assigned_peer_id`
            // update, or Host migration) so `connected_peers` stays populated.
            let mut peer_ids: Vec<PeerId> = self
                .transport
                .peers()
                .into_iter()
                .map(|p| p.peer_id)
                .filter(|&pid| pid != local_peer)
                .collect();
            if !is_host && local_peer != HOST_PEER_ID && !peer_ids.contains(&HOST_PEER_ID) {
                peer_ids.push(HOST_PEER_ID);
            }
            peer_ids.sort_unstable();
            peer_ids.dedup();
            for pid in peer_ids {
                sync::on_peer_connected(pid, &mut out_msgs);
            }
            let admins_vec: Vec<PeerId> = self.admin_peers.iter().copied().collect();
            sync::sync_admin_peers(&admins_vec);
            sync::sync_sandbox_config(
                g,
                self.free_shopping,
                self.unlimited_lights,
                self.move_speed_pct,
                self.time_of_day,
            );
        }
        self.dispatch_sync_outbound(out_msgs, Vec::new());
    }

    fn dispatch_gameplay_packet(
        &mut self,
        g: Option<&EngineGlobals>,
        from: PeerId,
        msg: NetMessage,
    ) {
        match msg {
            NetMessage::CutsceneStart {
                location_id,
                seq_name,
                skippable,
            } => {
                if !self.is_isolated_test_mode() {
                    let from_name = self.resolve_peer_display_name(from, 0);
                    let mut out_msgs = Vec::new();
                    let mut out_toasts = Vec::new();
                    let msg_clone = NetMessage::CutsceneStart {
                        location_id,
                        seq_name: seq_name.clone(),
                        skippable,
                    };
                    sync::handle_net_message(
                        g,
                        from,
                        &from_name,
                        &msg_clone,
                        &mut out_msgs,
                        &mut out_toasts,
                    );
                    self.dispatch_sync_outbound(out_msgs, out_toasts);
                }
                let peers: Vec<PeerId> =
                    self.effective_roster().iter().map(|p| p.peer_id).collect();
                self.cutscene_vote.start(seq_name, skippable, peers, true);
            }
            NetMessage::CutsceneSkipVote { voted, .. } => {
                if self.transport.is_host() {
                    let (_, effs) = self.cutscene_vote.cast_vote(from, voted);
                    self.apply_cutscene_effects(effs);
                }
            }
            NetMessage::CutsceneSkipVoteUpdate {
                seq_name,
                voter_peers,
                ..
            } => {
                if !self.transport.is_host() {
                    let eligible: Vec<PeerId> =
                        self.effective_roster().iter().map(|p| p.peer_id).collect();
                    self.cutscene_vote
                        .apply_remote_vote_update(&seq_name, &voter_peers, eligible);
                }
            }
            NetMessage::CutsceneSkipCommit { seq_name } => {
                let effs = self.cutscene_vote.apply_remote_commit(&seq_name);
                self.apply_cutscene_effects(effs);
            }
            NetMessage::CutsceneEnded { seq_name } => {
                if !self.is_isolated_test_mode() {
                    let from_name = self.resolve_peer_display_name(from, 0);
                    let mut out_msgs = Vec::new();
                    let mut out_toasts = Vec::new();
                    sync::handle_net_message(
                        g,
                        from,
                        &from_name,
                        &NetMessage::CutsceneEnded { seq_name },
                        &mut out_msgs,
                        &mut out_toasts,
                    );
                    self.dispatch_sync_outbound(out_msgs, out_toasts);
                }
                self.cutscene_vote.end();
            }
            other => {
                if !self.is_isolated_test_mode() {
                    let from_name = self.resolve_peer_display_name(from, 0);
                    let mut out_msgs = Vec::new();
                    let mut out_toasts = Vec::new();
                    sync::handle_net_message(
                        g,
                        from,
                        &from_name,
                        &other,
                        &mut out_msgs,
                        &mut out_toasts,
                    );
                    self.dispatch_sync_outbound(out_msgs, out_toasts);
                }
            }
        }
    }

    fn route_incoming_gameplay_packet(
        &mut self,
        g: Option<&EngineGlobals>,
        from: PeerId,
        msg: NetMessage,
    ) {
        if self.guest_bootstrap_pending && !self.transport.is_host() {
            if self.held_pre_bootstrap_packets.len() >= MAX_HELD_PRE_BOOTSTRAP_PACKETS {
                self.held_pre_bootstrap_packets.pop_front();
            }
            self.held_pre_bootstrap_packets.push_back((from, msg));
            return;
        }
        self.dispatch_gameplay_packet(g, from, msg);
    }

    fn handle_lobby_join_requested(
        &mut self,
        lobby_id: u64,
        friend_steam_id: u64,
        g: Option<&EngineGlobals>,
    ) {
        let raw_name = self.transport.steam().friend_persona_name(friend_steam_id);
        let friend_name = {
            let clean = sanitize_display_name(&raw_name, MAX_TOAST_NAME_CHARS);
            if clean.is_empty() {
                "Friend".to_string()
            } else {
                clean
            }
        };
        let in_coop = self.transport.is_in_session() || sync::is_coop_save_active();
        if in_coop || self.is_in_world_solo() {
            let sub = if in_coop {
                "your active co-op world will flush safely before joining."
            } else {
                "your solo save stays 100% isolated while joining co-op."
            };
            self.prompt_confirm(
                g,
                ConfirmPromptAction::JoinWarmInvite {
                    lobby_id,
                    friend_steam_id,
                    friend_name: friend_name.clone(),
                },
                &format!("save & join {friend_name}'s town?"),
                sub,
            );
        } else {
            if let Err(e) = self.enter_pending_guest_isolation(friend_steam_id) {
                self.status_banner = format!("co-op save isolation failed: {e}");
                self.toasts
                    .push(format!("Could not isolate save: {e}"), ToastKind::Warning);
                self.mark_modals_dirty();
                return;
            }
            self.guest_bootstrap_pending = true;
            self.held_pre_bootstrap_packets.clear();
            self.active_host_steam_id = friend_steam_id;
            let _ = self.transport.join_steam_lobby(lobby_id);
            self.toasts
                .push(format!("Joining {friend_name}'s town..."), ToastKind::Info);
        }
    }

    fn handle_host_migrated(
        &mut self,
        new_host_steam_id: u64,
        is_local_host: bool,
        g: Option<&EngineGlobals>,
    ) {
        self.active_host_steam_id = new_host_steam_id;
        self.bootstrap_assembler = sync::BootstrapChunkAssembler::new();
        self.bootstrap_sent_peers.clear();
        self.bootstrap_retry_cooldown_secs = 0.0;
        self.known_peer_names.clear();
        self.peer_zones_cache.clear();
        self.nametags.clear();
        self.local_peer_id_override = None;
        self.held_pre_bootstrap_packets.clear();
        self.reset_sandbox_state(g);

        if is_local_host {
            self.guest_bootstrap_pending = false;
            self.config.lobby_privacy = LobbyPrivacy::Private;
            match self.promote_guest_cache_on_migration(new_host_steam_id, g) {
                Ok(target) => {
                    self.selected_slot_id = Some(target.campaign_id.clone());
                    #[cfg(test)]
                    {
                        self.test_promoted_campaign = Some(target.campaign_id.clone());
                        if self.test_isolated_sync {
                            self.test_active_campaign = Some(target.campaign_id.clone());
                        }
                    }
                    logger::info(
                        "COOP_UI",
                        &format!(
                            "host_migrated_promoted campaign_id={} prefix={} new_host_steam_id={new_host_steam_id} privacy=Private",
                            target.campaign_id, target.rel_prefix
                        ),
                    );
                }
                Err(e) => {
                    logger::warn(
                        "COOP_UI",
                        &format!("host_migrated_promote_failed err=\"{e}\""),
                    );
                }
            }
            let (_, effs) =
                self.cutscene_vote
                    .migrate_host(HOST_PEER_ID, true, Some(HOST_PEER_ID), true);
            self.apply_cutscene_effects(effs);
            self.sync_config_to_transport_with_globals(g);
        } else {
            let (_, effs) =
                self.cutscene_vote
                    .migrate_host(HOST_PEER_ID, false, Some(HOST_PEER_ID), false);
            self.apply_cutscene_effects(effs);
        }

        let who = if is_local_host {
            "you are now the host!".to_string()
        } else {
            let raw = self.transport.steam().friend_persona_name(new_host_steam_id);
            let clean = sanitize_display_name(&raw, MAX_TOAST_NAME_CHARS);
            let display = if clean.is_empty() {
                "Host".to_string()
            } else {
                clean
            };
            format!("Host migrated to {display}")
        };
        self.status_banner = who.clone();
        self.toasts.push(who, ToastKind::Info);
        self.push_gameplay_session_state(g);
        self.mark_modals_dirty();
    }

    fn apply_cutscene_effects(&mut self, effects: Vec<CutsceneVoteSideEffect>) {
        for eff in effects {
            match eff {
                CutsceneVoteSideEffect::SendNet(msg) => {
                    if self.transport.is_in_session() {
                        let _ = self.transport.broadcast_message(&msg);
                    }
                }
                CutsceneVoteSideEffect::ShowToast(msg) => {
                    self.toasts
                        .push_superseding(msg, ToastKind::Vote, |_, k| k == ToastKind::Vote);
                }
                CutsceneVoteSideEffect::ExecuteNativeSkip => {
                    self.pending_cmds
                        .push_back(PendingCoopCmd::ExecuteNativeCutsceneSkip);
                }
            }
        }
    }

    fn handle_transport_events(&mut self, g: Option<&EngineGlobals>) {
        let events = self.transport.poll();
        let mut batch_peer_names = if events.is_empty() {
            HashMap::new()
        } else {
            self.known_peer_names.clone()
        };
        for ev in events {
            match ev {
                TransportEvent::PeerConnected {
                    peer_id,
                    steam_id,
                    display_name,
                } => {
                    let clean_name = sanitize_display_name(&display_name, MAX_TOAST_NAME_CHARS);
                    let shown_name = if clean_name.is_empty() {
                        if peer_id == HOST_PEER_ID {
                            "Host".to_string()
                        } else {
                            format!("Player #{peer_id}")
                        }
                    } else {
                        clean_name
                    };
                    self.known_peer_names.insert(peer_id, shown_name.clone());
                    batch_peer_names.insert(peer_id, shown_name.clone());
                    if peer_id == HOST_PEER_ID && steam_id != 0 {
                        self.active_host_steam_id = steam_id;
                    }
                    let join_toast = format_peer_connected_toast(
                        self.transport.is_host(),
                        peer_id,
                        &shown_name,
                    );
                    if !self.pause_modal.modal_open {
                        self.toasts.push_superseding(
                            join_toast,
                            ToastKind::Success,
                            |m, k| is_peer_session_toast(m) || k == ToastKind::Vote,
                        );
                    }
                    self.status_banner = format!("{shown_name} connected (Peer {peer_id})");
                    if self.transport.is_host() {
                        let scfg = self.current_session_config();
                        let host_in_world = !self.main_menu.main_menu_detected
                            && sync::is_coop_save_active();
                        let roster_infos: Vec<PeerInfo> = self
                            .effective_roster()
                            .into_iter()
                            .map(|p| {
                                let is_lobby_host = p.peer_id == HOST_PEER_ID && !host_in_world;
                                PeerInfo {
                                    peer_id: p.peer_id,
                                    steam_id: p.steam_id,
                                    display_name: p.display_name,
                                    location_id: if is_lobby_host {
                                        "MainMenu".to_string()
                                    } else {
                                        p.zone
                                    },
                                    load_state: if is_lobby_host {
                                        PeerLoadState::Loading
                                    } else if p.ready {
                                        PeerLoadState::Settled
                                    } else {
                                        PeerLoadState::Loading
                                    },
                                }
                            })
                            .collect();
                        let campaign_id = self
                            .selected_slot_id
                            .clone()
                            .or_else(|| self.config.active_coop_slot.clone())
                            .unwrap_or_default();
                        let welcome_loc = if host_in_world {
                            self.current_zone.clone()
                        } else {
                            "MainMenu".to_string()
                        };
                        // Send `Welcome` immediately on connect so joining guests receive their
                        // authoritative peer ID, session config, and live host zone right away.
                        let _ = self.transport.send_message(
                            peer_id,
                            &NetMessage::Welcome {
                                assigned_peer_id: peer_id,
                                campaign_id,
                                host_location_id: welcome_loc,
                                config: scfg.clone(),
                                peers: roster_infos.clone(),
                            },
                        );
                        if let Some(joined_info) =
                            roster_infos.iter().find(|p| p.peer_id == peer_id).cloned()
                        {
                            for other in &roster_infos {
                                if other.peer_id != HOST_PEER_ID && other.peer_id != peer_id {
                                    let _ = self
                                        .transport
                                        .send_message(other.peer_id, &NetMessage::PeerJoined(joined_info.clone()));
                                }
                            }
                        }
                        let _ = self
                            .transport
                            .send_message(peer_id, &NetMessage::SessionConfigSync(scfg));
                        let admins_vec: Vec<PeerId> = self.admin_peers.iter().copied().collect();
                        let _ = self.transport.send_message(
                            peer_id,
                            &NetMessage::AdminPermissionsSync {
                                admin_peers: admins_vec,
                            },
                        );
                        self.bootstrap_sent_peers.remove(&peer_id);
                        self.bootstrap_retry_cooldown_secs = 0.0;
                        self.maybe_stream_bootstrap_bundles(Some(peer_id));
                    }
                    self.push_gameplay_session_state(g);
                    if !self.is_isolated_test_mode()
                        && (self.transport.is_host() || !self.guest_bootstrap_pending)
                    {
                        let mut out_msgs = Vec::new();
                        sync::on_peer_connected(peer_id, &mut out_msgs);
                        self.dispatch_sync_outbound(out_msgs, Vec::new());
                    }
                    let count = self.effective_roster().len() as u32;
                    self.transport
                        .steam()
                        .set_rich_presence(&self.current_zone, count, self.config.max_players as u32);
                    self.mark_modals_dirty();
                }
                TransportEvent::PeerDisconnected {
                    peer_id,
                    steam_id,
                    reason,
                } => {
                    let peer_name = self
                        .known_peer_names
                        .remove(&peer_id)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| {
                            batch_peer_names
                                .get(&peer_id)
                                .cloned()
                                .filter(|s| !s.trim().is_empty())
                        })
                        .unwrap_or_else(|| self.resolve_peer_display_name(peer_id, steam_id));
                    self.bootstrap_sent_peers.remove(&peer_id);
                    self.peer_zones_cache.remove(&peer_id);
                    if self.admin_peers.remove(&peer_id) {
                        let admins_vec: Vec<PeerId> = self.admin_peers.iter().copied().collect();
                        if !self.is_isolated_test_mode() {
                            sync::sync_admin_peers(&admins_vec);
                        }
                        if self.transport.is_host() && self.transport.is_in_session() {
                            let _ = self.transport.broadcast_message(
                                &NetMessage::AdminPermissionsSync {
                                    admin_peers: admins_vec,
                                },
                            );
                        }
                    }
                    if !self.pause_modal.modal_open {
                        self.toasts.push_superseding(
                            format!("{peer_name} left ({reason})"),
                            ToastKind::Info,
                            |m, _| is_peer_session_toast(m),
                        );
                    }
                    self.status_banner = format!("{peer_name} disconnected ({reason})");
                    self.nametags.remove_peer(peer_id);
                    if !self.is_isolated_test_mode() {
                        sync::on_peer_disconnected(g, peer_id);
                    }
                    if self.transport.is_host() && peer_id != HOST_PEER_ID {
                        let _ = self.transport.broadcast_message(&NetMessage::PeerLeft {
                            peer_id,
                            reason: reason.clone(),
                        });
                    }
                    let (_, effs) = self.cutscene_vote.on_peer_left(peer_id);
                    self.apply_cutscene_effects(effs);
                    let count = self.effective_roster().len() as u32;
                    self.transport
                        .steam()
                        .set_rich_presence(&self.current_zone, count, self.config.max_players as u32);
                    self.mark_modals_dirty();
                }
                TransportEvent::Packet { from, msg, .. } => match msg {
                    NetMessage::SessionConfigSync(scfg) => {
                        let prev_tod = self.time_of_day;
                        self.config.max_players = scfg.max_players.clamp(2, 8);
                        self.config.lobby_privacy = scfg.privacy;
                        self.config.travel_mode = scfg.travel_mode;
                        self.config.cutscene_skip_mode = scfg.cutscene_skip_mode;
                        self.config.allow_drop_in = scfg.allow_drop_in;
                        self.config.head_bounce = scfg.head_bounce_enabled;
                        self.free_shopping = scfg.free_shopping;
                        self.unlimited_lights = scfg.unlimited_lights;
                        self.move_speed_pct = scfg.sanitized_move_speed_pct();
                        self.time_of_day = scfg.time_of_day;
                        let (_, effs) = self.cutscene_vote.set_mode(scfg.cutscene_skip_mode);
                        self.apply_cutscene_effects(effs);
                        self.push_gameplay_session_state(g);
                        if !self.is_isolated_test_mode() {
                            sync::sync_sandbox_config(
                                g,
                                self.free_shopping,
                                self.unlimited_lights,
                                self.move_speed_pct,
                                self.time_of_day,
                            );
                        }
                        if scfg.time_of_day != prev_tod {
                            self.toasts.push(
                                format!("Time of Day: {}", scfg.time_of_day.display_name()),
                                ToastKind::Info,
                            );
                        }
                        self.mark_modals_dirty();
                    }
                    NetMessage::AdminPermissionsSync { admin_peers } => {
                        self.apply_admin_permissions_sync(admin_peers);
                    }
                    NetMessage::CheatActionReq { action } => {
                        self.handle_incoming_cheat_action_req(g, from, action);
                    }
                    NetMessage::Welcome {
                        assigned_peer_id,
                        host_location_id,
                        config,
                        peers,
                        ..
                    } => {
                        self.local_peer_id_override = Some(assigned_peer_id);
                        self.config.max_players = config.max_players.clamp(2, 8);
                        self.config.lobby_privacy = config.privacy;
                        self.config.travel_mode = config.travel_mode;
                        self.config.cutscene_skip_mode = config.cutscene_skip_mode;
                        self.config.allow_drop_in = config.allow_drop_in;
                        self.config.head_bounce = config.head_bounce_enabled;
                        self.free_shopping = config.free_shopping;
                        self.unlimited_lights = config.unlimited_lights;
                        self.move_speed_pct = config.sanitized_move_speed_pct();
                        self.time_of_day = config.time_of_day;
                        let (_, effs) = self.cutscene_vote.set_mode(config.cutscene_skip_mode);
                        self.apply_cutscene_effects(effs);
                        if !host_location_id.is_empty() && host_location_id != "MainMenu" {
                            let host_settled = peers
                                .iter()
                                .find(|p| p.peer_id == HOST_PEER_ID)
                                .is_some_and(|p| p.load_state == PeerLoadState::Settled);
                            self.peer_zones_cache
                                .insert(HOST_PEER_ID, (host_location_id.clone(), host_settled));
                            if !self.transport.is_host()
                                && !self.guest_world_entry_triggered
                                && host_settled
                                && self.main_menu.main_menu_detected
                            {
                                self.pending_guest_world_entry = Some(Some(host_location_id));
                            }
                        }
                        for p in peers {
                            if p.peer_id != assigned_peer_id {
                                let name =
                                    sanitize_display_name(&p.display_name, MAX_TOAST_NAME_CHARS);
                                if !name.is_empty() {
                                    self.known_peer_names.insert(p.peer_id, name);
                                }
                                if !p.location_id.is_empty() {
                                    self.peer_zones_cache.insert(
                                        p.peer_id,
                                        (p.location_id, p.load_state == PeerLoadState::Settled),
                                    );
                                }
                            }
                        }
                        self.push_gameplay_session_state(g);
                        if !self.is_isolated_test_mode() {
                            sync::sync_sandbox_config(
                                g,
                                self.free_shopping,
                                self.unlimited_lights,
                                self.move_speed_pct,
                                self.time_of_day,
                            );
                        }
                        if config.time_of_day != TimeOfDayPreset::Auto {
                            self.toasts.push(
                                format!("Time of Day: {}", config.time_of_day.display_name()),
                                ToastKind::Info,
                            );
                        }
                        self.mark_modals_dirty();
                    }
                    NetMessage::PeerJoined(info) => {
                        if !self.transport.is_host() && info.peer_id != self.resolve_local_peer_id()
                        {
                            let name =
                                sanitize_display_name(&info.display_name, MAX_TOAST_NAME_CHARS);
                            if !name.is_empty() {
                                self.known_peer_names.insert(info.peer_id, name);
                            }
                            if !info.location_id.is_empty() {
                                self.peer_zones_cache.insert(
                                    info.peer_id,
                                    (info.location_id, info.load_state == PeerLoadState::Settled),
                                );
                            }
                            self.mark_modals_dirty();
                        }
                    }
                    NetMessage::PeerLeft { peer_id, .. } => {
                        if !self.transport.is_host() && peer_id != self.resolve_local_peer_id() {
                            self.known_peer_names.remove(&peer_id);
                            self.peer_zones_cache.remove(&peer_id);
                            if self.admin_peers.remove(&peer_id) && !self.is_isolated_test_mode() {
                                let admins_vec: Vec<PeerId> =
                                    self.admin_peers.iter().copied().collect();
                                sync::sync_admin_peers(&admins_vec);
                            }
                            self.nametags.remove_peer(peer_id);
                            if !self.is_isolated_test_mode() {
                                sync::on_peer_disconnected(g, peer_id);
                            }
                            self.mark_modals_dirty();
                        }
                    }
                    NetMessage::SaveBundleChunk {
                        transfer_id,
                        campaign_id,
                        chunk_index,
                        total_chunks,
                        compressed_bytes,
                        ..
                    } => {
                        if !self.transport.is_host() {
                            match self.bootstrap_assembler.push_chunk(
                                transfer_id,
                                &campaign_id,
                                chunk_index,
                                total_chunks,
                                compressed_bytes,
                            ) {
                                Ok(Some((cid, zstd_bytes))) => {
                                    let host_sid = self.resolve_host_steam_id(from);
                                    match self.unpack_received_bootstrap_bundle(
                                        host_sid,
                                        &cid,
                                        &zstd_bytes,
                                    ) {
                                        Ok(info) => {
                                            self.guest_bootstrap_pending = false;
                                            self.guest_bootstrap_files_count = info.files_written.len();
                                            self.selected_slot_id = Some(info.campaign_id.clone());
                                            let sync_label = match info.files_written.len() {
                                                0 => "fresh campaign".to_string(),
                                                1 => "1 file".to_string(),
                                                n => format!("{n} files"),
                                            };
                                            self.status_banner = format!(
                                                "synced co-op world '{}' ({sync_label}, local options preserved)",
                                                info.campaign_id
                                            );
                                            self.toasts.push(
                                                format!("Synced co-op world ({sync_label})!"),
                                                ToastKind::Success,
                                            );
                                            logger::info(
                                                "COOP_UI",
                                                &format!(
                                                    "bootstrap_bundle_unpacked host_steam_id={} campaign_id={} files={} user_options_grafted={} prefix={}",
                                                    info.host_steam_id,
                                                    info.campaign_id,
                                                    info.files_written.len(),
                                                    info.user_options_grafted,
                                                    info.rel_prefix
                                                ),
                                            );
                                            self.push_gameplay_session_state(g);
                                            if !self.is_isolated_test_mode() {
                                                if let Some(gg) = g {
                                                    let _ = sync::ue_hooks::reload_game_instance_saves(gg);
                                                }
                                                sync::seed_progression_from_active_save();
                                            }
                                            let held: Vec<(PeerId, NetMessage)> =
                                                self.held_pre_bootstrap_packets.drain(..).collect();
                                            for (hfrom, hmsg) in held {
                                                self.dispatch_gameplay_packet(g, hfrom, hmsg);
                                            }
                                            self.mark_modals_dirty();
                                        }
                                        Err(e) => {
                                            self.status_banner =
                                                format!("co-op world sync failed: {e}");
                                            self.toasts.push(
                                                format!("World sync failed: {e}"),
                                                ToastKind::Warning,
                                            );
                                            logger::warn(
                                                "COOP_UI",
                                                &format!(
                                                    "bootstrap_bundle_unpack_failed campaign_id={cid} err=\"{e}\""
                                                ),
                                            );
                                            if !self.is_isolated_test_mode() {
                                                sync::seed_progression_from_active_save();
                                            }
                                            self.mark_modals_dirty();
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    logger::warn(
                                        "COOP_UI",
                                        &format!(
                                            "bootstrap_chunk_error transfer_id={transfer_id} err=\"{e}\""
                                        ),
                                    );
                                }
                            }
                        }
                    }
                    other => {
                        if !self.transport.is_host()
                            && !self.guest_world_entry_triggered
                            && self.main_menu.main_menu_detected
                        {
                            match &other {
                                NetMessage::FollowHostWarp { target_location_id }
                                    if from == HOST_PEER_ID =>
                                {
                                    let trimmed = target_location_id.trim();
                                    let loc = if trimmed.is_empty() || trimmed == "MainMenu" {
                                        None
                                    } else {
                                        Some(trimmed.to_string())
                                    };
                                    self.pending_guest_world_entry = Some(loc);
                                }
                                NetMessage::PeerLocation {
                                    peer_id,
                                    location_id,
                                    state,
                                } if *peer_id == HOST_PEER_ID
                                    && *state == PeerLoadState::Settled
                                    && !location_id.is_empty()
                                    && location_id != "MainMenu" =>
                                {
                                    if self.pending_guest_world_entry.is_none() {
                                        self.pending_guest_world_entry =
                                            Some(Some(location_id.clone()));
                                    }
                                }
                                _ => {}
                            }
                        }
                        self.route_incoming_gameplay_packet(g, from, other);
                    }
                },
                TransportEvent::LanHostDiscovered(beacon) => {
                    let clean_host = sanitize_display_name(&beacon.host_name, MAX_TOAST_NAME_CHARS);
                    let display_host = if clean_host.is_empty() {
                        "LAN Host".to_string()
                    } else {
                        clean_host
                    };
                    self.status_banner = format!(
                        "discovered LAN town: {display_host} ({}/{})",
                        beacon.current_players, beacon.max_players
                    );
                    self.mark_modals_dirty();
                }
                TransportEvent::LobbyCreated {
                    join_code,
                    result_code,
                    ..
                } => {
                    if result_code == 1 {
                        self.status_banner = format!("Steam lobby ready — room code: {join_code}");
                        self.toasts
                            .push(format!("Lobby created! Code: {join_code}"), ToastKind::Success);
                        self.main_menu.active_view = MainMenuView::Lobby;
                        self.transport.steam().set_rich_presence(
                            &self.current_zone,
                            1,
                            self.config.max_players as u32,
                        );
                    } else {
                        self.status_banner = format!("Steam lobby creation failed (error {result_code})");
                        self.toasts
                            .push("Failed to create Steam lobby".to_string(), ToastKind::Warning);
                    }
                    self.mark_modals_dirty();
                }
                TransportEvent::LobbyEntered {
                    host_steam_id,
                    host_name,
                    response_code,
                    ..
                } => {
                    if response_code == 1 {
                        if host_steam_id != 0 {
                            self.active_host_steam_id = host_steam_id;
                        }
                        let clean_host = sanitize_display_name(&host_name, MAX_TOAST_NAME_CHARS);
                        let shown_host = if clean_host.is_empty() {
                            "Host".to_string()
                        } else {
                            self.known_peer_names
                                .insert(HOST_PEER_ID, clean_host.clone());
                            clean_host
                        };
                        self.status_banner = format!("Joined {shown_host}'s co-op lobby!");
                        self.toasts
                            .push(format!("Joined {shown_host}'s town!"), ToastKind::Success);
                        self.main_menu.active_view = MainMenuView::Lobby;
                    } else {
                        self.status_banner = format!("Could not enter lobby (error {response_code})");
                        self.toasts
                            .push("Could not join lobby".to_string(), ToastKind::Warning);
                    }
                    self.mark_modals_dirty();
                }
                TransportEvent::LobbyListReceived(list) => {
                    self.status_banner = if list.len() == 1 {
                        "found 1 public Steam lobby".to_string()
                    } else {
                        format!("found {} public Steam lobbies", list.len())
                    };
                    self.public_lobbies = list;
                    self.mark_modals_dirty();
                }
                TransportEvent::LobbyMemberUpdated { .. } => {
                    self.mark_modals_dirty();
                }
                TransportEvent::LobbyJoinRequested {
                    lobby_id,
                    friend_steam_id,
                    ..
                } => {
                    self.handle_lobby_join_requested(lobby_id, friend_steam_id, g);
                }
                TransportEvent::HostMigrated {
                    new_host_steam_id,
                    is_local_host,
                } => {
                    self.handle_host_migrated(new_host_steam_id, is_local_host, g);
                }
                TransportEvent::Kicked { banned, reason } => {
                    let msg = if banned {
                        format!("Banned from session: {reason}")
                    } else {
                        format!("Removed from session: {reason}")
                    };
                    self.status_banner = msg.clone();
                    self.leave_session_internal(g);
                    self.toasts.push_immediate(msg, ToastKind::Warning);
                }
                TransportEvent::RelayStatusChanged { status_msg, .. } => {
                    logger::info("COOP_UI", &format!("steam_relay_status=\"{status_msg}\""));
                }
                TransportEvent::Error(err) => {
                    self.status_banner = format!("transport error: {err}");
                    self.toasts.push(format!("Network: {err}"), ToastKind::Warning);
                    self.mark_modals_dirty();
                }
            }
        }
        // Stream bootstrap save bundle automatically if Host entered a co-op slot while peers
        // were already connected (via MainStartGame or RPC `coop_enter_slot`).
        self.maybe_stream_bootstrap_bundles(None);
        // Enter the co-op world automatically on Guests waiting on `W_MainMenu_C` once the host's
        // bootstrap save bundle has unpacked and the host starts or is already in-world.
        self.maybe_auto_enter_guest_world(g);
    }

    fn maybe_auto_enter_guest_world(&mut self, g: Option<&EngineGlobals>) {
        if self.is_isolated_test_mode()
            || self.transport.is_host()
            || !self.transport.is_in_session()
            || self.guest_bootstrap_pending
            || self.guest_world_entry_triggered
            || !sync::is_coop_save_active()
            || !self.main_menu.main_menu_detected
            || self.selected_slot_id.is_none()
        {
            return;
        }
        let Some(target_loc) = self.pending_guest_world_entry.take() else {
            return;
        };
        let Some(g) = g else {
            self.pending_guest_world_entry = Some(target_loc);
            return;
        };
        self.guest_world_entry_triggered = true;
        if self.main_menu.modal_open {
            unsafe {
                let mut reg = std::mem::take(&mut self.registry);
                self.main_menu.unmount(g, &mut reg);
                self.registry = reg;
            }
            MAIN_MODAL_OPEN_FLAG.store(false, Ordering::Release);
        }
        self.push_gameplay_session_state(Some(g));
        let mut out_msgs = Vec::new();
        let mut out_toasts = Vec::new();
        // Enter through `W_MainMenu_C`'s native Continue/New flow (`location: None`) so the
        // title screen pops off `UI_StackBase_Menu` and switches the input layer cleanly to
        // Gameplay mode (allowing `Esc` to open Pause and keeping HUD/controls responsive).
        let res = sync::execute_gameplay_rpc(
            Some(g),
            sync::GameplayRpcOp::EnterWorld { location: None },
            &mut out_msgs,
            &mut out_toasts,
        );
        self.dispatch_sync_outbound(out_msgs, out_toasts);
        logger::info(
            "COOP_UI",
            &format!(
                "guest_auto_enter_world hint={target_loc:?} files={} ok={}",
                self.guest_bootstrap_files_count,
                res.is_ok()
            ),
        );
    }

    fn dismiss_confirm_prompt(&mut self, g: Option<&EngineGlobals>) {
        if let Some(g) = g {
            unsafe {
                if let Some(root) = ue_ui::resolve_weak(g, self.confirm_prompt_widget) {
                    let _ = ue_ui::remove_from_parent(g, root);
                }
            }
        }
        self.registry.clear_confirm_prompt();
        self.confirm_prompt_widget = FWeakObjectPtr::INVALID;
    }

    fn prompt_confirm(
        &mut self,
        g: Option<&EngineGlobals>,
        action: ConfirmPromptAction,
        prompt_text: &str,
        sub_text: &str,
    ) {
        self.dismiss_confirm_prompt(g);
        let (confirm_label, destructive, open_sfx) = match &action {
            ConfirmPromptAction::DeleteCoopSlot(_) => ("yes, delete", true, SFX_TRASH),
            ConfirmPromptAction::KickPeer { ban: true, .. } => ("yes, ban", true, SFX_TRASH),
            ConfirmPromptAction::KickPeer { ban: false, .. } => ("yes, kick", true, SFX_TRASH),
            ConfirmPromptAction::DisbandSession => ("yes, disband", true, SFX_TRASH),
            ConfirmPromptAction::LeaveSession | ConfirmPromptAction::LeaveAndMigrateHost => {
                ("yes, leave", true, SFX_TRASH)
            }
            ConfirmPromptAction::JoinWarmInvite { .. } => ("yes, join", false, SFX_OPEN),
        };
        self.pending_confirm = Some(action);
        self.modal_esc_was_down = true;
        if let Some(g) = g {
            if !should_allow_ui_mutation(sync::is_local_loading_screen()) {
                return;
            }
            unsafe {
                if let Some(world) = ue_ui::get_live_gworld(g) {
                    if let Some(pc) = ue_ui::get_primary_player_controller(g, world) {
                        if let Some(dlg) = ue_ui::mount_night_sky_confirm_dialog(
                            g,
                            world,
                            pc,
                            prompt_text,
                            sub_text,
                            confirm_label,
                            "cancel",
                            destructive,
                        ) {
                            self.confirm_prompt_widget = dlg.root;
                            self.registry.register(dlg.yes_btn, CoopWidgetRole::ConfirmPromptYes);
                            self.registry.register(dlg.no_btn, CoopWidgetRole::ConfirmPromptNo);
                            ue_ui::play_wwise_sfx(g, world, open_sfx);
                            logger::info(
                                "COOP_UI",
                                &format!(
                                    "confirm_prompt_opened title=\"{prompt_text}\" via=AddToViewport(135)"
                                ),
                            );
                        }
                    }
                }
            }
        }
    }

    fn sync_config_to_transport(&mut self) {
        self.sync_config_to_transport_with_globals(None);
    }

    fn sync_config_to_transport_with_globals(&mut self, g: Option<&EngineGlobals>) {
        self.config.sanitize();
        self.persist_config();
        let scfg = self.current_session_config();
        self.transport
            .update_session_config(&scfg, &self.current_zone, self.transport.is_in_session());
        let (_, effs) = self.cutscene_vote.set_mode(self.config.cutscene_skip_mode);
        self.apply_cutscene_effects(effs);
        self.push_gameplay_session_state(g);
        self.mark_modals_dirty();
    }

    fn leave_session_internal(&mut self, g: Option<&EngineGlobals>) {
        self.transport.leave_session();
        self.transport.steam().clear_rich_presence();
        self.active_lan_endpoint = None;
        self.local_lan_name = None;
        self.known_peer_names.clear();
        self.peer_zones_cache.clear();
        self.local_peer_id_override = None;
        self.nametags_preview_active = false;
        self.active_host_steam_id = 0;
        self.bootstrap_assembler = sync::BootstrapChunkAssembler::new();
        self.bootstrap_sent_peers.clear();
        self.bootstrap_retry_cooldown_secs = 0.0;
        self.guest_bootstrap_pending = false;
        self.guest_bootstrap_files_count = 0;
        self.pending_guest_world_entry = None;
        self.guest_world_entry_triggered = false;
        self.held_pre_bootstrap_packets.clear();
        self.preview_roster = None;
        self.reset_sandbox_state(g);
        self.toasts.clear_all();
        self.nametags.clear();
        self.cutscene_vote.end();
        if let Some(gg) = g {
            self.toasts.tick(Some(gg), 0.0, true);
            self.nametags.tick(Some(gg), false, false, false, true, true);
            self.cutscene_vote.tick(Some(gg), 0.0, true);
        }
        #[cfg(test)]
        let skip_global_sync_leave = self.test_isolated_sync;
        #[cfg(not(test))]
        let skip_global_sync_leave = false;
        if !skip_global_sync_leave {
            let mut out_msgs = Vec::new();
            sync::sync_session_state(
                g,
                false,
                true,
                HOST_PEER_ID,
                self.config.travel_mode,
                self.config.head_bounce,
                &mut out_msgs,
            );
            let _ = sync::leave_coop_campaign(g);
        }
        self.mark_modals_dirty();
    }

    fn ensure_slot_selected_or_create(&mut self) -> Result<String, String> {
        let slots = sync::list_slots().map_err(|e| e.to_string())?;
        if let Some(id) = self.selected_slot_id.clone() {
            if slots.iter().any(|s| s.campaign_id.eq_ignore_ascii_case(&id)) {
                return Ok(id);
            }
            self.selected_slot_id = None;
        }
        if let Some(first) = slots.first() {
            self.selected_slot_id = Some(first.campaign_id.clone());
            self.config.active_coop_slot = Some(first.campaign_id.clone());
            self.persist_config();
            return Ok(first.campaign_id.clone());
        }
        let cid = format!("coop_town_{}", sync::catalog::now_unix_ms() % 100_000);
        let sid = self.transport.steam().steam_id64();
        let meta = sync::create_slot(&cid, "Co-op Town", sid).map_err(|e| e.to_string())?;
        self.selected_slot_id = Some(meta.campaign_id.clone());
        self.config.active_coop_slot = Some(meta.campaign_id.clone());
        self.persist_config();
        Ok(meta.campaign_id)
    }

    fn play_sfx(g: Option<&EngineGlobals>, sfx: &str) {
        if let Some(g) = g {
            unsafe {
                if let Some(world) = ue_ui::get_live_gworld(g) {
                    ue_ui::play_wwise_sfx(g, world, sfx);
                }
            }
        }
    }
}

impl CoopUiState {
    fn sync_live_lan_port_input(&mut self, g: Option<&EngineGlobals>) -> Result<u16, String> {
        if let Some(g) = g {
            if let Some(live) = unsafe { self.main_menu.read_live_lan_port_input(g) } {
                self.lan_port_input = live.trim().to_string();
            }
        }
        let port = parse_lan_port_input(&self.lan_port_input)?;
        self.lan_port_input = port.to_string();
        if self.config.lan_port != port {
            self.config.lan_port = port;
            self.persist_config();
        }
        Ok(port)
    }

    fn handle_widget_click(&mut self, role: CoopWidgetRole, g: Option<&EngineGlobals>) {
        if matches!(
            role,
            CoopWidgetRole::MainTab(_)
                | CoopWidgetRole::MainClose
                | CoopWidgetRole::MainSelectSlot(_)
                | CoopWidgetRole::MainCreateSlot
                | CoopWidgetRole::MainCloneSoloSlot
                | CoopWidgetRole::MainDeleteSlot(_)
                | CoopWidgetRole::MainCycleMaxPlayers
                | CoopWidgetRole::MainCyclePrivacy
                | CoopWidgetRole::MainCycleSkipMode
                | CoopWidgetRole::MainCycleTransport
        ) {
            let _ = self.sync_live_lan_port_input(g);
        }
        if crate::ui::pause_config::is_guest_readonly_setting(
            self.transport.is_in_session(),
            self.transport.is_host(),
            &role,
        ) {
            Self::play_sfx(g, SFX_CLICK);
            self.status_banner = "only the host can edit session settings".to_string();
            self.toasts.push(
                "Only the host can edit session settings".to_string(),
                ToastKind::Info,
            );
            self.mark_modals_dirty();
            return;
        }
        match role {
            CoopWidgetRole::MainMenuMultiplayerButton => {
                self.pending_cmds
                    .push_back(PendingCoopCmd::OpenMain(Some(MainMenuView::Home)));
            }
            CoopWidgetRole::PauseMultiplayerButton => {
                self.pending_cmds
                    .push_back(PendingCoopCmd::OpenPause(Some(PauseCoopTab::Session)));
            }
            CoopWidgetRole::MainTab(view) => {
                Self::play_sfx(g, SFX_TAB);
                self.main_menu.active_view = view;
                if view == MainMenuView::JoinBrowse {
                    let _ = self.transport.request_public_lobbies();
                }
                self.main_menu.needs_rebuild = true;
            }
            CoopWidgetRole::MainClose => {
                self.pending_cmds.push_back(PendingCoopCmd::CloseMain);
            }
            CoopWidgetRole::MainOpenCoopSettings => {
                Self::play_sfx(g, SFX_TAB);
                self.pending_cmds.push_back(PendingCoopCmd::CloseMain);
                self.pending_cmds
                    .push_back(PendingCoopCmd::OpenPause(Some(PauseCoopTab::Settings)));
            }
            CoopWidgetRole::MainSelectSlot(cid) => {
                Self::play_sfx(g, SFX_CLICK);
                let disp = self.slot_display_name(&cid);
                self.selected_slot_id = Some(cid.clone());
                self.config.active_coop_slot = Some(cid);
                self.persist_config();
                self.status_banner = format!("selected isolated co-op slot: {disp}");
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainCreateSlot => {
                Self::play_sfx(g, SFX_CLICK);
                let n = sync::list_slots().map(|v| v.len() + 1).unwrap_or(1);
                let cid = format!("coop_slot_{}_{}", n, sync::catalog::now_unix_ms() % 10_000);
                let sid = self.transport.steam().steam_id64();
                match sync::create_slot(&cid, &format!("Co-op Town #{n}"), sid) {
                    Ok(meta) => {
                        self.selected_slot_id = Some(meta.campaign_id.clone());
                        self.config.active_coop_slot = Some(meta.campaign_id.clone());
                        self.persist_config();
                        self.status_banner = format!("created fresh co-op slot '{}'", meta.display_name);
                        self.toasts.push(format!("Created {}", meta.display_name), ToastKind::Success);
                    }
                    Err(e) => {
                        self.status_banner = format!("create slot failed: {e}");
                        self.toasts.push(format!("Slot error: {e}"), ToastKind::Warning);
                    }
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainCloneSoloSlot => {
                Self::play_sfx(g, SFX_CLICK);
                let n = sync::list_slots().map(|v| v.len() + 1).unwrap_or(1);
                let cid = format!("solo_clone_{}_{}", n, sync::catalog::now_unix_ms() % 10_000);
                let sid = self.transport.steam().steam_id64();
                match sync::clone_solo_to_slot(&cid, &format!("Solo Clone #{n}"), sid) {
                    Ok(meta) => {
                        self.selected_slot_id = Some(meta.campaign_id.clone());
                        self.config.active_coop_slot = Some(meta.campaign_id.clone());
                        self.persist_config();
                        self.status_banner =
                            format!("cloned solo saves (read-only) into '{}'", meta.display_name);
                        self.toasts.push("Cloned solo save into co-op slot!".to_string(), ToastKind::Success);
                    }
                    Err(e) => {
                        self.status_banner = format!("clone solo failed: {e}");
                        self.toasts.push(format!("Clone failed: {e}"), ToastKind::Warning);
                    }
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainDeleteSlot(cid) => {
                let active_cid = self.active_host_campaign_id();
                let save_iso = !self.is_isolated_test_mode() && sync::is_coop_save_active();
                if is_slot_currently_active(
                    &cid,
                    active_cid.as_deref(),
                    save_iso,
                    self.transport.is_in_session(),
                ) {
                    Self::play_sfx(g, SFX_CLICK);
                    self.status_banner =
                        "cannot delete the currently active co-op save slot".to_string();
                    self.toasts.push(
                        "Cannot delete the active co-op slot".to_string(),
                        ToastKind::Warning,
                    );
                    self.mark_modals_dirty();
                    return;
                }
                let disp = self.slot_display_name(&cid);
                self.prompt_confirm(
                    g,
                    ConfirmPromptAction::DeleteCoopSlot(cid),
                    "delete co-op save slot?",
                    &format!("slot '{disp}' will be removed (solo saves are never touched)."),
                );
            }
            CoopWidgetRole::MainCycleMaxPlayers => {
                Self::play_sfx(g, SFX_CLICK);
                self.config.max_players = if self.config.max_players >= 8 {
                    2
                } else {
                    self.config.max_players + 1
                };
                self.sync_config_to_transport();
            }
            CoopWidgetRole::MainCyclePrivacy | CoopWidgetRole::PauseCyclePrivacy => {
                Self::play_sfx(g, SFX_CLICK);
                self.config.lobby_privacy = match self.config.lobby_privacy {
                    LobbyPrivacy::FriendsOnly => LobbyPrivacy::Private,
                    LobbyPrivacy::Private => LobbyPrivacy::Public,
                    LobbyPrivacy::Public => LobbyPrivacy::FriendsOnly,
                };
                self.sync_config_to_transport();
            }
            CoopWidgetRole::MainCycleSkipMode | CoopWidgetRole::PauseCycleSkipMode => {
                Self::play_sfx(g, SFX_CLICK);
                self.config.cutscene_skip_mode = match self.config.cutscene_skip_mode {
                    CutsceneSkipMode::Unanimous => CutsceneSkipMode::Majority,
                    CutsceneSkipMode::Majority => CutsceneSkipMode::HostOnly,
                    CutsceneSkipMode::HostOnly => CutsceneSkipMode::Anyone,
                    CutsceneSkipMode::Anyone => CutsceneSkipMode::Unanimous,
                };
                self.sync_config_to_transport();
            }
            CoopWidgetRole::MainCycleTransport => {
                Self::play_sfx(g, SFX_CLICK);
                self.host_transport = self.host_transport.toggle();
                self.status_banner = format!("host transport set to {}", self.host_transport.label());
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainLanPortInput => {
                Self::play_sfx(g, SFX_CLICK);
                match self.sync_live_lan_port_input(g) {
                    Ok(port) => {
                        self.status_banner = format!("LAN port set to {port} (saved to config.toml)");
                        self.toasts.push(format!("LAN port set to {port}"), ToastKind::Success);
                    }
                    Err(msg) => {
                        self.status_banner = msg.clone();
                        self.toasts.push(msg, ToastKind::Warning);
                    }
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainCreateLobby => {
                Self::play_sfx(g, SFX_CLICK);
                let lan_port_res = self.sync_live_lan_port_input(g);
                let slot_id = match self.ensure_slot_selected_or_create() {
                    Ok(id) => id,
                    Err(e) => {
                        self.status_banner = format!("save slot error: {e}");
                        return;
                    }
                };
                let scfg = self.current_session_config();
                let use_steam = self.host_transport == HostTransportChoice::SteamP2p
                    && self.transport.is_steam_bound();
                if use_steam {
                    match self
                        .transport
                        .host_steam_lobby(&scfg, &slot_id, &self.current_zone)
                    {
                        Ok(code) => {
                            self.status_banner = format!("creating Steam lobby (code {code})...");
                            self.main_menu.active_view = MainMenuView::Lobby;
                        }
                        Err(e) => {
                            self.status_banner = format!("Steam host failed: {e}");
                            self.toasts.push(format!("Host failed: {e}"), ToastKind::Warning);
                        }
                    }
                } else {
                    let lan_port = match lan_port_res {
                        Ok(p) => p,
                        Err(msg) => {
                            self.status_banner = msg.clone();
                            self.toasts.push(msg, ToastKind::Warning);
                            self.mark_modals_dirty();
                            return;
                        }
                    };
                    let bind = SocketAddr::V4(SocketAddrV4::new(
                        Ipv4Addr::UNSPECIFIED,
                        lan_port,
                    ));
                    let host_name = self.resolved_local_display_name();
                    let cfg = LanHostConfig {
                        bind_addr: bind,
                        beacon_port: self.config.lan_beacon_port,
                        host_name: host_name.clone(),
                        host_steam_id: self.transport.steam().steam_id64(),
                        zone_name: self.current_zone.clone(),
                        max_players: self.config.max_players,
                        enable_beacon: true,
                        ..LanHostConfig::default()
                    };
                    match self.transport.host_lan(cfg) {
                        Ok(addr) => {
                            let display_addr = format_routable_lan_endpoint(addr);
                            self.local_lan_name = Some(host_name);
                            self.active_lan_endpoint = Some(display_addr.clone());
                            self.status_banner = format!("LAN town live at {display_addr}");
                            self.toasts.push(
                                format!("LAN town hosted on {display_addr}"),
                                ToastKind::Success,
                            );
                            self.main_menu.active_view = MainMenuView::Lobby;
                        }
                        Err(e) => {
                            self.status_banner = format!("LAN host failed: {e}");
                            self.toasts.push(format!("LAN host error: {e}"), ToastKind::Warning);
                        }
                    }
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainCopyCode | CoopWidgetRole::PauseCopyCode => {
                Self::play_sfx(g, SFX_CLICK);
                let text = self
                    .transport
                    .steam()
                    .active_join_code()
                    .map(str::to_string)
                    .or_else(|| self.active_lan_endpoint.clone());
                if let Some(code) = text {
                    let _ = ue_ui::copy_text_to_clipboard(&code);
                    self.status_banner = format!("copied to clipboard: {code}");
                    self.toasts.push("code copied!".to_string(), ToastKind::Success);
                } else {
                    self.toasts.push("no active room code yet".to_string(), ToastKind::Info);
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainInviteSteamFriend | CoopWidgetRole::PauseInviteFriends => {
                Self::play_sfx(g, SFX_CLICK);
                if self.transport.steam().open_invite_overlay() {
                    self.status_banner = "opened Steam friend invite overlay".to_string();
                } else {
                    self.status_banner = "Steam invite overlay unavailable (offline or no Steam lobby)".to_string();
                    self.toasts
                        .push("Steam overlay unavailable in offline/LAN mode".to_string(), ToastKind::Info);
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainStartGame => {
                Self::play_sfx(g, SFX_CLICK);
                if self.transport.is_in_session() && !self.transport.is_host() {
                    self.status_banner = "waiting for host to start the co-op game".to_string();
                    self.toasts
                        .push("Only the host can start the co-op game".to_string(), ToastKind::Info);
                    self.mark_modals_dirty();
                    return;
                }
                if let Ok(slot_id) = self.ensure_slot_selected_or_create() {
                    match sync::enter_coop_campaign(&slot_id) {
                        Ok(target) => {
                            let disp = self.slot_display_name(&slot_id);
                            self.bootstrap_retry_cooldown_secs = 0.0;
                            self.maybe_stream_bootstrap_bundles(None);
                            if !self.is_isolated_test_mode() {
                                if let Some(gg) = g {
                                    let _ = sync::ue_hooks::reload_game_instance_saves(gg);
                                }
                                sync::seed_progression_from_active_save();
                                let mut out_msgs = Vec::new();
                                let mut out_toasts = Vec::new();
                                let _ = sync::execute_gameplay_rpc(
                                    g,
                                    sync::GameplayRpcOp::EnterWorld { location: None },
                                    &mut out_msgs,
                                    &mut out_toasts,
                                );
                                self.dispatch_sync_outbound(out_msgs, out_toasts);
                                if self.transport.is_host() && self.transport.is_in_session() {
                                    let slot_loc = sync::list_slots()
                                        .ok()
                                        .and_then(|v| {
                                            v.into_iter().find(|s| s.campaign_id == slot_id)
                                        })
                                        .map(|s| s.current_location)
                                        .unwrap_or_default();
                                    let target_loc = if !slot_loc.trim().is_empty()
                                        && slot_loc != "MainMenu"
                                    {
                                        slot_loc
                                    } else if target.campaign_dir.join("MasterSaveData.sav").is_file() {
                                        "TutHome".to_string()
                                    } else {
                                        String::new()
                                    };
                                    let _ = self.transport.broadcast_message(
                                        &NetMessage::FollowHostWarp {
                                            target_location_id: target_loc,
                                        },
                                    );
                                }
                            }
                            self.status_banner =
                                format!("co-op save '{disp}' isolated at {}", target.rel_prefix);
                            self.toasts.push("Co-op town ready!".to_string(), ToastKind::Success);
                            self.pending_cmds.push_back(PendingCoopCmd::CloseMain);
                        }
                        Err(e) => {
                            self.status_banner = format!("failed to enter co-op save: {e}");
                            self.toasts.push(format!("Save error: {e}"), ToastKind::Warning);
                        }
                    }
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainLeaveLobby => {
                Self::play_sfx(g, SFX_TRASH);
                self.leave_session_internal(g);
                self.status_banner = "left multiplayer lobby".to_string();
                self.toasts.push("Left multiplayer lobby".to_string(), ToastKind::Info);
                self.main_menu.active_view = MainMenuView::Home;
            }
            CoopWidgetRole::MainRefreshLobbies => {
                Self::play_sfx(g, SFX_TAB);
                self.main_menu.active_view = MainMenuView::JoinBrowse;
                let _ = self.transport.request_public_lobbies();
                if !self.lan_discovery_started {
                    if self.transport.start_lan_discovery(self.config.lan_beacon_port).is_ok() {
                        self.lan_discovery_started = true;
                    }
                }
                self.status_banner = "refreshing public Steam lobbies & LAN games...".to_string();
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainJoinSubmit => {
                Self::play_sfx(g, SFX_CLICK);
                if let Some(g) = g {
                    if let Some(live) = unsafe { self.main_menu.read_live_join_input(g) } {
                        self.join_input = live.trim().to_string();
                    }
                }
                let target = self.join_input.trim().to_string();
                if let Some(addr) = parse_direct_lan_target(&target, self.config.lan_port) {
                    let local_name = self.resolved_local_display_name();
                    let cfg = LanClientConfig::new(
                        addr,
                        local_name.clone(),
                        self.transport.steam().steam_id64(),
                    );
                    let was_iso = sync::is_coop_save_active();
                    if !was_iso {
                        let _ = self.enter_pending_guest_isolation(0);
                    }
                    match self.transport.join_lan(cfg) {
                        Ok(()) => {
                            if self.is_in_world_solo() {
                                self.guest_bootstrap_pending = true;
                                self.held_pre_bootstrap_packets.clear();
                            }
                            self.local_lan_name = Some(local_name);
                            self.active_lan_endpoint = Some(addr.to_string());
                            self.status_banner = format!("connecting to LAN host {addr}...");
                            self.main_menu.active_view = MainMenuView::Lobby;
                        }
                        Err(e) => {
                            if !was_iso && !self.is_isolated_test_mode() {
                                let _ = sync::leave_coop_campaign(g);
                            }
                            self.status_banner = format!("LAN join failed: {e}");
                            self.toasts.push(format!("Join failed: {e}"), ToastKind::Warning);
                        }
                    }
                } else if let Some(norm) = normalize_join_code(&target) {
                    let was_iso = sync::is_coop_save_active();
                    if !was_iso {
                        let _ = self.enter_pending_guest_isolation(0);
                    }
                    match self.transport.join_steam_by_code(&norm) {
                        Ok(()) => {
                            self.guest_bootstrap_pending = true;
                            self.held_pre_bootstrap_packets.clear();
                            self.status_banner = format!("searching Steam for room {norm}...");
                        }
                        Err(e) => {
                            if !was_iso && !self.is_isolated_test_mode() {
                                let _ = sync::leave_coop_campaign(g);
                            }
                            self.status_banner = format!("room code lookup failed: {e}");
                            self.toasts.push(format!("Lookup failed: {e}"), ToastKind::Warning);
                        }
                    }
                } else {
                    self.status_banner = "enter a 6-char room code (e.g. X7K9M2) or ip:port".to_string();
                    self.toasts.push("Invalid code or ip:port".to_string(), ToastKind::Warning);
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainJoinLobbyId(lid) => {
                Self::play_sfx(g, SFX_CLICK);
                let was_iso = sync::is_coop_save_active();
                if !was_iso {
                    let _ = self.enter_pending_guest_isolation(0);
                }
                match self.transport.join_steam_lobby(lid) {
                    Ok(()) => {
                        self.guest_bootstrap_pending = true;
                        self.held_pre_bootstrap_packets.clear();
                        self.status_banner = format!("joining Steam lobby {lid}...");
                    }
                    Err(e) => {
                        if !was_iso && !self.is_isolated_test_mode() {
                            let _ = sync::leave_coop_campaign(g);
                        }
                        self.status_banner = format!("join failed: {e}");
                    }
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainJoinLanAddr(addr_s) => {
                Self::play_sfx(g, SFX_CLICK);
                if let Ok(addr) = addr_s.parse::<SocketAddr>() {
                    let local_name = self.resolved_local_display_name();
                    let cfg = LanClientConfig::new(
                        addr,
                        local_name.clone(),
                        self.transport.steam().steam_id64(),
                    );
                    let was_iso = sync::is_coop_save_active();
                    if !was_iso {
                        let _ = self.enter_pending_guest_isolation(0);
                    }
                    match self.transport.join_lan(cfg) {
                        Ok(()) => {
                            if self.is_in_world_solo() {
                                self.guest_bootstrap_pending = true;
                                self.held_pre_bootstrap_packets.clear();
                            }
                            self.local_lan_name = Some(local_name);
                            self.active_lan_endpoint = Some(addr_s);
                            self.status_banner = format!("connecting to LAN host {addr}...");
                            self.main_menu.active_view = MainMenuView::Lobby;
                        }
                        Err(e) => {
                            if !was_iso && !self.is_isolated_test_mode() {
                                let _ = sync::leave_coop_campaign(g);
                            }
                            self.status_banner = format!("LAN join failed: {e}");
                        }
                    }
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::MainKickLobbyPeer(pid) | CoopWidgetRole::PauseKickPeer(pid) => {
                let name = self
                    .effective_roster()
                    .into_iter()
                    .find(|p| p.peer_id == pid)
                    .map(|p| p.display_name)
                    .unwrap_or_else(|| format!("Peer #{pid}"));
                self.prompt_confirm(
                    g,
                    ConfirmPromptAction::KickPeer {
                        peer_id: pid,
                        name: name.clone(),
                        ban: false,
                    },
                    &format!("kick {name}?"),
                    "they can rejoin later if invited.",
                );
            }
            CoopWidgetRole::PauseBanPeer(pid) => {
                let name = self
                    .effective_roster()
                    .into_iter()
                    .find(|p| p.peer_id == pid)
                    .map(|p| p.display_name)
                    .unwrap_or_else(|| format!("Peer #{pid}"));
                self.prompt_confirm(
                    g,
                    ConfirmPromptAction::KickPeer {
                        peer_id: pid,
                        name: name.clone(),
                        ban: true,
                    },
                    &format!("ban {name} from this session?"),
                    "they will be blocked from rejoining until the lobby resets.",
                );
            }
            CoopWidgetRole::PauseWarpToPeer(pid) => {
                Self::play_sfx(g, SFX_CLICK);
                let name = self.resolve_peer_display_name(pid, 0);
                if !self.is_isolated_test_mode() {
                    let mut out_msgs = Vec::new();
                    let mut out_toasts = Vec::new();
                    match sync::execute_gameplay_rpc(
                        g,
                        sync::GameplayRpcOp::WarpToPeer {
                            target_peer_id: pid,
                        },
                        &mut out_msgs,
                        &mut out_toasts,
                    ) {
                        Ok(_) => {
                            self.dispatch_sync_outbound(out_msgs, out_toasts);
                            self.status_banner = format!("warping to {name}...");
                            self.toasts
                                .push(format!("Warping to {name}..."), ToastKind::Info);
                            self.pending_cmds.push_back(PendingCoopCmd::ClosePause);
                        }
                        Err(e) => {
                            self.status_banner = format!("warp unavailable: {e}");
                            self.toasts
                                .push(format!("Warp unavailable: {e}"), ToastKind::Warning);
                        }
                    }
                } else {
                    self.status_banner = format!("warp requested to {name}");
                    self.toasts
                        .push(format!("Warping to {name}..."), ToastKind::Info);
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::PauseTab(tab) => {
                Self::play_sfx(g, SFX_TAB);
                self.pause_modal.active_tab = crate::ui::pause_config::effective_pause_tab(
                    tab,
                    self.local_is_sandbox_authorized(),
                );
                self.pause_modal.needs_rebuild = true;
            }
            CoopWidgetRole::PauseClose => {
                self.pending_cmds.push_back(PendingCoopCmd::ClosePause);
            }
            CoopWidgetRole::PauseSaveWorld => {
                Self::play_sfx(g, SFX_CLICK);
                if !self.transport.is_host() && self.preview_roster.is_none() {
                    self.status_banner = "only the host can save the co-op world".to_string();
                    self.toasts
                        .push("Only the host can save the co-op world".to_string(), ToastKind::Info);
                    self.mark_modals_dirty();
                    return;
                }
                match sync::flush_active_slot(g) {
                    Ok(_) => {
                        self.status_banner = "co-op world saved cleanly!".to_string();
                        self.toasts.push("Co-op world saved!".to_string(), ToastKind::Success);
                    }
                    Err(e) => {
                        self.status_banner = format!("save failed: {e}");
                        self.toasts.push(format!("Save error: {e}"), ToastKind::Warning);
                    }
                }
                self.mark_modals_dirty();
            }
            CoopWidgetRole::PauseLeaveSession => {
                self.prompt_confirm(
                    g,
                    ConfirmPromptAction::LeaveSession,
                    "leave co-op session?",
                    "returns you to solo mode; your solo saves stay untouched.",
                );
            }
            CoopWidgetRole::PauseLeaveOrMigrate => {
                if !self.transport.is_host() && self.preview_roster.is_none() {
                    self.prompt_confirm(
                        g,
                        ConfirmPromptAction::LeaveSession,
                        "leave co-op session?",
                        "returns you to solo mode; your solo saves stay untouched.",
                    );
                } else {
                    self.prompt_confirm(
                        g,
                        ConfirmPromptAction::LeaveAndMigrateHost,
                        "leave co-op session?",
                        "your co-op world will flush safely; host transfers automatically if others remain.",
                    );
                }
            }
            CoopWidgetRole::PauseDisband => {
                if !self.transport.is_host() && self.preview_roster.is_none() {
                    self.status_banner = "only the host can disband the session".to_string();
                    self.toasts
                        .push("Only the host can disband the session".to_string(), ToastKind::Info);
                    self.mark_modals_dirty();
                    return;
                }
                self.prompt_confirm(
                    g,
                    ConfirmPromptAction::DisbandSession,
                    "disband co-op session for everyone?",
                    "saves the co-op world and disconnects all players cleanly.",
                );
            }
            CoopWidgetRole::PauseMaxPlayersDec => {
                Self::play_sfx(g, SFX_CLICK);
                let floor = (self.effective_roster().len() as u8).clamp(2, 8);
                self.config.max_players = self.config.max_players.saturating_sub(1).max(floor);
                self.sync_config_to_transport();
            }
            CoopWidgetRole::PauseMaxPlayersInc => {
                Self::play_sfx(g, SFX_CLICK);
                self.config.max_players = (self.config.max_players + 1).min(8);
                self.sync_config_to_transport();
            }
            CoopWidgetRole::PauseCycleTravelMode => {
                Self::play_sfx(g, SFX_CLICK);
                self.config.travel_mode = match self.config.travel_mode {
                    TravelMode::FreeRoam => TravelMode::FollowHost,
                    TravelMode::FollowHost => TravelMode::FreeRoam,
                };
                self.sync_config_to_transport();
            }
            CoopWidgetRole::PauseToggleWarp => {
                Self::play_sfx(g, SFX_CLICK);
                self.warp_enabled = !self.warp_enabled;
                self.mark_modals_dirty();
            }
            CoopWidgetRole::PauseToggleHeadBounce => {
                Self::play_sfx(g, SFX_CLICK);
                self.config.head_bounce = !self.config.head_bounce;
                self.sync_config_to_transport();
            }
            CoopWidgetRole::PauseToggleNametags => {
                Self::play_sfx(g, SFX_CLICK);
                self.config.nametags = !self.config.nametags;
                self.persist_config();
                self.mark_modals_dirty();
            }
            CoopWidgetRole::PauseCycleFlightMode => {
                Self::play_sfx(g, SFX_CLICK);
                let next = self.config.flight_mode.next();
                self.config.flight_mode = next;
                self.persist_config();
                sync::set_local_flight_mode(next);
                let msg = format_flight_mode_toast(next);
                self.status_banner = msg.clone();
                self.toasts.push(
                    msg,
                    if next.is_enabled() {
                        ToastKind::Success
                    } else {
                        ToastKind::Info
                    },
                );
                self.mark_modals_dirty();
            }
            CoopWidgetRole::PauseToggleDropIn => {
                Self::play_sfx(g, SFX_CLICK);
                self.config.allow_drop_in = !self.config.allow_drop_in;
                self.sync_config_to_transport();
            }
            CoopWidgetRole::PauseToggleMod(pid) => {
                Self::play_sfx(g, SFX_CLICK);
                let next = !self.admin_peers.contains(&pid);
                let _ = self.set_peer_mod_internal(pid, next, g);
            }
            CoopWidgetRole::SandboxGrantCoins(amount) => {
                Self::play_sfx(g, SFX_CLICK);
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::GrantCoins { amount },
                    false,
                );
            }
            CoopWidgetRole::SandboxUnlockAllDecorations => {
                Self::play_sfx(g, SFX_CLICK);
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::UnlockAllDecorations,
                    false,
                );
            }
            CoopWidgetRole::SandboxUnlockAllOutfits => {
                Self::play_sfx(g, SFX_CLICK);
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::UnlockAllOutfits,
                    false,
                );
            }
            CoopWidgetRole::SandboxUnlockAllLocations => {
                Self::play_sfx(g, SFX_CLICK);
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::UnlockAllLocations,
                    false,
                );
            }
            CoopWidgetRole::SandboxFillZoneCheer => {
                Self::play_sfx(g, SFX_CLICK);
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::FillCurrentZoneCheer,
                    false,
                );
            }
            CoopWidgetRole::SandboxSummonAll => {
                Self::play_sfx(g, SFX_CLICK);
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::SummonAllToSender,
                    false,
                );
            }
            CoopWidgetRole::SandboxToggleFreeShopping => {
                Self::play_sfx(g, SFX_CLICK);
                let next = !self.free_shopping;
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::SetFreeShopping { enabled: next },
                    false,
                );
            }
            CoopWidgetRole::SandboxToggleUnlimitedLights => {
                Self::play_sfx(g, SFX_CLICK);
                let next = !self.unlimited_lights;
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::SetUnlimitedLights { enabled: next },
                    false,
                );
            }
            CoopWidgetRole::SandboxCycleMoveSpeed => {
                Self::play_sfx(g, SFX_CLICK);
                let next = crate::ui::pause_config::next_move_speed_pct(self.move_speed_pct);
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::SetMoveSpeedMultiplier { scale_pct: next },
                    false,
                );
            }
            CoopWidgetRole::SandboxSetTimeOfDay(preset) => {
                Self::play_sfx(g, SFX_CLICK);
                let _ = self.execute_or_request_sandbox_action(
                    g,
                    CheatAction::SetTimeOfDay(preset),
                    false,
                );
            }
            CoopWidgetRole::MainJoinCodeInput
            | CoopWidgetRole::ModOptionRow(_)
            | CoopWidgetRole::ConfirmPrompt
            | CoopWidgetRole::ConfirmPromptYes
            | CoopWidgetRole::ConfirmPromptNo => {}
        }
    }

    fn handle_confirm_answer(&mut self, confirmed: bool, g: Option<&EngineGlobals>) {
        self.dismiss_confirm_prompt(g);
        let Some(action) = self.pending_confirm.take() else { return };
        if !confirmed {
            Self::play_sfx(g, SFX_CLICK);
            self.status_banner = "action cancelled".to_string();
            self.mark_modals_dirty();
            return;
        }
        match action {
            ConfirmPromptAction::DeleteCoopSlot(cid) => {
                let active_cid = self.active_host_campaign_id();
                let save_iso = !self.is_isolated_test_mode() && sync::is_coop_save_active();
                if is_slot_currently_active(
                    &cid,
                    active_cid.as_deref(),
                    save_iso,
                    self.transport.is_in_session(),
                ) {
                    self.status_banner =
                        "cannot delete the currently active co-op save slot".to_string();
                    self.toasts.push(
                        "Cannot delete the active co-op slot".to_string(),
                        ToastKind::Warning,
                    );
                    self.mark_modals_dirty();
                    return;
                }
                let disp = self.slot_display_name(&cid);
                let delete_res = {
                    #[cfg(test)]
                    {
                        if let Some(ref dir) = self.test_save_dir {
                            sync::delete_slot_in(dir, &cid, !self.test_isolated_sync)
                        } else {
                            sync::delete_slot(&cid)
                        }
                    }
                    #[cfg(not(test))]
                    {
                        sync::delete_slot(&cid)
                    }
                };
                match delete_res {
                    Ok(_) => {
                        let remaining = {
                            #[cfg(test)]
                            {
                                if let Some(ref dir) = self.test_save_dir {
                                    sync::list_slots_in(dir).unwrap_or_default()
                                } else {
                                    sync::list_slots().unwrap_or_default()
                                }
                            }
                            #[cfg(not(test))]
                            {
                                sync::list_slots().unwrap_or_default()
                            }
                        };
                        if self.selected_slot_id.as_deref() == Some(cid.as_str()) {
                            self.selected_slot_id = None;
                        }
                        if self.config.active_coop_slot.as_deref() == Some(cid.as_str()) {
                            self.config.active_coop_slot = None;
                        }
                        let next_sel = resolve_selected_slot_id(
                            self.selected_slot_id.as_deref(),
                            self.config.active_coop_slot.as_deref(),
                            &remaining,
                        );
                        self.selected_slot_id = next_sel.clone();
                        self.config.active_coop_slot = next_sel;
                        self.persist_config();
                        Self::play_sfx(g, SFX_TRASH);
                        self.status_banner = format!("deleted co-op slot '{disp}'");
                        self.toasts.push(format!("Deleted slot '{disp}'"), ToastKind::Info);
                        logger::info(
                            "COOP_UI",
                            &format!(
                                "coop_slot_deleted campaign_id={cid} remaining={}",
                                remaining.len()
                            ),
                        );
                    }
                    Err(e) => {
                        self.status_banner = format!("delete failed: {e}");
                        self.toasts.push(format!("Delete failed: {e}"), ToastKind::Warning);
                    }
                }
            }
            ConfirmPromptAction::LeaveSession => {
                self.leave_session_internal(g);
                self.status_banner = "left co-op session cleanly".to_string();
                self.toasts.push("Left co-op session cleanly".to_string(), ToastKind::Info);
                self.pending_cmds.push_back(PendingCoopCmd::ClosePause);
            }
            ConfirmPromptAction::LeaveAndMigrateHost | ConfirmPromptAction::DisbandSession => {
                self.leave_session_internal(g);
                self.status_banner = "left co-op session cleanly (world flushed)".to_string();
                self.toasts.push("Left co-op session cleanly".to_string(), ToastKind::Info);
                self.pending_cmds.push_back(PendingCoopCmd::ClosePause);
            }
            ConfirmPromptAction::KickPeer { peer_id, name, ban } => {
                let reason = if ban { "Banned by Host" } else { "Kicked by Host" };
                self.transport.kick(peer_id, reason, ban);
                if self.admin_peers.remove(&peer_id) && !self.is_isolated_test_mode() {
                    let admins_vec: Vec<PeerId> = self.admin_peers.iter().copied().collect();
                    sync::sync_admin_peers(&admins_vec);
                    if self.transport.is_host() && self.transport.is_in_session() {
                        let _ = self.transport.broadcast_message(&NetMessage::AdminPermissionsSync {
                            admin_peers: admins_vec,
                        });
                    }
                }
                if let Some(ref mut roster) = self.preview_roster {
                    roster.retain(|p| p.peer_id != peer_id);
                }
                self.nametags.remove_peer(peer_id);
                let verb = if ban { "Banned" } else { "Kicked" };
                self.status_banner = format!("{verb} {name}");
                self.toasts.push(format!("{verb} {name}"), ToastKind::Warning);
            }
            ConfirmPromptAction::JoinWarmInvite {
                lobby_id,
                friend_steam_id,
                friend_name,
            } => {
                if self.transport.is_in_session() || sync::is_coop_save_active() {
                    self.leave_session_internal(g);
                }
                if let Err(e) = self.enter_pending_guest_isolation(friend_steam_id) {
                    self.status_banner = format!("co-op save isolation failed: {e}");
                    self.toasts
                        .push(format!("Could not isolate save: {e}"), ToastKind::Warning);
                    self.mark_modals_dirty();
                    return;
                }
                self.guest_bootstrap_pending = true;
                self.held_pre_bootstrap_packets.clear();
                self.active_host_steam_id = friend_steam_id;
                let _ = self.transport.join_steam_lobby(lobby_id);
                self.status_banner = format!("joining {friend_name}'s town...");
                self.toasts.push(format!("Joining {friend_name}'s town!"), ToastKind::Success);
            }
        }
        self.mark_modals_dirty();
    }
}

// ---------------------------------------------------------------------------
// Public Runtime Lifecycle (called from `boot.rs`)
// ---------------------------------------------------------------------------

pub fn init(globals: &'static EngineGlobals, coop_mod_dir: &Path) -> Result<(), String> {
    let _ = COOP_GLOBALS.set(globals);
    let cfg_path = coop_config_path(coop_mod_dir);
    let cfg = load_or_create_coop_config(&cfg_path);

    if let Ok(mut st) = state_lock().lock() {
        st.config_path = Some(cfg_path.clone());
        st.config = cfg.clone();
        sync::set_local_flight_mode(cfg.flight_mode);
        st.lan_port_input = cfg.lan_port.to_string();
        st.selected_slot_id = cfg.active_coop_slot.clone();
        let _ = st.cutscene_vote.set_mode(cfg.cutscene_skip_mode);
        if st.transport.is_force_lan() {
            st.host_transport = HostTransportChoice::LanDirectIp;
        }
        unsafe { ue_ui::refresh_fname_cache(globals) };
    }
    logger::info(
        "COOP_UI",
        &format!(
            "init ok=true config=\"{}\" max_players={} skip_mode={:?}",
            cfg_path.display(),
            cfg.max_players,
            cfg.cutscene_skip_mode
        ),
    );
    Ok(())
}

pub fn shutdown() {
    let g = COOP_GLOBALS.get().copied();
    if let Ok(mut st) = state_lock().lock() {
        st.dismiss_confirm_prompt(g);
        st.pending_confirm = None;
        if let Some(g) = g {
            unsafe {
                let mut reg = std::mem::take(&mut st.registry);
                st.main_menu.unmount(g, &mut reg);
                st.pause_modal.unmount(g, &mut reg);
                st.registry = reg;
            }
        }
        st.toasts.shutdown(g);
        st.nametags.shutdown(g);
        st.cutscene_vote.shutdown(g);
        st.transport.shutdown();
    }
    ue_ui::clear_object_cache();
    COOP_MOD_ROW_ACTIVE.store(false, Ordering::Release);
    MAIN_MODAL_OPEN_FLAG.store(false, Ordering::Release);
    PAUSE_MODAL_OPEN_FLAG.store(false, Ordering::Release);
}

pub fn on_engine_tick(_engine: *mut c_void, delta_seconds: f32, _b_idle_mode: bool) {
    let Some(g) = COOP_GLOBALS.get().copied() else {
        return;
    };
    let dt = sync::sanitize_dt(delta_seconds, 0.25);
    COOP_LIVE_TICKS.fetch_add(1, Ordering::Relaxed);
    COOP_MOD_ROW_ACTIVE.store(false, Ordering::Release);

    // 0. Drain any queued live-button clicks before locking `state_lock()` so the hooked
    //    `UObject::ProcessEvent` path (`HandleButtonClicked` -> `BP_OnClicked`) runs cleanly.
    let mut click_replies: Vec<std::sync::mpsc::SyncSender<Result<String, String>>> = Vec::new();
    let queued_clicks: Vec<SimulatedClickReq> = pending_coop_clicks()
        .try_lock()
        .map(|mut q| q.drain(..).collect())
        .unwrap_or_default();
    for (role_query, arg, tx) in queued_clicks {
        let resolved: Option<(*mut UObject, String)> = if role_query == "native_button" {
            arg.as_deref().and_then(|spec| {
                let (cls_name, prop_name) = spec.split_once(':')?;
                unsafe {
                    if let Some(idx_str) = prop_name.strip_prefix('#') {
                        let idx: usize = idx_str.parse().ok()?;
                        let objs = ue_ui::find_live_objects_by_class(g, cls_name);
                        let active_objs: Vec<*mut UObject> = objs
                            .iter()
                            .copied()
                            .filter(|&w| ue_ui::is_widget_active_in_viewport(g, w))
                            .collect();
                        let pool = if active_objs.is_empty() { &objs } else { &active_objs };
                        let btn = *pool.get(idx)?;
                        return Some((btn, format!("Native({spec})")));
                    }
                    let objs = ue_ui::find_live_objects_by_class(g, cls_name);
                    let active = objs
                        .iter()
                        .copied()
                        .rev()
                        .find(|&w| ue_ui::is_widget_active_in_viewport(g, w))
                        .or_else(|| objs.last().copied())?;
                    let btn = ue_ui::read_obj_prop(g, active, prop_name)?;
                    Some((btn, format!("Native({spec})")))
                }
            })
        } else {
            state_lock().try_lock().ok().and_then(|st| {
                let (weak, role) = st
                    .registry
                    .entries
                    .iter()
                    .rev()
                    .find(|(_, r)| role_matches_click_query(r, &role_query, arg.as_deref()))?;
                let ptr = unsafe { ue_ui::resolve_weak(g, *weak) }?;
                Some((ptr, format!("{role:?}")))
            })
        };
        match resolved {
            Some((btn_ptr, role_dbg)) => match unsafe { invoke_hooked_button_click(g, btn_ptr) } {
                Ok(fn_nm) => {
                    logger::info(
                        "COOP_UI",
                        &format!("rpc_click_widget role={role_dbg} fn={fn_nm}"),
                    );
                    click_replies.push(tx);
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            },
            None => {
                let _ = tx.send(Err(format!(
                    "no live mounted button matched role='{role_query}'"
                )));
            }
        }
    }

    let Ok(mut st) = state_lock().try_lock() else {
        for tx in click_replies {
            let _ = tx.send(Err("coop UI state lock busy".to_string()));
        }
        return;
    };

    unsafe { ue_ui::refresh_fname_cache(g) };

    // 1. Lazy Steam bind + cold-launch +connect_lobby capture (zero-hook dynamic GetModuleHandleA).
    if !st.steam_bind_attempted {
        st.steam_bind_attempted = true;
        let bound = st.transport.try_bind_steam();
        if bound {
            st.pending_cold_connect_lobby = st.transport.check_launch_connect_lobby();
            logger::info(
                "COOP_UI",
                &format!(
                    "steam_bound=true persona=\"{}\" cold_lobby={:?}",
                    st.transport.steam().persona_name(),
                    st.pending_cold_connect_lobby
                ),
            );
        } else {
            st.host_transport = HostTransportChoice::LanDirectIp;
            logger::info("COOP_UI", "steam_bound=false fallback=lan_udp");
        }
    }

    // 2. Poll transport, LAN discovery, and live Host->Guest bootstrap bundle streaming every tick.
    st.bootstrap_retry_cooldown_secs = (st.bootstrap_retry_cooldown_secs - dt).max(0.0);
    st.handle_transport_events(Some(g));

    // 2b. Sync injected main-menu button fade & visibility every tick, outside the 0.35s scan
    //     throttle and loading-screen mutation gate so StartOutro fades stay frame-locked.
    if st.main_menu.has_injected_buttons() {
        unsafe { st.main_menu.sync_injected_buttons(g) };
    }

    // 3. Periodic menu detection & native button injection (every 0.35s, gated off during load screens).
    let mut injected_pause_mp = false;
    st.scan_cooldown_secs -= dt;
    if st.scan_cooldown_secs <= 0.0 {
        st.scan_cooldown_secs = 0.35;
        if should_allow_ui_mutation(sync::is_local_loading_screen()) {
            let model = st.build_render_model();
            let prev_pause = st.was_pause_menu_detected;
            unsafe {
                let mut reg = std::mem::take(&mut st.registry);
                st.main_menu.try_inject_main_menu(g, &mut reg);
                if st.pause_modal.try_inject_pause_menu(g, &mut reg, &model) {
                    injected_pause_mp = true;
                }
                st.registry = reg;
                if st.main_menu.main_menu_detected
                    && should_suppress_main_menu_sleep(
                        st.main_menu.modal_open || st.pause_modal.modal_open,
                        crate::input::remap_ui::is_modal_open_fast(),
                        crate::bg_playtest::config().enabled,
                    )
                {
                    crate::ui::main_menu::keep_main_menu_awake(g, false);
                }
            }
            let now_pause = st.pause_modal.pause_menu_detected;
            let pause_modal_open = st.pause_modal.modal_open;
            st.was_pause_menu_detected = now_pause;
            st.cutscene_vote.set_paused(now_pause || pause_modal_open);
            if prev_pause && !now_pause {
                if pause_modal_open && !st.main_menu.main_menu_detected {
                    st.pending_cmds.push_back(PendingCoopCmd::ClosePause);
                }
                let _ = crate::input::accessibility::flush_pressed_keys_on_modal_close(Some(g));
            }
            // Auto-join queued cold-launch +connect_lobby invite once W_MainMenu_C mounts.
            if st.main_menu.main_menu_detected {
                if let Some(lid) = st.pending_cold_connect_lobby.take() {
                    if st.enter_pending_guest_isolation(0).is_ok() {
                        st.guest_bootstrap_pending = true;
                        st.held_pre_bootstrap_packets.clear();
                        let _ = st.transport.join_steam_lobby(lid);
                        st.toasts
                            .push(format!("Joining invited lobby {lid}..."), ToastKind::Info);
                    }
                }
            }
        }
    }

    // 4. Drain game-thread UI commands.
    while let Some(cmd) = st.pending_cmds.pop_front() {
        match cmd {
            PendingCoopCmd::OpenMain(view_opt) => {
                if let Some(v) = view_opt {
                    st.main_menu.active_view = v;
                }
                if !st.lan_discovery_started {
                    let bport = st.config.lan_beacon_port;
                    if st.transport.start_lan_discovery(bport).is_ok() {
                        st.lan_discovery_started = true;
                    }
                }
                if should_allow_ui_mutation(sync::is_local_loading_screen()) {
                    let model = st.build_render_model();
                    unsafe {
                        let mut reg = std::mem::take(&mut st.registry);
                        let mut tex = std::mem::take(&mut st.rooted_textures);
                        st.main_menu.mount_or_refresh(g, &mut reg, &mut tex, &model);
                        st.registry = reg;
                        st.rooted_textures = tex;
                    }
                } else {
                    st.main_menu.modal_open = true;
                    st.main_menu.needs_rebuild = true;
                }
                MAIN_MODAL_OPEN_FLAG.store(st.main_menu.modal_open, Ordering::Release);
                st.modal_esc_was_down = true;
            }
            PendingCoopCmd::CloseMain => {
                st.dismiss_confirm_prompt(Some(g));
                st.pending_confirm = None;
                unsafe {
                    let mut reg = std::mem::take(&mut st.registry);
                    st.main_menu.unmount(g, &mut reg);
                    st.registry = reg;
                    MAIN_MODAL_OPEN_FLAG.store(false, Ordering::Release);
                }
                let _ = crate::input::accessibility::flush_pressed_keys_on_modal_close(Some(g));
            }
            PendingCoopCmd::OpenPause(tab_opt) => {
                // Reset latched toggle Sprint / Aim / Tips / ThrowAdjust when opening the Pause Co-op modal.
                let _ = crate::input::accessibility::reset_on_context_change(Some(g));
                if let Some(t) = tab_opt {
                    st.pause_modal.active_tab = crate::ui::pause_config::effective_pause_tab(
                        t,
                        st.local_is_sandbox_authorized(),
                    );
                }
                // Clear lingering join/leave/vote HUD toasts so they never overlap the Pause Co-op header.
                st.toasts
                    .clear_matching(|m, k| is_peer_session_toast(m) || k == ToastKind::Vote);
                st.cutscene_vote.set_paused(true);
                if should_allow_ui_mutation(sync::is_local_loading_screen()) {
                    let model = st.build_render_model();
                    unsafe {
                        let mut reg = std::mem::take(&mut st.registry);
                        let mut tex = std::mem::take(&mut st.rooted_textures);
                        st.pause_modal.mount_or_refresh(g, &mut reg, &mut tex, &model);
                        st.registry = reg;
                        st.rooted_textures = tex;
                    }
                } else {
                    st.pause_modal.modal_open = true;
                    st.pause_modal.needs_rebuild = true;
                }
                PAUSE_MODAL_OPEN_FLAG.store(st.pause_modal.modal_open, Ordering::Release);
                st.modal_esc_was_down = true;
            }
            PendingCoopCmd::ClosePause => {
                st.dismiss_confirm_prompt(Some(g));
                st.pending_confirm = None;
                unsafe {
                    let mut reg = std::mem::take(&mut st.registry);
                    st.pause_modal.unmount(g, &mut reg);
                    st.registry = reg;
                    PAUSE_MODAL_OPEN_FLAG.store(false, Ordering::Release);
                    if st.main_menu.main_menu_detected {
                        crate::ui::main_menu::keep_main_menu_awake(g, true);
                        st.main_menu.sync_injected_buttons(g);
                    }
                }
                let pause_detected = st.pause_modal.pause_menu_detected;
                st.cutscene_vote.set_paused(pause_detected);
                let _ = crate::input::accessibility::flush_pressed_keys_on_modal_close(Some(g));
            }
            PendingCoopCmd::RefreshModals => {
                st.mark_modals_dirty();
            }
            PendingCoopCmd::WidgetClicked(role) => {
                st.handle_widget_click(role, Some(g));
            }
            PendingCoopCmd::ConfirmPromptAnswered(ok) => {
                st.handle_confirm_answer(ok, Some(g));
            }
            PendingCoopCmd::ExecuteNativeCutsceneSkip => {
                unsafe { st.cutscene_vote.execute_native_skip(g) };
                if !st.is_isolated_test_mode() {
                    let mut out_msgs = Vec::new();
                    sync::notify_cutscene_skipped_or_ended(Some(g), None, &mut out_msgs);
                    st.dispatch_sync_outbound(out_msgs, Vec::new());
                }
            }
            PendingCoopCmd::LeaveSession => {
                st.leave_session_internal(Some(g));
                st.status_banner = "left co-op session cleanly".to_string();
            }
            PendingCoopCmd::ExecuteGameplayRpc(op, tx) => {
                st.push_gameplay_session_state(Some(g));
                let is_enter_world = matches!(op, sync::GameplayRpcOp::EnterWorld { .. });
                let is_travel_op = matches!(
                    op,
                    sync::GameplayRpcOp::EnterWorld { .. }
                        | sync::GameplayRpcOp::TravelTo { .. }
                        | sync::GameplayRpcOp::WarpToPeer { .. }
                );
                let mut out_msgs = Vec::new();
                let mut out_toasts = Vec::new();
                let res = sync::execute_gameplay_rpc(Some(g), op, &mut out_msgs, &mut out_toasts);
                st.dispatch_sync_outbound(out_msgs, out_toasts);
                if is_travel_op && res.is_ok() && sync::is_local_loading_screen() {
                    st.local_loading_active = true;
                    st.cutscene_vote.end();
                    st.toasts.clear_matching(|_, k| k == ToastKind::Vote);
                }
                if is_enter_world && res.is_ok() && st.main_menu.modal_open {
                    unsafe {
                        let mut reg = std::mem::take(&mut st.registry);
                        st.main_menu.unmount(g, &mut reg);
                        st.registry = reg;
                    }
                    MAIN_MODAL_OPEN_FLAG.store(false, Ordering::Release);
                }
                let _ = tx.send(res);
            }
            PendingCoopCmd::SetPeerMod {
                peer_id,
                enabled,
                reply,
            } => {
                let res = st.set_peer_mod_internal(peer_id, enabled, Some(g));
                let _ = reply.send(res);
            }
            PendingCoopCmd::SandboxAction {
                action,
                spoof_send,
                reply,
            } => {
                st.push_gameplay_session_state(Some(g));
                let res = st.execute_or_request_sandbox_action(Some(g), action, spoof_send);
                let _ = reply.send(res);
            }
        }
    }

    // Tick gameplay sync coordinator (lock order: ui::state_lock -> sync::gameplay_state_lock).
    st.push_gameplay_session_state(Some(g));
    let mut gp_msgs = Vec::new();
    let mut gp_toasts = Vec::new();
    let tick_out = sync::tick_gameplay(Some(g), dt, &mut gp_msgs, &mut gp_toasts);
    st.dispatch_sync_outbound(gp_msgs, gp_toasts);

    if !tick_out.local_location_id.is_empty() && st.current_zone != tick_out.local_location_id {
        st.current_zone = tick_out.local_location_id.clone();
        if st.transport.is_in_session() {
            let count = st.effective_roster().len() as u32;
            st.transport.steam().set_rich_presence(
                &st.current_zone,
                count,
                st.config.max_players as u32,
            );
        }
        st.mark_modals_dirty();
    }
    if sync::is_solo_write_guard_active()
        && !sync::is_coop_save_active()
        && st.main_menu.main_menu_detected
        && sync::clear_solo_write_guard_if_active()
    {
        let _ = sync::ue_hooks::reload_game_instance_saves(g);
    }
    st.peer_zones_cache = tick_out.peer_zones;
    for cmd in tick_out.cutscene_ui_cmds {
        match cmd {
            sync::cinematics::CutsceneUiCommand::StartVote {
                seq_name,
                skippable,
                eligible_peers,
            } => {
                let _ = st.cutscene_vote.start(seq_name, skippable, eligible_peers, true);
            }
            sync::cinematics::CutsceneUiCommand::EndVote => {
                st.cutscene_vote.end();
            }
        }
    }
    if !st.nametags_preview_active && st.transport.is_in_session() {
        let live_entries: Vec<NametagEntry> = tick_out
            .nametag_positions
            .into_iter()
            .filter(|p| p.visible)
            .map(|p| {
                let raw_name = st.resolve_peer_display_name(p.peer_id, 0);
                let name = sanitize_display_name(&raw_name, MAX_NAMETAG_NAME_CHARS);
                NametagEntry {
                    peer_id: p.peer_id,
                    display_name: name,
                    zone: p.zone,
                    // `ProxyNametagPos.world_pos` already carries the single verified head Z offset.
                    world_pos: p.world_pos,
                    is_host: p.peer_id == HOST_PEER_ID,
                    screen_override: None,
                    projected_screen: None,
                    visible: false,
                }
            })
            .collect();
        st.nametags.set_entries(live_entries);
    }

    // 4b. Esc / Gamepad B dismissal (topmost overlay first: Confirm -> Main/Pause Modal)
    //     and loading-screen safety teardown for active confirmation dialogs.
    if st.pending_confirm.is_some() || st.main_menu.modal_open || st.pause_modal.modal_open {
        if sync::is_local_loading_screen() {
            if st.pending_confirm.is_some() {
                st.handle_confirm_answer(false, Some(g));
            }
        } else {
            let cancel_down = unsafe {
                ue_ui::get_live_gworld(g)
                    .and_then(|w| ue_ui::get_primary_player_controller(g, w))
                    .is_some_and(|pc| {
                        ue_ui::is_input_key_down(g, pc, "Escape")
                            || ue_ui::is_input_key_down(g, pc, "Gamepad_FaceButton_Right")
                    })
            };
            if cancel_down && !st.modal_esc_was_down {
                st.modal_esc_was_down = true;
                if st.pending_confirm.is_some() {
                    st.handle_confirm_answer(false, Some(g));
                } else if st.main_menu.modal_open {
                    st.pending_cmds.push_back(PendingCoopCmd::CloseMain);
                } else if st.pause_modal.modal_open {
                    st.pending_cmds.push_back(PendingCoopCmd::ClosePause);
                }
            } else if !cancel_down {
                st.modal_esc_was_down = false;
            }
        }
    } else {
        st.modal_esc_was_down = false;
    }

    // 5. Rebuild open modals if data/state changed (strictly suppressed during load screens).
    if should_allow_ui_mutation(sync::is_local_loading_screen()) {
        if st.main_menu.modal_open && st.main_menu.needs_rebuild {
            let model = st.build_render_model();
            unsafe {
                let mut reg = std::mem::take(&mut st.registry);
                let mut tex = std::mem::take(&mut st.rooted_textures);
                st.main_menu.mount_or_refresh(g, &mut reg, &mut tex, &model);
                st.registry = reg;
                st.rooted_textures = tex;
            }
        }
        if st.pause_modal.modal_open && st.pause_modal.needs_rebuild {
            let model = st.build_render_model();
            unsafe {
                let mut reg = std::mem::take(&mut st.registry);
                let mut tex = std::mem::take(&mut st.rooted_textures);
                st.pause_modal.mount_or_refresh(g, &mut reg, &mut tex, &model);
                st.registry = reg;
                st.rooted_textures = tex;
            }
        }
    }

    // 6. Tick native toasts, pooled HUD nametags, and Cutscene Vote-to-Skip overlay.
    // Keep the vote overlay alive when a story cutscene or opening movie is actively playing
    // during level-transition fade or post-load grace (e.g., Lutt_OpeningDrive_v04 and LS_01a_ArrivingHome).
    let loading_act = tick_out.local_loading;
    let vote_loading_hide = loading_act && !tick_out.cutscene_active;
    st.local_loading_active = loading_act;
    if vote_loading_hide {
        if st.cutscene_vote.is_active() {
            st.cutscene_vote.end();
        }
        st.toasts.clear_matching(|_, k| k == ToastKind::Vote);
    } else if !loading_act {
        // Once the destination zone settles (`!loading_act`), drop any stale in-flight travel
        // progress toasts so `"Traveling to ..."` / `"Following Host to ..."` never pops up
        // post-arrival.
        st.toasts.clear_matching(|m, _| is_travel_progress_toast(m));
    }
    let nametags_en = st.config.nametags;
    let cutscene_act = st.cutscene_vote.is_active() || tick_out.cutscene_active;
    let photo_act = st.photo_mode_active;
    let pause_or_modal_active = st.is_pause_or_modal_active();
    st.toasts.tick(Some(g), dt, vote_loading_hide);
    st.nametags.tick(
        Some(g),
        nametags_en,
        cutscene_act,
        photo_act,
        loading_act,
        pause_or_modal_active,
    );
    st.cutscene_vote.tick(Some(g), dt, vote_loading_hide);

    COOP_APPLIED_GEN.store(COOP_CMD_GEN.load(Ordering::Acquire), Ordering::Release);
    drop(st);
    if !click_replies.is_empty() {
        let snap = snapshot_coop_status_json();
        for tx in click_replies {
            let _ = tx.send(Ok(snap.clone()));
        }
    }
    if injected_pause_mp {
        crate::input::remap_ui::try_inject_pause_menu_now(g);
    }
}

/// Co-op UI `UObject::ProcessEvent` hook:
/// 1. Suppresses `UpdateUserOptionWithNewValue` / `ApplyAndSaveResult` for mod-owned Co-op rows.
/// 2. Intercepts `BP_CinematicManager_C::SkipCutscene` / `UI_MovieCutscenePlayer_C` for Vote-to-Skip.
/// 3. Routes zero-delegate clicks/prompts from `CoopUiRegistry` onto the game-thread command queue.
pub fn on_process_event(obj: *mut c_void, func: *mut c_void, parms: *mut c_void) -> bool {
    if obj.is_null() || func.is_null() {
        return false;
    }
    let Some(g) = COOP_GLOBALS.get().copied() else {
        return false;
    };

    let func_obj = func as *mut UObject;
    let obj_ptr = obj as *mut UObject;
    let fn_id = unsafe { (*func_obj).name_private.comparison_index };
    if fn_id == 0 {
        return false;
    }

    // 0. Main Menu sleep-timer guard: prevent `W_MainMenu_C::CheckSleepTimer` (5s idle
    //    `FadeInMainMenu` reverse + `bShowMouseCursor = false`) while a Night-Sky modal is open
    //    or during unfocused `bg_playtest` captures.
    let sleep_id = COOP_FNAME_IDS.check_sleep_timer.load(Ordering::Relaxed);
    if sleep_id != 0
        && fn_id == sleep_id
        && should_suppress_main_menu_sleep(
            MAIN_MODAL_OPEN_FLAG.load(Ordering::Acquire)
                || PAUSE_MODAL_OPEN_FLAG.load(Ordering::Acquire),
            crate::input::remap_ui::is_modal_open_fast(),
            crate::bg_playtest::config().enabled,
        )
    {
        let mm_cls_id = COOP_FNAME_IDS.w_main_menu_cls.load(Ordering::Relaxed);
        let cls_ptr = unsafe { (*obj_ptr).class_private };
        let is_main_menu = !cls_ptr.is_null()
            && (mm_cls_id == 0
                || unsafe { (*cls_ptr).base.base.base.name_private.comparison_index } == mm_cls_id);
        if is_main_menu {
            return true;
        }
    }

    // 1. Save-Pollution Guard for `LUTT_COOP_*` / mod-owned Co-op rows.
    let upd_id = COOP_FNAME_IDS.update_user_option.load(Ordering::Relaxed);
    let save_id = COOP_FNAME_IDS.apply_and_save.load(Ordering::Relaxed);
    if (upd_id != 0 && fn_id == upd_id) || (save_id != 0 && fn_id == save_id) {
        let obj_is_mod = state_lock()
            .try_lock()
            .ok()
            .map(|st| st.registry.contains_index(unsafe { (*obj_ptr).internal_index }))
            .unwrap_or(false);
        let hint = if !parms.is_null() {
            unsafe {
                let first_fname = *(parms as *const FName);
                lutt_ue5::global_name_pool(g).and_then(|p| p.resolve_name(first_fname))
            }
        } else {
            None
        };
        let fn_str = if fn_id == upd_id {
            "UpdateUserOptionWithNewValue"
        } else {
            "ApplyAndSaveResult"
        };
        if should_suppress_coop_user_option_save(
            fn_str,
            obj_is_mod,
            COOP_MOD_ROW_ACTIVE.load(Ordering::Acquire),
            hint.as_deref(),
        ) {
            COOP_SAVE_POLLUTION_SUPPRESSED.fetch_add(1, Ordering::Relaxed);
            return true;
        }
    }

    // 2. Cutscene Vote-to-Skip interception (`BP_CinematicManager_C` / `UI_MovieCutscenePlayer_C`).
    let skip_id = COOP_FNAME_IDS.skip_cutscene.load(Ordering::Relaxed);
    let skip_s_id = COOP_FNAME_IDS.skip.load(Ordering::Relaxed);
    let play_id = COOP_FNAME_IDS.play_cinematic_sequence.load(Ordering::Relaxed);
    let fin_id = COOP_FNAME_IDS.on_cutscene_finished.load(Ordering::Relaxed);
    if (skip_id != 0 && fn_id == skip_id)
        || (skip_s_id != 0 && fn_id == skip_s_id)
        || (play_id != 0 && fn_id == play_id)
        || (fin_id != 0 && fn_id == fin_id)
    {
        if (play_id != 0 && fn_id == play_id) && sync::is_local_loading_screen() {
            return false;
        }
        if let Ok(mut st) = state_lock().try_lock() {
            let in_coop = st.transport.is_in_session() || st.preview_roster.is_some();
            let peers: Vec<PeerId> = st.effective_roster().iter().map(|p| p.peer_id).collect();
            let (suppress, effs) = st.cutscene_vote.handle_process_event(
                g,
                obj_ptr,
                func_obj,
                parms,
                in_coop,
                &peers,
            );
            st.apply_cutscene_effects(effs);
            if suppress {
                return true;
            }
        }
    }

    // 3. Zero-delegate `CoopUiRegistry` widget click & `UI_PromptGeneric_C` dispatch.
    let is_click = [
        COOP_FNAME_IDS.handle_btn_clicked.load(Ordering::Relaxed),
        COOP_FNAME_IDS.bp_on_clicked.load(Ordering::Relaxed),
        COOP_FNAME_IDS.on_clicked.load(Ordering::Relaxed),
    ]
    .iter()
    .any(|&id| id != 0 && id == fn_id);
    let is_prompt = {
        let id = COOP_FNAME_IDS.prompt_answered.load(Ordering::Relaxed);
        id != 0 && id == fn_id
    };
    let is_commit = {
        let id = COOP_FNAME_IDS.on_text_committed.load(Ordering::Relaxed);
        id != 0 && id == fn_id
    };
    if !(is_click || is_prompt || is_commit) {
        return false;
    }

    if let Ok(mut st) = state_lock().try_lock() {
        let Some(role) = (unsafe { st.registry.lookup_live(g, obj_ptr) }).cloned() else {
            return false;
        };
        if matches!(role, CoopWidgetRole::ModOptionRow(_)) {
            COOP_MOD_ROW_ACTIVE.store(true, Ordering::Release);
            return false;
        }
        if is_prompt && matches!(role, CoopWidgetRole::ConfirmPrompt) {
            let confirmed = !parms.is_null() && unsafe { *(parms as *const u8) != 0 };
            st.pending_cmds
                .push_back(PendingCoopCmd::ConfirmPromptAnswered(confirmed));
            return false;
        }
        if is_commit && matches!(role, CoopWidgetRole::MainJoinCodeInput) {
            if st.pending_confirm.is_none() {
                st.pending_cmds
                    .push_back(PendingCoopCmd::WidgetClicked(CoopWidgetRole::MainJoinSubmit));
            }
            return false;
        }
        if is_commit && matches!(role, CoopWidgetRole::MainLanPortInput) {
            if st.pending_confirm.is_none() {
                st.pending_cmds
                    .push_back(PendingCoopCmd::WidgetClicked(CoopWidgetRole::MainLanPortInput));
            }
            return false;
        }
        if is_click {
            if st.pending_confirm.is_some() && !is_role_allowed_during_confirm(&role) {
                return false;
            }
            let obj_idx = unsafe { (*obj_ptr).internal_index };
            let tick = COOP_LIVE_TICKS.load(Ordering::Relaxed);
            let now_ms = sync::catalog::now_unix_ms();
            if !st.click_dedup.should_accept(obj_idx, tick, now_ms) {
                return false;
            }
            match role {
                CoopWidgetRole::ConfirmPromptYes => {
                    st.pending_cmds
                        .push_back(PendingCoopCmd::ConfirmPromptAnswered(true));
                }
                CoopWidgetRole::ConfirmPromptNo => {
                    st.pending_cmds
                        .push_back(PendingCoopCmd::ConfirmPromptAnswered(false));
                }
                other => {
                    st.pending_cmds
                        .push_back(PendingCoopCmd::WidgetClicked(other));
                }
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// JSON-RPC control entry points (called from `rpc.rs`)
// ---------------------------------------------------------------------------

pub fn snapshot_coop_status() -> CoopUiStatusSnapshot {
    let g = COOP_GLOBALS.get().copied();
    let st = state_lock().lock().unwrap_or_else(|e| e.into_inner());
    let model = st.build_render_model();
    CoopUiStatusSnapshot {
        config: st.config.clone(),
        warp_enabled: st.warp_enabled,
        host_transport: st.host_transport,
        active_join_code: st
            .transport
            .steam()
            .active_join_code()
            .map(str::to_string),
        active_lan_endpoint: st.active_lan_endpoint.clone(),
        selected_slot_id: model.selected_slot_id.clone(),
        current_zone: st.current_zone.clone(),
        status_banner: st.status_banner.clone(),
        save_pollution_suppressed: COOP_SAVE_POLLUTION_SUPPRESSED.load(Ordering::Relaxed),
        live_ticks: COOP_LIVE_TICKS.load(Ordering::Relaxed),
        rooted_textures_count: st.rooted_textures.len(),
        registered_widgets: st.registry.entries.len(),
        main_menu: st.main_menu.snapshot(&model),
        pause_modal: st.pause_modal.snapshot(&model, &st.rooted_textures),
        toasts: st.toasts.snapshot(g),
        nametags: st.nametags.snapshot(
            st.config.nametags,
            st.cutscene_vote.is_active(),
            st.photo_mode_active,
            st.local_loading_active,
            st.is_pause_or_modal_active(),
        ),
        cutscene_vote: st.cutscene_vote.snapshot(g),
        transport: st.transport.status_snapshot(),
        save_isolation: sync::status_snapshot(),
        admin_peers: model.admin_peers,
        local_is_sandbox_authorized: model.local_is_sandbox_authorized,
        free_shopping: model.free_shopping,
        unlimited_lights: model.unlimited_lights,
        move_speed_pct: model.move_speed_pct,
        time_of_day: model.time_of_day,
        confirm_prompt_open: st.pending_confirm.is_some(),
    }
}

pub fn snapshot_coop_status_json() -> String {
    serde_json::to_string(&snapshot_coop_status()).unwrap_or_else(|_| "{}".to_string())
}

pub fn rpc_open_main_modal(view: Option<&str>) -> Result<String, String> {
    let parsed = match view {
        Some(v) => Some(MainMenuView::parse(v).ok_or_else(|| format!("Invalid main view: {v}"))?),
        None => None,
    };
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        if let Some(v) = parsed {
            st.main_menu.active_view = v;
        }
        st.main_menu.modal_open = true;
        MAIN_MODAL_OPEN_FLAG.store(true, Ordering::Release);
        st.pending_cmds
            .push_back(PendingCoopCmd::OpenMain(parsed));
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_close_main_modal() -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.main_menu.modal_open = false;
        MAIN_MODAL_OPEN_FLAG.store(false, Ordering::Release);
        st.pending_cmds.push_back(PendingCoopCmd::CloseMain);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_open_pause_modal(tab: Option<&str>) -> Result<String, String> {
    let parsed = match tab {
        Some(t) => Some(PauseCoopTab::parse(t).ok_or_else(|| format!("Invalid pause tab: {t}"))?),
        None => None,
    };
    if COOP_GLOBALS.get().is_none() {
        let _ = crate::input::accessibility::reset_on_context_change(None);
    }
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        if let Some(t) = parsed {
            st.pause_modal.active_tab = crate::ui::pause_config::effective_pause_tab(
                t,
                st.local_is_sandbox_authorized(),
            );
        }
        st.pause_modal.modal_open = true;
        PAUSE_MODAL_OPEN_FLAG.store(true, Ordering::Release);
        st.toasts
            .clear_matching(|m, k| is_peer_session_toast(m) || k == ToastKind::Vote);
        if COOP_LIVE_TICKS.load(Ordering::Acquire) == 0 {
            let en = st.config.nametags;
            let cut = st.cutscene_vote.is_active();
            let pm = st.photo_mode_active;
            let ld = st.local_loading_active;
            let pause_act = st.is_pause_or_modal_active();
            st.nametags.tick(None, en, cut, pm, ld, pause_act);
        }
        st.pending_cmds
            .push_back(PendingCoopCmd::OpenPause(parsed));
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_close_pause_modal() -> Result<String, String> {
    if COOP_GLOBALS.get().is_none() {
        let _ = crate::input::accessibility::flush_pressed_keys_on_modal_close(None);
    }
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.pause_modal.modal_open = false;
        PAUSE_MODAL_OPEN_FLAG.store(false, Ordering::Release);
        if COOP_LIVE_TICKS.load(Ordering::Acquire) == 0 {
            let en = st.config.nametags;
            let cut = st.cutscene_vote.is_active();
            let pm = st.photo_mode_active;
            let ld = st.local_loading_active;
            let pause_act = st.is_pause_or_modal_active();
            st.nametags.tick(None, en, cut, pm, ld, pause_act);
        }
        st.pending_cmds.push_back(PendingCoopCmd::ClosePause);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_click_coop_widget(role: &str, arg: Option<&str>) -> Result<String, String> {
    if COOP_GLOBALS.get().is_none() {
        return Err("UE globals not initialized".to_string());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    {
        let mut q = pending_coop_clicks()
            .lock()
            .map_err(|_| "coop click queue poisoned".to_string())?;
        q.push_back((
            role.trim().to_ascii_lowercase(),
            arg.map(str::to_string),
            tx,
        ));
    }
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| "timed out waiting for game-thread button click".to_string())?
}

pub fn rpc_set_join_input(text: &str) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.join_input = text.trim().to_string();
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_set_lan_port_input(text: &str) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.lan_port_input = text.trim().to_string();
        if let Ok(port) = parse_lan_port_input(&st.lan_port_input) {
            st.lan_port_input = port.to_string();
            if st.config.lan_port != port {
                st.config.lan_port = port;
                st.persist_config();
            }
        }
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_set_coop_config(patch: CoopConfigPatch) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        if let Some(v) = patch.max_players {
            st.config.max_players = v.clamp(2, 8);
        }
        if let Some(v) = patch.lobby_privacy {
            st.config.lobby_privacy = v;
        }
        if let Some(v) = patch.travel_mode {
            st.config.travel_mode = v;
        }
        if let Some(v) = patch.warp_enabled {
            st.warp_enabled = v;
        }
        if let Some(v) = patch.cutscene_skip_mode {
            st.config.cutscene_skip_mode = v;
        }
        if let Some(v) = patch.head_bounce {
            st.config.head_bounce = v;
        }
        if let Some(v) = patch.nametags {
            st.config.nametags = v;
        }
        if let Some(v) = patch.flight_mode {
            st.config.flight_mode = v;
            sync::set_local_flight_mode(v);
            let msg = format_flight_mode_toast(v);
            st.status_banner = msg.clone();
            st.toasts.push(
                msg,
                if v.is_enabled() {
                    ToastKind::Success
                } else {
                    ToastKind::Info
                },
            );
        }
        if let Some(v) = patch.allow_drop_in {
            st.config.allow_drop_in = v;
        }
        st.sync_config_to_transport();
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

/// Sets this player's personal Starlight Flight mode locally (Host, Guest, or Solo),
/// persists it to `config.toml`, updates the flight controller, and shows a Night-Sky toast.
pub fn rpc_set_flight_mode(mode: FlightMode) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.config.flight_mode = mode;
        st.persist_config();
        sync::set_local_flight_mode(mode);
        let msg = format_flight_mode_toast(mode);
        st.status_banner = msg.clone();
        st.toasts.push_immediate(
            msg,
            if mode.is_enabled() {
                ToastKind::Success
            } else {
                ToastKind::Info
            },
        );
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(format_flight_state_json(mode, None))
}

/// Requests engaging, disengaging, or toggling local Starlight Flight for the active player.
pub fn rpc_toggle_flight(enable: Option<bool>) -> Result<String, String> {
    let enabled = sync::request_toggle_local_flight(enable);
    let mode = {
        let st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.config.flight_mode
    };
    Ok(format_flight_state_json(mode, Some(enabled)))
}

pub fn rpc_host_lan(
    bind_addr: Option<&str>,
    beacon_port: Option<u16>,
    host_name: Option<&str>,
    enable_beacon: Option<bool>,
) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        let bind: SocketAddr = match bind_addr {
            Some(s) => s.parse().map_err(|e| format!("Invalid bind_addr '{s}': {e}"))?,
            None => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
        };
        let resolved_host_name = host_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| st.resolved_local_display_name());
        let cfg = LanHostConfig {
            bind_addr: bind,
            beacon_port: beacon_port.unwrap_or(st.config.lan_beacon_port),
            host_name: resolved_host_name.clone(),
            host_steam_id: st.transport.steam().steam_id64(),
            zone_name: st.current_zone.clone(),
            max_players: st.config.max_players,
            enable_beacon: enable_beacon.unwrap_or(false),
            ..LanHostConfig::default()
        };
        let local_addr = st.transport.host_lan(cfg).map_err(|e| e.to_string())?;
        let display_addr = format_routable_lan_endpoint(local_addr);
        st.local_lan_name = Some(resolved_host_name);
        st.active_lan_endpoint = Some(display_addr.clone());
        st.status_banner = format!("LAN session hosted on {display_addr}");
        st.toasts
            .push(format!("LAN town hosted on {display_addr}"), ToastKind::Success);
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_join_lan(host_addr: &str, display_name: Option<&str>) -> Result<String, String> {
    let addr: SocketAddr = host_addr
        .parse()
        .map_err(|e| format!("Invalid host_addr '{host_addr}': {e}"))?;
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        let name = display_name
            .map(|s| sanitize_display_name(s, MAX_TOAST_NAME_CHARS))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| st.resolved_local_display_name());
        let was_iso = sync::is_coop_save_active();
        if !was_iso {
            let _ = st.enter_pending_guest_isolation(0);
        }
        let cfg = LanClientConfig::new(addr, name.clone(), st.transport.steam().steam_id64());
        if let Err(e) = st.transport.join_lan(cfg) {
            if !was_iso {
                let _ = sync::leave_coop_campaign(None);
            }
            return Err(e.to_string());
        }
        if st.is_in_world_solo() {
            st.guest_bootstrap_pending = true;
            st.held_pre_bootstrap_packets.clear();
        }
        st.local_lan_name = Some(name);
        st.active_lan_endpoint = Some(addr.to_string());
        st.status_banner = format!("joining LAN host {addr}");
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_host_steam(world_id: Option<&str>) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        let wid = match world_id {
            Some(w) if !w.trim().is_empty() => w.trim().to_string(),
            _ => st.ensure_slot_selected_or_create()?,
        };
        let scfg = st.current_session_config();
        let zone = st.current_zone.clone();
        let code = st
            .transport
            .host_steam_lobby(&scfg, &wid, &zone)
            .map_err(|e| e.to_string())?;
        st.status_banner = format!("Steam lobby requested (code {code})");
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_join_code(code: &str) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.join_input = code.trim().to_string();
        st.transport
            .join_steam_by_code(code)
            .map_err(|e| e.to_string())?;
        st.status_banner = format!("looking up Steam lobby code {code}...");
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_leave_session() -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        if COOP_LIVE_TICKS.load(Ordering::Acquire) > 0 {
            // Execute proxy despawn & widget teardown strictly on the UE5 game thread.
            st.pending_cmds.push_back(PendingCoopCmd::LeaveSession);
            st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
        } else {
            st.leave_session_internal(None);
            st.status_banner = "left co-op session cleanly".to_string();
            st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
        }
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_kick_peer(peer_id: PeerId, reason: &str, ban: bool) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        let name = st.resolve_peer_display_name(peer_id, 0);
        st.transport.kick(peer_id, reason, ban);
        if st.admin_peers.remove(&peer_id) && !st.is_isolated_test_mode() {
            let admins_vec: Vec<PeerId> = st.admin_peers.iter().copied().collect();
            sync::sync_admin_peers(&admins_vec);
            if st.transport.is_host() && st.transport.is_in_session() {
                let _ = st
                    .transport
                    .broadcast_message(&NetMessage::AdminPermissionsSync {
                        admin_peers: admins_vec,
                    });
            }
        }
        if let Some(ref mut roster) = st.preview_roster {
            roster.retain(|p| p.peer_id != peer_id);
        }
        st.nametags.remove_peer(peer_id);
        st.toasts.push(
            format!("{} {name}", if ban { "Banned" } else { "Kicked" }),
            ToastKind::Warning,
        );
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_show_toast(message: &str, kind: Option<&str>) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        let k = kind.map(ToastKind::parse).unwrap_or(ToastKind::Info);
        st.toasts.push_immediate(message, k);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_set_nametags_preview(
    entries: Vec<NametagEntry>,
    photo_mode: Option<bool>,
) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        if let Some(pm) = photo_mode {
            st.photo_mode_active = pm;
        }
        st.nametags_preview_active = !entries.is_empty();
        st.nametags.set_entries(entries);
        if COOP_LIVE_TICKS.load(Ordering::Acquire) == 0 {
            let en = st.config.nametags;
            let cut = st.cutscene_vote.is_active();
            let pm = st.photo_mode_active;
            let ld = st.local_loading_active;
            let pause_act = st.is_pause_or_modal_active();
            st.nametags.tick(None, en, cut, pm, ld, pause_act);
        }
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

pub fn rpc_set_preview_roster(roster: Option<Vec<RosterPlayerView>>) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.preview_roster = roster;
        st.pending_cmds.push_back(PendingCoopCmd::RefreshModals);
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

#[allow(clippy::too_many_arguments)]
pub fn rpc_cutscene_vote_action(
    action: &str,
    seq_name: Option<&str>,
    peer_id: Option<PeerId>,
    voted: Option<bool>,
    eligible_peers: Option<Vec<PeerId>>,
    mode: Option<CutsceneSkipMode>,
    show_overlay: Option<bool>,
) -> Result<String, String> {
    let gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        match action.trim().to_ascii_lowercase().as_str() {
            "start" => {
                let seq = seq_name.unwrap_or("LS_StoryIntro_01");
                let peers = eligible_peers.unwrap_or_else(|| vec![1, 2, 3]);
                let ok = st
                    .cutscene_vote
                    .start(seq, true, peers, show_overlay.unwrap_or(true));
                if !ok {
                    return Err(format!("Cutscene sequence '{seq}' is blacklisted/non-story"));
                }
            }
            "vote" => {
                let pid = peer_id.unwrap_or_else(|| st.cutscene_vote.local_peer());
                let v = voted.unwrap_or(true);
                let (_, effs) = st.cutscene_vote.cast_vote(pid, v);
                st.apply_cutscene_effects(effs);
            }
            "peer_left" => {
                let pid = peer_id.ok_or_else(|| "Missing 'peer_id' for peer_left".to_string())?;
                let (_, effs) = st.cutscene_vote.on_peer_left(pid);
                st.apply_cutscene_effects(effs);
            }
            "set_mode" => {
                let m = mode.ok_or_else(|| "Missing 'mode' for set_mode".to_string())?;
                st.config.cutscene_skip_mode = m;
                let (_, effs) = st.cutscene_vote.set_mode(m);
                st.apply_cutscene_effects(effs);
            }
            "end" => {
                st.cutscene_vote.end();
            }
            other => return Err(format!("Unknown cutscene_vote action: {other}")),
        }
    }
    wait_for_coop_ui_barrier(gen);
    Ok(snapshot_coop_status_json())
}

/// Dispatches a gameplay sync RPC onto the UE5 game thread when live
/// (or executes synchronously when headless/unit-testing), flushing outbound network
/// packets & toasts in the same tick while preserving lock order `ui -> sync`.
pub fn rpc_execute_gameplay(op: sync::GameplayRpcOp) -> Result<String, String> {
    if COOP_LIVE_TICKS.load(Ordering::Acquire) == 0 {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.push_gameplay_session_state(None);
        let mut out_msgs = Vec::new();
        let mut out_toasts = Vec::new();
        let val = sync::execute_gameplay_rpc(None, op, &mut out_msgs, &mut out_toasts)?;
        st.dispatch_sync_outbound(out_msgs, out_toasts);
        return serde_json::to_string(&val).map_err(|e| e.to_string());
    }

    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.pending_cmds
            .push_back(PendingCoopCmd::ExecuteGameplayRpc(op, tx));
    }
    let val = rx
        .recv_timeout(std::time::Duration::from_millis(5000))
        .map_err(|_| "gameplay RPC timed out waiting for UE game thread".to_string())??;
    serde_json::to_string(&val).map_err(|e| e.to_string())
}

pub fn rpc_set_peer_mod(peer_id: PeerId, enabled: bool) -> Result<String, String> {
    if COOP_LIVE_TICKS.load(Ordering::Acquire) == 0 {
        {
            let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
            st.set_peer_mod_internal(peer_id, enabled, None)?;
        }
        return Ok(snapshot_coop_status_json());
    }

    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.pending_cmds.push_back(PendingCoopCmd::SetPeerMod {
            peer_id,
            enabled,
            reply: tx,
        });
    }
    rx.recv_timeout(std::time::Duration::from_millis(5000))
        .map_err(|_| "set_peer_mod RPC timed out waiting for UE game thread".to_string())??;
    Ok(snapshot_coop_status_json())
}

fn rpc_sandbox_action_impl(action: CheatAction, spoof_send: bool) -> Result<String, String> {
    if COOP_LIVE_TICKS.load(Ordering::Acquire) == 0 {
        {
            let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
            st.push_gameplay_session_state(None);
            st.execute_or_request_sandbox_action(None, action, spoof_send)?;
        }
        return Ok(snapshot_coop_status_json());
    }

    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _gen = COOP_CMD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut st = state_lock().lock().map_err(|_| "coop UI mutex poisoned")?;
        st.pending_cmds.push_back(PendingCoopCmd::SandboxAction {
            action,
            spoof_send,
            reply: tx,
        });
    }
    rx.recv_timeout(std::time::Duration::from_millis(5000))
        .map_err(|_| "sandbox RPC timed out waiting for UE game thread".to_string())??;
    Ok(snapshot_coop_status_json())
}

pub fn rpc_sandbox_action(action: CheatAction) -> Result<String, String> {
    rpc_sandbox_action_impl(action, false)
}

pub(crate) fn rpc_sandbox_action_raw_wire(action: CheatAction) -> Result<String, String> {
    rpc_sandbox_action_impl(action, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::hud_toasts::should_display_nametags;
    use crate::ui::main_menu::verify_main_menu_garland_safety;
    use crate::ui::pause_config::verify_pause_modal_garland_safety;
    use crate::ui::registry::{encode_rgba_to_png, generate_bean_avatar_png};

    #[test]
    fn night_sky_garland_safe_insets_hold_for_main_and_pause_modals() {
        assert!(verify_main_menu_garland_safety());
        assert!(verify_pause_modal_garland_safety());
    }

    #[test]
    fn bean_avatar_and_rgba_png_encoder_roundtrip_via_lutt_assets_decoder() {
        let png = generate_bean_avatar_png(76561198000000042);
        let (w, h, rgba) = lutt_assets::decode_png_rgba(&png).expect("bean avatar PNG must decode");
        assert_eq!((w, h), (32, 32));
        assert_eq!(rgba.len(), 32 * 32 * 4);
        assert_eq!(rgba[3], 0, "outer corner of circular badge must be transparent");
        let center = (16 * 32 + 16) * 4;
        assert_eq!(rgba[center + 3], 255, "center of bean avatar must be opaque");

        // Arbitrary 4x4 RGBA Steam avatar mock
        let mock = vec![0xAAu8; 4 * 4 * 4];
        let encoded = encode_rgba_to_png(4, 4, &mock).expect("4x4 encode");
        let (ew, eh, decoded) = lutt_assets::decode_png_rgba(&encoded).expect("4x4 decode");
        assert_eq!((ew, eh), (4, 4));
        assert_eq!(decoded, mock);
    }

    #[test]
    fn save_pollution_guard_suppresses_coop_mod_rows_and_allows_vanilla_options() {
        assert!(should_suppress_coop_user_option_save(
            "UpdateUserOptionWithNewValue",
            true,
            false,
            None
        ));
        assert!(should_suppress_coop_user_option_save(
            "UpdateUserOptionWithNewValue",
            false,
            true,
            None
        ));
        assert!(should_suppress_coop_user_option_save(
            "ApplyAndSaveResult",
            false,
            false,
            Some("LUTT_COOP_MaxPlayers")
        ));
        assert!(!should_suppress_coop_user_option_save(
            "UpdateUserOptionWithNewValue",
            false,
            false,
            Some("MasterVolume")
        ));
        assert!(!should_suppress_coop_user_option_save(
            "HandleButtonClicked",
            true,
            true,
            Some("LUTT_COOP_MaxPlayers")
        ));
    }

    #[test]
    fn coop_config_toml_atomic_roundtrip_and_sanitization() {
        let dir = std::env::temp_dir().join(format!(
            "lutt_coop_cfg_test_{}",
            sync::catalog::now_unix_ms()
        ));
        let path = coop_config_path(&dir);
        let mut cfg = CoopConfig::default();
        cfg.max_players = 99; // must clamp to 8
        cfg.cutscene_skip_mode = CutsceneSkipMode::Majority;
        cfg.travel_mode = TravelMode::FollowHost;
        cfg.head_bounce = false;
        cfg.nametags = false;
        save_coop_config_atomic(&path, &cfg).expect("atomic save config.toml");

        let loaded = load_or_create_coop_config(&path);
        assert_eq!(loaded.max_players, 8);
        assert_eq!(loaded.cutscene_skip_mode, CutsceneSkipMode::Majority);
        assert_eq!(loaded.travel_mode, TravelMode::FollowHost);
        assert!(!loaded.head_bounce);
        assert!(!loaded.nametags);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn toasts_queue_expire_and_nametags_respect_cutscene_and_photo_mode() {
        let mut tm = ToastManager::default();
        tm.push_with_duration("Alex joined the town!", ToastKind::Success, 1.0);
        tm.push_with_duration("World saved!", ToastKind::Info, 1.0);
        tm.tick(None, 0.1, false);
        let s1 = tm.snapshot(None);
        assert_eq!(s1.active.as_ref().unwrap().message, "Alex joined the town!");
        assert_eq!(s1.queued_count, 1);

        // Expire first toast -> pops second
        for _ in 0..6 {
            tm.tick(None, 0.2, false);
        }
        let s2 = tm.snapshot(None);
        assert_eq!(s2.active.as_ref().unwrap().message, "World saved!");

        assert!(should_display_nametags(true, false, false, false, false));
        assert!(!should_display_nametags(false, false, false, false, false));
        assert!(!should_display_nametags(true, true, false, false, false));
        assert!(!should_display_nametags(true, false, true, false, false));
        assert!(!should_display_nametags(true, false, false, true, false));
        assert!(!should_display_nametags(true, false, false, false, true));
    }

    #[test]
    fn cutscene_vote_controller_consensus_host_only_and_disconnect_unlock() {
        let mut cv = CutsceneVoteController::default();
        assert!(!cv.start("LS_Inactive_Idle", true, vec![1, 2], false));
        assert!(cv.start("LS_TownReveal_01", true, vec![1, 2, 3], true));

        let (d1, eff1) = cv.cast_vote(1, true);
        assert!(matches!(d1, lutt_protocol::cutscene_vote::VoteDecision::Pending { votes_cast: 1, votes_required: 3 }));
        assert!(!eff1.is_empty());
        assert!(cv.format_pill_headline().contains("1 / 3"));

        let (d2, _) = cv.cast_vote(2, true);
        assert!(matches!(d2, lutt_protocol::cutscene_vote::VoteDecision::Pending { votes_cast: 2, votes_required: 3 }));

        // Peer 3 disconnects mid-cutscene -> unanimous threshold drops to 2/2 and commits immediately!
        let (d3, eff3) = cv.on_peer_left(3);
        assert!(matches!(d3, lutt_protocol::cutscene_vote::VoteDecision::Commit { .. }));
        assert!(eff3.iter().any(|e| matches!(e, CutsceneVoteSideEffect::ExecuteNativeSkip)));

        // HostOnly mode denies guest
        cv.end();
        let _ = cv.set_mode(CutsceneSkipMode::HostOnly);
        cv.set_local_peer(2);
        assert!(cv.start("LS_TownReveal_02", true, vec![1, 2], true));
        let (denied, _) = cv.cast_vote(2, true);
        assert_eq!(denied, lutt_protocol::cutscene_vote::VoteDecision::HostOnlyDenied);
        assert_eq!(cv.format_pill_headline(), "Only the host can skip cutscenes");
    }

    #[test]
    fn cutscene_vote_start_is_idempotent_and_preserves_arrived_votes() {
        let mut cv = CutsceneVoteController::default();
        cv.set_local_peer(1);
        assert!(cv.start("Lutt_OpeningDrive_v04", true, vec![0, 1], true));
        let (d1, _) = cv.cast_vote(0, true);
        assert!(matches!(
            d1,
            lutt_protocol::cutscene_vote::VoteDecision::Pending {
                votes_cast: 1,
                votes_required: 2
            }
        ));

        // Second StartVote (e.g. from Cinematics tick cmd or path-qualified name) MUST NOT wipe peer 0's vote!
        assert!(cv.start("/Game/Movies/Lutt_OpeningDrive_v04.Lutt_OpeningDrive_v04", true, vec![0, 1], true));
        let snap = cv.snapshot(None);
        assert_eq!(snap.votes_cast, 1);
        assert_eq!(snap.votes_required, 2);
        assert!(snap.pips.iter().any(|p| p.peer_id == 0 && p.voted));

        // Peer 1 casts second vote -> immediate consensus commit (2/2)
        let (d2, eff2) = cv.cast_vote(1, true);
        assert!(matches!(d2, lutt_protocol::cutscene_vote::VoteDecision::Commit { .. }));
        assert!(eff2.iter().any(|e| matches!(e, CutsceneVoteSideEffect::ExecuteNativeSkip)));

        // Loading screen immediately clears any active cutscene vote overlay.
        assert!(cv.start("LS_Suburb01Intro", true, vec![0, 1], true));
        assert!(cv.is_active());
        cv.tick(None, 0.05, true);
        assert!(!cv.is_active());
    }

    #[test]
    fn headless_coop_ui_rpc_roundtrip_and_modals() {
        let _guard = COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let open_main = rpc_open_main_modal(Some("host_setup")).unwrap();
        assert!(open_main.contains(r#""modal_open":true"#));
        assert!(open_main.contains(r#""active_view":"host_setup""#));

        let cfg_res = rpc_set_coop_config(CoopConfigPatch {
            max_players: Some(6),
            cutscene_skip_mode: Some(CutsceneSkipMode::Majority),
            travel_mode: Some(TravelMode::FollowHost),
            warp_enabled: Some(false),
            head_bounce: Some(true),
            nametags: Some(true),
            ..CoopConfigPatch::default()
        })
        .unwrap();
        assert!(cfg_res.contains(r#""max_players":6"#));
        assert!(cfg_res.contains(r#""warp_enabled":false"#));

        let pause_res = rpc_open_pause_modal(Some("players")).unwrap();
        assert!(pause_res.contains(r#""active_tab":"players""#));

        let toast_res = rpc_show_toast("Co-op town ready!", Some("success")).unwrap();
        assert!(toast_res.contains("Co-op town ready!"));

        let vote_res = rpc_cutscene_vote_action(
            "start",
            Some("LS_StoryIntro"),
            None,
            None,
            Some(vec![1, 2, 3]),
            None,
            Some(true),
        )
        .unwrap();
        assert!(vote_res.contains("LS_StoryIntro"));
        let _ = rpc_cutscene_vote_action("end", None, None, None, None, None, None);

        let _ = rpc_close_pause_modal();
        let _ = rpc_close_main_modal();
    }

    fn test_synthetic_header(class_name: &str) -> lutt_gvas::GvasHeader {
        lutt_gvas::GvasHeader {
            save_game_file_version: 3,
            package_version_ue4: 522,
            package_version_ue5: 1012,
            engine_major: 5,
            engine_minor: 4,
            engine_patch: 4,
            engine_changelist: 35_576_357,
            engine_branch: lutt_gvas::GvasString::from("++UE5+Release-5.4"),
            custom_version_format: 3,
            custom_versions: vec![lutt_gvas::CustomVersion {
                guid: [0x22; 16],
                version: 1,
            }],
            save_game_class_name: lutt_gvas::GvasString::from(class_name),
            header_prefix_byte: 0,
        }
    }

    fn test_make_master_sav() -> Vec<u8> {
        let f = lutt_gvas::GvasFile {
            header: test_synthetic_header("/Game/Blueprints/SaveGame/Save_Master.Save_Master_C"),
            properties: vec![lutt_gvas::PropertyTag {
                name: lutt_gvas::GvasString::from("UserSaves"),
                type_name: lutt_gvas::PropertyTypeName {
                    name: lutt_gvas::GvasString::from("ArrayProperty"),
                    inners: vec![lutt_gvas::PropertyTypeName::simple("StrProperty")],
                },
                flags: 0,
                array_index: None,
                property_guid: None,
                extensions: None,
                value: lutt_gvas::PropertyValue::Array(vec![lutt_gvas::PropertyValue::Str(
                    lutt_gvas::GvasString::from("user_0"),
                )]),
            }],
            trailer: vec![0, 0, 0, 0],
        };
        lutt_gvas::encode(&f)
    }

    fn test_make_user_sav(location: &str, res_pct: f64, sfx_vol: f64) -> Vec<u8> {
        let opt_struct_type = lutt_gvas::PropertyTypeName {
            name: lutt_gvas::GvasString::from("StructProperty"),
            inners: vec![lutt_gvas::PropertyTypeName {
                name: lutt_gvas::GvasString::from("Struct_OptionSave"),
                inners: vec![lutt_gvas::PropertyTypeName::simple(
                    "/Game/UserInterface/Options/SaveGame/Struct_OptionSave",
                )],
            }],
        };
        let res_val = sync::build_struct_option_save_value(
            "",
            res_pct,
            0,
            false,
            [0, 0, 0, 255],
            [0.0; 3],
            "",
        );
        let sfx_val = sync::build_struct_option_save_value(
            "",
            sfx_vol,
            0,
            true,
            [0, 0, 0, 255],
            [0.0; 3],
            "",
        );
        let f = lutt_gvas::GvasFile {
            header: test_synthetic_header("/Game/Blueprints/SaveGame/Save_User.Save_User_C"),
            properties: vec![
                lutt_gvas::PropertyTag {
                    name: lutt_gvas::GvasString::from("CurrentLocation"),
                    type_name: lutt_gvas::PropertyTypeName::simple("StrProperty"),
                    flags: 0,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: lutt_gvas::PropertyValue::Str(lutt_gvas::GvasString::from(location)),
                },
                lutt_gvas::PropertyTag {
                    name: lutt_gvas::GvasString::from("UserOptions"),
                    type_name: lutt_gvas::PropertyTypeName {
                        name: lutt_gvas::GvasString::from("MapProperty"),
                        inners: vec![
                            lutt_gvas::PropertyTypeName::simple("StrProperty"),
                            opt_struct_type,
                        ],
                    },
                    flags: 0,
                    array_index: None,
                    property_guid: None,
                    extensions: None,
                    value: lutt_gvas::PropertyValue::Map {
                        keys_to_remove: Vec::new(),
                        entries: vec![
                            (
                                lutt_gvas::PropertyValue::Str(lutt_gvas::GvasString::from(
                                    "ResolutionPercent",
                                )),
                                res_val,
                            ),
                            (
                                lutt_gvas::PropertyValue::Str(lutt_gvas::GvasString::from(
                                    "volume_sfx",
                                )),
                                sfx_val,
                            ),
                        ],
                    },
                },
            ],
            trailer: vec![0, 0, 0, 0],
        };
        lutt_gvas::encode(&f)
    }

    #[test]
    fn live_lan_zstd_bootstrap_bundle_stream_on_connect_and_slot_enter_plus_named_disconnect() {
        let base = std::env::temp_dir().join(format!(
            "lutt_ui_bundle_stream_{}_{}",
            std::process::id(),
            sync::catalog::now_unix_ms()
        ));
        let host_dir = base.join("host_saves");
        let guest_dir = base.join("guest_saves");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(host_dir.join("Coop").join("lan_p3_town")).unwrap();
        fs::create_dir_all(host_dir.join("Coop").join("lan_p3_town_v2")).unwrap();
        fs::create_dir_all(&guest_dir).unwrap();

        // Host slot 1 has Host's progression ("Suburb01Edit") & Host options (50.0, 0.2).
        fs::write(
            host_dir.join("Coop").join("lan_p3_town").join("MasterSaveData.sav"),
            test_make_master_sav(),
        )
        .unwrap();
        fs::write(
            host_dir.join("Coop").join("lan_p3_town").join("user_0.sav"),
            test_make_user_sav("Suburb01Edit", 50.0, 0.2),
        )
        .unwrap();

        // Host slot 2 for testing slot-enter while peer is already connected.
        fs::write(
            host_dir.join("Coop").join("lan_p3_town_v2").join("MasterSaveData.sav"),
            test_make_master_sav(),
        )
        .unwrap();
        fs::write(
            host_dir.join("Coop").join("lan_p3_town_v2").join("user_0.sav"),
            test_make_user_sav("DowntownSquare", 60.0, 0.3),
        )
        .unwrap();

        // Guest solo save has Guest's own UserOptions (100.0, 0.85) which MUST be grafted.
        fs::write(
            guest_dir.join("user_0.sav"),
            test_make_user_sav("Tutorial_Home", 100.0, 0.85),
        )
        .unwrap();

        let mut host = CoopUiState::default();
        host.test_isolated_sync = true;
        host.transport.set_force_lan(true);
        host.test_save_dir = Some(host_dir.clone());
        host.test_active_campaign = Some("lan_p3_town".to_string());
        host.local_lan_name = Some("HostStar".to_string());
        let host_addr = host
            .transport
            .host_lan(LanHostConfig {
                bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
                host_name: "HostStar".to_string(),
                host_steam_id: 0,
                max_players: 4,
                enable_beacon: false,
                ..LanHostConfig::default()
            })
            .expect("host_lan");

        let mut guest = CoopUiState::default();
        guest.test_isolated_sync = true;
        guest.transport.set_force_lan(true);
        guest.test_save_dir = Some(guest_dir.clone());
        guest.local_lan_name = Some("GuestBean".to_string());
        guest
            .transport
            .join_lan(LanClientConfig::new(host_addr, "GuestBean", 0))
            .expect("join_lan");

        // 1. Connect + live stream of `lan_p3_town` on PeerConnected.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while std::time::Instant::now() < deadline && guest.test_guest_cache_info.is_none() {
            host.handle_transport_events(None);
            guest.handle_transport_events(None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let info = guest
            .test_guest_cache_info
            .clone()
            .expect("Guest must receive and unpack live zstd bootstrap bundle on PeerConnected");
        assert_eq!(info.campaign_id, "lan_p3_town");
        assert_eq!(info.rel_prefix, "Coop/_guest_cache/0_lan_p3_town");
        assert!(info.user_options_grafted);
        assert!(info.files_written.iter().any(|f| f == "MasterSaveData.sav"));
        assert!(info.files_written.iter().any(|f| f == "user_0.sav"));

        // Verify Guest's unpacked user_0.sav kept Host's location and grafted Guest's UserOptions!
        let unpacked_bytes = fs::read(info.cache_dir.join("user_0.sav")).unwrap();
        let unpacked_gvas = lutt_gvas::decode(&unpacked_bytes).unwrap();
        let summary = lutt_gvas::lutt_ops::extract_user_summary(&unpacked_gvas);
        assert_eq!(summary.current_location, "Suburb01Edit");
        let opts = lutt_gvas::lutt_ops::extract_user_options(&unpacked_gvas).unwrap();
        let serialized_opts = format!("{opts:?}");
        assert!(serialized_opts.contains("100.0"), "Guest ResolutionPercent 100.0 grafted: {serialized_opts}");
        assert!(serialized_opts.contains("0.85"), "Guest volume_sfx 0.85 grafted: {serialized_opts}");

        // 2. Host switches/enters a new slot while Guest is ALREADY connected -> live re-stream!
        guest.test_guest_cache_info = None;
        host.test_active_campaign = Some("lan_p3_town_v2".to_string());
        let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while std::time::Instant::now() < deadline2 && guest.test_guest_cache_info.is_none() {
            host.handle_transport_events(None);
            guest.handle_transport_events(None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let info2 = guest
            .test_guest_cache_info
            .clone()
            .expect("Guest must receive bootstrap bundle when Host enters a slot while connected");
        assert_eq!(info2.campaign_id, "lan_p3_town_v2");
        assert!(info2.user_options_grafted);

        // 3. Disconnect toast uses peer display name ("HostStar left ..."), never "Player #0 left".
        host.transport.shutdown();
        let mut saw_named_disconnect = false;
        let deadline3 = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline3 && !saw_named_disconnect {
            guest.handle_transport_events(None);
            if guest.status_banner.contains("HostStar disconnected") {
                saw_named_disconnect = true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            saw_named_disconnect,
            "expected named disconnect banner, got: {}",
            guest.status_banner
        );
        // Drain toasts (`ToastManager::tick` clamps dt to 0.25s, ~3.5s per toast) and confirm
        // "HostStar left (...)" appears and "Player #0" never does.
        let mut toast_msgs = Vec::new();
        for _ in 0..160 {
            guest.toasts.tick(None, 0.25, false);
            if let Some(active) = guest.toasts.snapshot(None).active {
                if toast_msgs.last() != Some(&active.message) {
                    toast_msgs.push(active.message);
                }
            }
        }
        assert!(
            toast_msgs.iter().any(|m| m.starts_with("HostStar left (")),
            "expected 'HostStar left (...)' toast, got: {toast_msgs:?}"
        );
        assert!(
            toast_msgs.iter().all(|m| !m.contains("Player #0")),
            "disconnect toast must not fall back to 'Player #0': {toast_msgs:?}"
        );

        guest.transport.shutdown();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn lan_roster_dedup_two_and_four_players_with_local_lan_names() {
        let mut host = CoopUiState::default();
        host.test_isolated_sync = true;
        host.transport.set_force_lan(true);
        host.config.max_players = 4;
        host.local_lan_name = Some("HostStar".to_string());
        let host_addr = host
            .transport
            .host_lan(LanHostConfig {
                bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
                host_name: "HostStar".to_string(),
                host_steam_id: 0,
                max_players: 4,
                enable_beacon: false,
                ..LanHostConfig::default()
            })
            .expect("host_lan");

        let mut g1 = CoopUiState::default();
        g1.test_isolated_sync = true;
        g1.transport.set_force_lan(true);
        g1.local_lan_name = Some("GuestBean".to_string());
        g1.transport
            .join_lan(LanClientConfig::new(host_addr, "GuestBean", 0))
            .expect("g1 join_lan");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline
            && (host.effective_roster().len() < 2 || g1.effective_roster().len() < 2)
        {
            host.handle_transport_events(None);
            g1.handle_transport_events(None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // 2/4 LAN check on Host (must NOT duplicate HostStar into 3/4!)
        let host_r2 = host.effective_roster();
        assert_eq!(host_r2.len(), 2, "Host LAN roster must be 2/4, got: {host_r2:?}");
        assert_eq!(host_r2[0].display_name, "HostStar");
        assert!(host_r2[0].is_host && host_r2[0].is_local);
        assert_eq!(host_r2[1].display_name, "GuestBean");
        assert!(!host_r2[1].is_host && !host_r2[1].is_local);

        // 2/4 LAN check on Guest (must display GuestBean [YOU], never Local Player [YOU]!)
        let guest_r2 = g1.effective_roster();
        assert_eq!(guest_r2.len(), 2, "Guest LAN roster must be 2/4, got: {guest_r2:?}");
        assert_eq!(guest_r2[0].display_name, "HostStar");
        assert!(guest_r2[0].is_host && !guest_r2[0].is_local);
        assert_eq!(guest_r2[1].display_name, "GuestBean");
        assert!(!guest_r2[1].is_host && guest_r2[1].is_local);
        assert_ne!(
            guest_r2[0].peer_id, guest_r2[1].peer_id,
            "Guest local peer_id must not collide with HOST_PEER_ID"
        );

        // Add 2 more Guests -> verify exact 4/4 roster dedup on Host!
        let mut g2 = CoopUiState::default();
        g2.test_isolated_sync = true;
        g2.transport.set_force_lan(true);
        g2.local_lan_name = Some("StarGuest2".to_string());
        g2.transport
            .join_lan(LanClientConfig::new(host_addr, "StarGuest2", 0))
            .expect("g2 join_lan");

        let mut g3 = CoopUiState::default();
        g3.test_isolated_sync = true;
        g3.transport.set_force_lan(true);
        g3.local_lan_name = Some("StarGuest3".to_string());
        g3.transport
            .join_lan(LanClientConfig::new(host_addr, "StarGuest3", 0))
            .expect("g3 join_lan");

        let deadline4 = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline4 && host.effective_roster().len() < 4 {
            host.handle_transport_events(None);
            g1.handle_transport_events(None);
            g2.handle_transport_events(None);
            g3.handle_transport_events(None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let host_r4 = host.effective_roster();
        assert_eq!(host_r4.len(), 4, "Host 4p LAN roster must be 4/4, got: {host_r4:?}");
        assert_eq!(host_r4.iter().filter(|p| p.is_host).count(), 1);
        assert_eq!(host_r4.iter().filter(|p| p.is_local).count(), 1);
        let names: Vec<&str> = host_r4.iter().map(|p| p.display_name.as_str()).collect();
        assert!(names.contains(&"HostStar"));
        assert!(names.contains(&"GuestBean"));
        assert!(names.contains(&"StarGuest2"));
        assert!(names.contains(&"StarGuest3"));

        g3.transport.shutdown();
        g2.transport.shutdown();
        g1.transport.shutdown();
        host.transport.shutdown();
    }

    #[test]
    fn routable_lan_ipv4_endpoint_display_and_fallback() {
        let wild_v4: SocketAddr = "0.0.0.0:27777".parse().unwrap();
        assert_eq!(
            format_routable_lan_endpoint_with(wild_v4, || Ipv4Addr::new(192, 168, 68, 69)),
            "192.168.68.69:27777"
        );
        assert_eq!(
            format_routable_lan_endpoint_with(wild_v4, || Ipv4Addr::UNSPECIFIED),
            "127.0.0.1:27777"
        );

        let wild_v6: SocketAddr = "[::]:27777".parse().unwrap();
        assert_eq!(
            format_routable_lan_endpoint_with(wild_v6, || Ipv4Addr::new(10, 0, 0, 42)),
            "10.0.0.42:27777"
        );

        let explicit_lo: SocketAddr = "127.0.0.1:27777".parse().unwrap();
        assert_eq!(
            format_routable_lan_endpoint_with(explicit_lo, || Ipv4Addr::new(192, 168, 68, 69)),
            "127.0.0.1:27777"
        );

        let explicit_lan: SocketAddr = "192.168.68.69:27777".parse().unwrap();
        assert_eq!(
            format_routable_lan_endpoint_with(explicit_lan, || Ipv4Addr::LOCALHOST),
            "192.168.68.69:27777"
        );

        // Live workstation probe must never emit 0.0.0.0:27777.
        let live = format_routable_lan_endpoint(wild_v4);
        assert!(!live.starts_with("0.0.0.0:"), "live endpoint must be routable: {live}");
        assert!(live.ends_with(":27777"), "port must be preserved: {live}");
        let parsed: SocketAddr = live.parse().expect("valid SocketAddr");
        assert!(!parsed.ip().is_unspecified());
    }

    #[test]
    fn role_gating_enum_spacing_and_slot_display_name_polish() {
        let _guard = COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        use crate::ui::registry::{
            format_cutscene_skip_mode, format_cutscene_skip_mode_str, format_lobby_privacy,
            format_travel_mode,
        };

        assert_eq!(crate::boot::MOD_VERSION, "1.1.0");
        assert_eq!(format_lobby_privacy(LobbyPrivacy::FriendsOnly), "Friends Only");
        assert_eq!(format_lobby_privacy(LobbyPrivacy::Private), "Private");
        assert_eq!(format_lobby_privacy(LobbyPrivacy::Public), "Public");
        assert_eq!(format_travel_mode(TravelMode::FreeRoam), "Free Roam");
        assert_eq!(format_travel_mode(TravelMode::FollowHost), "Follow Host");
        assert_eq!(format_cutscene_skip_mode(CutsceneSkipMode::HostOnly), "Host Only");
        assert_eq!(format_cutscene_skip_mode(CutsceneSkipMode::Unanimous), "Unanimous");
        assert_eq!(format_cutscene_skip_mode_str("host_only"), "Host Only");
        assert_eq!(format_cutscene_skip_mode_str("HostOnly"), "Host Only");
        assert_eq!(format_cutscene_skip_mode_str("unanimous"), "Unanimous");
        assert_eq!(format_cutscene_skip_mode_str("majority"), "Majority");
        assert_eq!(format_cutscene_skip_mode_str("anyone"), "Anyone");

        let mut st = CoopUiState::default();
        st.test_isolated_sync = true;
        let mut model = st.build_render_model();
        model.slots = vec![CoopSlotMeta {
            campaign_id: "lan_p3_town".to_string(),
            display_name: "Cozy Winter Town".to_string(),
            created_unix_ms: 1,
            last_played_unix_ms: 2,
            cloned_from_solo: true,
            is_guest_cache: false,
            host_steam_id: 0,
            current_location: "TutHome".to_string(),
            unlocked_locations_count: 1,
            player_roster: Vec::new(),
        }];
        model.active_coop_slot_id = Some("lan_p3_town".to_string());
        assert_eq!(model.active_or_selected_slot_display_name(), Some("Cozy Winter Town"));
        model.active_coop_slot_id = Some("guest_unlisted_slot".to_string());
        assert_eq!(model.active_or_selected_slot_display_name(), Some("guest_unlisted_slot"));

        // Guest role-gating guards host-only actions and supports PauseLeaveSession cleanly.
        st.transport.set_force_lan(true);
        let mut host = CoopUiState::default();
        host.test_isolated_sync = true;
        host.transport.set_force_lan(true);
        let addr = host
            .transport
            .host_lan(LanHostConfig {
                bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
                host_name: "GateHost".to_string(),
                enable_beacon: false,
                ..LanHostConfig::default()
            })
            .unwrap();
        st.transport
            .join_lan(LanClientConfig::new(addr, "GateGuest", 0))
            .unwrap();

        let guest_model = st.build_render_model();
        assert!(guest_model.in_session);
        assert!(!guest_model.is_host);

        st.handle_widget_click(CoopWidgetRole::MainStartGame, None);
        assert!(st.status_banner.contains("waiting for host"));
        st.handle_widget_click(CoopWidgetRole::PauseSaveWorld, None);
        assert!(st.status_banner.contains("only the host"));
        st.handle_widget_click(CoopWidgetRole::PauseDisband, None);
        assert!(st.status_banner.contains("only the host"));
        assert!(st.pending_confirm.is_none());

        // Guest Settings read-only polish: Host-only settings are dimmed & blocked, while local Nametags stays editable.
        assert!(crate::ui::pause_config::is_guest_readonly_setting(
            true,
            false,
            &CoopWidgetRole::PauseCycleTravelMode
        ));
        assert!(!crate::ui::pause_config::is_guest_readonly_setting(
            true,
            false,
            &CoopWidgetRole::PauseToggleNametags
        ));
        assert!(!crate::ui::pause_config::is_guest_readonly_setting(
            true,
            false,
            &CoopWidgetRole::PauseCycleFlightMode
        ));
        let prev_tm = st.config.travel_mode;
        st.handle_widget_click(CoopWidgetRole::PauseCycleTravelMode, None);
        assert_eq!(st.config.travel_mode, prev_tm);
        assert!(st.status_banner.contains("only the host"));
        let prev_nt = st.config.nametags;
        st.handle_widget_click(CoopWidgetRole::PauseToggleNametags, None);
        assert_eq!(st.config.nametags, !prev_nt);

        // Starlight Flight cycles independently for Guests without host lock.
        st.config.flight_mode = FlightMode::Off;
        for expected in [
            FlightMode::Gold,
            FlightMode::Silver,
            FlightMode::Rgb,
            FlightMode::Plain,
            FlightMode::Off,
        ] {
            st.handle_widget_click(CoopWidgetRole::PauseCycleFlightMode, None);
            assert_eq!(st.config.flight_mode, expected);
            assert_eq!(sync::local_flight_mode(), expected);
        }

        st.handle_widget_click(CoopWidgetRole::PauseLeaveSession, None);
        assert_eq!(st.pending_confirm, Some(ConfirmPromptAction::LeaveSession));
        st.handle_confirm_answer(true, None);
        assert!(!st.transport.is_in_session());
        host.transport.shutdown();
    }

    #[test]
    fn main_menu_sleep_suppression_policy_protects_modals_and_bg_playtest() {
        // Normal gameplay with no mod modals open preserves LUTT's native 5s sleepy-bear screensaver.
        assert!(!should_suppress_main_menu_sleep(false, false, false));
        // Any open Night-Sky modal (Co-op or Controls Remapper) or bg_playtest suppresses CheckSleepTimer.
        assert!(should_suppress_main_menu_sleep(true, false, false));
        assert!(should_suppress_main_menu_sleep(false, true, false));
        assert!(should_suppress_main_menu_sleep(false, false, true));
        assert!(should_suppress_main_menu_sleep(true, true, true));
        // Verify animated/required widget sets exclude `button_continue` from forced visibility.
        assert!(crate::ui::main_menu::MAIN_MENU_ANIMATED_WIDGET_PROPS.contains(&"Logo"));
        assert!(crate::ui::main_menu::MAIN_MENU_ANIMATED_WIDGET_PROPS.contains(&"button_continue"));
        assert!(!crate::ui::main_menu::MAIN_MENU_REQUIRED_VISIBLE_PROPS.contains(&"button_continue"));
        assert!(crate::ui::main_menu::MAIN_MENU_REQUIRED_VISIBLE_PROPS.contains(&"button_new"));
        assert!(crate::ui::main_menu::MAIN_MENU_REQUIRED_VISIBLE_PROPS.contains(&"button_options"));
        assert!(crate::ui::main_menu::MAIN_MENU_REQUIRED_VISIBLE_PROPS.contains(&"button_quit"));
    }

    #[test]
    fn guest_join_host_toast_wording_and_pause_modal_clear() {
        // Pure wording check across Host, Guest->Host, and Guest->Peer perspectives.
        assert_eq!(
            format_peer_connected_toast(false, HOST_PEER_ID, "HostSoak"),
            "Joined HostSoak's town!"
        );
        assert_eq!(
            format_peer_connected_toast(true, 1, "GuestSoak"),
            "GuestSoak joined the town!"
        );
        assert_eq!(
            format_peer_connected_toast(false, 2, "GuestTwo"),
            "GuestTwo joined the town!"
        );
        assert!(is_peer_session_toast("Joined HostSoak's town!"));

        // End-to-end loopback LAN handshake: Guest sees "Joined HostSoak's town!" while Host sees "GuestSoak joined the town!".
        let mut host = CoopUiState::default();
        host.test_isolated_sync = true;
        host.transport.set_force_lan(true);
        let addr = host
            .transport
            .host_lan(LanHostConfig {
                bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
                host_name: "HostSoak".to_string(),
                enable_beacon: false,
                ..LanHostConfig::default()
            })
            .unwrap();

        let mut guest = CoopUiState::default();
        guest.test_isolated_sync = true;
        guest.transport.set_force_lan(true);
        guest
            .transport
            .join_lan(LanClientConfig::new(addr, "GuestSoak", 0))
            .unwrap();

        for _ in 0..40 {
            host.handle_transport_events(None);
            guest.handle_transport_events(None);
            if host.toasts.snapshot(None).active.is_some()
                && guest.toasts.snapshot(None).active.is_some()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        assert_eq!(
            host.toasts.snapshot(None).active.as_ref().map(|t| t.message.as_str()),
            Some("GuestSoak joined the town!")
        );
        assert_eq!(
            guest.toasts.snapshot(None).active.as_ref().map(|t| t.message.as_str()),
            Some("Joined HostSoak's town!")
        );

        // Opening Pause Co-op modal clears lingering peer-session toasts so they never overlap the modal header.
        guest
            .toasts
            .clear_matching(|m, k| is_peer_session_toast(m) || k == ToastKind::Vote);
        assert!(guest.toasts.snapshot(None).active.is_none());

        guest.transport.shutdown();
        host.transport.shutdown();
    }

    #[test]
    fn bug_live_02_loading_suppresses_queued_toast_promotion() {
        let mut tm = ToastManager::default();
        tm.push("Queued during travel", ToastKind::Info);
        // While loading screen is active, queued toasts are NOT promoted onto screen.
        tm.tick(None, 0.1, true);
        assert!(tm.snapshot(None).active.is_none());
        assert_eq!(tm.snapshot(None).queued_count, 1);

        // Once loading finishes, queued toast promotes cleanly.
        tm.tick(None, 0.1, false);
        assert_eq!(
            tm.snapshot(None).active.as_ref().map(|a| a.message.as_str()),
            Some("Queued during travel")
        );
    }

    #[test]
    fn bug_live_02_travel_toast_cleared_on_settle() {
        let mut tm = ToastManager::default();
        tm.push("Traveling to Yellowwood Dr...", ToastKind::Info);
        tm.push("Following Host to Downtown...", ToastKind::Info);
        // Suppressed during loading screen.
        tm.tick(None, 0.1, true);
        assert!(tm.snapshot(None).active.is_none());
        assert_eq!(tm.snapshot(None).queued_count, 2);

        // On settle (`!loading_act`), travel progress toasts are cleared BEFORE tick promotes them.
        tm.clear_matching(|m, _| is_travel_progress_toast(m));
        tm.tick(None, 0.1, false);
        assert!(
            tm.snapshot(None).active.is_none(),
            "stale travel toast must NOT pop up post-arrival"
        );
        assert_eq!(tm.snapshot(None).queued_count, 0);
    }

    #[test]
    fn audit_3p4p_01_lan_welcome_assigns_distinct_peer_ids_for_4p_guests() {
        let mut host = CoopUiState::default();
        host.test_isolated_sync = true;
        host.transport.set_force_lan(true);
        host.config.max_players = 4;
        host.local_lan_name = Some("HostStar".to_string());
        host.current_zone = "Suburb01".to_string();
        let host_addr = host
            .transport
            .host_lan(LanHostConfig {
                bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
                host_name: "HostStar".to_string(),
                host_steam_id: 0,
                max_players: 4,
                enable_beacon: false,
                ..LanHostConfig::default()
            })
            .expect("host_lan");

        let mut guests = Vec::new();
        for name in ["Guest1", "Guest2", "Guest3"] {
            let mut g = CoopUiState::default();
            g.test_isolated_sync = true;
            g.transport.set_force_lan(true);
            g.local_lan_name = Some(name.to_string());
            g.transport
                .join_lan(LanClientConfig::new(host_addr, name, 0))
                .expect("join_lan");
            guests.push(g);
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while std::time::Instant::now() < deadline
            && (host.effective_roster().len() < 4
                || guests.iter().any(|g| g.local_peer_id_override.is_none()))
        {
            host.handle_transport_events(None);
            for g in &mut guests {
                g.handle_transport_events(None);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let mut assigned: Vec<PeerId> = guests.iter().map(|g| g.resolve_local_peer_id()).collect();
        assigned.sort_unstable();
        assert_eq!(
            assigned,
            vec![1, 2, 3],
            "All 3 LAN Guests must receive distinct Welcome assigned_peer_ids [1,2,3]"
        );
        for g in &guests {
            let local_entry = g
                .effective_roster()
                .into_iter()
                .find(|p| p.is_local)
                .expect("local roster entry");
            assert_eq!(local_entry.peer_id, g.resolve_local_peer_id());
        }

        for mut g in guests {
            g.transport.shutdown();
        }
        host.transport.shutdown();
    }

    #[test]
    fn cutscene_vote_audit_guest_non_authority_peer_left_update_and_eligible_sync() {
        use lutt_protocol::cutscene_vote::VoteDecision;

        // 1. Host 3-player vote: Host votes (1/3), Peer 2 disconnects -> Pending (1/2) MUST emit
        //    CutsceneSkipVoteUpdate so Guests never display a stale `1 / 3` overlay.
        let mut host_cv = CutsceneVoteController::default();
        host_cv.set_local_peer(HOST_PEER_ID);
        host_cv.set_host_peer(HOST_PEER_ID);
        assert!(host_cv.start("LS_Suburb01Intro", true, vec![0, 1, 2], true));
        let (d1, _) = host_cv.cast_vote(0, true);
        assert_eq!(
            d1,
            VoteDecision::Pending {
                votes_cast: 1,
                votes_required: 3
            }
        );

        let (d_left, eff_left) = host_cv.on_peer_left(2);
        assert_eq!(
            d_left,
            VoteDecision::Pending {
                votes_cast: 1,
                votes_required: 2
            }
        );
        assert!(
            eff_left.iter().any(|e| matches!(
                e,
                CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipVoteUpdate {
                    votes_cast: 1,
                    votes_required: 2,
                    ..
                })
            )),
            "Host on_peer_left(Pending) must broadcast CutsceneSkipVoteUpdate: {eff_left:?}"
        );

        // 2. Guest mirror already active with 3 eligible peers receives updated 2-peer roster ->
        //    `apply_remote_vote_update` shrinks eligible_peers & votes_required from 3 to 2!
        let mut guest_cv = CutsceneVoteController::default();
        guest_cv.set_local_peer(1);
        guest_cv.set_host_peer(HOST_PEER_ID);
        assert!(guest_cv.start("LS_Suburb01Intro", true, vec![0, 1, 2], true));
        assert_eq!(guest_cv.snapshot(None).votes_required, 3);

        guest_cv.apply_remote_vote_update("LS_Suburb01Intro", &[0], vec![0, 1]);
        let gsnap = guest_cv.snapshot(None);
        assert_eq!(gsnap.votes_cast, 1);
        assert_eq!(gsnap.votes_required, 2);
        assert_eq!(gsnap.pips.len(), 2);

        // 3. Non-host `cast_vote` reaching threshold MUST NOT emit wire `CutsceneSkipCommit`;
        //    it forwards `CutsceneSkipVote` to Host (and deduplicates subsequent remote commit).
        let (_, g_effs) = guest_cv.cast_vote(1, true);
        assert!(
            !g_effs.iter().any(|e| matches!(
                e,
                CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipCommit { .. })
            )),
            "Guest must never broadcast wire CutsceneSkipCommit: {g_effs:?}"
        );
        assert!(
            g_effs.iter().any(|e| matches!(
                e,
                CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipVote {
                    peer_id: 1,
                    voted: true,
                    ..
                })
            )),
            "Guest must forward CutsceneSkipVote to Host: {g_effs:?}"
        );
        // Subsequent Host `CutsceneSkipCommit` does not double-fire ExecuteNativeSkip.
        assert!(guest_cv.apply_remote_commit("LS_Suburb01Intro").is_empty());

        // 4. Non-host `on_peer_left` and `set_mode` also NEVER emit CutsceneSkipCommit.
        let mut guest2 = CutsceneVoteController::default();
        guest2.set_local_peer(1);
        guest2.set_host_peer(HOST_PEER_ID);
        assert!(guest2.start("LS_Suburb01Intro", true, vec![0, 1], true));
        let _ = guest2.cast_vote(1, true);
        let (_, left_effs) = guest2.on_peer_left(0);
        assert!(left_effs.is_empty(), "Guest on_peer_left must not commit: {left_effs:?}");
        let (_, mode_effs) = guest2.set_mode(CutsceneSkipMode::Anyone);
        assert!(mode_effs.is_empty(), "Guest set_mode must not commit: {mode_effs:?}");
    }

    #[test]
    fn bug_live_07_open_pause_modal_resets_toggled_sprint_and_aim() {
        let _guard = COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let mut acc = crate::input::get_config_snapshot().accessibility;
        acc.sprint_mode = lutt_protocol::config::SprintMode::Toggle;
        acc.aim_mode = lutt_protocol::config::HoldToggleMode::Toggle;
        let _ = crate::input::set_accessibility(acc);

        let s1 = crate::input::simulate_accessibility_event("sprint", true, 0.0);
        let s2 = crate::input::simulate_accessibility_event("aim", true, 0.0);
        assert!(s1.sprint_active && s2.aim_active);
        let before_resets = s2.context_resets;

        let _ = rpc_open_pause_modal(Some("session")).unwrap();
        let after = crate::input::accessibility::snapshot();
        assert!(!after.sprint_active, "Pause Co-op modal must clear toggled sprint");
        assert!(!after.aim_active, "Pause Co-op modal must clear toggled aim");
        assert!(
            after.context_resets > before_resets,
            "context_resets should increment on Pause Co-op modal open"
        );
        let _ = rpc_close_pause_modal();
    }

    #[test]
    fn t2_ui_and_t10_ui_chained_host_migration_a_to_b_to_c_mid_vote_and_mid_bootstrap() {
        let _guard = COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!(
            "lutt_ui_t2_t10_mig_{}_{}",
            std::process::id(),
            sync::catalog::now_unix_ms()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        // Stock solo save that MUST remain 100% byte-identical across chained migrations!
        let solo_bytes = test_make_user_sav("Tutorial_Home", 100.0, 0.85);
        fs::write(base.join("user_0.sav"), &solo_bytes).unwrap();

        // Simulate Guest B having unpacked Host A's campaign into `_guest_cache`.
        let host_a_sid = 76561198000000001u64;
        let host_b_sid = 76561198000000002u64;
        let host_c_sid = 76561198000000003u64;
        let guest_cache_rel = format!("Coop/_guest_cache/{host_a_sid}_winter_town");
        let guest_cache_dir = base.join(&guest_cache_rel);
        fs::create_dir_all(&guest_cache_dir).unwrap();
        let host_master_bytes = test_make_master_sav();
        let host_user_bytes = test_make_user_sav("Suburb01Edit", 100.0, 0.85);
        fs::write(guest_cache_dir.join("MasterSaveData.sav"), &host_master_bytes).unwrap();
        fs::write(guest_cache_dir.join("user_0.sav"), &host_user_bytes).unwrap();
        sync::set_active_guest_cache(host_a_sid, "winter_town", &guest_cache_rel);

        let mut peer_b = CoopUiState::default();
        peer_b.test_isolated_sync = true;
        peer_b.test_save_dir = Some(base.clone());
        peer_b.active_host_steam_id = host_a_sid;
        peer_b.local_peer_id_override = Some(1);
        peer_b.known_peer_names.insert(0, "HostA".to_string());
        peer_b.known_peer_names.insert(2, "GuestC".to_string());
        peer_b.peer_zones_cache.insert(0, ("Suburb01".to_string(), true));
        peer_b.peer_zones_cache.insert(2, ("Suburb01".to_string(), true));
        peer_b.bootstrap_sent_peers.insert(2, "stale_slot".to_string());
        peer_b.guest_bootstrap_pending = true;
        peer_b.held_pre_bootstrap_packets.push_back((
            0,
            NetMessage::CheerSync {
                location_id: "Suburb01".to_string(),
                fraction: 0.5,
                visible: true,
            },
        ));
        // Push partial mid-transfer bootstrap chunk from Host A (1 of 3 chunks).
        assert!(peer_b
            .bootstrap_assembler
            .push_chunk(77, "winter_town", 0, 3, vec![1, 2, 3, 4])
            .unwrap()
            .is_none());

        // Active mid-cutscene vote (`Unanimous`, 3 peers [0, 1, 2], Peer 1 & 2 voted, Host A=0 had NOT).
        peer_b.cutscene_vote.set_local_peer(1);
        peer_b.cutscene_vote.set_host_peer(0);
        let _ = peer_b.cutscene_vote.set_mode(CutsceneSkipMode::Unanimous);
        assert!(peer_b
            .cutscene_vote
            .start("LS_01a_ArrivingHome", true, vec![0, 1, 2], true));
        peer_b
            .cutscene_vote
            .apply_remote_vote_update("LS_01a_ArrivingHome", &[1, 2], vec![0, 1, 2]);

        // --- Migration 1: Host A crashes -> Peer B promoted to Host B ---
        peer_b.handle_host_migrated(host_b_sid, true, None);
        assert_eq!(peer_b.active_host_steam_id, host_b_sid);
        assert!(peer_b.known_peer_names.is_empty(), "stale peer names must clear");
        assert!(peer_b.peer_zones_cache.is_empty(), "stale peer zones must clear");
        assert!(peer_b.bootstrap_sent_peers.is_empty(), "stale bootstrap sent map must clear");
        assert!(!peer_b.guest_bootstrap_pending, "promoted Host must not stay pending bootstrap");
        assert!(peer_b.held_pre_bootstrap_packets.is_empty());
        assert_eq!(peer_b.local_peer_id_override, None);

        // Save mode promoted from GuestCache -> Host campaign with saves copied!
        let promoted_cid = peer_b
            .test_promoted_campaign
            .clone()
            .expect("GuestCache must promote to Host campaign slot");
        assert!(promoted_cid.starts_with("migrated_"));
        assert!(base.join("Coop").join(&promoted_cid).join("MasterSaveData.sav").is_file());
        assert!(base.join("Coop").join(&promoted_cid).join("user_0.sav").is_file());
        assert_eq!(sync::status_snapshot().mode, sync::CoopSaveMode::Host);

        // Partial Host A chunk was cleared; pushing chunk 1/3 of old transfer 77 must not assemble.
        assert!(peer_b
            .bootstrap_assembler
            .push_chunk(77, "winter_town", 1, 3, vec![5, 6])
            .unwrap()
            .is_none());

        // Cutscene vote: with Host A evicted and remaining peers [0 (promoted B), 2 (Guest C)] BOTH
        // having voted, Unanimous consensus commits immediately & queues ExecuteNativeCutsceneSkip!
        assert!(peer_b
            .pending_cmds
            .iter()
            .any(|c| matches!(c, PendingCoopCmd::ExecuteNativeCutsceneSkip)));

        // --- Migration 2 (Chained A -> B -> C): Guest C survives B's crash and becomes Host C ---
        sync::set_active_guest_cache(host_b_sid, &promoted_cid, &format!("Coop/{promoted_cid}"));
        let mut peer_c = CoopUiState::default();
        peer_c.test_isolated_sync = true;
        peer_c.test_save_dir = Some(base.clone());
        peer_c.active_host_steam_id = host_a_sid;
        peer_c.known_peer_names.insert(0, "HostA".to_string());
        peer_c.known_peer_names.insert(1, "HostB".to_string());
        peer_c.guest_bootstrap_pending = true;
        // First migration (A -> B): Peer C remains Guest, clears stale caches & updates active_host_steam_id.
        peer_c.handle_host_migrated(host_b_sid, false, None);
        assert_eq!(peer_c.active_host_steam_id, host_b_sid);
        assert!(peer_c.known_peer_names.is_empty());
        assert!(peer_c.guest_bootstrap_pending);

        // Second migration (B -> C): Peer C promoted to Host C!
        peer_c.handle_host_migrated(host_c_sid, true, None);
        assert_eq!(peer_c.active_host_steam_id, host_c_sid);
        assert!(!peer_c.guest_bootstrap_pending);
        let cid_c = peer_c
            .test_promoted_campaign
            .clone()
            .expect("Chained B -> C migration must promote Host C cleanly");
        assert!(base.join("Coop").join(&cid_c).join("MasterSaveData.sav").is_file());

        // Stock solo save MUST remain 100% byte-identical!
        assert_eq!(fs::read(base.join("user_0.sav")).unwrap(), solo_bytes);
        let _ = sync::leave_coop_campaign(None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn t3_ui_solo_warm_invite_prompts_isolates_before_join_and_holds_packets_until_bootstrap() {
        let _guard = COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _ = sync::leave_coop_campaign(None);

        let base = std::env::temp_dir().join(format!(
            "lutt_ui_t3_solo_invite_{}_{}",
            std::process::id(),
            sync::catalog::now_unix_ms()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let solo_bytes = test_make_user_sav("Suburb01Edit", 100.0, 0.9);
        fs::write(base.join("user_0.sav"), &solo_bytes).unwrap();

        let mut st = CoopUiState::default();
        st.test_isolated_sync = true;
        st.test_save_dir = Some(base.clone());
        // Playing Solo in-world (main menu is NOT mounted, not in co-op session, COOP_SAVE_ACTIVE == false).
        st.main_menu.main_menu_detected = false;
        assert!(!st.transport.is_in_session());
        assert!(!sync::is_coop_save_active());

        // 1. Steam invite arrives while in-world Solo -> MUST prompt confirm (never bypass silently!).
        let friend_sid = 76561198000000099u64;
        let lobby_id = 109775241000000042u64;
        st.handle_lobby_join_requested(lobby_id, friend_sid, None);
        assert!(
            matches!(
                st.pending_confirm,
                Some(ConfirmPromptAction::JoinWarmInvite {
                    lobby_id: lid,
                    friend_steam_id: fsid,
                    ..
                }) if lid == lobby_id && fsid == friend_sid
            ),
            "in-world Solo warm invite MUST prompt confirm, got: {:?}",
            st.pending_confirm
        );
        assert!(!sync::is_coop_save_active(), "confirm cancel/wait must not activate isolation early");

        // 2. User accepts prompt -> fail-closed guest pending isolation activates BEFORE join!
        st.handle_confirm_answer(true, None);
        assert!(
            sync::is_coop_save_active(),
            "COOP_SAVE_ACTIVE must engage BEFORE transport join / GAMEPLAY_IN_SESSION"
        );
        assert_eq!(sync::status_snapshot().mode, sync::CoopSaveMode::GuestCache);
        assert!(st.guest_bootstrap_pending);

        // 3. Gameplay mutation packets arriving before SaveBundleChunk finishes are HELD, never applied.
        st.route_incoming_gameplay_packet(
            None,
            HOST_PEER_ID,
            NetMessage::CheerSync {
                location_id: "Suburb01".to_string(),
                fraction: 0.75,
                visible: true,
            },
        );
        st.route_incoming_gameplay_packet(
            None,
            HOST_PEER_ID,
            NetMessage::CutsceneStart {
                location_id: "Suburb01".to_string(),
                seq_name: "LS_01a_ArrivingHome".to_string(),
                skippable: true,
            },
        );
        assert_eq!(st.held_pre_bootstrap_packets.len(), 2);
        assert!(
            !st.cutscene_vote.is_active(),
            "held pre-bootstrap CutsceneStart must NOT activate until bootstrap unpack finishes"
        );

        // 4. Once SaveBundleChunk completes unpack, pending hold clears & held packets replay cleanly!
        let host_slot_dir = base.join("Coop").join("host_live_slot");
        fs::create_dir_all(&host_slot_dir).unwrap();
        fs::write(host_slot_dir.join("MasterSaveData.sav"), test_make_master_sav()).unwrap();
        fs::write(
            host_slot_dir.join("user_0.sav"),
            test_make_user_sav("Suburb01Edit", 50.0, 0.2),
        )
        .unwrap();
        let zstd_bytes = sync::pack_bootstrap_bundle_in(&base, "host_live_slot").unwrap();
        let unpacked = st
            .unpack_received_bootstrap_bundle(friend_sid, "host_live_slot", &zstd_bytes)
            .expect("bootstrap bundle unpack");
        assert!(unpacked.user_options_grafted);
        st.guest_bootstrap_pending = false;
        let held: Vec<(PeerId, NetMessage)> = st.held_pre_bootstrap_packets.drain(..).collect();
        for (hfrom, hmsg) in held {
            st.dispatch_gameplay_packet(None, hfrom, hmsg);
        }
        assert!(st.held_pre_bootstrap_packets.is_empty());
        assert!(
            st.cutscene_vote.is_active(),
            "held CutsceneStart must replay cleanly once bootstrap unpack completes"
        );

        // 5. Stock solo save remains 100% byte-identical.
        assert_eq!(fs::read(base.join("user_0.sav")).unwrap(), solo_bytes);
        let _ = sync::leave_coop_campaign(None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn t8_ui_loading_screen_mutation_gate_and_pause_close_flush() {
        let _guard = COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!should_allow_ui_mutation(true));
        assert!(should_allow_ui_mutation(false));

        let before_flushes = crate::input::accessibility::snapshot().flush_pressed_keys_calls;
        let _ = rpc_close_pause_modal().unwrap();
        let after_flushes = crate::input::accessibility::snapshot().flush_pressed_keys_calls;
        assert!(
            after_flushes > before_flushes,
            "closing Pause Co-op modal must invoke FlushPressedKeys (`UE-203642`)"
        );
    }

    #[test]
    fn t4_ui_and_t7_ui_coop_ui_state_sanitizes_hostile_names_and_nan_dt() {
        let mut st = CoopUiState::default();
        st.test_isolated_sync = true;
        // Hostile RTL override + control + 255-char peer name stored & resolved safely
        let hostile_name = format!("\u{202E}\u{2067}町の灯り👨\u{200D}👩\u{200D}👧\u{200D}👦\x00\n{}", "X".repeat(240));
        st.known_peer_names.insert(2, hostile_name.clone());
        let resolved = st.resolve_peer_display_name(2, 0);
        assert!(!resolved.contains('\u{202E}'));
        assert!(!resolved.contains('\u{2067}'));
        assert!(!resolved.contains('\x00'));
        assert!(!resolved.contains('\n'));
        assert!(resolved.chars().count() <= MAX_TOAST_NAME_CHARS);

        // Local LAN name sanitization also strips bidi/control chars and bounds length
        st.local_lan_name = Some("\u{202E}\u{200F}\x1B\tCozyHost".to_string());
        assert_eq!(st.resolved_local_display_name(), "CozyHost");

        // NaN / Inf / negative delta_seconds never poison UI timers
        for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0] {
            let dt = sync::sanitize_dt(bad_dt, 0.25);
            assert_eq!(dt, 0.0);
            st.bootstrap_retry_cooldown_secs = (st.bootstrap_retry_cooldown_secs - dt).max(0.0);
            st.scan_cooldown_secs -= dt;
            assert!(st.bootstrap_retry_cooldown_secs.is_finite());
            assert!(st.scan_cooldown_secs.is_finite());
        }
    }

    #[test]
    fn host_migration_promoted_host_defaults_lobby_privacy_to_private() {
        let _guard = COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());

        // Promoted Host switches Public -> Private immediately on migration.
        let mut promoted_public = CoopUiState::default();
        promoted_public.test_isolated_sync = true;
        promoted_public.config.lobby_privacy = LobbyPrivacy::Public;
        promoted_public.handle_host_migrated(76561198000001234, true, None);
        assert_eq!(promoted_public.config.lobby_privacy, LobbyPrivacy::Private);

        // Promoted Host switches FriendsOnly -> Private as well.
        let mut promoted_friends = CoopUiState::default();
        promoted_friends.test_isolated_sync = true;
        promoted_friends.config.lobby_privacy = LobbyPrivacy::FriendsOnly;
        promoted_friends.handle_host_migrated(76561198000001235, true, None);
        assert_eq!(promoted_friends.config.lobby_privacy, LobbyPrivacy::Private);

        // Remaining Guest leaves its local config privacy untouched until Host broadcasts config.
        let mut guest = CoopUiState::default();
        guest.test_isolated_sync = true;
        guest.config.lobby_privacy = LobbyPrivacy::Public;
        guest.handle_host_migrated(76561198000001234, false, None);
        assert_eq!(guest.config.lobby_privacy, LobbyPrivacy::Public);
    }

    #[test]
    fn sandbox_tab_gating_mod_toggle_admin_sync_and_pause_nametags() {
        let _guard = COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());

        // 1. Host preview roster: authorized for Sandbox, can toggle Guest Peer 2 MOD ON/OFF.
        let mut host = CoopUiState::default();
        host.test_isolated_sync = true;
        host.preview_roster = Some(vec![
            RosterPlayerView {
                peer_id: HOST_PEER_ID,
                steam_id: 1001,
                display_name: "HostBean".to_string(),
                is_host: true,
                is_local: true,
                is_mod: false,
                ping_ms: Some(0),
                zone: "Suburb01".to_string(),
                ready: true,
                avatar_rgba: None,
            },
            RosterPlayerView {
                peer_id: 2,
                steam_id: 1002,
                display_name: "Clara".to_string(),
                is_host: false,
                is_local: false,
                is_mod: false,
                ping_ms: Some(25),
                zone: "Suburb01".to_string(),
                ready: true,
                avatar_rgba: None,
            },
        ]);
        assert!(host.local_is_sandbox_authorized());
        host.handle_widget_click(CoopWidgetRole::PauseTab(PauseCoopTab::Sandbox), None);
        assert_eq!(host.pause_modal.active_tab, PauseCoopTab::Sandbox);

        host.handle_widget_click(CoopWidgetRole::PauseToggleMod(2), None);
        assert!(host.admin_peers.contains(&2));
        assert!(host.preview_roster.as_ref().unwrap()[1].is_mod);
        assert!(host.status_banner.contains("Promoted Clara to Moderator!"));

        host.handle_widget_click(CoopWidgetRole::PauseToggleMod(2), None);
        assert!(!host.admin_peers.contains(&2));
        assert!(!host.preview_roster.as_ref().unwrap()[1].is_mod);
        assert!(host.status_banner.contains("Removed Moderator from Clara"));

        // Host sandbox toggles update local state and SessionConfig cleanly.
        host.handle_widget_click(CoopWidgetRole::SandboxToggleFreeShopping, None);
        host.handle_widget_click(CoopWidgetRole::SandboxToggleUnlimitedLights, None);
        host.handle_widget_click(CoopWidgetRole::SandboxCycleMoveSpeed, None);
        host.handle_widget_click(CoopWidgetRole::SandboxSetTimeOfDay(TimeOfDayPreset::Night), None);
        let scfg = host.current_session_config();
        assert!(scfg.free_shopping);
        assert!(scfg.unlimited_lights);
        assert_eq!(scfg.move_speed_pct, 150);
        assert_eq!(scfg.time_of_day, TimeOfDayPreset::Night);

        // Unauthorized Guest Peer 2 clicking SandboxSetTimeOfDay is rejected locally.
        let mut unauth = CoopUiState::default();
        unauth.test_isolated_sync = true;
        unauth.local_peer_id_override = Some(2);
        unauth.handle_widget_click(CoopWidgetRole::SandboxSetTimeOfDay(TimeOfDayPreset::Day), None);
        assert_eq!(unauth.time_of_day, TimeOfDayPreset::Auto);
        assert!(unauth.status_banner.contains("Host or Moderator"));

        // Leave session resets all sandbox state & admin_peers cleanly.
        host.admin_peers.insert(2);
        host.leave_session_internal(None);
        assert!(host.admin_peers.is_empty());
        assert!(!host.free_shopping);
        assert!(!host.unlimited_lights);
        assert_eq!(host.move_speed_pct, MIN_MOVE_SPEED_PCT);
        assert_eq!(host.time_of_day, TimeOfDayPreset::Auto);

        // 2. Guest: regular Guest blocked from Sandbox -> promoted via AdminPermissionsSync -> demoted clamps tab back to Session.
        let mut guest = CoopUiState::default();
        guest.test_isolated_sync = true;
        guest.local_peer_id_override = Some(2);
        guest.preview_roster = Some(vec![
            RosterPlayerView {
                peer_id: HOST_PEER_ID,
                steam_id: 1001,
                display_name: "HostBean".to_string(),
                is_host: true,
                is_local: false,
                is_mod: false,
                ping_ms: Some(18),
                zone: "Suburb01".to_string(),
                ready: true,
                avatar_rgba: None,
            },
            RosterPlayerView {
                peer_id: 2,
                steam_id: 1002,
                display_name: "Clara".to_string(),
                is_host: false,
                is_local: true,
                is_mod: false,
                ping_ms: Some(0),
                zone: "Suburb01".to_string(),
                ready: true,
                avatar_rgba: None,
            },
        ]);
        assert!(!guest.local_is_sandbox_authorized());
        guest.handle_widget_click(CoopWidgetRole::PauseTab(PauseCoopTab::Sandbox), None);
        assert_eq!(guest.pause_modal.active_tab, PauseCoopTab::Session);

        // Promote Guest 2 via AdminPermissionsSync -> unlocks Sandbox tab + promotion toast.
        guest.apply_admin_permissions_sync(vec![2]);
        assert!(guest.local_is_sandbox_authorized());
        guest.handle_widget_click(CoopWidgetRole::PauseTab(PauseCoopTab::Sandbox), None);
        assert_eq!(guest.pause_modal.active_tab, PauseCoopTab::Sandbox);

        // Demote Guest 2 via AdminPermissionsSync -> clamps active_tab back to Session!
        guest.apply_admin_permissions_sync(vec![]);
        assert!(!guest.local_is_sandbox_authorized());
        assert_eq!(guest.pause_modal.active_tab, PauseCoopTab::Session);

        // 3. Pause menu open hides nametags immediately and closing Pause restores them.
        guest.nametags.set_entries(vec![NametagEntry {
            peer_id: HOST_PEER_ID,
            display_name: "HostBean".to_string(),
            zone: "Suburb01".to_string(),
            world_pos: [0.0, 0.0, 200.0],
            is_host: true,
            screen_override: Some([800.0, 320.0]),
            projected_screen: None,
            visible: false,
        }]);
        guest.pause_modal.pause_menu_detected = false;
        guest.pause_modal.modal_open = false;
        guest.nametags.tick(None, true, false, false, false, guest.is_pause_or_modal_active());
        assert_eq!(guest.nametags.snapshot(true, false, false, false, guest.is_pause_or_modal_active()).visible_count, 1);

        guest.pause_modal.pause_menu_detected = true;
        guest.nametags.tick(None, true, false, false, false, guest.is_pause_or_modal_active());
        assert_eq!(guest.nametags.snapshot(true, false, false, false, guest.is_pause_or_modal_active()).visible_count, 0);

        guest.pause_modal.pause_menu_detected = false;
        guest.nametags.tick(None, true, false, false, false, guest.is_pause_or_modal_active());
        assert_eq!(guest.nametags.snapshot(true, false, false, false, guest.is_pause_or_modal_active()).visible_count, 1);
    }

    #[test]
    fn click_deduplicator_suppresses_double_dispatch_and_allows_intentional_clicks() {
        let mut dedup = ClickDeduplicator::default();
        // First click on widget #42 accepted.
        assert!(dedup.should_accept(42, 100, 10_000));
        // Duplicate BP_OnClicked in same tick (0ms later) rejected.
        assert!(!dedup.should_accept(42, 100, 10_000));
        // Bounce within 80ms window on next tick also rejected.
        assert!(!dedup.should_accept(42, 101, 10_050));
        // Intentional second click >= 80ms later on a newer tick accepted.
        assert!(dedup.should_accept(42, 110, 10_090));
        // Click on a different widget immediately accepted even on the same tick.
        assert!(dedup.should_accept(99, 110, 10_090));
        // Duplicate on widget #99 suppressed.
        assert!(!dedup.should_accept(99, 110, 10_091));
    }

    #[test]
    fn delete_coop_slot_confirm_cancel_active_guard_and_last_slot_cleanup() {
        let tmp = std::env::temp_dir().join(format!(
            "lutt_delete_slot_test_{}",
            sync::catalog::now_unix_ms()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let s1 = sync::create_slot_in(&tmp, "slot_alpha", "Alpha Town", 1001).unwrap();
        let s2 = sync::create_slot_in(&tmp, "slot_beta", "Beta Town", 1001).unwrap();

        let mut st = CoopUiState::default();
        st.test_isolated_sync = true;
        st.test_save_dir = Some(tmp.clone());
        st.selected_slot_id = Some(s1.campaign_id.clone());
        st.config.active_coop_slot = Some(s1.campaign_id.clone());

        // 1. Deleting the currently loaded active slot is blocked cleanly before opening a prompt.
        st.test_active_campaign = Some(s1.campaign_id.clone());
        st.transport
            .host_lan(LanHostConfig {
                bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
                beacon_port: 0,
                host_name: "Host".to_string(),
                host_steam_id: 1001,
                zone_name: "TutHome".to_string(),
                max_players: 4,
                enable_beacon: false,
                ..LanHostConfig::default()
            })
            .unwrap();
        st.handle_widget_click(CoopWidgetRole::MainDeleteSlot(s1.campaign_id.clone()), None);
        assert!(st.pending_confirm.is_none());
        assert!(st.status_banner.contains("active co-op save slot"));
        st.transport.shutdown();
        st.test_active_campaign = None;

        // 2. Delete -> Cancel leaves both slots intact and clears pending_confirm.
        st.handle_widget_click(CoopWidgetRole::MainDeleteSlot(s1.campaign_id.clone()), None);
        assert_eq!(
            st.pending_confirm,
            Some(ConfirmPromptAction::DeleteCoopSlot(s1.campaign_id.clone()))
        );
        assert!(!is_role_allowed_during_confirm(&CoopWidgetRole::MainCloneSoloSlot));
        assert!(is_role_allowed_during_confirm(&CoopWidgetRole::ConfirmPromptYes));
        assert!(is_role_allowed_during_confirm(&CoopWidgetRole::ConfirmPromptNo));
        st.handle_confirm_answer(false, None);
        assert!(st.pending_confirm.is_none());
        assert_eq!(sync::list_slots_in(&tmp).unwrap().len(), 2);

        // 3. Delete -> Confirm removes slot_alpha and advances selection + config to slot_beta.
        st.handle_widget_click(CoopWidgetRole::MainDeleteSlot(s1.campaign_id.clone()), None);
        st.handle_confirm_answer(true, None);
        assert!(st.pending_confirm.is_none());
        assert_eq!(sync::list_slots_in(&tmp).unwrap().len(), 1);
        assert_eq!(st.selected_slot_id.as_deref(), Some(s2.campaign_id.as_str()));
        assert_eq!(
            st.config.active_coop_slot.as_deref(),
            Some(s2.campaign_id.as_str())
        );

        // 4. Deleting the final remaining slot clears both selected_slot_id and config.active_coop_slot.
        st.handle_widget_click(CoopWidgetRole::MainDeleteSlot(s2.campaign_id.clone()), None);
        st.handle_confirm_answer(true, None);
        assert!(sync::list_slots_in(&tmp).unwrap().is_empty());
        assert_eq!(st.selected_slot_id, None);
        assert_eq!(st.config.active_coop_slot, None);
        assert_eq!(
            resolve_selected_slot_id(
                Some("slot_alpha"),
                Some("slot_beta"),
                &sync::list_slots_in(&tmp).unwrap()
            ),
            None
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn role_click_queries_cover_sandbox_mod_and_browse_buttons() {
        assert!(role_matches_click_query(&CoopWidgetRole::PauseToggleMod(2), "pause_toggle_mod", None));
        assert!(role_matches_click_query(&CoopWidgetRole::PauseToggleMod(2), "pause_toggle_mod", Some("2")));
        assert!(!role_matches_click_query(&CoopWidgetRole::PauseToggleMod(2), "pause_toggle_mod", Some("3")));
        assert!(role_matches_click_query(&CoopWidgetRole::SandboxGrantCoins(1000), "sandbox_grant_coins", Some("1000")));
        assert!(!role_matches_click_query(&CoopWidgetRole::SandboxGrantCoins(100), "sandbox_grant_coins", Some("1000")));
        assert!(role_matches_click_query(&CoopWidgetRole::SandboxToggleUnlimitedLights, "sandbox_unlimited_lights", None));
        assert!(role_matches_click_query(&CoopWidgetRole::PauseCycleFlightMode, "pause_flight", None));
        assert!(role_matches_click_query(&CoopWidgetRole::PauseCycleFlightMode, "settings_flight", None));
        assert!(role_matches_click_query(&CoopWidgetRole::PauseCycleFlightMode, "sandbox_flight", None));
        assert!(role_matches_click_query(&CoopWidgetRole::SandboxUnlockAllDecorations, "sandbox_unlock_decorations", None));
        assert!(role_matches_click_query(&CoopWidgetRole::SandboxUnlockAllOutfits, "sandbox_unlock_outfits", None));
        assert!(role_matches_click_query(
            &CoopWidgetRole::SandboxSetTimeOfDay(TimeOfDayPreset::Snowy),
            "sandbox_tod",
            Some("snowy"),
        ));
        assert!(role_matches_click_query(
            &CoopWidgetRole::MainJoinLanAddr("127.0.0.1:27777".to_string()),
            "join_lan_addr",
            None,
        ));
    }

    #[test]
    fn guest_auto_enter_queues_on_host_start_and_clears_on_leave() {
        let mut st = CoopUiState::default();
        st.test_isolated_sync = true;
        st.main_menu.main_menu_detected = true;
        st.pending_guest_world_entry = Some(Some("TutHome".to_string()));
        st.guest_bootstrap_files_count = 3;
        st.guest_world_entry_triggered = true;
        assert_eq!(st.pending_guest_world_entry, Some(Some("TutHome".to_string())));
        st.leave_session_internal(None);
        assert_eq!(st.pending_guest_world_entry, None);
        assert_eq!(st.guest_bootstrap_files_count, 0);
        assert!(!st.guest_world_entry_triggered);
    }

    #[test]
    fn lan_port_input_validation_persistence_host_bind_and_bare_ip_join() {
        assert_eq!(parse_lan_port_input("1"), Ok(1));
        assert_eq!(parse_lan_port_input(" 27777 "), Ok(27777));
        assert_eq!(parse_lan_port_input("28000"), Ok(28000));
        assert_eq!(parse_lan_port_input("65535"), Ok(65535));
        for bad in ["0", "65536", "-1", "", "abc"] {
            assert!(parse_lan_port_input(bad).is_err(), "expected err for {bad:?}");
        }

        assert_eq!(
            parse_direct_lan_target("127.0.0.1", 28777),
            Some("127.0.0.1:28777".parse().unwrap())
        );
        assert_eq!(
            parse_direct_lan_target("127.0.0.1:29000", 28777),
            Some("127.0.0.1:29000".parse().unwrap())
        );
        assert_eq!(parse_direct_lan_target("936QKJ", 28777), None);

        let dir = std::env::temp_dir().join(format!(
            "lutt_lan_port_test_{}_{}",
            std::process::id(),
            sync::catalog::now_unix_ms()
        ));
        let cfg_path = coop_config_path(&dir);

        let free_port = {
            let sock = std::net::UdpSocket::bind("0.0.0.0:0").expect("bind free port");
            sock.local_addr().unwrap().port()
        };
        let port_str = free_port.to_string();

        let mut st = CoopUiState::default();
        st.test_isolated_sync = true;
        st.test_save_dir = Some(dir.clone());
        st.config_path = Some(cfg_path.clone());
        st.host_transport = HostTransportChoice::LanDirectIp;
        st.transport.set_force_lan(true);

        // Invalid ports must block hosting without leaving a live LAN session.
        for bad in ["99999", "0"] {
            st.lan_port_input = bad.to_string();
            st.handle_widget_click(CoopWidgetRole::MainCreateLobby, None);
            assert!(st.active_lan_endpoint.is_none(), "invalid port {bad} must not bind");
            assert!(st.status_banner.contains("1 to 65535"), "unexpected banner: {}", st.status_banner);
        }

        // Valid custom port persists to config.toml and binds that exact port.
        st.lan_port_input = port_str.clone();
        st.handle_widget_click(CoopWidgetRole::MainCreateLobby, None);
        let ep = st.active_lan_endpoint.clone().expect("LAN host endpoint");
        assert!(ep.ends_with(&format!(":{free_port}")), "expected port {free_port} in {ep}");
        let loaded = load_or_create_coop_config(&cfg_path);
        assert_eq!(loaded.lan_port, free_port);

        st.leave_session_internal(None);
        let _ = fs::remove_dir_all(&dir);
    }
}
