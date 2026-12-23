//! In-DLL Co-op Save Isolation and Shared-Campaign Gameplay Sync Coordinator.
//!
//! Wires all 6 gameplay sync domains behind `gameplay_state_lock()`:
//! - `outfits`: 36-item Body/Neck/Head clothing (`CL_*` + `CI_*` + `PDA_CL_*`) + 3 custom color slots + palette.
//! - `proxies`: Safe deferred 2..8p `BP_HolidayCharacter_C` proxies, 20-30Hz kinematics/AnimBP,
//!   held items, cosmetic bike, bounce pad FX, optional Head-Bounce, live nametag positions.
//! - `decorations`: All 66 `DS_*` styles (incl. Gold Tinsel & 3 `ValentinesLunar`), `ZoneDecDag`, cables/Neon/
//!   Tinsel/Icicles, cross-player `CommandPattern` Undo Guard, zstd `ZoneSnapshot` catch-up.
//! - `progression`: Host-authoritative `UI_CheerMeter_v2`, `CoinLedgerCrdt`, Host-serialized 5-shop
//!   arbitration + peer unlock toasts, deduplicated `CompletedFlags`/`UnlockedLocations`.
//! - `streaming`: `00_MasterLevel1` 21-location split-map tracking, `FreeRoam`/`FollowHost`/Warp,
//!   `TutHome` map lock + Chuck barn + `BP_AnimObject_GarageDoor_C`, `enter_world_from_menu`.
//! - `cinematics`: Spatial NPC voice relay (<=1500cm, 0 remote post-convo actions), 15 story `LS_*`
//!   + Bink sync, 800ms Ready Barrier + Wwise-safe drift, `UI_SkipCutsceneOverlay` Vote-to-Skip.
//!
//! Lock order: always acquire `ui::state_lock` before `sync::gameplay_state_lock`.

pub mod bootstrap_bundle;
pub mod catalog;
pub mod cinematics;
pub mod decorations;
pub mod flight;
pub mod gvas_options;
pub mod outfits;
pub mod progression;
pub mod proxies;
pub mod save_isolation;
pub mod streaming;
pub mod time_of_day;
pub mod ue_hooks;

#[cfg(test)]
mod tests;

pub use save_isolation::*;

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

use lutt_protocol::messages::{
    AdjustmentRawData, AnimMontageId, CheatAction, DecorationRecord, HeldItemKind, NetMessage,
    OutfitSlot, PeerLoadState, PurchaseKind, TimeOfDayPreset, TravelMode, TutBarnStageKind,
    UserAdjustmentType,
};
use lutt_protocol::{clamp_move_speed_pct, Guid, PeerId, HOST_PEER_ID, MIN_MOVE_SPEED_PCT};
use lutt_ue5::{fname_from_str, EFindName, EngineGlobals, UObject};
use serde::Serialize;

use crate::sync::cinematics::{CinematicsSyncManager, CinematicsSyncSnapshot, CutsceneUiCommand};
use crate::sync::decorations::{DecorationSyncManager, DecorationSyncSnapshot};
use crate::sync::outfits::{OutfitSyncManager, OutfitSyncSnapshot};
use crate::sync::progression::{ProgressionSyncManager, ProgressionSyncSnapshot};
use crate::sync::proxies::{ProxyNametagPos, ProxySyncManager, ProxySyncSnapshot};
use crate::sync::streaming::{StreamingSyncManager, StreamingSyncSnapshot, WarpActionResult};
use crate::sync::time_of_day::{TimeOfDaySyncManager, TimeOfDaySyncSnapshot};

static GAMEPLAY_GLOBALS: OnceLock<&'static EngineGlobals> = OnceLock::new();
static GAMEPLAY_STATE: OnceLock<Mutex<GameplaySyncState>> = OnceLock::new();
static GAMEPLAY_IN_SESSION: AtomicBool = AtomicBool::new(false);
static HAS_ACTIVE_PROXIES: AtomicBool = AtomicBool::new(false);
static LOCAL_LOADING_SCREEN: AtomicBool = AtomicBool::new(false);

/// Fast lock-free check used by UI ProcessEvent hooks to avoid spawning cutscene vote overlays
/// while a level transition / loading screen is active.
#[inline]
pub fn is_local_loading_screen() -> bool {
    LOCAL_LOADING_SCREEN.load(Ordering::Acquire)
}

/// Sanitizes tick delta-seconds against `NaN`, `Inf`, and negative spikes.
#[inline]
pub fn sanitize_dt(dt: f32, max: f32) -> f32 {
    if dt.is_finite() && max.is_finite() && max >= 0.0 {
        dt.clamp(0.0, max)
    } else {
        0.0
    }
}

/// Returns true when the local player is inside a playable world location (not main menu / empty).
pub fn is_in_playable_world() -> bool {
    gameplay_state_lock()
        .lock()
        .ok()
        .map(|st| streaming::is_playable_zone(st.streaming.local_location_id()))
        .unwrap_or(false)
}

/// Updates the local player's Starlight Flight mode (persisted in `CoopConfig.flight_mode`).
/// Applies in solo and co-op sessions alike without resetting on disconnect.
pub fn set_local_flight_mode(mode: lutt_protocol::messages::FlightMode) {
    let g = GAMEPLAY_GLOBALS.get().copied();
    if let Ok(mut st) = gameplay_state_lock().lock() {
        st.proxies.set_local_flight_mode(mode, g);
    }
}

/// Returns the local player's currently configured Starlight Flight mode.
pub fn local_flight_mode() -> lutt_protocol::messages::FlightMode {
    gameplay_state_lock()
        .lock()
        .map(|st| st.proxies.local_flight_mode())
        .unwrap_or_default()
}

/// Queues a local Starlight Flight toggle (`None` toggles, `Some(true)` engages when flight is
/// enabled, `Some(false)` disengages). Returns whether local flight mode is currently enabled.
pub fn request_toggle_local_flight(enable: Option<bool>) -> bool {
    gameplay_state_lock()
        .lock()
        .map(|mut st| st.proxies.request_toggle_local_flight(enable))
        .unwrap_or(false)
}

/// Returns true while the local character is actively flying.
pub fn is_local_flying() -> bool {
    gameplay_state_lock()
        .lock()
        .map(|st| st.proxies.is_local_flying())
        .unwrap_or(false)
}

/// Returns `(is_flying, is_boosting, active_local_sparkles)` for the local character.
pub fn local_flight_stats() -> (bool, bool, usize) {
    gameplay_state_lock()
        .lock()
        .map(|st| st.proxies.local_flight_stats())
        .unwrap_or((false, false, 0))
}

/// UE5 `UFunction` names intercepted across the 6 gameplay sync domains.
/// Resolved into `FName` comparison indices on tick for a zero-allocation `ProcessEvent` hot path.
const GAMEPLAY_HOOK_NAMES: &[&str] = &[
    // Streaming & TutHome (0..15)
    "ChangeLevelEvent",
    "BeginLoadingFromConfig",
    "AllDecorationsLoaded",
    "AllDecorationsLoaded__DelegateSignature",
    "LoadingFinishedDispatcher",
    "LoadingFinishedDispatcher__DelegateSignature",
    "FastTravel",
    "MapLocationPressed",
    "LocationButtonPressed",
    "Interactable_DoneInBarn",
    "PromptAnswered",
    "PlayCinematicSequence",
    "Interact",
    "ToggleDoor",
    "OpenDoor",
    // Cinematics & Spatial Voice (15..20)
    "CharacterInteracted",
    "ExecutePostConvoActionsFromConfig",
    "PlayDialogueFromID",
    "Construct",
    "OnCutsceneFinished",
    "OnFinished",
    // Proxies & AnimBP & Bounce (21..29)
    "ReceiveTick",
    "PossessPawn",
    "ReceivePossessed",
    "RegisterCharacter",
    "RegisterClothingManagerComponent",
    "Montage_Play",
    "PlayAnimMontage",
    "VisualMeshBounceAnim",
    // Outfits & Wardrobe (29..39)
    "ChangeSectionColor",
    "ClearSelfSlotClothingItem",
    "ClothingCustomizationChanged",
    "ClothingItemChanged",
    "Destruct",
    "OnClosed",
    "OnOpened",
    "SetClothingItem",
    "SetSelfSlotClothingItem",
    "SetVisibility",
    // Decorations (39..45)
    "SpawnAndRegisterDecorationV2",
    "UpdateDecorationInfo",
    "UpdateDecorationStyle",
    "SwapDecoration",
    "AddDecUserAdjustment",
    "DestroyDecoration",
    // Progression (45..57)
    "AddCompletedFlag",
    "AddOwnedClothingItem",
    "AddOwnedDecoration",
    "AddUnlockedLocation",
    "CoinCollected",
    "CoinPickupTimeline__FinishedFunc",
    "FullCheerReachedDispatcher",
    "FullCheerReachedDispatcher__DelegateSignature",
    "MarkHasPlayedCinematic",
    "MarkLocationComplete",
    "OnCoinCollected",
    "RemoveCoins",
    // Pause-during-cutscene recovery (idx 57)
    "SetGamePaused",
    // Decoration actor post-attach hooks (idx 58..60)
    "UpdateDecorationInfoInManager",
    "SetAttachmentFinalized",
];

static GAMEPLAY_HOOK_IDS: [AtomicU32; 60] = [const { AtomicU32::new(0) }; 60];

fn refresh_gameplay_fname_cache(g: &EngineGlobals) {
    for (idx, name) in GAMEPLAY_HOOK_NAMES.iter().enumerate() {
        if GAMEPLAY_HOOK_IDS[idx].load(Ordering::Relaxed) == 0 {
            if let Ok(fnm) = unsafe { fname_from_str(g, name, EFindName::Find) } {
                if fnm.comparison_index != 0 {
                    GAMEPLAY_HOOK_IDS[idx].store(fnm.comparison_index, Ordering::Release);
                }
            }
        }
    }
}

fn lookup_cached_hook_name(fn_id: u32) -> Option<(usize, &'static str)> {
    for (idx, slot) in GAMEPLAY_HOOK_IDS.iter().enumerate() {
        if slot.load(Ordering::Relaxed) == fn_id {
            return Some((idx, GAMEPLAY_HOOK_NAMES[idx]));
        }
    }
    None
}

/// Config-mutation patch returned by `execute_sandbox_cheat` when a toggle/slider changed
/// so the Host UI layer can persist the fields into `SessionConfig` and broadcast `SessionConfigSync`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SandboxConfigPatch {
    pub free_shopping: Option<bool>,
    pub unlimited_lights: Option<bool>,
    pub move_speed_pct: Option<u16>,
    pub time_of_day: Option<TimeOfDayPreset>,
}

/// Read-only snapshot of Host/Moderator sandbox state & telemetry.
#[derive(Debug, Clone, Serialize)]
pub struct SandboxSyncSnapshot {
    pub admin_peers: Vec<PeerId>,
    pub free_shopping: bool,
    pub unlimited_lights: bool,
    pub move_speed_pct: u16,
    pub time_of_day: TimeOfDayPreset,
    pub active_lighting_level: Option<String>,
    pub loaded_lighting_levels: Vec<String>,
    pub loaded_lighting_count: usize,
    pub time_of_day_state: TimeOfDaySyncSnapshot,
    pub rejected_cheat_reqs: u64,
    pub executed_cheat_reqs: u64,
    pub summon_warps_received: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GameplaySyncSnapshot {
    pub in_session: bool,
    pub is_host: bool,
    pub local_peer_id: PeerId,
    pub travel_mode: TravelMode,
    pub head_bounce_enabled: bool,
    pub connected_peers: Vec<PeerId>,
    pub sandbox: SandboxSyncSnapshot,
    pub proxies: ProxySyncSnapshot,
    pub outfits: OutfitSyncSnapshot,
    pub decorations: DecorationSyncSnapshot,
    pub progression: ProgressionSyncSnapshot,
    pub streaming: StreamingSyncSnapshot,
    pub cinematics: CinematicsSyncSnapshot,
}

#[derive(Debug, Default)]
pub struct GameplayTickOutput {
    pub local_location_id: String,
    pub local_loading: bool,
    pub peer_zones: HashMap<PeerId, (String, bool)>,
    pub nametag_positions: Vec<ProxyNametagPos>,
    pub cutscene_active: bool,
    pub cutscene_ui_cmds: Vec<CutsceneUiCommand>,
}

pub struct GameplaySyncState {
    in_session: bool,
    is_host: bool,
    local_peer_id: PeerId,
    travel_mode: TravelMode,
    head_bounce_enabled: bool,
    connected_peers: BTreeSet<PeerId>,
    admin_peers: BTreeSet<PeerId>,
    free_shopping: bool,
    unlimited_lights: bool,
    move_speed_pct: u16,
    rejected_cheat_reqs: u64,
    executed_cheat_reqs: u64,
    summon_warps_received: u64,
    pending_summon_warp: Option<(String, [f32; 3], f32)>,
    sandbox_pawn_reapply_cooldown: f32,
    fname_refresh_cooldown: f32,
    last_cutscene_hidden: bool,
    last_wardrobe_hidden: bool,
    game_paused: bool,
    pending_out_msgs: Vec<(Option<PeerId>, NetMessage)>,
    pending_toasts: Vec<(String, &'static str)>,
    pub outfits: OutfitSyncManager,
    pub proxies: ProxySyncManager,
    pub decorations: DecorationSyncManager,
    pub progression: ProgressionSyncManager,
    pub streaming: StreamingSyncManager,
    pub cinematics: CinematicsSyncManager,
    pub time_of_day: TimeOfDaySyncManager,
}

impl Default for GameplaySyncState {
    fn default() -> Self {
        Self {
            in_session: false,
            is_host: true,
            local_peer_id: HOST_PEER_ID,
            travel_mode: TravelMode::FreeRoam,
            head_bounce_enabled: true,
            connected_peers: BTreeSet::new(),
            admin_peers: BTreeSet::new(),
            free_shopping: false,
            unlimited_lights: false,
            move_speed_pct: MIN_MOVE_SPEED_PCT,
            rejected_cheat_reqs: 0,
            executed_cheat_reqs: 0,
            summon_warps_received: 0,
            pending_summon_warp: None,
            sandbox_pawn_reapply_cooldown: 0.0,
            fname_refresh_cooldown: 0.0,
            last_cutscene_hidden: false,
            last_wardrobe_hidden: false,
            game_paused: false,
            pending_out_msgs: Vec::new(),
            pending_toasts: Vec::new(),
            outfits: OutfitSyncManager::default(),
            proxies: ProxySyncManager::default(),
            decorations: DecorationSyncManager::default(),
            progression: ProgressionSyncManager::default(),
            streaming: StreamingSyncManager::default(),
            cinematics: CinematicsSyncManager::default(),
            time_of_day: TimeOfDaySyncManager::default(),
        }
    }
}

pub fn gameplay_state_lock() -> &'static Mutex<GameplaySyncState> {
    GAMEPLAY_STATE.get_or_init(|| Mutex::new(GameplaySyncState::default()))
}

/// Combined save-isolation and gameplay sync init (called from `boot.rs`).
pub fn init(globals: &'static EngineGlobals) {
    let _ = GAMEPLAY_GLOBALS.set(globals);
    ue_hooks::init(globals);
    refresh_gameplay_fname_cache(globals);
}

/// Combined save-isolation and gameplay sync shutdown (called from `boot.rs`).
pub fn shutdown() {
    let g = GAMEPLAY_GLOBALS.get().copied();
    GAMEPLAY_IN_SESSION.store(false, Ordering::Release);
    HAS_ACTIVE_PROXIES.store(false, Ordering::Release);
    if let Ok(mut st) = gameplay_state_lock().lock() {
        if let Some(g_ref) = g {
            let _ = proxies::apply_local_sandbox_pawn_mods(g_ref, MIN_MOVE_SPEED_PCT, false);
        }
        st.decorations.set_session_ue(g, false, true, HOST_PEER_ID);
        st.proxies.reset(g);
        st.outfits.reset();
        st.decorations.reset();
        st.progression.reset();
        st.streaming.reset();
        st.cinematics.reset();
        st.time_of_day.reset();
        st.last_cutscene_hidden = false;
        st.last_wardrobe_hidden = false;
        st.game_paused = false;
        st.connected_peers.clear();
        st.admin_peers.clear();
        st.free_shopping = false;
        st.unlimited_lights = false;
        st.move_speed_pct = MIN_MOVE_SPEED_PCT;
        st.rejected_cheat_reqs = 0;
        st.executed_cheat_reqs = 0;
        st.summon_warps_received = 0;
        st.pending_summon_warp = None;
        st.sandbox_pawn_reapply_cooldown = 0.0;
        st.pending_out_msgs.clear();
        st.pending_toasts.clear();
    }
    ue_hooks::shutdown();
}

/// Game-thread tick hook called from `boot.rs` (save-flush drain; full gameplay tick runs via
/// `tick_gameplay` from `ui::on_engine_tick` to preserve `ui::state_lock -> sync::gameplay_state_lock`).
pub fn on_engine_tick() {
    ue_hooks::on_engine_tick();
}

/// Combined save-isolation and gameplay `UObject::ProcessEvent` pre-hook.
/// Never acquires `ui::state_lock()` (strict lock-order safety).
pub fn on_process_event(obj: *mut c_void, func: *mut c_void, parms: *mut c_void) -> bool {
    // 1. Save isolation always runs first.
    if ue_hooks::on_process_event(obj, func, parms) {
        return true;
    }
    if obj.is_null() || func.is_null() {
        return false;
    }
    let Some(g) = GAMEPLAY_GLOBALS.get().copied() else {
        return false;
    };
    let func_obj = func as *mut UObject;
    let fn_id = unsafe { (*func_obj).name_private.comparison_index };
    if fn_id == 0 {
        return false;
    }
    let Some((idx, func_name)) = lookup_cached_hook_name(fn_id) else {
        return false;
    };

    let in_session = GAMEPLAY_IN_SESSION.load(Ordering::Relaxed);
    // Out of session, track only streaming zone transitions (indices 0..=6).
    if !in_session && idx > 6 {
        return false;
    }
    // Fast skip for `ReceiveTick` when no remote proxies exist.
    if func_name == "ReceiveTick" && !HAS_ACTIVE_PROXIES.load(Ordering::Relaxed) {
        return false;
    }

    let Ok(mut st) = gameplay_state_lock().try_lock() else {
        return false;
    };

    // Proxy safety filters (PossessPawn, ReceivePossessed, RegisterCharacter, RegisterClothingManagerComponent,
    // ReceiveTick, Montages, BouncePad) + remote proxy dialogue/interaction guards (`PlayDialogueFromID`, `CharacterInteracted`).
    if ((21..29).contains(&idx)
        || func_name == "PlayDialogueFromID"
        || func_name == "CharacterInteracted")
        && st.proxies.on_process_event(g, obj, func_name, parms)
    {
        return true;
    }
    // Outfits & Wardrobe (`Construct` also shared with Bink `UI_MovieCutscenePlayer_C`)
    if ((29..39).contains(&idx) || func_name == "Construct")
        && st.outfits.on_process_event(g, obj, func_name, parms)
    {
        return true;
    }
    // Decorations (`BP_DecorationManager` 39..45 + `BP_Decoration_C` finalize hooks 58..60)
    if ((39..45).contains(&idx) || (58..60).contains(&idx))
        && st.decorations.on_process_event(g, obj, func_name, parms)
    {
        return true;
    }
    // Progression (`BP_Coin`, `UI_CheerMeter_v2`, `Save_User_C`)
    if (45..57).contains(&idx) && st.progression.on_process_event(g, obj, func_name, parms) {
        return true;
    }
    // Streaming & TutHome
    if idx < 15 {
        let mut msgs = Vec::new();
        let mut toasts = Vec::new();
        let suppress = st
            .streaming
            .on_process_event(g, obj, func_name, parms, &mut msgs, &mut toasts);
        st.pending_out_msgs.extend(msgs);
        st.pending_toasts.extend(toasts);
        if suppress {
            return true;
        }
    }
    // Track live UE5 pause state so remote cable flight/settle clocks freeze cleanly while paused.
    if func_name == "SetGamePaused"
        && !parms.is_null()
        && lutt_ue5::is_readable_range(parms as usize, 16)
    {
        let cls_is_gameplay_statics = (!obj.is_null()
            && lutt_ue5::is_readable_range(obj as usize, core::mem::size_of::<UObject>()))
            .then(|| {
                let cls = unsafe { (*(obj as *const UObject)).class_private };
                if !cls.is_null() {
                    unsafe {
                        lutt_ue5::global_name_pool(g)
                            .and_then(|p| p.resolve_name((*cls).base.base.base.name_private))
                            .is_some_and(|n| n.contains("GameplayStatics"))
                    }
                } else {
                    false
                }
            })
            .unwrap_or(false);
        let paused = if cls_is_gameplay_statics {
            unsafe { *((parms as *const u8).add(8)) != 0 }
        } else {
            unsafe { *(parms as *const u8) != 0 }
        };
        st.game_paused = paused;
    }
    // Cinematics & Spatial NPC Voice (`PlayCinematicSequence` is idx 11; `PromptAnswered` is idx 10;
    // `SetGamePaused` is idx 57; cinematics 15..21)
    if (15..21).contains(&idx)
        || func_name == "PlayCinematicSequence"
        || func_name == "PromptAnswered"
        || func_name == "SetGamePaused"
    {
        let mut msgs = Vec::new();
        let suppress = st
            .cinematics
            .on_process_event(g, obj, func_name, parms, &mut msgs);
        st.pending_out_msgs.extend(msgs);
        if suppress {
            return true;
        }
    }
    false
}

/// Synchronizes session membership, role, and live settings from `ui::CoopUiState` into all 6 domains.
pub fn sync_session_state(
    g: Option<&EngineGlobals>,
    in_session: bool,
    is_host: bool,
    local_peer_id: PeerId,
    travel_mode: TravelMode,
    head_bounce_enabled: bool,
    out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
) -> bool {
    GAMEPLAY_IN_SESSION.store(in_session, Ordering::Release);
    let Ok(mut st) = gameplay_state_lock().lock() else {
        return false;
    };
    let session_changed = st.in_session != in_session
        || st.is_host != is_host
        || st.local_peer_id != local_peer_id;
    st.in_session = in_session;
    st.is_host = is_host;
    st.local_peer_id = local_peer_id;
    st.travel_mode = travel_mode;
    st.head_bounce_enabled = head_bounce_enabled;

    if session_changed {
        // Purge connected peers, queued outbound packets, and live remote proxies on BOTH
        // session exit (`!in_session`) and role/PeerId flips during Host Migration.
        // MUST reset proxies BEFORE `set_session` so live UE5 remote proxy actors are cleanly
        // despawned and never leak as ghosts when surviving peers reconnect with fresh PeerIds.
        st.connected_peers.clear();
        st.admin_peers.clear();
        st.free_shopping = false;
        st.unlimited_lights = false;
        st.move_speed_pct = MIN_MOVE_SPEED_PCT;
        st.rejected_cheat_reqs = 0;
        st.executed_cheat_reqs = 0;
        st.summon_warps_received = 0;
        st.pending_summon_warp = None;
        st.sandbox_pawn_reapply_cooldown = 0.0;
        st.pending_out_msgs.clear();
        st.pending_toasts.clear();
        HAS_ACTIVE_PROXIES.store(false, Ordering::Release);
        st.proxies.reset(g);
        if let Some(g_ref) = g {
            let _ = proxies::apply_local_sandbox_pawn_mods(g_ref, MIN_MOVE_SPEED_PCT, false);
        }

        st.outfits.set_session(in_session, local_peer_id);
        st.proxies
            .set_session(in_session, local_peer_id, head_bounce_enabled, g);
        st.decorations
            .set_session_ue(g, in_session, is_host, local_peer_id);
        st.progression.set_session(in_session, is_host, local_peer_id);
        st.progression.set_free_shopping(false);
        st.streaming
            .set_session(in_session, is_host, local_peer_id, travel_mode, out_msgs);
        st.cinematics
            .set_session(in_session, is_host, local_peer_id, g);
        if in_session {
            st.time_of_day.set_desired_preset(TimeOfDayPreset::Auto);
        } else {
            st.time_of_day.on_leave_session();
        }
        if in_session {
            // Re-seed local zone state into `proxies` immediately on session join/reconnect
            // so `on_peer_connected` can emit pose/held-item on the same frame.
            let loc = st.streaming.local_location_id().to_string();
            let settled = st.streaming.local_settled();
            let cutscene_act = st.cinematics.should_hide_proxies();
            let wardrobe_open = st.outfits.is_wardrobe_open();
            st.last_cutscene_hidden = cutscene_act;
            st.last_wardrobe_hidden = wardrobe_open;
            st.proxies
                .set_local_zone_state(&loc, settled, cutscene_act, wardrobe_open, g);
            if save_isolation::is_coop_save_active() {
                let _ = st.progression.seed_from_active_user_save();
            }
        } else {
            st.last_cutscene_hidden = false;
            st.last_wardrobe_hidden = false;
            st.game_paused = false;
        }
    } else {
        st.proxies.set_head_bounce_enabled(head_bounce_enabled);
        st.streaming.set_travel_mode(travel_mode);
    }
    session_changed
}

/// Synchronizes Host-authoritative sandbox toggles, movement speed, and Time of Day preset
/// into gameplay subsystems and live local pawn/lighting state.
pub fn sync_sandbox_config(
    g: Option<&EngineGlobals>,
    free_shopping: bool,
    unlimited_lights: bool,
    move_speed_pct: u16,
    time_of_day: TimeOfDayPreset,
) {
    let Ok(mut st) = gameplay_state_lock().lock() else {
        return;
    };
    let clean_speed = clamp_move_speed_pct(move_speed_pct);
    if !st.in_session {
        st.free_shopping = false;
        st.unlimited_lights = false;
        st.move_speed_pct = MIN_MOVE_SPEED_PCT;
        st.time_of_day.on_leave_session();
        st.progression.set_free_shopping(false);
        if let Some(g_ref) = g {
            let _ = proxies::apply_local_sandbox_pawn_mods(g_ref, MIN_MOVE_SPEED_PCT, false);
        }
        return;
    }
    st.free_shopping = free_shopping;
    st.unlimited_lights = unlimited_lights;
    st.move_speed_pct = clean_speed;
    st.time_of_day.set_desired_preset(time_of_day);
    st.progression.set_free_shopping(free_shopping || unlimited_lights);
    if let Some(g_ref) = g {
        let _ = proxies::apply_local_sandbox_pawn_mods(g_ref, clean_speed, unlimited_lights);
    }
}

/// Replaces the authorized moderator peer set synced from Host (`AdminPermissionsSync`).
pub fn sync_admin_peers(admin_peers: &[PeerId]) {
    if let Ok(mut st) = gameplay_state_lock().lock() {
        st.admin_peers = admin_peers
            .iter()
            .copied()
            .filter(|&pid| pid != HOST_PEER_ID)
            .collect();
    }
}

/// Returns `true` iff `peer_id` is authorized to execute sandbox actions (Host or Moderator).
pub fn is_peer_authorized_admin(peer_id: PeerId) -> bool {
    if peer_id == HOST_PEER_ID {
        return true;
    }
    gameplay_state_lock()
        .lock()
        .ok()
        .is_some_and(|st| st.admin_peers.contains(&peer_id))
}

/// Executes a Host-authoritative sandbox action on the UE game thread.
/// Strictly rejects any non-Host, non-Moderator peer (`rejected_cheat_reqs += 1`) and any
/// out-of-session invocation so solo saves are never touched.
pub fn execute_sandbox_cheat(
    g: Option<&EngineGlobals>,
    from_peer: PeerId,
    from_name: &str,
    action: CheatAction,
    out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    out_toasts: &mut Vec<(String, &'static str)>,
) -> Result<Option<SandboxConfigPatch>, String> {
    let mut st = gameplay_state_lock()
        .lock()
        .map_err(|_| "gameplay sync mutex poisoned".to_string())?;
    execute_sandbox_cheat_locked(&mut st, g, from_peer, from_name, action, out_msgs, out_toasts)
}

fn execute_sandbox_cheat_locked(
    st: &mut GameplaySyncState,
    g: Option<&EngineGlobals>,
    from_peer: PeerId,
    from_name: &str,
    action: CheatAction,
    out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    out_toasts: &mut Vec<(String, &'static str)>,
) -> Result<Option<SandboxConfigPatch>, String> {
    if !st.in_session || !st.is_host {
        st.rejected_cheat_reqs = st.rejected_cheat_reqs.saturating_add(1);
        crate::logger::warn(
            "SANDBOX_CHEAT_REJECT",
            &format!(
                "rejected {action:?} from peer={from_peer}: not active host (in_session={} is_host={})",
                st.in_session, st.is_host
            ),
        );
        return Err("unauthorized sandbox action".to_string());
    }
    if from_peer != HOST_PEER_ID && !st.admin_peers.contains(&from_peer) {
        st.rejected_cheat_reqs = st.rejected_cheat_reqs.saturating_add(1);
        crate::logger::warn(
            "SANDBOX_CHEAT_REJECT",
            &format!("unauthorized sandbox action {action:?} from peer={from_peer} ({from_name})"),
        );
        return Err("unauthorized sandbox action".to_string());
    }

    let actor = if !from_name.trim().is_empty() {
        from_name.trim().to_string()
    } else if from_peer == HOST_PEER_ID {
        "Host".to_string()
    } else {
        format!("Player {}", from_peer.saturating_add(1))
    };

    match action {
        CheatAction::GrantCoins { amount } => {
            let granted = st.progression.grant_sandbox_coins(g, amount, out_msgs);
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            out_toasts.push((
                format!("{actor} granted +{granted} sandbox coins!"),
                "success",
            ));
            Ok(None)
        }
        CheatAction::UnlockAllDecorations => {
            let count = st
                .progression
                .unlock_all_decorations(g, from_peer, out_msgs);
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            let total_decs = lutt_protocol::ALL_DECORATION_STYLES.len();
            let msg = if count > 0 {
                format!("{actor} unlocked {count} decorations (all {total_decs} owned)!")
            } else {
                format!("All {total_decs} decorations are already unlocked!")
            };
            out_toasts.push((msg, "success"));
            Ok(None)
        }
        CheatAction::UnlockAllOutfits => {
            let count = st.progression.unlock_all_outfits(g, from_peer, out_msgs);
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            let msg = if count > 0 {
                format!("{actor} unlocked {count} outfits (all 36 owned)!")
            } else {
                "All 36 outfits are already unlocked!".to_string()
            };
            out_toasts.push((msg, "success"));
            Ok(None)
        }
        CheatAction::UnlockAllLocations => {
            let count = st.progression.unlock_all_locations(g, out_msgs);
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            let msg = if count > 0 {
                format!("{actor} unlocked {count} neighborhoods (all 21 towns)!")
            } else {
                "All 21 neighborhoods are already unlocked!".to_string()
            };
            out_toasts.push((msg, "success"));
            Ok(None)
        }
        CheatAction::FillCurrentZoneCheer => {
            let zone = st.progression.fill_current_zone_cheer(g, out_msgs);
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            let disp = progression::display_location_name(&zone);
            out_toasts.push((
                format!("{actor} filled Cheer to 100% in {disp}!"),
                "success",
            ));
            Ok(None)
        }
        CheatAction::SetFreeShopping { enabled } => {
            st.free_shopping = enabled;
            st.progression
                .set_free_shopping(st.free_shopping || st.unlimited_lights);
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            out_toasts.push((
                format!(
                    "{actor} turned Free Shopping {}",
                    if enabled { "ON" } else { "OFF" }
                ),
                "info",
            ));
            Ok(Some(SandboxConfigPatch {
                free_shopping: Some(enabled),
                ..Default::default()
            }))
        }
        CheatAction::SetUnlimitedLights { enabled } => {
            st.unlimited_lights = enabled;
            st.progression
                .set_free_shopping(st.free_shopping || st.unlimited_lights);
            if let Some(g_ref) = g {
                let _ = proxies::apply_local_sandbox_pawn_mods(
                    g_ref,
                    st.move_speed_pct,
                    st.unlimited_lights,
                );
            }
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            out_toasts.push((
                format!(
                    "{actor} turned Unlimited Lights {}",
                    if enabled { "ON" } else { "OFF" }
                ),
                "info",
            ));
            Ok(Some(SandboxConfigPatch {
                unlimited_lights: Some(enabled),
                ..Default::default()
            }))
        }
        CheatAction::SetMoveSpeedMultiplier { scale_pct } => {
            let clamped = clamp_move_speed_pct(scale_pct);
            st.move_speed_pct = clamped;
            if let Some(g_ref) = g {
                let _ = proxies::apply_local_sandbox_pawn_mods(
                    g_ref,
                    st.move_speed_pct,
                    st.unlimited_lights,
                );
            }
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            out_toasts.push((
                format!("{actor} set Walk Speed to {:.1}x!", clamped as f32 / 100.0),
                "info",
            ));
            Ok(Some(SandboxConfigPatch {
                move_speed_pct: Some(clamped),
                ..Default::default()
            }))
        }
        CheatAction::SetTimeOfDay(preset) => {
            st.time_of_day.set_desired_preset(preset);
            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            out_toasts.push((format!("Time of Day: {}", preset.display_name()), "info"));
            Ok(Some(SandboxConfigPatch {
                time_of_day: Some(preset),
                ..Default::default()
            }))
        }
        CheatAction::SummonAllToSender => {
            let (raw_loc, target_pos, target_yaw) = if from_peer == st.local_peer_id {
                let loc = st.streaming.local_location_id().to_string();
                let (pos, yaw) = g
                    .and_then(proxies::local_pawn_pos_and_yaw)
                    .or_else(|| {
                        st.proxies
                            .peer_live_pos_and_yaw(st.local_peer_id)
                            .map(|(_, p, y)| (p, y))
                    })
                    .unwrap_or(([0.0; 3], 0.0));
                (loc, pos, yaw)
            } else if let Some((zone, pos, yaw)) = st.proxies.peer_live_pos_and_yaw(from_peer) {
                (zone, pos, yaw)
            } else if let Some((zone, _)) = st.streaming.peer_zone(from_peer) {
                (zone.to_string(), [0.0; 3], 0.0)
            } else {
                return Err(format!("sender peer #{from_peer} has no known zone yet"));
            };

            let norm_loc = streaming::normalize_location_id(&raw_loc)
                .filter(|z| streaming::is_playable_zone(z))
                .ok_or_else(|| {
                    format!("cannot summon players while sender is outside a playable town ({raw_loc})")
                })?
                .to_string();
            let clean_pos = if proxies::is_valid_world_pos(target_pos) {
                target_pos
            } else {
                [0.0; 3]
            };
            let clean_yaw = if target_yaw.is_finite() {
                target_yaw
            } else {
                0.0
            };

            st.executed_cheat_reqs = st.executed_cheat_reqs.saturating_add(1);
            if from_peer == st.local_peer_id {
                // Sender is summoning everyone to their own zone: clear any older incoming
                // deferred summon so it cannot later yank the sender away.
                st.pending_summon_warp = None;
                st.streaming.clear_pending_local_travel();
            }
            out_msgs.push((
                None,
                NetMessage::SummonWarp {
                    target_location_id: norm_loc.clone(),
                    target_pos: clean_pos,
                    target_yaw: clean_yaw,
                    sender_peer_id: from_peer,
                },
            ));
            if from_peer != st.local_peer_id {
                apply_incoming_summon_warp(
                    st,
                    g,
                    &norm_loc,
                    clean_pos,
                    clean_yaw,
                    out_msgs,
                    out_toasts,
                );
            }
            out_toasts.push((
                format!(
                    "{actor} summoned everyone to {}!",
                    streaming::display_name_for_location(&norm_loc)
                ),
                "info",
            ));
            Ok(None)
        }
    }
}

fn apply_incoming_summon_warp(
    st: &mut GameplaySyncState,
    g: Option<&EngineGlobals>,
    target_location_id: &str,
    target_pos: [f32; 3],
    target_yaw: f32,
    out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    out_toasts: &mut Vec<(String, &'static str)>,
) {
    let Some(norm_loc) =
        streaming::normalize_location_id(target_location_id).filter(|z| streaming::is_playable_zone(z))
    else {
        return;
    };
    if !proxies::is_valid_world_pos(target_pos) || !target_yaw.is_finite() {
        return;
    }
    st.summon_warps_received = st.summon_warps_received.saturating_add(1);

    let pre_loc = st.streaming.local_location_id().to_string();
    let same_zone_settled = pre_loc == norm_loc
        && st.streaming.local_settled()
        && !st.streaming.has_pending_travel();

    if same_zone_settled {
        st.pending_summon_warp = None;
        if let Some(g_ref) = g {
            let _ = proxies::teleport_local_pawn_with_peer_offset(
                g_ref,
                target_pos,
                target_yaw,
                st.local_peer_id,
            );
        }
        out_toasts.push((
            format!(
                "Summoned to {}!",
                streaming::display_name_for_location(norm_loc)
            ),
            "info",
        ));
        return;
    }

    // Despawn remote proxies before calling `ChangeLevelEvent`.
    st.proxies.set_local_zone_state(
        &pre_loc,
        false,
        st.cinematics.should_hide_proxies(),
        st.outfits.is_wardrobe_open(),
        g,
    );
    st.pending_summon_warp = Some((norm_loc.to_string(), target_pos, target_yaw));
    match st
        .streaming
        .request_summon_travel(g, norm_loc, out_msgs, out_toasts)
    {
        Ok(true) => {
            // Immediately settled (e.g., headless unit test mode).
            st.pending_summon_warp = None;
            let loc = st.streaming.local_location_id().to_string();
            let settled = st.streaming.local_settled();
            let cutscene_hidden = st.cinematics.should_hide_proxies();
            let wardrobe_hidden = st.outfits.is_wardrobe_open();
            st.last_cutscene_hidden = cutscene_hidden;
            st.last_wardrobe_hidden = wardrobe_hidden;
            st.proxies
                .set_local_zone_state(&loc, settled, cutscene_hidden, wardrobe_hidden, g);
            st.outfits.set_local_zone(&loc, settled);
            st.decorations.set_local_zone(&loc);
            st.progression.set_zone_state(&loc, settled);
            if let Some(g_ref) = g {
                let _ = proxies::teleport_local_pawn_with_peer_offset(
                    g_ref,
                    target_pos,
                    target_yaw,
                    st.local_peer_id,
                );
            }
            out_toasts.push((
                format!(
                    "Summoned to {}!",
                    streaming::display_name_for_location(norm_loc)
                ),
                "info",
            ));
        }
        Ok(false) => {
            let _ = crate::input::accessibility::reset_on_context_change(g);
            let loc = st.streaming.local_location_id().to_string();
            let settled = st.streaming.local_settled();
            let proxies_settled = settled && !st.streaming.has_pending_travel();
            if !settled {
                st.cinematics.on_local_loading_started(g);
                LOCAL_LOADING_SCREEN.store(true, Ordering::Release);
            }
            let cutscene_hidden = st.cinematics.should_hide_proxies();
            let wardrobe_hidden = st.outfits.is_wardrobe_open();
            st.last_cutscene_hidden = cutscene_hidden;
            st.last_wardrobe_hidden = wardrobe_hidden;
            st.proxies.set_local_zone_state(
                &loc,
                proxies_settled,
                cutscene_hidden,
                wardrobe_hidden,
                g,
            );
            st.outfits.set_local_zone(&loc, settled);
            st.decorations.set_local_zone(&loc);
            st.progression.set_zone_state(&loc, settled);
        }
        Err(e) => {
            st.pending_summon_warp = None;
            crate::logger::warn("SANDBOX_SUMMON_TRAVEL_ERR", &e);
        }
    }
}

/// Seeds `ProgressionSyncManager` from the currently isolated co-op `user_0.sav`.
pub fn seed_progression_from_active_save() {
    if let Ok(mut st) = gameplay_state_lock().lock() {
        st.progression.invalidate_save_user_cache();
        let _ = st.progression.seed_from_active_user_save();
    }
}

pub fn on_peer_connected(peer_id: PeerId, out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>) {
    let Ok(mut st) = gameplay_state_lock().lock() else {
        return;
    };
    if peer_id != st.local_peer_id {
        st.connected_peers.insert(peer_id);
    }
    st.outfits.on_peer_connected(peer_id, out_msgs);
    st.proxies.on_peer_connected(peer_id, out_msgs);
    st.progression.on_peer_connected(peer_id, out_msgs);
    st.streaming.on_peer_connected(peer_id, out_msgs);
}

pub fn on_peer_disconnected(g: Option<&EngineGlobals>, peer_id: PeerId) {
    let Ok(mut st) = gameplay_state_lock().lock() else {
        return;
    };
    st.connected_peers.remove(&peer_id);
    st.admin_peers.remove(&peer_id);
    st.outfits.on_peer_disconnected(peer_id);
    st.proxies.on_peer_disconnected(peer_id, g);
    st.decorations.on_peer_disconnected_ue(g, peer_id);
    st.progression.on_peer_disconnected(peer_id);
    st.streaming.on_peer_disconnected(peer_id);
    st.cinematics.on_peer_disconnected(g, peer_id);
}

/// Routes an inbound `NetMessage` to the owning gameplay domain and performs Host relay
/// for proxy/outfit messages in 3..8-player sessions without echoing back to `from`.
pub fn handle_net_message(
    g: Option<&EngineGlobals>,
    from: PeerId,
    from_name: &str,
    msg: &NetMessage,
    out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    out_toasts: &mut Vec<(String, &'static str)>,
) -> bool {
    let Ok(mut st) = gameplay_state_lock().lock() else {
        return false;
    };

    let relay_to_others = |peers: &BTreeSet<PeerId>,
                           is_host: bool,
                           sender: PeerId,
                           m: &NetMessage,
                           out: &mut Vec<(Option<PeerId>, NetMessage)>| {
        if is_host && sender != HOST_PEER_ID {
            for &other in peers {
                if other != sender && other != HOST_PEER_ID {
                    out.push((Some(other), m.clone()));
                }
            }
        }
    };

    let stamp_sender_peer_id = |sender: PeerId, m: &NetMessage| -> NetMessage {
        match m {
            NetMessage::PlayerOutfit { slots, .. } => NetMessage::PlayerOutfit {
                peer_id: sender,
                slots: slots.clone(),
            },
            NetMessage::PlayerPose(pose) => {
                let mut stamped = pose.clone();
                stamped.peer_id = sender;
                NetMessage::PlayerPose(stamped)
            }
            NetMessage::PlayerAnimEvent {
                location_id_hash,
                montage,
                play_rate,
                ..
            } => NetMessage::PlayerAnimEvent {
                peer_id: sender,
                location_id_hash: *location_id_hash,
                montage: *montage,
                play_rate: *play_rate,
            },
            NetMessage::PlayerHeldItem {
                kind,
                mesh_path,
                socket_name,
                rel_pos,
                rel_rot,
                rel_scale,
                bulb_palette,
                is_neon,
                mat_overrides,
                ..
            } => NetMessage::PlayerHeldItem {
                peer_id: sender,
                kind: *kind,
                mesh_path: mesh_path.clone(),
                socket_name: socket_name.clone(),
                rel_pos: *rel_pos,
                rel_rot: *rel_rot,
                rel_scale: *rel_scale,
                bulb_palette: *bulb_palette,
                is_neon: *is_neon,
                mat_overrides: mat_overrides.clone(),
            },
            NetMessage::PlayerHeldTether {
                active,
                zone_id,
                style_asset_path,
                anchor_pos,
                palette,
                ..
            } => NetMessage::PlayerHeldTether {
                peer_id: sender,
                active: *active,
                zone_id: zone_id.clone(),
                style_asset_path: style_asset_path.clone(),
                anchor_pos: *anchor_pos,
                palette: *palette,
            },
            other => other.clone(),
        }
    };

    match msg {
        NetMessage::PlayerOutfit { peer_id, slots } => {
            let sender = if st.is_host && from != HOST_PEER_ID {
                from
            } else if *peer_id == HOST_PEER_ID && from != HOST_PEER_ID {
                from
            } else {
                *peer_id
            };
            if sender != st.local_peer_id {
                let _ = st.outfits.on_remote_outfit(sender, slots.clone());
                let relay_msg = if st.is_host && from != HOST_PEER_ID {
                    stamp_sender_peer_id(from, msg)
                } else {
                    msg.clone()
                };
                relay_to_others(&st.connected_peers, st.is_host, from, &relay_msg, out_msgs);
            }
            true
        }
        NetMessage::PlayerPose(_)
        | NetMessage::PlayerAnimEvent { .. }
        | NetMessage::PlayerHeldItem { .. }
        | NetMessage::WorldBouncePad { .. } => {
            if !proxies::is_valid_proxy_net_message(msg) {
                return true;
            }
            let handled = st.proxies.on_net_message(g, from, msg);
            if handled {
                let relay_msg = if st.is_host && from != HOST_PEER_ID {
                    stamp_sender_peer_id(from, msg)
                } else {
                    msg.clone()
                };
                relay_to_others(&st.connected_peers, st.is_host, from, &relay_msg, out_msgs);
            }
            handled
        }
        NetMessage::DecHeldLock { .. }
        | NetMessage::DecEditReq { .. }
        | NetMessage::DecEditCommit { .. }
        | NetMessage::ZoneSnapshotBegin { .. }
        | NetMessage::ZoneSnapshotChunk { .. }
        | NetMessage::ZoneSnapshotEnd { .. } => {
            let author_hand_origin = match msg {
                NetMessage::DecEditReq { location_id, .. } => st
                    .proxies
                    .peer_throw_hand_origin(from, location_id)
                    .map(|pos| (from, pos)),
                NetMessage::DecEditCommit {
                    location_id,
                    author_peer,
                    ..
                } => st
                    .proxies
                    .peer_throw_hand_origin(*author_peer, location_id)
                    .map(|pos| (*author_peer, pos)),
                _ => None,
            };
            st.decorations
                .on_net_message_with_hand_origin(g, from, msg, author_hand_origin, out_msgs)
        }
        NetMessage::PlayerHeldTether {
            peer_id,
            active,
            zone_id,
            anchor_pos,
            ..
        } => {
            if *active && !proxies::is_valid_world_pos(*anchor_pos) {
                return true;
            }
            let relay_msg = if st.is_host && from != HOST_PEER_ID {
                stamp_sender_peer_id(from, msg)
            } else {
                msg.clone()
            };
            relay_to_others(&st.connected_peers, st.is_host, from, &relay_msg, out_msgs);
            let effective_peer = if st.is_host { from } else { *peer_id };
            let author_hand_origin = if *active {
                st.proxies
                    .peer_throw_hand_origin(effective_peer, zone_id)
                    .map(|pos| (effective_peer, pos))
            } else {
                None
            };
            st.decorations.on_net_message_with_hand_origin(
                g,
                from,
                &relay_msg,
                author_hand_origin,
                out_msgs,
            )
        }
        NetMessage::SummonWarp {
            target_location_id,
            target_pos,
            target_yaw,
            sender_peer_id,
        } => {
            if from != HOST_PEER_ID || *sender_peer_id == st.local_peer_id {
                return true;
            }
            apply_incoming_summon_warp(
                &mut st,
                g,
                target_location_id,
                *target_pos,
                *target_yaw,
                out_msgs,
                out_toasts,
            );
            true
        }
        NetMessage::CheerSync { .. }
        | NetMessage::ZoneCheerCompleted { .. }
        | NetMessage::CoinCollected { .. }
        | NetMessage::CoinLedgerSync { .. }
        | NetMessage::PurchaseReq { .. }
        | NetMessage::PurchaseCommit { .. }
        | NetMessage::PurchaseDenied { .. }
        | NetMessage::CampaignFlagsSync { .. } => {
            st.progression
                .on_net_message(g, from, from_name, msg, out_msgs, out_toasts)
        }
        NetMessage::PeerLocation { .. }
        | NetMessage::FollowHostWarp { .. }
        | NetMessage::TutBarnStage { .. }
        | NetMessage::GarageDoorSync { .. } => {
            st.streaming
                .on_net_message(g, from, msg, out_msgs, out_toasts)
        }
        NetMessage::NpcVoiceLine { .. }
        | NetMessage::CutsceneStart { .. }
        | NetMessage::CutsceneReady { .. }
        | NetMessage::CutsceneClock { .. }
        | NetMessage::CutsceneEnded { .. } => st.cinematics.on_net_message(g, from, msg, out_msgs),
        _ => false,
    }
}

/// Runs one gameplay sync tick across all 6 domains, returning UI-facing telemetry
/// (live proxy nametag positions, peer zones, cutscene UI commands).
/// Caller (`ui::on_engine_tick`) sends `out_msgs` and displays `out_toasts`.
/// Applies scene-hide transitions (cutscene OR wardrobe preview) to proxies, progression, and
/// live remote cable flights/tethers whenever either flag changes.
pub(crate) fn reconcile_scene_hide_transition(
    st: &mut GameplaySyncState,
    loc: &str,
    proxies_settled: bool,
    cutscene_hidden: bool,
    wardrobe_hidden: bool,
    force_proxy_update: bool,
    g: Option<&EngineGlobals>,
) {
    if !force_proxy_update
        && cutscene_hidden == st.last_cutscene_hidden
        && wardrobe_hidden == st.last_wardrobe_hidden
    {
        return;
    }
    let prev_scene_hidden = st.last_cutscene_hidden || st.last_wardrobe_hidden;
    st.last_cutscene_hidden = cutscene_hidden;
    st.last_wardrobe_hidden = wardrobe_hidden;
    let now_scene_hidden = cutscene_hidden || wardrobe_hidden;
    st.proxies
        .set_local_zone_state(loc, proxies_settled, cutscene_hidden, wardrobe_hidden, g);
    st.progression.set_cutscene_hidden(cutscene_hidden);
    if now_scene_hidden && !prev_scene_hidden {
        st.decorations.on_scene_hide_changed(g, true);
    }
}

pub fn tick_gameplay(
    g: Option<&EngineGlobals>,
    dt: f32,
    out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    out_toasts: &mut Vec<(String, &'static str)>,
) -> GameplayTickOutput {
    let Ok(mut st) = gameplay_state_lock().lock() else {
        return GameplayTickOutput::default();
    };
    let st = &mut *st;
    let dt = sanitize_dt(dt, 0.25);

    if let Some(g) = g {
        st.fname_refresh_cooldown = (st.fname_refresh_cooldown - dt).max(0.0);
        if st.fname_refresh_cooldown <= 0.0 {
            st.fname_refresh_cooldown = 0.50;
            refresh_gameplay_fname_cache(g);
        }
    }

    // Drain any outbound packets/toasts queued during `ProcessEvent`.
    out_msgs.extend(st.pending_out_msgs.drain(..));
    out_toasts.extend(st.pending_toasts.drain(..));

    // 1. Pre-despawn live remote proxies BEFORE `streaming.tick` can invoke `ChangeLevelEvent`
    //    for any pending deferred/FollowHost travel, then tick streaming.
    let in_cutscene = st.cinematics.should_hide_proxies();
    if st.streaming.has_pending_travel() {
        let cur_loc = st.streaming.local_location_id().to_string();
        st.proxies.set_local_zone_state(
            &cur_loc,
            false,
            in_cutscene,
            st.outfits.is_wardrobe_open(),
            g,
        );
    }
    let proxy_ptrs = g
        .map(|gg| st.proxies.registered_proxy_actor_ptrs(gg))
        .unwrap_or_default();
    st.streaming
        .tick(g, dt, in_cutscene, &proxy_ptrs, out_msgs, out_toasts);

    let (local_dirty, peer_dirty) = st.streaming.take_dirty_zone_events();
    let mut loc = st.streaming.local_location_id().to_string();
    let mut settled = st.streaming.local_settled();
    let mut proxies_settled = settled && !st.streaming.has_pending_travel();
    let wardrobe_hidden = st.outfits.is_wardrobe_open();
    let cutscene_hidden = st.cinematics.should_hide_proxies();

    let proxies_stale =
        st.proxies.local_zone() != loc || st.proxies.local_settled() != proxies_settled;
    let force_scene_update =
        local_dirty || st.streaming.has_pending_travel() || proxies_stale;
    reconcile_scene_hide_transition(
        st,
        &loc,
        proxies_settled,
        cutscene_hidden,
        wardrobe_hidden,
        force_scene_update,
        g,
    );
    // Always reconcile `decorations.local_zone` whenever `streaming.local_location_id` diverges
    // (not only on the single `local_dirty == true` frame) so `decorations` can never remain stuck
    // on a departing neighborhood after a mid-travel summon or redirect.
    let dec_zone_stale = !loc.is_empty() && st.decorations.local_zone() != loc;
    if local_dirty || dec_zone_stale {
        if local_dirty {
            st.game_paused = false;
        }
        if local_dirty && (!settled || streaming::is_playable_zone(&loc)) {
            let _ = crate::input::accessibility::reset_on_context_change(g);
        }
        st.outfits.set_local_zone(&loc, settled);
        st.decorations.set_local_zone(&loc);
        st.progression.set_zone_state(&loc, settled);
    }
    for (pid, ploc, psettled) in peer_dirty {
        st.proxies.set_peer_zone(pid, &ploc, psettled, g);
    }

    // Complete or advance any cross-zone SummonWarp:
    // - If a load just finished in another neighborhood without an active redirect queued to
    //   `target_loc`, immediately re-issue `request_summon_travel` so `pending_summon_warp` is
    //   not stranded across in-flight load completion.
    // - Once settled in `target_loc` (with no pending redirect), apply local teleport and clear.
    if let Some((target_loc, target_pos, target_yaw)) = st.pending_summon_warp.clone() {
        if loc == target_loc && proxies_settled {
            st.pending_summon_warp = None;
            if let Some(g_ref) = g {
                let _ = proxies::teleport_local_pawn_with_peer_offset(
                    g_ref,
                    target_pos,
                    target_yaw,
                    st.local_peer_id,
                );
            }
            out_toasts.push((
                format!(
                    "Summoned to {}!",
                    streaming::display_name_for_location(&target_loc)
                ),
                "info",
            ));
        } else if loc != target_loc
            && !st.streaming.has_pending_travel_to(&target_loc)
            && st.streaming.is_ready_for_travel(g)
        {
            st.proxies.set_local_zone_state(
                &loc,
                false,
                cutscene_hidden,
                wardrobe_hidden,
                g,
            );
            match st
                .streaming
                .request_summon_travel(g, &target_loc, out_msgs, out_toasts)
            {
                Ok(true) => {
                    st.pending_summon_warp = None;
                    if let Some(g_ref) = g {
                        let _ = proxies::teleport_local_pawn_with_peer_offset(
                            g_ref,
                            target_pos,
                            target_yaw,
                            st.local_peer_id,
                        );
                    }
                    out_toasts.push((
                        format!(
                            "Summoned to {}!",
                            streaming::display_name_for_location(&target_loc)
                        ),
                        "info",
                    ));
                }
                Ok(false) => {
                    let _ = crate::input::accessibility::reset_on_context_change(g);
                    if !st.streaming.local_settled() {
                        st.cinematics.on_local_loading_started(g);
                        LOCAL_LOADING_SCREEN.store(true, Ordering::Release);
                    }
                }
                Err(e) => {
                    st.pending_summon_warp = None;
                    crate::logger::warn("SANDBOX_SUMMON_TRAVEL_ERR", &e);
                }
            }
            loc = st.streaming.local_location_id().to_string();
            settled = st.streaming.local_settled();
            proxies_settled = settled && !st.streaming.has_pending_travel();
            if !loc.is_empty() && st.decorations.local_zone() != loc {
                st.proxies.set_local_zone_state(
                    &loc,
                    proxies_settled,
                    cutscene_hidden,
                    wardrobe_hidden,
                    g,
                );
                st.outfits.set_local_zone(&loc, settled);
                st.decorations.set_local_zone(&loc);
                st.progression.set_zone_state(&loc, settled);
            }
        }
    }

    // Periodically re-apply active sandbox move speed / throw distance so freshly spawned or
    // re-possessed pawns keep the synced multiplier across zone travel & cutscenes.
    if st.in_session && (st.move_speed_pct != MIN_MOVE_SPEED_PCT || st.unlimited_lights) {
        st.sandbox_pawn_reapply_cooldown = (st.sandbox_pawn_reapply_cooldown - dt).max(0.0);
        if (st.sandbox_pawn_reapply_cooldown <= 0.0 || local_dirty) && settled {
            st.sandbox_pawn_reapply_cooldown = 0.50;
            if let Some(g_ref) = g {
                let _ = proxies::apply_local_sandbox_pawn_mods(
                    g_ref,
                    st.move_speed_pct,
                    st.unlimited_lights,
                );
            }
        }
    }

    // Reconcile Host/Mod synced Time of Day lighting sublevels (also restores Auto on leave).
    st.time_of_day
        .tick(g, dt, &loc, proxies_settled, st.in_session);

    // 2. Host sends compressed ZoneSnapshot for any peer that settled in a playable zone.
    for (target_peer, snap_loc) in st.streaming.take_pending_zone_snapshots() {
        st.decorations
            .send_zone_snapshot_to_peer(g, target_peer, &snap_loc, out_msgs);
    }

    // 3. Keep cinematics zone/peer/position context updated.
    // If Host departs a zone while a synced cutscene is still active (e.g. `TutHome` auto-intro
    // `LS_01a_ArrivingHome`), broadcast `CutsceneEnded` before clearing local cutscene state so
    // Guests in `FollowHost` mode are never stranded watching an orphaned cutscene in the old zone.
    if local_dirty && !settled && st.is_host && st.in_session {
        if let Some(active_seq) = st.cinematics.active_seq_name().map(str::to_string) {
            if !active_seq.is_empty() {
                out_msgs.push((None, NetMessage::CutsceneEnded { seq_name: active_seq }));
            }
        }
    }
    let same_zone_peers = st.streaming.same_zone_settled_peers();
    let local_pos = st.proxies.local_pawn_world_pos();
    st.cinematics
        .set_connected_peers(st.connected_peers.iter().copied().collect());
    st.cinematics
        .set_zone_context(g, &loc, settled, same_zone_peers, local_pos);

    // 4. Tick outfits, proxies, decorations, progression, and cinematics.
    let physics_paused = st.game_paused || st.streaming.is_loading_hud_hidden(g);
    st.proxies
        .set_local_flight_context(physics_paused, st.move_speed_pct);
    st.outfits.tick(g, dt, out_msgs);
    st.proxies.tick(g, dt, &mut st.outfits, out_msgs);
    let proxies_ref = &st.proxies;
    st.decorations.tick_with_peer_hand_lookup_and_pause(
        g,
        dt,
        physics_paused,
        out_msgs,
        |peer_id, zone_id| proxies_ref.peer_throw_hand_origin(peer_id, zone_id),
    );
    st.progression.tick(g, dt, out_msgs, out_toasts);
    st.cinematics.tick(g, dt, out_msgs);
    let post_tick_cutscene_hidden = st.cinematics.should_hide_proxies();
    let post_tick_wardrobe_hidden = st.outfits.is_wardrobe_open();
    reconcile_scene_hide_transition(
        st,
        &loc,
        proxies_settled,
        post_tick_cutscene_hidden,
        post_tick_wardrobe_hidden,
        false,
        g,
    );

    // 5. Cross-notify cinematics -> streaming (TutHome Chuck wowbean & LS_HomeTutEnd map lock).
    if st.cinematics.take_chuck_wowbean_triggered() {
        st.streaming.on_chuck_wowbean_dialogue(out_msgs);
    }
    if st.cinematics.take_tut_end_started() {
        st.streaming.activate_tut_map_lock(g, out_toasts);
    }

    let local_loading = st.streaming.is_loading_hud_hidden(g);
    LOCAL_LOADING_SCREEN.store(local_loading, Ordering::Release);

    let nametag_positions = if local_loading {
        Vec::new()
    } else {
        st.proxies.live_nametag_positions()
    };
    HAS_ACTIVE_PROXIES.store(!nametag_positions.is_empty(), Ordering::Relaxed);

    let stream_snap = st.streaming.snapshot();
    let mut peer_zones = HashMap::new();
    for p in stream_snap.peers {
        peer_zones.insert(p.peer_id, (p.location_id, p.state == PeerLoadState::Settled));
    }

    GameplayTickOutput {
        local_location_id: loc,
        local_loading,
        peer_zones,
        nametag_positions,
        cutscene_active: st.cinematics.is_cutscene_active(),
        cutscene_ui_cmds: st.cinematics.take_ui_commands(),
    }
}

pub fn notify_cutscene_skipped_or_ended(
    g: Option<&EngineGlobals>,
    seq_name: Option<&str>,
    out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
) {
    if let Ok(mut st) = gameplay_state_lock().lock() {
        let name = seq_name
            .map(str::to_string)
            .or_else(|| st.cinematics.active_seq_name().map(str::to_string))
            .unwrap_or_default();
        if !name.is_empty() {
            st.cinematics.finish_cutscene_locally(g, &name, out_msgs);
        }
    }
}

pub fn snapshot_gameplay_sync() -> GameplaySyncSnapshot {
    let st = gameplay_state_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    GameplaySyncSnapshot {
        in_session: st.in_session,
        is_host: st.is_host,
        local_peer_id: st.local_peer_id,
        travel_mode: st.travel_mode,
        head_bounce_enabled: st.head_bounce_enabled,
        connected_peers: st.connected_peers.iter().copied().collect(),
        sandbox: {
            let tod_snap = st.time_of_day.snapshot();
            SandboxSyncSnapshot {
                admin_peers: st.admin_peers.iter().copied().collect(),
                free_shopping: st.free_shopping,
                unlimited_lights: st.unlimited_lights,
                move_speed_pct: st.move_speed_pct,
                time_of_day: tod_snap.desired_preset,
                active_lighting_level: tod_snap.active_lighting_level.clone(),
                loaded_lighting_levels: tod_snap.loaded_lighting_levels.clone(),
                loaded_lighting_count: tod_snap.loaded_lighting_count,
                time_of_day_state: tod_snap,
                rejected_cheat_reqs: st.rejected_cheat_reqs,
                executed_cheat_reqs: st.executed_cheat_reqs,
                summon_warps_received: st.summon_warps_received,
            }
        },
        proxies: st.proxies.snapshot(),
        outfits: st.outfits.snapshot(),
        decorations: st.decorations.snapshot(),
        progression: st.progression.snapshot(),
        streaming: st.streaming.snapshot(),
        cinematics: st.cinematics.snapshot(),
    }
}

pub fn snapshot_gameplay_sync_json() -> String {
    serde_json::to_string(&snapshot_gameplay_sync()).unwrap_or_else(|_| "{}".to_string())
}

/// Game-thread RPC operations dispatched via `ui::rpc_execute_gameplay` so live UE5 calls
/// ALWAYS execute on the UE game thread while preserving lock order `ui -> sync`.
#[derive(Debug)]
pub enum GameplayRpcOp {
    EnterWorld {
        location: Option<String>,
    },
    TravelTo {
        location_id: String,
        force_follow_warp: bool,
    },
    WarpToPeer {
        target_peer_id: PeerId,
    },
    SetTutBarnStage {
        stage: TutBarnStageKind,
    },
    SetGarageDoor {
        z_cm: f32,
    },
    DriveLocalPawn {
        delta_pos: Option<[f32; 3]>,
        abs_pos: Option<[f32; 3]>,
        yaw_deg: Option<f32>,
        vel: Option<[f32; 3]>,
        montage: Option<AnimMontageId>,
        held_item: Option<(HeldItemKind, Option<String>)>,
        trigger_bounce: bool,
        trigger_head_bounce: bool,
    },
    SetOutfit {
        section: u8,
        slot: Option<OutfitSlot>,
    },
    PlaceDecoration {
        record: DecorationRecord,
        is_throw: bool,
    },
    AdjustDecoration {
        guid: Guid,
        kind: UserAdjustmentType,
        data: AdjustmentRawData,
    },
    SwapDecoration {
        guid: Guid,
        new_style: String,
    },
    RemoveDecoration {
        guid: Guid,
        cascade: bool,
    },
    TestUndoGuard {
        guid: Guid,
    },
    ForceResyncZone,
    CollectCoin {
        coin_guid: Guid,
    },
    RequestPurchase {
        item_asset_path: String,
        kind: PurchaseKind,
        cost: u32,
    },
    SetCheer {
        fraction: f32,
        visible: bool,
        complete_unlock: Option<String>,
    },
    SyncFlag {
        flag: Option<String>,
        unlock_loc: Option<String>,
    },
    RelayNpcVoice {
        npc_class: String,
        line_id: String,
        npc_pos: [f32; 3],
        speaker_is_bean: bool,
    },
    TriggerCutscene {
        seq_name: String,
        skippable: bool,
        is_bink: bool,
    },
    EndCutscene {
        seq_name: Option<String>,
    },
    SyncCutsceneClock {
        seq_name: Option<String>,
        time_sec: f32,
    },
    SetGamePaused {
        paused: bool,
    },
    ExecuteCheat {
        from_peer: PeerId,
        from_name: String,
        action: CheatAction,
    },
    InspectUe {
        target: String,
    },
}

pub fn execute_gameplay_rpc(
    g: Option<&EngineGlobals>,
    op: GameplayRpcOp,
    out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    out_toasts: &mut Vec<(String, &'static str)>,
) -> Result<serde_json::Value, String> {
    if let GameplayRpcOp::SetGamePaused { paused } = op {
        // Handle BEFORE acquiring `gameplay_state_lock()` so raw UE `ProcessEvent` hooks
        // (`cinematics::on_game_paused_changed` + `accessibility` UE-203642 flush) fire cleanly
        // without recursive lock contention!
        if let Some(g_ref) = g {
            let invoked = unsafe { invoke_ue_set_game_paused(g_ref, paused) };
            let (during_cs, recoveries) = gameplay_state_lock()
                .lock()
                .map(|mut s| {
                    if invoked {
                        s.game_paused = paused;
                    }
                    (
                        s.cinematics.is_game_paused_during_cutscene(),
                        s.cinematics.pause_recoveries(),
                    )
                })
                .unwrap_or((false, 0));
            return Ok(serde_json::json!({
                "ok": invoked,
                "paused": paused,
                "invoked_ue": invoked,
                "game_paused_during_cutscene": during_cs,
                "pause_recoveries": recoveries,
            }));
        }
        let mut guard = gameplay_state_lock()
            .lock()
            .map_err(|_| "gameplay sync mutex poisoned".to_string())?;
        guard.game_paused = paused;
        guard.cinematics.on_game_paused_changed(None, paused);
        return Ok(serde_json::json!({
            "ok": true,
            "paused": paused,
            "invoked_ue": false,
            "game_paused_during_cutscene": guard.cinematics.is_game_paused_during_cutscene(),
            "pause_recoveries": guard.cinematics.pause_recoveries(),
        }));
    }
    let mut st = gameplay_state_lock()
        .lock()
        .map_err(|_| "gameplay sync mutex poisoned".to_string())?;
    let st = &mut *st;
    match op {
        GameplayRpcOp::EnterWorld { location } => {
            // Despawn remote proxies before calling `ChangeLevelEvent`.
            let pre_loc = st.streaming.local_location_id().to_string();
            st.proxies.set_local_zone_state(
                &pre_loc,
                false,
                st.cinematics.should_hide_proxies(),
                st.outfits.is_wardrobe_open(),
                g,
            );
            let res =
                st.streaming
                    .enter_world_from_menu(g, location.as_deref(), out_msgs, out_toasts)?;
            let _ = crate::input::accessibility::reset_on_context_change(g);
            let loc = st.streaming.local_location_id().to_string();
            let settled = st.streaming.local_settled();
            let proxies_settled = settled && !st.streaming.has_pending_travel();
            if !settled {
                if st.is_host && st.in_session {
                    if let Some(active_seq) = st.cinematics.active_seq_name().map(str::to_string) {
                        if !active_seq.is_empty() {
                            out_msgs.push((None, NetMessage::CutsceneEnded { seq_name: active_seq }));
                        }
                    }
                }
                st.cinematics.on_local_loading_started(g);
                LOCAL_LOADING_SCREEN.store(true, Ordering::Release);
            }
            let cutscene_hidden = st.cinematics.should_hide_proxies();
            let wardrobe_hidden = st.outfits.is_wardrobe_open();
            st.last_cutscene_hidden = cutscene_hidden;
            st.last_wardrobe_hidden = wardrobe_hidden;
            st.proxies.set_local_zone_state(
                &loc,
                proxies_settled,
                cutscene_hidden,
                wardrobe_hidden,
                g,
            );
            st.outfits.set_local_zone(&loc, settled);
            st.decorations.set_local_zone(&loc);
            st.progression.set_zone_state(&loc, settled);
            Ok(res)
        }
        GameplayRpcOp::TravelTo {
            location_id,
            force_follow_warp,
        } => {
            // Despawn remote proxies before calling `ChangeLevelEvent`.
            let pre_loc = st.streaming.local_location_id().to_string();
            st.proxies.set_local_zone_state(
                &pre_loc,
                false,
                st.cinematics.should_hide_proxies(),
                st.outfits.is_wardrobe_open(),
                g,
            );
            let res = st.streaming.rpc_travel_to(
                g,
                &location_id,
                force_follow_warp,
                out_msgs,
                out_toasts,
            )?;
            let _ = crate::input::accessibility::reset_on_context_change(g);
            let loc = st.streaming.local_location_id().to_string();
            let settled = st.streaming.local_settled();
            let proxies_settled = settled && !st.streaming.has_pending_travel();
            if !settled {
                if st.is_host && st.in_session {
                    if let Some(active_seq) = st.cinematics.active_seq_name().map(str::to_string) {
                        if !active_seq.is_empty() {
                            out_msgs.push((None, NetMessage::CutsceneEnded { seq_name: active_seq }));
                        }
                    }
                }
                st.cinematics.on_local_loading_started(g);
                LOCAL_LOADING_SCREEN.store(true, Ordering::Release);
            }
            let cutscene_hidden = st.cinematics.should_hide_proxies();
            let wardrobe_hidden = st.outfits.is_wardrobe_open();
            st.last_cutscene_hidden = cutscene_hidden;
            st.last_wardrobe_hidden = wardrobe_hidden;
            st.proxies.set_local_zone_state(
                &loc,
                proxies_settled,
                cutscene_hidden,
                wardrobe_hidden,
                g,
            );
            st.outfits.set_local_zone(&loc, settled);
            st.decorations.set_local_zone(&loc);
            st.progression.set_zone_state(&loc, settled);
            Ok(res)
        }
        GameplayRpcOp::WarpToPeer { target_peer_id } => {
            // Despawn remote proxies before warping to another zone.
            let pre_loc = st.streaming.local_location_id().to_string();
            let cross_zone = st
                .streaming
                .peer_zone(target_peer_id)
                .is_some_and(|(ploc, _)| ploc != pre_loc);
            if cross_zone {
                st.proxies.set_local_zone_state(
                    &pre_loc,
                    false,
                    st.cinematics.should_hide_proxies(),
                    st.outfits.is_wardrobe_open(),
                    g,
                );
            }
            match st
                .streaming
                .rpc_warp_to_peer(g, target_peer_id, out_msgs, out_toasts)?
            {
                WarpActionResult::SameZoneTeleport {
                    target_peer_id,
                    location_id,
                } => {
                    let target_pos = st
                        .proxies
                        .live_nametag_positions()
                        .into_iter()
                        .find(|p| p.peer_id == target_peer_id)
                        .map(|p| {
                            [
                                p.world_pos[0] + 120.0,
                                p.world_pos[1],
                                (p.world_pos[2] - proxies::HEAD_NAMETAG_Z_OFFSET_CM).max(0.0),
                            ]
                        });
                    if let Some(pos) = target_pos {
                        let _ = st.proxies.rpc_drive_local_pawn(
                            g,
                            None,
                            Some(pos),
                            None,
                            None,
                            None,
                            None,
                            false,
                            false,
                            out_msgs,
                        );
                    }
                    Ok(serde_json::json!({
                        "mode": "same_zone_teleport",
                        "target_peer_id": target_peer_id,
                        "location_id": location_id,
                        "teleported_to": target_pos
                    }))
                }
                WarpActionResult::CrossZoneTravel {
                    target_peer_id,
                    target_location_id,
                } => {
                    let _ = crate::input::accessibility::reset_on_context_change(g);
                    let loc = st.streaming.local_location_id().to_string();
                    let settled = st.streaming.local_settled();
                    let proxies_settled = settled && !st.streaming.has_pending_travel();
                    if !settled {
                        st.cinematics.on_local_loading_started(g);
                        LOCAL_LOADING_SCREEN.store(true, Ordering::Release);
                    }
                    let cutscene_hidden = st.cinematics.should_hide_proxies();
                    let wardrobe_hidden = st.outfits.is_wardrobe_open();
                    st.last_cutscene_hidden = cutscene_hidden;
                    st.last_wardrobe_hidden = wardrobe_hidden;
                    st.proxies.set_local_zone_state(
                        &loc,
                        proxies_settled,
                        cutscene_hidden,
                        wardrobe_hidden,
                        g,
                    );
                    st.outfits.set_local_zone(&loc, settled);
                    st.decorations.set_local_zone(&loc);
                    st.progression.set_zone_state(&loc, settled);
                    Ok(serde_json::json!({
                        "mode": "cross_zone_travel",
                        "target_peer_id": target_peer_id,
                        "location_id": target_location_id
                    }))
                }
            }
        }
        GameplayRpcOp::SetTutBarnStage { stage } => {
            st.streaming.rpc_trigger_tut_barn_stage(g, stage, out_msgs)
        }
        GameplayRpcOp::SetGarageDoor { z_cm } => {
            st.streaming.rpc_set_garage_door(g, z_cm, out_msgs)
        }
        GameplayRpcOp::DriveLocalPawn {
            delta_pos,
            abs_pos,
            yaw_deg,
            vel,
            montage,
            held_item,
            trigger_bounce,
            trigger_head_bounce,
        } => st.proxies.rpc_drive_local_pawn(
            g,
            delta_pos,
            abs_pos,
            yaw_deg,
            vel,
            montage,
            held_item,
            trigger_bounce,
            trigger_head_bounce,
            out_msgs,
        ),
        GameplayRpcOp::SetOutfit { section, slot } => {
            st.outfits
                .set_local_outfit_override(g, section, slot, out_msgs)?;
            Ok(serde_json::to_value(st.outfits.snapshot()).unwrap_or_default())
        }
        GameplayRpcOp::PlaceDecoration { record, is_throw } => {
            st.decorations
                .rpc_place_decoration(g, record, is_throw, out_msgs)
        }
        GameplayRpcOp::AdjustDecoration { guid, kind, data } => {
            st.decorations
                .rpc_adjust_decoration(g, guid, kind, data, out_msgs)
        }
        GameplayRpcOp::SwapDecoration { guid, new_style } => {
            st.decorations
                .rpc_swap_decoration(g, guid, new_style, out_msgs)
        }
        GameplayRpcOp::RemoveDecoration { guid, cascade } => {
            st.decorations
                .rpc_remove_decoration(g, guid, cascade, out_msgs)
        }
        GameplayRpcOp::TestUndoGuard { guid } => st.decorations.rpc_test_undo_guard(g, guid),
        GameplayRpcOp::ForceResyncZone => {
            st.decorations.force_resync_zone(g, out_msgs);
            Ok(serde_json::to_value(st.decorations.snapshot()).unwrap_or_default())
        }
        GameplayRpcOp::CollectCoin { coin_guid } => {
            st.progression.rpc_collect_coin(g, coin_guid, out_msgs)
        }
        GameplayRpcOp::RequestPurchase {
            item_asset_path,
            kind,
            cost,
        } => st
            .progression
            .rpc_request_purchase(g, item_asset_path, kind, cost, out_msgs, out_toasts),
        GameplayRpcOp::SetCheer {
            fraction,
            visible,
            complete_unlock,
        } => st
            .progression
            .rpc_set_cheer(g, fraction, visible, complete_unlock, out_msgs, out_toasts),
        GameplayRpcOp::SyncFlag { flag, unlock_loc } => {
            st.progression.rpc_sync_flag(g, flag, unlock_loc, out_msgs)
        }
        GameplayRpcOp::RelayNpcVoice {
            npc_class,
            line_id,
            npc_pos,
            speaker_is_bean,
        } => st
            .cinematics
            .rpc_relay_npc_voice(npc_class, line_id, npc_pos, speaker_is_bean, out_msgs),
        GameplayRpcOp::TriggerCutscene {
            seq_name,
            skippable,
            is_bink,
        } => st
            .cinematics
            .rpc_trigger_cutscene(g, &seq_name, skippable, is_bink, out_msgs),
        GameplayRpcOp::EndCutscene { seq_name } => {
            st.cinematics
                .rpc_end_cutscene(g, seq_name.as_deref(), out_msgs)
        }
        GameplayRpcOp::SyncCutsceneClock { seq_name, time_sec } => {
            st.cinematics
                .rpc_sync_cutscene_clock(g, seq_name.as_deref(), time_sec, out_msgs)
        }
        GameplayRpcOp::SetGamePaused { .. } => unreachable!("handled prior to lock"),
        GameplayRpcOp::ExecuteCheat {
            from_peer,
            from_name,
            action,
        } => {
            let patch = execute_sandbox_cheat_locked(
                st,
                g,
                from_peer,
                &from_name,
                action,
                out_msgs,
                out_toasts,
            )?;
            Ok(serde_json::json!({
                "ok": true,
                "patch": patch,
                "free_shopping": st.free_shopping,
                "unlimited_lights": st.unlimited_lights,
                "move_speed_pct": st.move_speed_pct,
                "time_of_day": st.time_of_day.desired_preset().as_str(),
                "executed_cheat_reqs": st.executed_cheat_reqs,
                "rejected_cheat_reqs": st.rejected_cheat_reqs,
            }))
        }
        GameplayRpcOp::InspectUe { target } => {
            let Some(g) = g else {
                return Err("engine globals not ready".to_string());
            };
            if target == "decorations_parity" {
                return Ok(unsafe { st.decorations.inspect_live_decorations_parity(g) });
            }
            if target == "held_glow_inspect" {
                let proxy_ptrs = st.proxies.registered_proxy_actor_ptrs(g);
                return Ok(unsafe { inspect_held_glow_deep(g, &proxy_ptrs) });
            }
            if target == "lighting_sublevels" || target == "time_of_day" {
                return Ok(unsafe { time_of_day::inspect_lighting_sublevels_ue(g) });
            }
            if target == "main_menu_slots" {
                return Ok(unsafe { inspect_main_menu_slots_ue(g) });
            }
            let proxy_ptrs = st.proxies.registered_proxy_actor_ptrs(g);
            Ok(unsafe { inspect_ue_target(g, &target, &proxy_ptrs) })
        }
    }
}

unsafe fn inspect_ue_target(
    g: &EngineGlobals,
    target: &str,
    proxy_ptrs: &[usize],
) -> serde_json::Value {
    use core::mem::size_of;
    use lutt_ue5::{
        field_cast_flags, global_name_pool, is_readable_range, read_bool_property,
        resolve_property_offset, static_find_object, FName, FProperty, FRotator, FUObjectArray,
        FVector, TArray, UClass, UFunction, UStruct,
    };
    use crate::ui::registry::ue_ui;

    unsafe fn obj_label(g: &EngineGlobals, obj: *mut UObject) -> String {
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

    unsafe fn dump_struct(
        g: &EngineGlobals,
        cls: *const UClass,
        inst: Option<*mut UObject>,
        max_depth: usize,
    ) -> serde_json::Value {
        let Some(pool) = global_name_pool(g) else {
            return serde_json::json!({"error": "no_pool"});
        };
        let mut funcs = Vec::new();
        let mut props = Vec::new();
        let mut cur: *const UStruct = &(*cls).base;
        let mut depth = 0usize;
        while !cur.is_null() && depth < max_depth {
            let sname = pool
                .resolve_name((*cur).base.base.name_private)
                .unwrap_or_default();
            if matches!(
                sname.as_str(),
                "Object" | "Actor" | "Pawn" | "Character" | "ActorComponent" | "SceneComponent" | "UserWidget" | "Widget"
            ) && depth > 0
            {
                break;
            }
            // Functions
            let mut ch = (*cur).children;
            while !ch.is_null() && is_readable_range(ch as usize, size_of::<UFunction>()) {
                let fname = pool
                    .resolve_name((*ch).base.name_private)
                    .unwrap_or_default();
                let fptr = ch as *const UFunction;
                let mut params = Vec::new();
                let mut pf = (*fptr).base.child_properties;
                while !pf.is_null() && is_readable_range(pf as usize, size_of::<FProperty>()) {
                    let p = &*(pf as *const FProperty);
                    let pname = pool.resolve_name(p.base.name_private).unwrap_or_default();
                    let ptype = if !p.base.class_private.is_null()
                        && is_readable_range(p.base.class_private as usize, 40)
                    {
                        pool.resolve_name((*p.base.class_private).name)
                            .unwrap_or_default()
                    } else {
                        "?".to_string()
                    };
                    params.push(serde_json::json!({
                        "name": pname,
                        "type": ptype,
                        "size": p.element_size,
                        "off": p.offset_internal,
                        "flags": format!("0x{:x}", p.property_flags),
                    }));
                    pf = (*pf).next;
                }
                funcs.push(serde_json::json!({
                    "owner": sname,
                    "name": fname,
                    "num_parms": (*fptr).num_parms,
                    "parms_size": (*fptr).parms_size,
                    "params": params,
                }));
                ch = (*ch).next;
            }
            // Properties
            let mut fld = (*cur).child_properties;
            while !fld.is_null() && is_readable_range(fld as usize, size_of::<FProperty>()) {
                let is_p = (*fld).class_private.is_null()
                    || ((*(*fld).class_private).cast_flags & field_cast_flags::CASTCLASS_FPROPERTY)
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
                        "?".to_string()
                    };
                    let val = if let Some(obj) = inst {
                        let off = p.offset_internal.max(0) as usize;
                        let addr = (obj as usize).saturating_add(off);
                        match ptype.as_str() {
                            "ObjectProperty" | "ClassProperty" | "ObjectPropertyBase" => {
                                if is_readable_range(addr, 8) {
                                    let ptr = *(addr as *const *mut UObject);
                                    serde_json::json!(obj_label(g, ptr))
                                } else {
                                    serde_json::json!("unreadable")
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
                                    serde_json::json!(*(addr as *const i32))
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "FloatProperty" => {
                                if is_readable_range(addr, 4) {
                                    serde_json::json!(*(addr as *const f32))
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "DoubleProperty" => {
                                if is_readable_range(addr, 8) {
                                    serde_json::json!(*(addr as *const f64))
                                } else {
                                    serde_json::json!(null)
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
                            "MapProperty" => {
                                // TMap<K,V> starts with TSet -> TSparseArray<...> -> Data (16B) + AllocationFlags... Num at +8 in TArray
                                if is_readable_range(addr + 12, 4) {
                                    let num = *(addr.wrapping_add(8) as *const i32);
                                    serde_json::json!(format!("sparse_num={num}"))
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            "NameProperty" => {
                                if is_readable_range(addr, size_of::<FName>()) {
                                    serde_json::json!(pool.resolve_name(*(addr as *const FName)))
                                } else {
                                    serde_json::json!(null)
                                }
                            }
                            _ => serde_json::json!(null),
                        }
                    } else {
                        serde_json::json!(null)
                    };
                    props.push(serde_json::json!({
                        "owner": sname,
                        "name": pname,
                        "type": ptype,
                        "size": p.element_size,
                        "off": p.offset_internal,
                        "val": val,
                    }));
                }
                fld = (*fld).next;
            }
            cur = (*cur).super_struct;
            depth += 1;
        }
        serde_json::json!({ "funcs": funcs, "props": props })
    }

    if let Some(cls_name) = target.strip_prefix("class_deep:") {
        let live = ue_ui::find_live_objects_by_class(g, cls_name);
        if let Some(&obj) = live.first() {
            let mut out = dump_struct(g, (*obj).class_private, Some(obj), 6);
            out["live_count"] = serde_json::json!(live.len());
            out["sample_obj"] = serde_json::json!(obj_label(g, obj));
            return out;
        }
        return serde_json::json!({"error": format!("class_deep {cls_name} not found")});
    }

    if let Some(cls_name) = target.strip_prefix("class:") {
        let live = ue_ui::find_live_objects_by_class(g, cls_name);
        if let Some(&obj) = live.first() {
            let mut out = dump_struct(g, (*obj).class_private, Some(obj), 3);
            out["live_count"] = serde_json::json!(live.len());
            out["sample_obj"] = serde_json::json!(obj_label(g, obj));
            return out;
        }
        if g.guobject_array != 0 {
            if let Some(pool) = global_name_pool(g) {
                let arr = &*(g.guobject_array as *const FUObjectArray);
                for i in 0..arr.num_elements() {
                    if let Some(obj) = arr.get_object(i) {
                        if pool.resolve_name((*obj).name_private).as_deref() == Some(cls_name) {
                            return dump_struct(g, obj as *const UClass, None, 3);
                        }
                    }
                }
            }
        }
        return serde_json::json!({"error": format!("class {cls_name} not found")});
    }

    // "live_diag": comprehensive runtime probe for outfits, held items, sockets, nametags, cheer meter, DPI scale.
    let Some(pool) = global_name_pool(g) else {
        return serde_json::json!({"error": "no_pool"});
    };
    let world = ue_ui::get_live_gworld(g);
    let pc = world.and_then(|w| ue_ui::get_primary_player_controller(g, w));
    let local_pawn = pc.and_then(|p| {
        ue_ui::read_obj_prop(g, p, "AcknowledgedPawn").or_else(|| ue_ui::read_obj_prop(g, p, "Pawn"))
    });

    unsafe fn inspect_character(g: &EngineGlobals, actor: *mut UObject) -> serde_json::Value {
        let Some(pool) = global_name_pool(g) else {
            return serde_json::json!(null);
        };
        unsafe fn read_fvec(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Option<[f64; 3]> {
            let pool = global_name_pool(g)?;
            if obj.is_null() || (*obj).class_private.is_null() {
                return None;
            }
            let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
            let addr = (obj as usize).saturating_add(info.offset);
            if !is_readable_range(addr, size_of::<FVector>()) {
                return None;
            }
            let v = core::ptr::read_unaligned(addr as *const FVector);
            Some([v.x, v.y, v.z])
        }
        unsafe fn read_frot(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Option<[f64; 3]> {
            let pool = global_name_pool(g)?;
            if obj.is_null() || (*obj).class_private.is_null() {
                return None;
            }
            let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
            let addr = (obj as usize).saturating_add(info.offset);
            if !is_readable_range(addr, size_of::<FRotator>()) {
                return None;
            }
            let r = core::ptr::read_unaligned(addr as *const FRotator);
            Some([r.pitch, r.yaw, r.roll])
        }
        let loc = ue_ui::find_fn_on_obj(g, actor, "K2_GetActorLocation").and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, actor, f).ok()?;
            let v = p.read_prop::<FVector>(g, f, "ReturnValue")?;
            Some([v.x, v.y, v.z])
        });
        let capsule_hh = ue_ui::read_obj_prop(g, actor, "CapsuleComponent").and_then(|cap| {
            let f = ue_ui::find_fn_on_obj(g, cap, "GetScaledCapsuleHalfHeight")?;
            let mut p = ue_ui::DynParams::new();
            p.call(g, cap, f).ok()?;
            p.read_prop::<f32>(g, f, "ReturnValue")
        });
        let mut sockets = Vec::new();
        let mut socket_locs = serde_json::Map::new();
        if let Some(mesh) = ue_ui::read_obj_prop(g, actor, "CharacterMesh0")
            .or_else(|| ue_ui::read_obj_prop(g, actor, "Mesh"))
        {
            if let Some(f) = ue_ui::find_fn_on_obj(g, mesh, "GetAllSocketNames") {
                let mut p = ue_ui::DynParams::new();
                if p.call(g, mesh, f).is_ok() {
                    if let Some(arr) = p.read_prop::<TArray<FName>>(g, f, "ReturnValue") {
                        for &fnm in arr.as_slice().iter().take(120) {
                            if let Some(s) = pool.resolve_name(fnm) {
                                let sl = s.to_ascii_lowercase();
                                if sl.contains("hand")
                                    || sl.contains("head")
                                    || sl.contains("neck")
                                    || sl.contains("body")
                                    || sl.contains("item")
                                    || sl.contains("object")
                                    || sl.contains("socket")
                                    || sl.contains("arm")
                                    || sl.contains("wrist")
                                    || sl.contains("prop")
                                {
                                    sockets.push(s);
                                }
                            }
                        }
                    }
                }
            }
            for sname in [
                "RightHand",
                "LeftHand",
                "Head",
                "head",
                "hand_r",
                "hand_l",
                "Hand_R",
                "Hand_L",
                "Item_R",
                "ObjectRight",
            ] {
                if let (Some(f), Ok(fnm)) = (
                    ue_ui::find_fn_on_obj(g, mesh, "GetSocketLocation"),
                    fname_from_str(g, sname, EFindName::Add),
                ) {
                    let mut p = ue_ui::DynParams::new();
                    p.write_prop::<FName>(g, f, "InSocketName", fnm);
                    if p.call(g, mesh, f).is_ok() {
                        if let Some(v) = p.read_prop::<FVector>(g, f, "ReturnValue") {
                            socket_locs.insert(sname.to_string(), serde_json::json!([v.x, v.y, v.z]));
                        }
                    }
                }
            }
        }
        // Inspect all SceneComponents on actor via K2_GetComponentsByClass
        let mut comps = Vec::new();
        let sc_cls = ue_ui::find_or_load_class(g, "/Script/Engine.SceneComponent");
        if !sc_cls.is_null() {
            if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_GetComponentsByClass") {
                let mut p = ue_ui::DynParams::new();
                p.write_prop::<*mut UObject>(g, f, "ComponentClass", sc_cls as *mut UObject);
                if p.call(g, actor, f).is_ok() {
                    if let Some(arr) = p.read_prop::<TArray<*mut UObject>>(g, f, "ReturnValue") {
                        for &c in arr.as_slice().iter().take(60) {
                            if c.is_null() || !is_readable_range(c as usize, size_of::<UObject>()) {
                                continue;
                            }
                            let attach_sock = ue_ui::find_fn_on_obj(g, c, "GetAttachSocketName").and_then(|sf| {
                                let mut sp = ue_ui::DynParams::new();
                                sp.call(g, c, sf).ok()?;
                                let fnm = sp.read_prop::<FName>(g, sf, "ReturnValue")?;
                                pool.resolve_name(fnm)
                            });
                            let rel_loc = read_fvec(g, c, "RelativeLocation");
                            let rel_rot = read_frot(g, c, "RelativeRotation");
                            let rel_scl = read_fvec(g, c, "RelativeScale3D");
                            let sk_asset = ue_ui::read_obj_prop(g, c, "SkeletalMesh")
                                .or_else(|| ue_ui::read_obj_prop(g, c, "SkinnedAsset"))
                                .or_else(|| ue_ui::read_obj_prop(g, c, "StaticMesh"))
                                .map(|m| obj_label(g, m));
                            let vis = ue_ui::find_fn_on_obj(g, c, "IsVisible").and_then(|vf| {
                                let mut vp = ue_ui::DynParams::new();
                                vp.call(g, c, vf).ok()?;
                                vp.read_prop::<u8>(g, vf, "ReturnValue").map(|b| b != 0)
                            });
                            comps.push(serde_json::json!({
                                "label": obj_label(g, c),
                                "sock": attach_sock,
                                "mesh": sk_asset,
                                "vis": vis,
                                "rel_loc": rel_loc,
                                "rel_rot": rel_rot,
                                "rel_scl": rel_scl,
                            }));
                        }
                    }
                }
            }
        }
        // Attached actors (e.g., EquippedItem / held cable / scissors)
        let mut attached = Vec::new();
        if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "GetAttachedActors") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_bool(g, f, "bResetArray", true);
            let _ = p.write_bool(g, f, "bRecursivelyIncludeAttachedActors", true);
            if p.call(g, actor, f).is_ok() {
                if let Some(arr) = p.read_prop::<TArray<*mut UObject>>(g, f, "OutActors") {
                    for &aa in arr.as_slice().iter().take(20) {
                        if aa.is_null() || !is_readable_range(aa as usize, size_of::<UObject>()) {
                            continue;
                        }
                        let root = ue_ui::read_obj_prop(g, aa, "RootComponent");
                        let sock = root.and_then(|r| {
                            let sf = ue_ui::find_fn_on_obj(g, r, "GetAttachSocketName")?;
                            let mut sp = ue_ui::DynParams::new();
                            sp.call(g, r, sf).ok()?;
                            pool.resolve_name(sp.read_prop::<FName>(g, sf, "ReturnValue")?)
                        });
                        let parent = root.and_then(|r| {
                            let pf = ue_ui::find_fn_on_obj(g, r, "GetAttachParent")?;
                            let mut pp = ue_ui::DynParams::new();
                            pp.call(g, r, pf).ok()?;
                            pp.read_prop::<*mut UObject>(g, pf, "ReturnValue")
                                .map(|o| obj_label(g, o))
                        });
                        let rloc = root.and_then(|r| read_fvec(g, r, "RelativeLocation"));
                        let rrot = root.and_then(|r| read_frot(g, r, "RelativeRotation"));
                        let rscl = root.and_then(|r| read_fvec(g, r, "RelativeScale3D"));
                        attached.push(serde_json::json!({
                            "label": obj_label(g, aa),
                            "parent": parent,
                            "sock": sock,
                            "rel_loc": rloc,
                            "rel_rot": rrot,
                            "rel_scl": rscl,
                        }));
                    }
                }
            }
        }
        let eq = ue_ui::read_obj_prop(g, actor, "EquippedItem").map(|e| obj_label(g, e));
        let cm = ue_ui::read_obj_prop(g, actor, "CustomClothingManager")
            .map(|c| dump_struct(g, (*c).class_private, Some(c), 2));
        serde_json::json!({
            "label": obj_label(g, actor),
            "loc": loc,
            "capsule_hh": capsule_hh,
            "equipped": eq,
            "sockets": sockets,
            "socket_locs": socket_locs,
            "comps": comps,
            "attached_actors": attached,
            "cm": cm,
        })
    }

    // CheerMeter inspection
    let mut cheer_info = Vec::new();
    for cmw in ue_ui::find_live_objects_by_class(g, "UI_CheerMeter_v2_C") {
        let vis = ue_ui::get_widget_visibility(g, cmw);
        let op = ue_ui::find_fn_on_obj(g, cmw, "GetRenderOpacity").and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, cmw, f).ok()?;
            p.read_prop::<f32>(g, f, "ReturnValue")
        });
        let is_vis = ue_ui::find_fn_on_obj(g, cmw, "IsVisible").and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, cmw, f).ok()?;
            p.read_prop::<u8>(g, f, "ReturnValue").map(|b| b != 0)
        });
        let mut parents = Vec::new();
        let mut cur = cmw;
        for _ in 0..8 {
            let Some(gf) = ue_ui::find_fn_on_obj(g, cur, "GetParent") else { break };
            let mut gp = ue_ui::DynParams::new();
            if gp.call(g, cur, gf).is_err() {
                break;
            }
            let Some(par) = gp.read_prop::<*mut UObject>(g, gf, "ReturnValue") else { break };
            if par.is_null() || !is_readable_range(par as usize, size_of::<UObject>()) {
                break;
            }
            let pv = ue_ui::get_widget_visibility(g, par);
            let po = ue_ui::find_fn_on_obj(g, par, "GetRenderOpacity").and_then(|f| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, par, f).ok()?;
                p.read_prop::<f32>(g, f, "ReturnValue")
            });
            parents.push(serde_json::json!({"label": obj_label(g, par), "vis": pv, "opacity": po}));
            cur = par;
        }
        let mut tree_widgets = Vec::new();
        if let Some(wt) = ue_ui::read_obj_prop(g, cmw, "WidgetTree") {
            if let Some(info) = resolve_property_offset(&(*(*wt).class_private).base, pool, "AllWidgets") {
                let arr = &*((wt as usize + info.offset) as *const TArray<*mut UObject>);
                for &w in arr.as_slice().iter().take(40) {
                    if w.is_null() || !is_readable_range(w as usize, size_of::<UObject>()) {
                        continue;
                    }
                    let wv = ue_ui::get_widget_visibility(g, w);
                    let wo = ue_ui::find_fn_on_obj(g, w, "GetRenderOpacity").and_then(|f| {
                        let mut p = ue_ui::DynParams::new();
                        p.call(g, w, f).ok()?;
                        p.read_prop::<f32>(g, f, "ReturnValue")
                    });
                    tree_widgets.push(serde_json::json!({"label": obj_label(g, w), "vis": wv, "opacity": wo}));
                }
            }
        }
        cheer_info.push(serde_json::json!({
            "label": obj_label(g, cmw),
            "vis": vis,
            "is_vis": is_vis,
            "opacity": op,
            "parents": parents,
            "children": tree_widgets,
            "meta": dump_struct(g, (*cmw).class_private, Some(cmw), 2),
        }));
    }

    // Viewport DPI scale & size
    let mut vp_scale: Option<f32> = None;
    let wll_cdo = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        "/Script/UMG.Default__WidgetLayoutLibrary",
        false,
    );
    if !wll_cdo.is_null() {
        if let (Some(w), Some(f)) = (world, ue_ui::find_fn_on_obj(g, wll_cdo, "GetViewportScale")) {
            let mut p = ue_ui::DynParams::new();
            p.write_prop::<*mut UObject>(g, f, "WorldContextObject", w);
            if p.call(g, wll_cdo, f).is_ok() {
                vp_scale = p.read_prop::<f32>(g, f, "ReturnValue");
            }
        }
    }
    let vp_size = pc.and_then(|p| {
        let f = ue_ui::find_fn_on_obj(g, p, "GetViewportSize")?;
        let mut dp = ue_ui::DynParams::new();
        dp.call(g, p, f).ok()?;
        let sx = dp.read_prop::<i32>(g, f, "SizeX")?;
        let sy = dp.read_prop::<i32>(g, f, "SizeY")?;
        Some([sx, sy])
    });

    serde_json::json!({
        "vp_scale": vp_scale,
        "vp_size": vp_size,
        "local_pawn": local_pawn.map(|a| inspect_character(g, a)),
        "first_proxy": proxy_ptrs.first().copied().map(|a| inspect_character(g, a as *mut UObject)),
        "cheer_meters": cheer_info,
    })
}

unsafe fn inspect_held_glow_deep(
    g: &EngineGlobals,
    proxy_ptrs: &[usize],
) -> serde_json::Value {
    use core::ffi::c_void;
    use core::mem::size_of;
    use lutt_ue5::{
        find_property, fname_from_str, global_name_pool, is_readable_range, read_bool_property,
        resolve_property_offset, static_find_object, EFindName, FArrayProperty, FLinearColor,
        FMemory, FName, FRotator, FStructProperty, FTransform, FVector, TArray, UObject, UStruct,
    };
    use crate::ui::registry::ue_ui;

    unsafe fn obj_path(g: &EngineGlobals, obj: *mut UObject) -> String {
        if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
            return String::new();
        }
        let Some(pool) = global_name_pool(g) else {
            return String::new();
        };
        let mut parts = Vec::new();
        let mut cur = obj;
        for _ in 0..12 {
            if cur.is_null() || !is_readable_range(cur as usize, size_of::<UObject>()) {
                break;
            }
            let Some(nm) = pool.resolve_name((*cur).name_private) else {
                break;
            };
            parts.push(nm);
            cur = (*cur).outer_private;
        }
        parts.reverse();
        if parts.len() <= 1 {
            parts.join("")
        } else {
            format!("{}.{}", parts[0], parts[1..].join(":"))
        }
    }

    unsafe fn obj_label(g: &EngineGlobals, obj: *mut UObject) -> String {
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

    unsafe fn read_f32_or_f64(g: &EngineGlobals, obj: *mut UObject, name: &str) -> Option<f64> {
        let pool = global_name_pool(g)?;
        let cls = (*obj).class_private;
        if cls.is_null() {
            return None;
        }
        let fp = find_property(&(*cls).base, pool, name)?;
        let off = (*fp).offset_internal.max(0) as usize;
        let addr = (obj as usize).saturating_add(off);
        match (*fp).element_size {
            4 if is_readable_range(addr, 4) => Some(core::ptr::read_unaligned(addr as *const f32) as f64),
            8 if is_readable_range(addr, 8) => Some(core::ptr::read_unaligned(addr as *const f64)),
            _ => None,
        }
    }

    unsafe fn read_u8_prop(g: &EngineGlobals, obj: *mut UObject, name: &str) -> Option<u8> {
        let pool = global_name_pool(g)?;
        let cls = (*obj).class_private;
        if cls.is_null() {
            return None;
        }
        let info = resolve_property_offset(&(*cls).base, pool, name)?;
        let addr = (obj as usize).saturating_add(info.offset);
        is_readable_range(addr, 1).then(|| core::ptr::read_unaligned(addr as *const u8))
    }

    unsafe fn read_bool_p(g: &EngineGlobals, obj: *mut UObject, name: &str) -> Option<bool> {
        let pool = global_name_pool(g)?;
        let cls = (*obj).class_private;
        if cls.is_null() {
            return None;
        }
        let info = resolve_property_offset(&(*cls).base, pool, name)?;
        read_bool_property(obj as *const u8, &info)
    }

    unsafe fn read_fvec_p(g: &EngineGlobals, obj: *mut UObject, name: &str) -> Option<[f64; 3]> {
        let pool = global_name_pool(g)?;
        let cls = (*obj).class_private;
        if cls.is_null() {
            return None;
        }
        let info = resolve_property_offset(&(*cls).base, pool, name)?;
        let addr = (obj as usize).saturating_add(info.offset);
        if !is_readable_range(addr, size_of::<FVector>()) {
            return None;
        }
        let v = core::ptr::read_unaligned(addr as *const FVector);
        Some([v.x, v.y, v.z])
    }

    unsafe fn read_frot_p(g: &EngineGlobals, obj: *mut UObject, name: &str) -> Option<[f64; 3]> {
        let pool = global_name_pool(g)?;
        let cls = (*obj).class_private;
        if cls.is_null() {
            return None;
        }
        let info = resolve_property_offset(&(*cls).base, pool, name)?;
        let addr = (obj as usize).saturating_add(info.offset);
        if !is_readable_range(addr, size_of::<FRotator>()) {
            return None;
        }
        let r = core::ptr::read_unaligned(addr as *const FRotator);
        Some([r.pitch, r.yaw, r.roll])
    }

    unsafe fn call_comp_world_scale(g: &EngineGlobals, comp: *mut UObject) -> Option<[f64; 3]> {
        let f = ue_ui::find_fn_on_obj(g, comp, "K2_GetComponentScale")?;
        let mut p = ue_ui::DynParams::new();
        p.call(g, comp, f).ok()?;
        let v = p.read_prop::<FVector>(g, f, "ReturnValue")?;
        Some([v.x, v.y, v.z])
    }

    unsafe fn call_comp_bounds(g: &EngineGlobals, comp: *mut UObject) -> Option<serde_json::Value> {
        let ksl = static_find_object(
            g,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            "/Script/Engine.Default__KismetSystemLibrary",
            false,
        );
        if ksl.is_null() {
            return None;
        }
        let f = ue_ui::find_fn_on_obj(g, ksl, "GetComponentBounds")?;
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop::<*mut UObject>(g, f, "Component", comp);
        p.call(g, ksl, f).ok()?;
        let origin = p.read_prop::<FVector>(g, f, "Origin");
        let extent = p.read_prop::<FVector>(g, f, "BoxExtent");
        let radius = p.read_prop::<f32>(g, f, "SphereRadius");
        Some(serde_json::json!({
            "origin": origin.map(|v| [v.x, v.y, v.z]),
            "box_extent": extent.map(|v| [v.x, v.y, v.z]),
            "sphere_radius": radius,
        }))
    }

    unsafe fn read_char_socket_scale(
        g: &EngineGlobals,
        pawn: *mut UObject,
        socket_name: &str,
    ) -> Option<[f64; 3]> {
        let mesh = ue_ui::read_obj_prop(g, pawn, "CharacterMesh0")
            .or_else(|| ue_ui::read_obj_prop(g, pawn, "Mesh"))?;
        let f = ue_ui::find_fn_on_obj(g, mesh, "GetSocketTransform")?;
        let fnm = fname_from_str(g, socket_name, EFindName::Add).ok()?;
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop::<FName>(g, f, "InSocketName", fnm);
        let _ = p.write_prop::<u8>(g, f, "TransformSpace", 0u8);
        p.call(g, mesh, f).ok()?;
        let tf = p.read_prop::<FTransform>(g, f, "ReturnValue")?;
        Some([tf.scale3d.x, tf.scale3d.y, tf.scale3d.z])
    }

    unsafe fn read_color_p(g: &EngineGlobals, obj: *mut UObject, name: &str) -> Option<[f32; 4]> {
        let pool = global_name_pool(g)?;
        let cls = (*obj).class_private;
        if cls.is_null() {
            return None;
        }
        let fp = find_property(&(*cls).base, pool, name)?;
        let off = (*fp).offset_internal.max(0) as usize;
        let addr = (obj as usize).saturating_add(off);
        if (*fp).element_size == 4 && is_readable_range(addr, 4) {
            let bgra = core::ptr::read_unaligned(addr as *const [u8; 4]);
            Some([
                bgra[2] as f32 / 255.0,
                bgra[1] as f32 / 255.0,
                bgra[0] as f32 / 255.0,
                bgra[3] as f32 / 255.0,
            ])
        } else if (*fp).element_size == 16 && is_readable_range(addr, 16) {
            let c = core::ptr::read_unaligned(addr as *const FLinearColor);
            Some([c.r, c.g, c.b, c.a])
        } else {
            None
        }
    }

    unsafe fn dump_mid_params(g: &EngineGlobals, mat: *mut UObject) -> serde_json::Value {
        let Some(pool) = global_name_pool(g) else {
            return serde_json::json!({});
        };
        let cls = (*mat).class_private;
        if cls.is_null() {
            return serde_json::json!({});
        }
        let mut scalars = serde_json::Map::new();
        let mut vectors = serde_json::Map::new();
        for (arr_name, is_vec) in [("ScalarParameterValues", false), ("VectorParameterValues", true)] {
            let Some(fp) = find_property(&(*cls).base, pool, arr_name) else {
                continue;
            };
            let ap = &*(fp as *const FArrayProperty);
            if ap.inner.is_null() || !is_readable_range(ap.inner as usize, size_of::<FStructProperty>()) {
                continue;
            }
            let inner = &*ap.inner;
            let elem_sz = inner.element_size.max(0) as usize;
            let sp = &*(ap.inner as *const FStructProperty);
            if elem_sz < 16 || sp.struct_type.is_null() || !is_readable_range(sp.struct_type as usize, size_of::<UStruct>()) {
                continue;
            }
            let Some(info_p) = find_property(sp.struct_type as *const UStruct, pool, "ParameterInfo") else {
                continue;
            };
            let Some(val_p) = find_property(sp.struct_type as *const UStruct, pool, "ParameterValue") else {
                continue;
            };
            let info_off = (*info_p).offset_internal.max(0) as usize;
            let val_off = (*val_p).offset_internal.max(0) as usize;
            let arr_addr = (mat as usize).saturating_add((*fp).offset_internal.max(0) as usize);
            if !is_readable_range(arr_addr, size_of::<TArray<u8>>()) {
                continue;
            }
            let arr = &*(arr_addr as *const TArray<u8>);
            let len = arr.len().min(64);
            if len == 0 || arr.data.is_null() || !is_readable_range(arr.data as usize, len * elem_sz) {
                continue;
            }
            for i in 0..len {
                let base = (arr.data as usize).saturating_add(i * elem_sz);
                let fnm = core::ptr::read_unaligned((base + info_off) as *const FName);
                let pname = pool.resolve_name(fnm).unwrap_or_else(|| format!("param_{i}"));
                if is_vec {
                    let c = core::ptr::read_unaligned((base + val_off) as *const FLinearColor);
                    vectors.insert(pname, serde_json::json!([c.r, c.g, c.b, c.a]));
                } else {
                    let v = core::ptr::read_unaligned((base + val_off) as *const f32);
                    scalars.insert(pname, serde_json::json!(v));
                }
            }
        }
        serde_json::json!({ "scalars": scalars, "vectors": vectors })
    }

    unsafe fn inspect_actor_glow(g: &EngineGlobals, actor: *mut UObject) -> serde_json::Value {
        let mut comps_out = Vec::new();
        let sc_cls = ue_ui::find_or_load_class(g, "/Script/Engine.SceneComponent");
        if !sc_cls.is_null() {
            if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_GetComponentsByClass") {
                let mut p = ue_ui::DynParams::new();
                p.write_prop::<*mut UObject>(g, f, "ComponentClass", sc_cls as *mut UObject);
                if p.call(g, actor, f).is_ok() {
                    if let Some(arr) = p.read_prop::<TArray<*mut UObject>>(g, f, "ReturnValue") {
                        for &c in arr.as_slice().iter().take(24) {
                            if c.is_null() || !is_readable_range(c as usize, size_of::<UObject>()) {
                                continue;
                            }
                            let clbl = obj_label(g, c);
                            let mesh = ue_ui::read_obj_prop(g, c, "SkeletalMesh")
                                .or_else(|| ue_ui::read_obj_prop(g, c, "SkinnedAsset"))
                                .or_else(|| ue_ui::read_obj_prop(g, c, "StaticMesh"))
                                .map(|m| obj_path(g, m));
                            let mut mats = Vec::new();
                            if let Some(get_mat) = ue_ui::find_fn_on_obj(g, c, "GetMaterial") {
                                for slot in 0i32..3 {
                                    let mut gp = ue_ui::DynParams::new();
                                    let _ = gp.write_prop::<i32>(g, get_mat, "ElementIndex", slot);
                                    if gp.call(g, c, get_mat).is_ok() {
                                        if let Some(mptr) = gp
                                            .read_prop::<*mut UObject>(g, get_mat, "ReturnValue")
                                            .filter(|x| !x.is_null() && is_readable_range(*x as usize, size_of::<UObject>()))
                                        {
                                            let parent = ue_ui::read_obj_prop(g, mptr, "Parent").map(|pm| obj_path(g, pm));
                                            mats.push(serde_json::json!({
                                                "slot": slot,
                                                "mat": obj_path(g, mptr),
                                                "parent": parent,
                                                "params": dump_mid_params(g, mptr),
                                            }));
                                        }
                                    }
                                }
                            }
                            let light = if clbl.contains("LightComponent") {
                                Some(serde_json::json!({
                                    "intensity": read_f32_or_f64(g, c, "Intensity"),
                                    "intensity_units": read_u8_prop(g, c, "IntensityUnits"),
                                    "attenuation_radius": read_f32_or_f64(g, c, "AttenuationRadius"),
                                    "source_radius": read_f32_or_f64(g, c, "SourceRadius"),
                                    "soft_source_radius": read_f32_or_f64(g, c, "SoftSourceRadius"),
                                    "light_color": read_color_p(g, c, "LightColor"),
                                    "use_temperature": read_bool_p(g, c, "bUseTemperature"),
                                    "temperature": read_f32_or_f64(g, c, "Temperature"),
                                    "use_inv_sq": read_bool_p(g, c, "bUseInverseSquaredFalloff"),
                                    "falloff_exp": read_f32_or_f64(g, c, "LightFalloffExponent"),
                                    "cast_shadows": read_bool_p(g, c, "CastShadows"),
                                    "affects_world": read_bool_p(g, c, "bAffectsWorld"),
                                    "rel_loc": read_fvec_p(g, c, "RelativeLocation"),
                                    "is_vis": ue_ui::find_fn_on_obj(g, c, "IsVisible").and_then(|vf| {
                                        let mut vp = ue_ui::DynParams::new();
                                        vp.call(g, c, vf).ok()?;
                                        vp.read_prop::<u8>(g, vf, "ReturnValue").map(|b| b != 0)
                                    }),
                                }))
                            } else {
                                None
                            };
                            let sim_phys = ue_ui::find_fn_on_obj(g, c, "IsSimulatingPhysics").and_then(|pf| {
                                let mut pp = ue_ui::DynParams::new();
                                let _ = pp.write_prop::<FName>(g, pf, "BoneName", FName::NONE);
                                pp.call(g, c, pf).ok()?;
                                pp.read_prop::<u8>(g, pf, "ReturnValue").map(|b| b != 0)
                            });
                            let col_enabled = ue_ui::find_fn_on_obj(g, c, "GetCollisionEnabled").and_then(|cf| {
                                let mut cp = ue_ui::DynParams::new();
                                cp.call(g, c, cf).ok()?;
                                cp.read_prop::<u8>(g, cf, "ReturnValue")
                            });
                            let mut bones_sim = Vec::new();
                            if let (Some(f_num), Some(f_bn), Some(f_sim), Some(pool)) = (
                                ue_ui::find_fn_on_obj(g, c, "GetNumBones"),
                                ue_ui::find_fn_on_obj(g, c, "GetBoneName"),
                                ue_ui::find_fn_on_obj(g, c, "IsSimulatingPhysics"),
                                global_name_pool(g),
                            ) {
                                let mut np = ue_ui::DynParams::new();
                                if np.call(g, c, f_num).is_ok() {
                                    let n = np.read_prop::<i32>(g, f_num, "ReturnValue").unwrap_or(0).clamp(0, 12);
                                    for bi in 0..n {
                                        let mut bp = ue_ui::DynParams::new();
                                        let _ = bp.write_prop::<i32>(g, f_bn, "BoneIndex", bi);
                                        if bp.call(g, c, f_bn).is_ok() {
                                            if let Some(bn) = bp.read_prop::<FName>(g, f_bn, "ReturnValue") {
                                                let mut sp = ue_ui::DynParams::new();
                                                let _ = sp.write_prop::<FName>(g, f_sim, "BoneName", bn);
                                                let bsim = sp.call(g, c, f_sim).ok().and_then(|_| {
                                                    sp.read_prop::<u8>(g, f_sim, "ReturnValue").map(|b| b != 0)
                                                });
                                                bones_sim.push(serde_json::json!({
                                                    "i": bi,
                                                    "name": pool.resolve_name(bn),
                                                    "sim": bsim,
                                                }));
                                            }
                                        }
                                    }
                                }
                            }
                            comps_out.push(serde_json::json!({
                                "label": clbl,
                                "mesh": mesh,
                                "rel_loc": read_fvec_p(g, c, "RelativeLocation"),
                                "rel_rot": read_frot_p(g, c, "RelativeRotation"),
                                "rel_scl": read_fvec_p(g, c, "RelativeScale3D"),
                                "world_scl": call_comp_world_scale(g, c),
                                "bounds": call_comp_bounds(g, c),
                                "simulating_physics": sim_phys,
                                "collision_enabled": col_enabled,
                                "phys_tf_mode": read_u8_prop(g, c, "PhysicsTransformUpdateMode"),
                                "bones": bones_sim,
                                "mats": mats,
                                "light": light,
                            }));
                        }
                        let mem = FMemory::from_globals(g);
                        if mem.is_valid() && !arr.data.is_null() {
                            mem.free(arr.data as *mut c_void);
                        }
                    }
                }
            }
        }
        let style_obj = ue_ui::read_obj_prop(g, actor, "Dec Style")
            .or_else(|| ue_ui::read_obj_prop(g, actor, "DecStyle"));
        let style_info = style_obj.map(|so| {
            let mut spawned_meshes = Vec::new();
            let mut colors = Vec::new();
            if let Some(pool) = global_name_pool(g) {
                let scls = (*so).class_private;
                if !scls.is_null() {
                    if let Some(fp) = find_property(&(*scls).base, pool, "Spawned Mesh(s)") {
                        let addr = (so as usize).saturating_add((*fp).offset_internal.max(0) as usize);
                        if is_readable_range(addr, size_of::<TArray<*mut UObject>>()) {
                            let arr = &*(addr as *const TArray<*mut UObject>);
                            let len = arr.len().min(16);
                            if len > 0 && !arr.data.is_null() && is_readable_range(arr.data as usize, len * 8) {
                                for i in 0..len {
                                    let m = core::ptr::read_unaligned(arr.data.add(i));
                                    spawned_meshes.push(obj_path(g, m));
                                }
                            }
                        }
                    }
                    if let Some(fp) = find_property(&(*scls).base, pool, "Colors") {
                        let addr = (so as usize).saturating_add((*fp).offset_internal.max(0) as usize);
                        if is_readable_range(addr, size_of::<TArray<FLinearColor>>()) {
                            let arr = &*(addr as *const TArray<FLinearColor>);
                            let len = arr.len().min(16);
                            if len > 0 && !arr.data.is_null() && is_readable_range(arr.data as usize, len * 16) {
                                for i in 0..len {
                                    let c = core::ptr::read_unaligned(arr.data.add(i));
                                    colors.push([c.r, c.g, c.b, c.a]);
                                }
                            }
                        }
                    }
                }
            }
            serde_json::json!({
                "path": obj_path(g, so),
                "light_intensity": read_f32_or_f64(g, so, "LightIntensity"),
                "light_catcher_color": read_color_p(g, so, "Light Catcher Color"),
                "colors": colors,
                "spawned_meshes": spawned_meshes,
            })
        });
        serde_json::json!({
            "label": obj_label(g, actor),
            "style": style_info,
            "components": comps_out,
        })
    }

    unsafe fn attached_actors_glow(g: &EngineGlobals, parent: *mut UObject) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        if let Some(f) = ue_ui::find_fn_on_obj(g, parent, "GetAttachedActors") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_bool(g, f, "bResetArray", true);
            let _ = p.write_bool(g, f, "bRecursivelyIncludeAttachedActors", true);
            if p.call(g, parent, f).is_ok() {
                if let Some(arr) = p.read_prop::<TArray<*mut UObject>>(g, f, "OutActors") {
                    for &aa in arr.as_slice().iter().take(12) {
                        if !aa.is_null() && is_readable_range(aa as usize, size_of::<UObject>()) {
                            out.push(inspect_actor_glow(g, aa));
                        }
                    }
                    let mem = FMemory::from_globals(g);
                    if mem.is_valid() && !arr.data.is_null() {
                        mem.free(arr.data as *mut c_void);
                    }
                }
            }
        }
        out
    }

    let world = ue_ui::get_live_gworld(g);
    let pc = world.and_then(|w| ue_ui::get_primary_player_controller(g, w));
    let local_pawn = pc.and_then(|p| {
        ue_ui::read_obj_prop(g, p, "AcknowledgedPawn").or_else(|| ue_ui::read_obj_prop(g, p, "Pawn"))
    });
    let local_eq = local_pawn.and_then(|lp| ue_ui::read_obj_prop(g, lp, "EquippedItem"));
    let local_inactive = local_pawn.map(|lp| {
        serde_json::json!({
            "user_is_inactive": read_bool_p(g, lp, "UserIsInactive"),
            "inactive_seq": ue_ui::read_obj_prop(g, lp, "InactiveLevelSequence").map(|o| obj_label(g, o)),
            "mouse_inactive": read_bool_p(g, lp, "MouseInactive"),
        })
    });
    let first_proxy_ptr = proxy_ptrs.first().copied();
    let first_proxy_attached = first_proxy_ptr.map(|a| attached_actors_glow(g, a as *mut UObject));
    let local_socket_scales = local_pawn.map(|lp| {
        serde_json::json!({
            "LeftHand": read_char_socket_scale(g, lp, "LeftHand"),
            "RightHand": read_char_socket_scale(g, lp, "RightHand"),
        })
    });
    let first_proxy_socket_scales = first_proxy_ptr.map(|a| {
        serde_json::json!({
            "LeftHand": read_char_socket_scale(g, a as *mut UObject, "LeftHand"),
            "RightHand": read_char_socket_scale(g, a as *mut UObject, "RightHand"),
        })
    });

    serde_json::json!({
        "local_inactive": local_inactive,
        "local_socket_scales": local_socket_scales,
        "first_proxy_socket_scales": first_proxy_socket_scales,
        "local_equipped": local_eq.map(|e| inspect_actor_glow(g, e)),
        "local_attached": local_pawn.map(|lp| attached_actors_glow(g, lp)),
        "first_proxy_attached": first_proxy_attached,
    })
}

/// Invoke real UE5 `UGameplayStatics::SetGamePaused(World, paused)` via raw `ProcessEvent`
/// so live `ProcessEvent` hooks (`cinematics::on_game_paused_changed` + `accessibility` UE-203642
/// pressed-key flush) run authentically during unfocused background playtesting.
unsafe fn invoke_ue_set_game_paused(g: &EngineGlobals, paused: bool) -> bool {
    use core::ffi::c_void;
    use lutt_ue5::{
        find_function_on_class, global_name_pool, is_readable_range, resolve_property_offset,
        static_find_object, UObject,
    };
    use crate::ui::registry::ue_ui;

    type FnRawProcessEvent = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);

    if g.process_event == 0 {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let Some(world) = ue_ui::get_live_gworld(g) else {
        return false;
    };
    let cdo = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        "/Script/Engine.Default__GameplayStatics",
        false,
    );
    if cdo.is_null() || !is_readable_range(cdo as usize, core::mem::size_of::<UObject>()) {
        return false;
    }
    let cls = (*cdo).class_private;
    if cls.is_null() {
        return false;
    }
    let Some(func) = find_function_on_class(cls, pool, "SetGamePaused") else {
        return false;
    };
    let mut buf = [0u8; 64];
    let Some(w_info) = resolve_property_offset(&(*func).base, pool, "WorldContextObject") else {
        return false;
    };
    let Some(p_info) = resolve_property_offset(&(*func).base, pool, "bPaused") else {
        return false;
    };
    if w_info.offset + core::mem::size_of::<*mut UObject>() > buf.len()
        || p_info.offset + 1 > buf.len()
    {
        return false;
    }
    core::ptr::write_unaligned(buf.as_mut_ptr().add(w_info.offset) as *mut *mut UObject, world);
    let (b_off, mask) = p_info.bool_meta.map_or((0usize, 1u8), |m| {
        (m.byte_offset as usize, if m.byte_mask == 0 { 1 } else { m.byte_mask })
    });
    if p_info.offset + b_off >= buf.len() {
        return false;
    }
    if paused {
        buf[p_info.offset + b_off] |= mask;
    } else {
        buf[p_info.offset + b_off] &= !mask;
    }
    let pe: FnRawProcessEvent = core::mem::transmute(g.process_event);
    pe(cdo as *mut c_void, func as *mut c_void, buf.as_mut_ptr() as *mut c_void);
    true
}

unsafe fn inspect_main_menu_slots_ue(g: &EngineGlobals) -> serde_json::Value {
    use core::mem::size_of;
    use lutt_ue5::{global_name_pool, is_readable_range, resolve_property_offset, FVector2D};
    use crate::ui::registry::ue_ui;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FAnchorsRaw {
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
    }

    let menus = ue_ui::find_live_objects_by_class(g, "W_MainMenu_C");
    let Some(&menu) = menus.first() else {
        return serde_json::json!({ "found": false });
    };
    let mut entries = serde_json::Map::new();
    for prop in ["Logo", "button_continue", "button_new", "button_options", "button_quit"] {
        if let Some(w) = ue_ui::read_obj_prop(g, menu, prop) {
            let slot_info = ue_ui::get_canvas_slot_pos_size(g, w).map(|(slot, pos, sz)| {
                let mut anchors = None;
                let mut alignment = None;
                if let Some(f) = ue_ui::find_fn_on_obj(g, slot, "GetAnchors") {
                    let mut p = ue_ui::DynParams::new();
                    if p.call(g, slot, f).is_ok() {
                        if let Some(a) = p.read_prop::<FAnchorsRaw>(g, f, "ReturnValue") {
                            anchors = Some([a.min_x, a.min_y, a.max_x, a.max_y]);
                        }
                    }
                }
                if let Some(f) = ue_ui::find_fn_on_obj(g, slot, "GetAlignment") {
                    let mut p = ue_ui::DynParams::new();
                    if p.call(g, slot, f).is_ok() {
                        if let Some(al) = p.read_prop::<FVector2D>(g, f, "ReturnValue") {
                            alignment = Some([al.x, al.y]);
                        }
                    }
                }
                if anchors.is_none() {
                    if let (Some(pool), false) = (global_name_pool(g), (*slot).class_private.is_null()) {
                        if let Some(info) = resolve_property_offset(&(*(*slot).class_private).base, pool, "LayoutData") {
                            let addr = (slot as usize).saturating_add(info.offset);
                            if is_readable_range(addr, size_of::<FAnchorsRaw>() + 32) {
                                // LayoutData.Offsets is 4x f32 (16 B) or 4x f64 (32 B) followed by Anchors
                                let _ = addr;
                            }
                        }
                    }
                }
                serde_json::json!({
                    "pos": [pos.x, pos.y],
                    "size": [sz.x, sz.y],
                    "anchors": anchors,
                    "alignment": alignment,
                })
            });
            entries.insert(prop.to_string(), serde_json::json!({
                "slot": slot_info,
                "vis": ue_ui::get_widget_visibility(g, w),
                "opacity": ue_ui::get_widget_render_opacity(g, w),
            }));
        }
    }
    serde_json::json!({ "found": true, "menu_count": menus.len(), "widgets": entries })
}
