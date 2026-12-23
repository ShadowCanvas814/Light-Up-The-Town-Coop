//! Domain 4: `00_MasterLevel1` 21-location split-map streaming, peer zone presence,
//! compressed zone decoration catch-up triggers, `FreeRoam`/`FollowHost`/`Warp to Peer`,
//! `TutHome -> Suburb01` first-map lock, Chuck barn & `BP_AnimObject_GarageDoor_C` sync,
//! and live Gate-2 `enter_world_from_menu`.

use core::ffi::c_void;
use std::collections::HashMap;

use lutt_protocol::messages::{NetMessage, PeerLoadState, TravelMode, TutBarnStageKind};
use lutt_protocol::{
    is_known_location, PeerId, CAMPAIGN_LOCATIONS, HOST_PEER_ID, NON_MAP_LOCATIONS,
};
use lutt_ue5::{
    find_property, fname_from_str, global_name_pool, is_readable_range, read_bool_property,
    resolve_property_offset, slate_visibility, static_find_object, static_load_object,
    with_mod_call_guard, write_bool_property, EFindName, EngineGlobals, FLinearColor, FMemory,
    FName, FString, FStructProperty, FVector, FWeakObjectPtr, TArray, UObject, UStruct, UeFString,
};
use serde::Serialize;

use crate::logger;
use crate::ui::registry::ue_ui;

/// Maximum sliding height for `BP_AnimObject_GarageDoor_C` (`TutHome`).
pub const GARAGE_DOOR_MAX_Z_CM: f32 = 275.0;
/// Open threshold for disabling nearby `BP_InteractionTrigger_C`.
pub const GARAGE_DOOR_OPEN_Z_CM: f32 = 5.0;
/// Local prediction lock window after interacting with or moving the garage door.
pub const GARAGE_DOOR_PREDICT_LOCK_SECS: f32 = 1.5;
/// Echo-suppression lock window after applying a remote `GarageDoorSync` so local polling
/// does not echo the remote update back across the network.
pub const GARAGE_DOOR_ECHO_LOCK_SECS: f32 = 0.75;
/// `TutHome` barn-exit camera departure sequence name.
pub const TUT_BARN_LEAVE_SEQUENCE: &str = "LS_01_CamMoveFromBarn";
/// `TutHome` barn-exit return-to-player camera sequence name.
pub const TUT_BARN_RETURN_CAM_SEQUENCE: &str = "LS_01_ReturnCamToPlayer";
/// Safety timeout (seconds) if a `LoadingFinishedDispatcher` delegate is missed.
pub const LOADING_SETTLE_TIMEOUT_SECS: f32 = 18.0;
/// Grace window (seconds) while `PeerLoadState::Loading` during which world polls still reading
/// the departing zone must NOT revert `local_location_id` or falsely mark the departing zone `Settled`.
pub const LOADING_REVERT_GUARD_SECS: f32 = 8.0;
/// Post-load fade-from-black HUD suppression grace window (seconds) after `Loading -> Settled`
/// so nametags/vote pills never draw over LUTT's ~1.5–2.0s UMG `"loading"` overlay after
/// `LoadingMovie` ends and `AreAllLevelsFinishedLoading()` flips `Settled`.
pub const POST_LOAD_HUD_FADE_GRACE_SECS: f32 = 2.2;
/// Short fade-out grace window (seconds) held after any live loading/black-fade UMG overlay
/// unmounts or hides so nametags/vote pills never flicker across the tail fade frame.
pub const POST_LOADING_WIDGET_GRACE_SECS: f32 = 0.35;
/// Minimum cooldown (seconds) between single-pass `GUObjectArray` scans for mounted loading/fade
/// UMG overlay widgets while actively transitioning (`Loading`, post-load grace, movie, or fade).
pub const LOADING_WIDGET_SCAN_COOLDOWN_SECS: f32 = 0.40;
/// Exact UE 5.4 Blueprint UMG overlay classes shipped by LUTT for level-load and black screen fades.
pub const LOADING_OVERLAY_WIDGET_CLASSES: &[&str] = &[
    "Widget_LoadingScreen_C",
    "UI_SimpleScreenFade_C",
    "SimpleBlackFade_C",
    "SimpleBlackFade_ManualDestroy_C",
];

/// Normalizes a raw zone string (`LocationId`, display name, or `.sav` LevelName)
/// to its canonical `DT_LevelLoadConfigs` row name.
pub fn normalize_location_id(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .split('.')
        .next()
        .unwrap_or(trimmed);
    if clean.eq_ignore_ascii_case("MainMenu") {
        return Some("Home_Int_MENU");
    }
    if clean.eq_ignore_ascii_case("Market_PostGame") {
        return Some("MarketPOSTGAME");
    }
    let stripped = clean
        .strip_suffix("_Default")
        .or_else(|| clean.strip_suffix("_CinematicIntro"))
        .or_else(|| clean.strip_suffix("_Cinematic"))
        .or_else(|| clean.strip_suffix("_CelebrationNight"))
        .or_else(|| clean.strip_suffix("_Dusk_NoInt"))
        .or_else(|| clean.strip_suffix("_NoInt"))
        .or_else(|| clean.strip_suffix("_Intro"))
        .unwrap_or(clean);
    let prefix_head = clean.split('_').next().unwrap_or(clean);

    for &(loc_id, disp, sav_prefix) in CAMPAIGN_LOCATIONS {
        if trimmed.eq_ignore_ascii_case(loc_id)
            || trimmed.eq_ignore_ascii_case(disp)
            || trimmed.eq_ignore_ascii_case(sav_prefix)
            || clean.eq_ignore_ascii_case(loc_id)
            || clean.eq_ignore_ascii_case(disp)
            || clean.eq_ignore_ascii_case(sav_prefix)
            || stripped.eq_ignore_ascii_case(loc_id)
            || stripped.eq_ignore_ascii_case(sav_prefix)
            || prefix_head.eq_ignore_ascii_case(loc_id)
        {
            return Some(loc_id);
        }
    }
    for &non_map in NON_MAP_LOCATIONS {
        if clean.eq_ignore_ascii_case(non_map) {
            return Some(non_map);
        }
    }
    None
}

/// Returns the exact live-verified playable `DT_LevelLoadConfigs` row name for a canonical
/// location (e.g. `"TutHome" -> "TutHome_Default"`, `"Suburb01" -> "Suburb01_Default"`,
/// `"Public" -> "PublicBuildings01_Default"`).
pub fn level_load_config_row_for_location(location_id: &str) -> Option<&'static str> {
    let canon = normalize_location_id(location_id)?;
    Some(match canon {
        "TutHome" => "TutHome_Default",
        "Suburb01" => "Suburb01_Default",
        "Suburb02" => "Suburb02_Default",
        "Suburb03" => "Suburb03_Default",
        "Suburb04" => "Suburb04_Default",
        "Suburb05" => "Suburb05_Default",
        "Suburb06" => "Suburb06_Default",
        "Midtown" => "Midtown_Default",
        "Apartment" => "Apartment_Default",
        "Public" => "PublicBuildings01_Default",
        "Downtown" => "Downtown_Default",
        "HospitalRadio" => "HospitalRadio_Default",
        "LibraryPostOffice" => "LibraryPostOffice_Default",
        "Park01" => "Park01_Default",
        "Park02" => "Park02_Cinematic",
        "Park03" => "Park03_Default",
        "School" => "School_Default",
        "TrainStation" => "TrainStation_Default",
        "Market" => "Market_Default",
        "Market02" => "Market02_Cinematic",
        "Tower" => "Tower_Default",
        "Home_Int_MENU" => "MainMenu",
        "MarketPOSTGAME" => "Market_PostGame",
        _ => return None,
    })
}

/// Returns the `.sav` level prefix (e.g. `"Suburb01Edit"`) for a canonical campaign location.
pub fn sav_prefix_for_location(location_id: &str) -> Option<&'static str> {
    CAMPAIGN_LOCATIONS
        .iter()
        .find(|(id, _, _)| id.eq_ignore_ascii_case(location_id))
        .map(|(_, _, sav)| *sav)
}

/// Returns the human-readable display name for a canonical location.
pub fn display_name_for_location(location_id: &str) -> &'static str {
    if let Some((_, disp, _)) = CAMPAIGN_LOCATIONS
        .iter()
        .find(|(id, _, _)| id.eq_ignore_ascii_case(location_id))
    {
        return disp;
    }
    match location_id {
        "Home_Int_MENU" => "Main Menu",
        "Windmill01" => "Windmill",
        "HedgeMaze" => "Hedge Maze",
        "MarketPOSTGAME" => "Market (Postgame)",
        "Credits" => "Credits",
        _ => "Unknown Zone",
    }
}

/// Formats a travel toast with a clean 3-dot ellipsis without duplicating a trailing period
/// (e.g. `"Yellowwood Dr."` -> `"Traveling to Yellowwood Dr..."`).
pub fn format_travel_ellipsis(prefix: &str, display_name: &str) -> String {
    let trimmed = display_name.trim_end_matches('.');
    format!("{prefix}{trimmed}...")
}

/// Returns `true` for playable gameplay zones (excludes menu/credits).
pub fn is_playable_zone(location_id: &str) -> bool {
    !location_id.is_empty()
        && !location_id.eq_ignore_ascii_case("Home_Int_MENU")
        && !location_id.eq_ignore_ascii_case("Credits")
        && is_known_location(location_id)
}

#[derive(Debug, Clone)]
struct PeerZoneRecord {
    location_id: String,
    state: PeerLoadState,
    snapshot_sent: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PeerZoneEntry {
    pub peer_id: PeerId,
    pub location_id: String,
    pub display_name: String,
    pub state: PeerLoadState,
    pub same_zone_as_local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarpActionResult {
    SameZoneTeleport { target_peer_id: PeerId, location_id: String },
    CrossZoneTravel { target_peer_id: PeerId, target_location_id: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct StreamingSyncSnapshot {
    pub in_session: bool,
    pub is_host: bool,
    pub local_peer_id: PeerId,
    pub travel_mode: TravelMode,
    pub local_location_id: String,
    pub local_display_name: String,
    pub local_load_state: PeerLoadState,
    pub decorations_fully_loaded: bool,
    pub tut_map_lock_active: bool,
    pub tut_barn_stage: Option<TutBarnStageKind>,
    pub chuck_interaction_locked: bool,
    pub garage_door_z_cm: f32,
    pub garage_door_open: bool,
    pub deferred_follow_target: Option<String>,
    pub pending_local_travel: Option<String>,
    pub post_load_hud_grace_secs: f32,
    pub peers: Vec<PeerZoneEntry>,
    pub same_zone_peers: Vec<PeerId>,
    pub zone_transitions: u64,
    pub snapshots_triggered: u64,
    pub follow_warps_sent: u64,
    pub follow_warps_executed: u64,
    pub garage_syncs_sent: u64,
    pub garage_syncs_applied: u64,
    pub tut_barn_syncs: u64,
    pub world_entries_triggered: u64,
}

pub struct StreamingSyncManager {
    in_session: bool,
    is_host: bool,
    local_peer_id: PeerId,
    travel_mode: TravelMode,
    local_location_id: String,
    local_load_state: PeerLoadState,
    decorations_fully_loaded: bool,
    loading_elapsed_secs: f32,
    post_load_hud_grace_secs: f32,
    loading_widget_scan_cooldown_secs: f32,
    loading_poll_cooldown_secs: f32,
    zone_poll_cooldown_secs: f32,
    garage_scan_cooldown_secs: f32,
    cached_gi: FWeakObjectPtr,
    cached_level_mgr: FWeakObjectPtr,
    cached_dec_mgr: FWeakObjectPtr,
    cached_garage_door: FWeakObjectPtr,
    cached_loading_movie_weak: FWeakObjectPtr,
    cached_loading_widget_weak: FWeakObjectPtr,
    peer_zones: HashMap<PeerId, PeerZoneRecord>,
    pending_zone_snapshots: Vec<(PeerId, String)>,
    local_zone_dirty: bool,
    dirty_peer_zones: Vec<(PeerId, String, bool)>,
    deferred_follow_target: Option<String>,
    pending_local_travel: Option<(String, bool)>,
    pending_world_entry_target: Option<String>,
    tut_map_lock_active: bool,
    tut_host_picked_destination: Option<String>,
    tut_map_toast_cooldown_secs: f32,
    tut_barn_stage: Option<TutBarnStageKind>,
    chuck_interaction_locked: bool,
    garage_door_z_cm: f32,
    garage_door_open: bool,
    last_garage_sync_z: f32,
    garage_sync_cooldown_secs: f32,
    garage_client_predict_lock_secs: f32,
    garage_remote_echo_lock_secs: f32,
    zone_transitions: u64,
    snapshots_triggered: u64,
    follow_warps_sent: u64,
    follow_warps_executed: u64,
    garage_syncs_sent: u64,
    garage_syncs_applied: u64,
    tut_barn_syncs: u64,
    world_entries_triggered: u64,
}

impl Default for StreamingSyncManager {
    fn default() -> Self {
        Self {
            in_session: false,
            is_host: true,
            local_peer_id: HOST_PEER_ID,
            travel_mode: TravelMode::FreeRoam,
            local_location_id: "Home_Int_MENU".to_string(),
            local_load_state: PeerLoadState::Settled,
            decorations_fully_loaded: true,
            loading_elapsed_secs: 0.0,
            post_load_hud_grace_secs: 0.0,
            loading_widget_scan_cooldown_secs: 0.0,
            loading_poll_cooldown_secs: 0.0,
            zone_poll_cooldown_secs: 0.0,
            garage_scan_cooldown_secs: 0.0,
            cached_gi: FWeakObjectPtr::INVALID,
            cached_level_mgr: FWeakObjectPtr::INVALID,
            cached_dec_mgr: FWeakObjectPtr::INVALID,
            cached_garage_door: FWeakObjectPtr::INVALID,
            cached_loading_movie_weak: FWeakObjectPtr::INVALID,
            cached_loading_widget_weak: FWeakObjectPtr::INVALID,
            peer_zones: HashMap::new(),
            pending_zone_snapshots: Vec::new(),
            local_zone_dirty: true,
            dirty_peer_zones: Vec::new(),
            deferred_follow_target: None,
            pending_local_travel: None,
            pending_world_entry_target: None,
            tut_map_lock_active: false,
            tut_host_picked_destination: None,
            tut_map_toast_cooldown_secs: 0.0,
            tut_barn_stage: None,
            chuck_interaction_locked: false,
            garage_door_z_cm: 0.0,
            garage_door_open: false,
            last_garage_sync_z: 0.0,
            garage_sync_cooldown_secs: 0.0,
            garage_client_predict_lock_secs: 0.0,
            garage_remote_echo_lock_secs: 0.0,
            zone_transitions: 0,
            snapshots_triggered: 0,
            follow_warps_sent: 0,
            follow_warps_executed: 0,
            garage_syncs_sent: 0,
            garage_syncs_applied: 0,
            tut_barn_syncs: 0,
            world_entries_triggered: 0,
        }
    }
}

impl StreamingSyncManager {
    pub fn reset(&mut self) {
        let loc = self.local_location_id.clone();
        *self = Self::default();
        self.local_location_id = loc;
        self.local_zone_dirty = true;
    }

    pub fn set_session(
        &mut self,
        in_session: bool,
        is_host: bool,
        local_peer_id: PeerId,
        travel_mode: TravelMode,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let was_in_session = self.in_session;
        let changed = self.in_session != in_session
            || self.is_host != is_host
            || self.local_peer_id != local_peer_id;
        self.in_session = in_session;
        self.is_host = is_host;
        self.local_peer_id = local_peer_id;
        self.travel_mode = travel_mode;
        if !in_session {
            self.peer_zones.clear();
            self.pending_zone_snapshots.clear();
            self.deferred_follow_target = None;
            self.pending_local_travel = None;
            self.tut_map_lock_active = false;
            self.tut_host_picked_destination = None;
            self.chuck_interaction_locked = false;
            self.garage_client_predict_lock_secs = 0.0;
            self.garage_remote_echo_lock_secs = 0.0;
            return;
        }
        if changed {
            if was_in_session {
                // Host migration role flip: clear stale pre-migration peer zones and pending snapshots.
                self.peer_zones.clear();
                self.pending_zone_snapshots.clear();
                self.deferred_follow_target = None;
            }
            self.local_zone_dirty = true;
            self.broadcast_local_location(out_msgs);
        }
    }

    pub fn set_travel_mode(&mut self, mode: TravelMode) {
        self.travel_mode = mode;
    }

    pub fn local_location_id(&self) -> &str {
        &self.local_location_id
    }

    pub fn local_load_state(&self) -> PeerLoadState {
        self.local_load_state
    }

    pub fn local_settled(&self) -> bool {
        self.local_load_state == PeerLoadState::Settled
    }

    /// Returns `true` when any local/FollowHost/world-entry travel is queued waiting for settle.
    pub fn has_pending_travel(&self) -> bool {
        self.pending_local_travel.is_some()
            || self.pending_world_entry_target.is_some()
            || self.deferred_follow_target.is_some()
    }

    /// Returns `true` when an explicit pending travel targets a zone different from
    /// `local_location_id` (e.g., a mid-travel `SummonWarp` waiting for the current load's
    /// settle grace before redirecting).
    pub fn has_pending_redirect(&self) -> bool {
        self.pending_local_travel
            .as_ref()
            .is_some_and(|(t, _)| t != &self.local_location_id)
            || self
                .pending_world_entry_target
                .as_ref()
                .is_some_and(|t| t != &self.local_location_id)
    }

    pub fn has_pending_travel_to(&self, target: &str) -> bool {
        self.pending_local_travel
            .as_ref()
            .is_some_and(|(t, _)| t == target)
            || self
                .pending_world_entry_target
                .as_ref()
                .is_some_and(|t| t == target)
    }

    pub fn clear_pending_local_travel(&mut self) {
        self.pending_local_travel = None;
    }

    fn effective_reported_load_state(&self) -> PeerLoadState {
        if self.has_pending_redirect() {
            PeerLoadState::Loading
        } else {
            self.local_load_state
        }
    }

    /// Returns `true` when invoking `ChangeLevelEvent` is safe:
    /// - Leaving `Home_Int_MENU` / non-playable zones is always permitted.
    /// - From any playable zone, requires `Settled`, `post_load_hud_grace_secs <= 0.0`, no active
    ///   loading overlay/movie/camera fade, and an idle `BP_LevelStreamingManager_C`.
    pub fn is_ready_for_travel(&mut self, g: Option<&EngineGlobals>) -> bool {
        if !is_playable_zone(&self.local_location_id) {
            return true;
        }
        if self.local_load_state != PeerLoadState::Settled || self.post_load_hud_grace_secs > 0.0 {
            return false;
        }
        if let Some(g) = g {
            if self.is_loading_hud_hidden(Some(g)) {
                return false;
            }
            if !unsafe { self.is_live_streaming_manager_idle(g) } {
                return false;
            }
        }
        true
    }

    unsafe fn is_live_streaming_manager_idle(&mut self, g: &EngineGlobals) -> bool {
        if is_loading_movie_playing_cached(g, &mut self.cached_loading_movie_weak) == Some(true) {
            return false;
        }
        if is_camera_faded_to_black(g) {
            return false;
        }
        if let Some(mgr) = self.resolve_level_mgr(g) {
            if !is_level_streaming_manager_done(g, mgr) {
                return false;
            }
        }
        if let Some(dm) = self.resolve_dec_mgr(g) {
            if read_bool_prop(g, dm, "DecorationsFullyLoaded") == Some(false) {
                return false;
            }
        }
        true
    }

    /// Returns `true` when sitting idle on the Title Screen (`Home_Int_MENU`) with no active
    /// zone/world travel pending. Because `Home_Int_MENU` is non-playable, `local_load_state`
    /// stays `PeerLoadState::Loading` there; without this guard, `LOCAL_LOADING_SCREEN` stays
    /// permanently `true` on Title Screen and blocks `W_MainMenu_C` injection and Main Menu modals.
    #[inline]
    pub fn is_idle_main_menu(&self) -> bool {
        self.local_location_id.eq_ignore_ascii_case("Home_Int_MENU")
            && self.pending_local_travel.is_none()
            && self.pending_world_entry_target.is_none()
    }

    #[cfg(test)]
    pub(crate) fn set_local_zone_for_test(&mut self, location_id: &str, state: PeerLoadState) {
        let mut out = Vec::new();
        self.set_local_zone(location_id.to_string(), state, &mut out);
    }

    #[cfg(test)]
    pub(crate) fn set_pending_world_entry_for_test(&mut self, target: Option<&str>) {
        self.pending_world_entry_target = target.map(str::to_string);
    }

    /// Pure HUD-suppression evaluator combining `local_load_state`, `post_load_hud_grace_secs`,
    /// and live UE loading signals (movie, camera fade, or mounted visible loading/fade widget).
    /// Any active live signal refreshes `post_load_hud_grace_secs` to at least
    /// `POST_LOADING_WIDGET_GRACE_SECS` so overlays never flicker on widget unmount.
    pub fn evaluate_loading_hud_hidden(
        &mut self,
        loading_movie_playing: bool,
        camera_faded_to_black: bool,
        loading_widget_visible: bool,
    ) -> bool {
        if loading_movie_playing || camera_faded_to_black || loading_widget_visible {
            self.post_load_hud_grace_secs = self
                .post_load_hud_grace_secs
                .max(POST_LOADING_WIDGET_GRACE_SECS);
            return true;
        }
        (self.local_load_state == PeerLoadState::Loading && !self.is_idle_main_menu())
            || self.post_load_hud_grace_secs > 0.0
    }

    /// Returns `true` ONLY when a single-pass `GUObjectArray` scan for loading/fade UMG
    /// widgets is permitted: actively `Loading` (outside idle `Home_Int_MENU`), inside
    /// `post_load_hud_grace_secs`, or while a live loading movie or black camera fade is active,
    /// AND scan cooldown has expired. In steady-state `Settled` gameplay or idle `Home_Int_MENU`
    /// (`grace == 0`, no movie/fade), returns `false` so zero `GUObjectArray` scans ever run on
    /// the UE5 game thread.
    pub fn should_scan_loading_widgets(
        &self,
        live_loading_movie: bool,
        live_camera_fade: bool,
    ) -> bool {
        self.loading_widget_scan_cooldown_secs <= 0.0
            && ((self.local_load_state == PeerLoadState::Loading && !self.is_idle_main_menu())
                || self.post_load_hud_grace_secs > 0.0
                || live_loading_movie
                || live_camera_fade)
    }

    fn probe_loading_widget_visible<FCached, FScan>(
        &mut self,
        live_loading_movie: bool,
        live_camera_fade: bool,
        cached_visible: FCached,
        mut scan_single_pass: FScan,
    ) -> bool
    where
        FCached: FnOnce(&mut FWeakObjectPtr) -> bool,
        FScan: FnMut() -> Option<FWeakObjectPtr>,
    {
        if !self.cached_loading_widget_weak.is_explicitly_null()
            && cached_visible(&mut self.cached_loading_widget_weak)
        {
            return true;
        }
        if !self.should_scan_loading_widgets(live_loading_movie, live_camera_fade) {
            return false;
        }
        self.loading_widget_scan_cooldown_secs = LOADING_WIDGET_SCAN_COOLDOWN_SECS;
        if let Some(weak) = scan_single_pass() {
            self.cached_loading_widget_weak = weak;
            return true;
        }
        false
    }

    /// Returns `true` whenever a loading screen, visible loading/fade UMG overlay, or black
    /// camera fade is active so co-op HUD overlays (nametags, cutscene skip vote pill) stay
    /// strictly hidden over loading screens.
    pub fn is_loading_hud_hidden(&mut self, g: Option<&EngineGlobals>) -> bool {
        if self.local_load_state == PeerLoadState::Loading && !self.is_idle_main_menu() {
            return true;
        }
        let mut live_loading_movie = false;
        let mut live_camera_fade = false;
        let mut live_loading_widget = false;
        if let Some(g) = g {
            unsafe {
                live_loading_movie =
                    is_loading_movie_playing_cached(g, &mut self.cached_loading_movie_weak)
                        == Some(true);
                live_camera_fade = is_camera_faded_to_black(g);
                live_loading_widget = self.is_loading_widget_visible_cached(
                    g,
                    live_loading_movie,
                    live_camera_fade,
                );
            }
        }
        self.evaluate_loading_hud_hidden(
            live_loading_movie,
            live_camera_fade,
            live_loading_widget,
        )
    }

    unsafe fn is_loading_widget_visible_cached(
        &mut self,
        g: &EngineGlobals,
        live_loading_movie: bool,
        live_camera_fade: bool,
    ) -> bool {
        // Fast O(1) direct probe of `BP_LevelStreamingManager_C::LoadingScreenWidget` (zero GUObjectArray scan).
        if let Some(mgr) = self.resolve_level_mgr(g) {
            if let Some(lsw) = ue_ui::read_obj_prop(g, mgr, "LoadingScreenWidget") {
                if is_loading_overlay_widget_visible(g, lsw) {
                    self.cached_loading_widget_weak = ue_ui::make_weak(g, lsw);
                    return true;
                }
            }
        }
        self.probe_loading_widget_visible(
            live_loading_movie,
            live_camera_fade,
            |weak| match ue_ui::resolve_weak(g, *weak) {
                Some(w) => is_loading_overlay_widget_visible(g, w),
                None => {
                    *weak = FWeakObjectPtr::INVALID;
                    false
                }
            },
            || {
                for w in ue_ui::find_live_objects_by_classes(g, LOADING_OVERLAY_WIDGET_CLASSES) {
                    if is_loading_overlay_widget_visible(g, w) {
                        return Some(ue_ui::make_weak(g, w));
                    }
                }
                None
            },
        )
    }

    /// Guard while `PeerLoadState::Loading` (`loading_elapsed_secs < LOADING_REVERT_GUARD_SECS`):
    /// ignore stale world polls still reporting the departing zone before the destination level mounts.
    pub fn should_ignore_departing_world_poll(&self, polled_loc: &str) -> bool {
        self.local_load_state == PeerLoadState::Loading
            && self.loading_elapsed_secs < LOADING_REVERT_GUARD_SECS
            && polled_loc != self.local_location_id
    }

    pub fn peer_zone(&self, peer_id: PeerId) -> Option<(&str, PeerLoadState)> {
        self.peer_zones
            .get(&peer_id)
            .map(|r| (r.location_id.as_str(), r.state))
    }

    /// Returns all peers (including local if settled) currently settled in `local_location_id`.
    pub fn same_zone_settled_peers(&self) -> Vec<PeerId> {
        let mut out = Vec::new();
        if self.local_load_state == PeerLoadState::Settled {
            out.push(self.local_peer_id);
        }
        for (&pid, rec) in &self.peer_zones {
            if pid != self.local_peer_id
                && rec.state == PeerLoadState::Settled
                && rec.location_id == self.local_location_id
            {
                out.push(pid);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Returns remote peers currently in the same zone as local.
    pub fn same_zone_remote_peers(&self) -> Vec<PeerId> {
        let mut out: Vec<PeerId> = self
            .peer_zones
            .iter()
            .filter(|(&pid, rec)| {
                pid != self.local_peer_id && rec.location_id == self.local_location_id
            })
            .map(|(&pid, _)| pid)
            .collect();
        out.sort_unstable();
        out
    }

    pub fn take_pending_zone_snapshots(&mut self) -> Vec<(PeerId, String)> {
        std::mem::take(&mut self.pending_zone_snapshots)
    }

    pub fn take_dirty_zone_events(&mut self) -> (bool, Vec<(PeerId, String, bool)>) {
        let local_dirty = std::mem::take(&mut self.local_zone_dirty);
        let peer_dirty = std::mem::take(&mut self.dirty_peer_zones);
        (local_dirty, peer_dirty)
    }

    pub fn on_peer_connected(
        &mut self,
        peer_id: PeerId,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if !self.in_session || peer_id == self.local_peer_id {
            return;
        }
        out_msgs.push((
            Some(peer_id),
            NetMessage::PeerLocation {
                peer_id: self.local_peer_id,
                location_id: self.local_location_id.clone(),
                state: self.local_load_state,
            },
        ));
        if self.is_host && self.local_location_id == "TutHome" {
            if let Some(stage) = self.tut_barn_stage {
                out_msgs.push((Some(peer_id), NetMessage::TutBarnStage { stage }));
            }
            if self.garage_door_z_cm > 0.5 || self.garage_door_open {
                out_msgs.push((
                    Some(peer_id),
                    NetMessage::GarageDoorSync {
                        location_id: self.local_location_id.clone(),
                        z_cm: self.garage_door_z_cm,
                        open: self.garage_door_open,
                    },
                ));
            }
        }
    }

    pub fn on_peer_disconnected(&mut self, peer_id: PeerId) {
        self.peer_zones.remove(&peer_id);
        self.pending_zone_snapshots.retain(|(p, _)| *p != peer_id);
    }

    /// Cross-notified by `CinematicsSyncManager` when Host's Chuck plays `seq01_chuck_wowbean`.
    pub fn on_chuck_wowbean_dialogue(&mut self, out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>) {
        if !self.in_session || !self.is_host || self.local_location_id != "TutHome" {
            return;
        }
        if self.tut_barn_stage != Some(TutBarnStageKind::Confirmed) {
            self.tut_barn_stage = Some(TutBarnStageKind::Confirmed);
            self.tut_barn_syncs = self.tut_barn_syncs.saturating_add(1);
            out_msgs.push((
                None,
                NetMessage::TutBarnStage {
                    stage: TutBarnStageKind::Confirmed,
                },
            ));
        }
    }

    /// Notified when `LS_HomeTutEnd` starts in `TutHome` so guests wait for Host's Suburb01 pick.
    pub fn activate_tut_map_lock(&mut self, g: Option<&EngineGlobals>, out_toasts: &mut Vec<(String, &'static str)>) {
        if !self.in_session || self.local_location_id != "TutHome" {
            return;
        }
        self.tut_map_lock_active = true;
        self.tut_host_picked_destination = None;
        if !self.is_host {
            if let Some(g) = g {
                unsafe { apply_guest_tut_map_hold(g, true) };
            }
            out_toasts.push((
                "Waiting for Host to pick destination...".to_string(),
                "info",
            ));
        }
    }

    fn broadcast_local_location(&self, out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>) {
        if !self.in_session {
            return;
        }
        out_msgs.push((
            None,
            NetMessage::PeerLocation {
                peer_id: self.local_peer_id,
                location_id: self.local_location_id.clone(),
                state: self.effective_reported_load_state(),
            },
        ));
    }

    fn set_local_zone(
        &mut self,
        location_id: String,
        state: PeerLoadState,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let loc_changed = self.local_location_id != location_id;
        let prev_state = self.local_load_state;
        let state_changed = prev_state != state;
        if !loc_changed && !state_changed {
            return;
        }
        self.local_location_id = location_id.clone();
        self.local_load_state = state;
        self.local_zone_dirty = true;
        if loc_changed {
            self.zone_transitions = self.zone_transitions.saturating_add(1);
            self.cached_garage_door = FWeakObjectPtr::INVALID;
            self.garage_door_z_cm = 0.0;
            self.garage_door_open = false;
            self.last_garage_sync_z = 0.0;
            self.garage_client_predict_lock_secs = 0.0;
            self.garage_remote_echo_lock_secs = 0.0;
            if location_id != "TutHome" {
                self.tut_map_lock_active = false;
                self.tut_host_picked_destination = None;
                self.chuck_interaction_locked = false;
            }
        }
        if state == PeerLoadState::Loading {
            self.decorations_fully_loaded = false;
            self.loading_elapsed_secs = 0.0;
            self.post_load_hud_grace_secs = 0.0;
            self.loading_widget_scan_cooldown_secs = 0.0;
        } else {
            self.decorations_fully_loaded = true;
            self.loading_elapsed_secs = 0.0;
            if prev_state == PeerLoadState::Loading {
                self.post_load_hud_grace_secs = POST_LOAD_HUD_FADE_GRACE_SECS;
                self.loading_widget_scan_cooldown_secs = 0.0;
            }
        }
        self.broadcast_local_location(out_msgs);
        if self.in_session
            && self.is_host
            && loc_changed
            && self.travel_mode == TravelMode::FollowHost
            && is_playable_zone(&location_id)
        {
            self.follow_warps_sent = self.follow_warps_sent.saturating_add(1);
            out_msgs.push((
                None,
                NetMessage::FollowHostWarp {
                    target_location_id: location_id,
                },
            ));
        }
    }

    /// `ProcessEvent` pre-hook for streaming, map lock, Chuck barn, and garage door.
    /// Returns `true` to suppress the original UE call (e.g. guest `MapLocationPressed` during `LS_HomeTutEnd`).
    pub fn on_process_event(
        &mut self,
        g: &EngineGlobals,
        obj: *mut c_void,
        func_name: &str,
        parms: *mut c_void,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> bool {
        if obj.is_null() {
            return false;
        }
        let uobj = obj as *mut UObject;
        let class_name = unsafe { object_class_name(g, uobj) };
        let cls = class_name.as_deref().unwrap_or("");

        match func_name {
            "ChangeLevelEvent" | "BeginLoadingFromConfig"
                if cls.contains("LevelStreamingManager") =>
            {
                let next_loc = unsafe {
                    extract_change_level_target(g, parms)
                        .or_else(|| read_level_streaming_location(g, uobj))
                }
                .and_then(|raw| normalize_location_id(&raw))
                .map(str::to_string)
                .unwrap_or_else(|| self.local_location_id.clone());
                logger::info(
                    "STREAMING_SYNC",
                    &format!("change_level_event target={next_loc}"),
                );
                self.set_local_zone(next_loc, PeerLoadState::Loading, out_msgs);
            }
            "AllDecorationsLoaded" | "AllDecorationsLoaded__DelegateSignature" => {
                self.decorations_fully_loaded = true;
            }
            "LoadingFinishedDispatcher" | "LoadingFinishedDispatcher__DelegateSignature" => {
                let loc = unsafe { self.read_live_world_location_cached(g) }
                    .and_then(|raw| normalize_location_id(&raw))
                    .map(str::to_string)
                    .unwrap_or_else(|| self.local_location_id.clone());
                if self.should_ignore_departing_world_poll(&loc) {
                    return false;
                }
                let playable_ready = is_playable_zone(&loc)
                    && unsafe { !is_main_menu_visible(g) && get_local_pawn(g).is_some() };
                let next_state = if playable_ready {
                    PeerLoadState::Settled
                } else {
                    PeerLoadState::Loading
                };
                logger::info(
                    "STREAMING_SYNC",
                    &format!("loading_finished zone={loc} state={next_state:?}"),
                );
                self.set_local_zone(loc, next_state, out_msgs);
            }
            "FastTravel" if cls == "GameInstance_LUTT_C" => {
                if let Some(target) = unsafe { extract_first_name_or_str(g, parms) }
                    .and_then(|raw| normalize_location_id(&raw))
                {
                    logger::info("STREAMING_SYNC", &format!("fast_travel target={target}"));
                    self.set_local_zone(target.to_string(), PeerLoadState::Loading, out_msgs);
                }
            }
            "MapLocationPressed" | "LocationButtonPressed"
                if cls.contains("LS_HomeTutEnd") || cls == "UI_Map_C" =>
            {
                if self.in_session && self.tut_map_lock_active {
                    if !self.is_host && self.tut_host_picked_destination.is_none() {
                        if self.tut_map_toast_cooldown_secs <= 0.0 {
                            self.tut_map_toast_cooldown_secs = 2.5;
                            out_toasts.push((
                                "Waiting for Host to pick destination...".to_string(),
                                "info",
                            ));
                        }
                        return true;
                    }
                    if self.is_host {
                        let target = unsafe { extract_map_button_location(g, parms) }
                            .and_then(|raw| normalize_location_id(&raw))
                            .unwrap_or("Suburb01")
                            .to_string();
                        self.tut_map_lock_active = false;
                        self.tut_host_picked_destination = Some(target.clone());
                        self.follow_warps_sent = self.follow_warps_sent.saturating_add(1);
                        out_msgs.push((
                            None,
                            NetMessage::FollowHostWarp {
                                target_location_id: target,
                            },
                        ));
                    }
                }
            }
            "Interactable_DoneInBarn" | "PromptAnswered" if cls.contains("Tutorial_Home") => {
                if self.in_session && self.is_host && self.local_location_id == "TutHome" {
                    self.tut_barn_stage = Some(TutBarnStageKind::Confirmed);
                    self.tut_barn_syncs = self.tut_barn_syncs.saturating_add(1);
                    out_msgs.push((
                        None,
                        NetMessage::TutBarnStage {
                            stage: TutBarnStageKind::Confirmed,
                        },
                    ));
                }
            }
            "PlayCinematicSequence" if cls == "BP_CinematicManager_C" => {
                if self.in_session && self.local_location_id == "TutHome" {
                    let seq_opt = unsafe { extract_first_name_or_str(g, parms) };
                    if let Some(seq) = seq_opt {
                        if seq.contains("LS_HomeTutEnd") {
                            self.activate_tut_map_lock(Some(g), out_toasts);
                        } else if self.is_host && seq.contains("LS_01_CamMoveFromBarn") {
                            self.tut_barn_stage = Some(TutBarnStageKind::Leaving);
                            self.tut_barn_syncs = self.tut_barn_syncs.saturating_add(1);
                            out_msgs.push((
                                None,
                                NetMessage::TutBarnStage {
                                    stage: TutBarnStageKind::Leaving,
                                },
                            ));
                        } else if self.is_host && seq.contains("LS_01_ReturnCamToPlayer") {
                            self.tut_barn_stage = Some(TutBarnStageKind::Walk);
                            self.tut_barn_syncs = self.tut_barn_syncs.saturating_add(1);
                            out_msgs.push((
                                None,
                                NetMessage::TutBarnStage {
                                    stage: TutBarnStageKind::Walk,
                                },
                            ));
                        }
                    }
                }
            }
            _ => {
                if self.in_session
                    && self.local_location_id == "TutHome"
                    && cls.contains("BP_AnimObject_GarageDoor")
                    && (func_name.contains("Interact")
                        || func_name.contains("Toggle")
                        || func_name.contains("Open")
                        || func_name.contains("Close"))
                {
                    self.garage_client_predict_lock_secs = GARAGE_DOOR_PREDICT_LOCK_SECS;
                    self.garage_remote_echo_lock_secs = 0.0;
                }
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
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> bool {
        match msg {
            NetMessage::PeerLocation {
                peer_id,
                location_id,
                state,
            } => {
                // On Host, transport `from` is authoritative for Guests, so even
                // packets sent before a 3rd/4th LAN Guest processes `Welcome` never collide on peer 1.
                let pid = if self.is_host && from != HOST_PEER_ID {
                    from
                } else {
                    *peer_id
                };
                if pid == self.local_peer_id {
                    return true;
                }
                let loc = normalize_location_id(location_id)
                    .unwrap_or(location_id.as_str())
                    .to_string();
                let is_new = !self.peer_zones.contains_key(&pid);
                let entry = self.peer_zones.entry(pid).or_insert_with(|| PeerZoneRecord {
                    location_id: loc.clone(),
                    state: *state,
                    snapshot_sent: false,
                });
                let loc_changed = is_new || entry.location_id != loc;
                let state_changed = is_new || entry.state != *state;
                if loc_changed || *state == PeerLoadState::Loading {
                    entry.snapshot_sent = false;
                }
                entry.location_id = loc.clone();
                entry.state = *state;

                if loc_changed || state_changed {
                    self.dirty_peer_zones
                        .push((pid, loc.clone(), *state == PeerLoadState::Settled));
                }

                // Host triggers compressed ZoneSnapshot catch-up whenever a peer settles in a playable zone
                // (even if Host has not visited that zone yet; DecorationSyncManager seeds from GVAS disk).
                if self.is_host
                    && pid != HOST_PEER_ID
                    && *state == PeerLoadState::Settled
                    && is_playable_zone(&loc)
                    && !entry.snapshot_sent
                {
                    entry.snapshot_sent = true;
                    self.pending_zone_snapshots.push((pid, loc.clone()));
                    self.snapshots_triggered = self.snapshots_triggered.saturating_add(1);
                }

                // Star-topology relay so 3..8p peers see each other's live zones.
                if self.is_host && from != HOST_PEER_ID {
                    out_msgs.push((
                        None,
                        NetMessage::PeerLocation {
                            peer_id: pid,
                            location_id: loc.clone(),
                            state: *state,
                        },
                    ));
                }

                // FollowHost mode: when Host settles in a different playable zone, queue warp.
                if !self.is_host
                    && pid == HOST_PEER_ID
                    && self.travel_mode == TravelMode::FollowHost
                    && *state == PeerLoadState::Settled
                    && is_playable_zone(&loc)
                    && loc != self.local_location_id
                {
                    self.deferred_follow_target = Some(loc);
                }
                true
            }
            NetMessage::FollowHostWarp { target_location_id } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                let target = normalize_location_id(target_location_id)
                    .unwrap_or(target_location_id.as_str())
                    .to_string();
                if self.tut_map_lock_active {
                    self.tut_host_picked_destination = Some(target.clone());
                    self.tut_map_lock_active = false;
                    self.follow_warps_executed = self.follow_warps_executed.saturating_add(1);
                    if let Some(g) = g {
                        unsafe {
                            apply_guest_tut_map_hold(g, false);
                            advance_guest_tut_map_selection(g, &target);
                        }
                    } else {
                        self.set_local_zone(target.clone(), PeerLoadState::Settled, out_msgs);
                    }
                    out_toasts.push((
                        format!("Host selected {} — traveling together!", display_name_for_location(&target)),
                        "info",
                    ));
                } else if target != self.local_location_id && is_playable_zone(&target) {
                    self.deferred_follow_target = Some(target);
                }
                true
            }
            NetMessage::TutBarnStage { stage } => {
                if !self.is_host && from == HOST_PEER_ID {
                    self.tut_barn_stage = Some(*stage);
                    self.tut_barn_syncs = self.tut_barn_syncs.saturating_add(1);
                    if let Some(g) = g {
                        unsafe { apply_guest_tut_barn_stage(g, *stage) };
                    }
                    if *stage == TutBarnStageKind::Walk {
                        self.chuck_interaction_locked = false;
                    }
                }
                true
            }
            NetMessage::GarageDoorSync {
                location_id,
                z_cm,
                open,
            } => {
                if !self.is_host && from == HOST_PEER_ID && *location_id == self.local_location_id {
                    if self.garage_client_predict_lock_secs > 0.0 {
                        return true;
                    }
                    if !z_cm.is_finite() {
                        return true;
                    }
                    let clamped_z = z_cm.clamp(0.0, GARAGE_DOOR_MAX_Z_CM);
                    let is_open = *open || clamped_z > GARAGE_DOOR_OPEN_Z_CM;
                    self.garage_door_z_cm = clamped_z;
                    self.garage_door_open = is_open;
                    self.last_garage_sync_z = clamped_z;
                    self.garage_remote_echo_lock_secs = GARAGE_DOOR_ECHO_LOCK_SECS;
                    self.garage_syncs_applied = self.garage_syncs_applied.saturating_add(1);
                    if let Some(g) = g {
                        unsafe { apply_garage_door_state(g, clamped_z, is_open) };
                    }
                } else if self.is_host
                    && self.in_session
                    && from != HOST_PEER_ID
                    && *location_id == "TutHome"
                    && self.local_location_id == "TutHome"
                {
                    if self.garage_client_predict_lock_secs > 0.0 {
                        return true;
                    }
                    if !is_valid_guest_garage_door_z(*z_cm) {
                        return true;
                    }
                    let clamped_z = z_cm.clamp(0.0, GARAGE_DOOR_MAX_Z_CM);
                    let is_open = *open || clamped_z > GARAGE_DOOR_OPEN_Z_CM;
                    self.garage_door_z_cm = clamped_z;
                    self.garage_door_open = is_open;
                    self.last_garage_sync_z = clamped_z;
                    self.garage_remote_echo_lock_secs = GARAGE_DOOR_ECHO_LOCK_SECS;
                    self.garage_syncs_applied = self.garage_syncs_applied.saturating_add(1);
                    if let Some(g) = g {
                        unsafe { apply_garage_door_state(g, clamped_z, is_open) };
                    }
                    self.garage_syncs_sent = self.garage_syncs_sent.saturating_add(1);
                    out_msgs.push((
                        None,
                        NetMessage::GarageDoorSync {
                            location_id: self.local_location_id.clone(),
                            z_cm: clamped_z,
                            open: is_open,
                        },
                    ));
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
        in_cutscene: bool,
        excluded_proxy_ptrs: &[usize],
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) {
        let dt = crate::sync::sanitize_dt(dt, 15.0);
        self.tut_map_toast_cooldown_secs = (self.tut_map_toast_cooldown_secs - dt).max(0.0);
        self.post_load_hud_grace_secs = (self.post_load_hud_grace_secs - dt).max(0.0);
        self.loading_widget_scan_cooldown_secs =
            (self.loading_widget_scan_cooldown_secs - dt).max(0.0);
        self.garage_client_predict_lock_secs =
            (self.garage_client_predict_lock_secs - dt).max(0.0);
        self.garage_remote_echo_lock_secs =
            (self.garage_remote_echo_lock_secs - dt).max(0.0);
        self.loading_poll_cooldown_secs = (self.loading_poll_cooldown_secs - dt).max(0.0);
        self.zone_poll_cooldown_secs = (self.zone_poll_cooldown_secs - dt).max(0.0);
        self.garage_sync_cooldown_secs = (self.garage_sync_cooldown_secs - dt).max(0.0);
        self.garage_scan_cooldown_secs = (self.garage_scan_cooldown_secs - dt).max(0.0);

        // Safety settle fallback if `LoadingFinishedDispatcher` didn't fire (throttled to 0.15s).
        if self.local_load_state == PeerLoadState::Loading {
            self.loading_elapsed_secs += dt;
            if let Some(g) = g {
                if self.loading_poll_cooldown_secs <= 0.0 {
                    self.loading_poll_cooldown_secs = 0.15;
                    let polled_loc = unsafe { self.read_live_world_location_cached(g) }
                        .and_then(|raw| normalize_location_id(&raw))
                        .map(str::to_string);
                    let stale_departing = polled_loc
                        .as_deref()
                        .is_some_and(|loc| self.should_ignore_departing_world_poll(loc));
                    if !stale_departing {
                        let live_ready = unsafe { self.is_live_zone_settled_cached(g) };
                        let timeout_ready = self.loading_elapsed_secs >= LOADING_SETTLE_TIMEOUT_SECS
                            && unsafe { !is_main_menu_visible(g) && get_local_pawn(g).is_some() };
                        if live_ready || timeout_ready {
                            let loc = polled_loc.unwrap_or_else(|| self.local_location_id.clone());
                            self.set_local_zone(loc, PeerLoadState::Settled, out_msgs);
                        }
                    }
                }
            } else if self.loading_elapsed_secs >= LOADING_SETTLE_TIMEOUT_SECS {
                let loc = self.local_location_id.clone();
                self.set_local_zone(loc, PeerLoadState::Settled, out_msgs);
            }
        }

        // Periodic live UE5 zone & TutHome polling (0.5s).
        if let Some(g) = g {
            if self.zone_poll_cooldown_secs <= 0.0 {
                self.zone_poll_cooldown_secs = 0.50;
                if let Some(live_raw) = unsafe { self.read_live_world_location_cached(g) } {
                    if let Some(canon) = normalize_location_id(&live_raw) {
                        // Mid-Loading guard: do not revert `local_location_id` back to the
                        // departing world while UE5 is still unloading it before destination mounts.
                        if !self.should_ignore_departing_world_poll(canon) {
                            if is_playable_zone(canon) && !in_cutscene {
                                unsafe {
                                    self.ensure_playable_local_pawn_possessed(
                                        g,
                                        excluded_proxy_ptrs,
                                    );
                                }
                            }
                            // Preserve `Settled` during in-zone cutscenes (when UE temporarily binds
                            // `BP_CinematicPawn_C`) so proxies hide cleanly instead of despawning.
                            let preserve_settled_in_cutscene = self.local_load_state
                                == PeerLoadState::Settled
                                && canon == self.local_location_id
                                && is_playable_zone(canon)
                                && unsafe {
                                    !is_main_menu_visible(g)
                                        && (in_cutscene
                                            || is_any_live_cutscene_or_movie_playing(g))
                                };
                            let settled = if preserve_settled_in_cutscene {
                                true
                            } else if is_playable_zone(canon) {
                                unsafe { self.is_live_zone_settled_cached(g) }
                            } else {
                                false
                            };
                            let desired_state = if settled {
                                PeerLoadState::Settled
                            } else {
                                PeerLoadState::Loading
                            };
                            if canon != self.local_location_id
                                || desired_state != self.local_load_state
                            {
                                self.set_local_zone(canon.to_string(), desired_state, out_msgs);
                            }
                        }
                    }
                } else if unsafe { is_main_menu_visible(g) }
                    && is_playable_zone(&self.local_location_id)
                    && self.local_load_state == PeerLoadState::Settled
                {
                    // Guard against stale Settled while still on W_MainMenu_C.
                    self.set_local_zone(
                        self.local_location_id.clone(),
                        PeerLoadState::Loading,
                        out_msgs,
                    );
                }
                // Enforce Chuck barn Host-only interaction lock on Guests during TutHome.
                if self.in_session
                    && !self.is_host
                    && self.local_location_id == "TutHome"
                    && self.local_load_state == PeerLoadState::Settled
                    && self.tut_barn_stage.is_none()
                {
                    if unsafe { set_chuck_interaction_enabled(g, false) } {
                        self.chuck_interaction_locked = true;
                    }
                }
                if self.in_session && !self.is_host && self.tut_map_lock_active {
                    unsafe { apply_guest_tut_map_hold(g, true) };
                }
            }

            // Both Host and Guest poll `BP_AnimObject_GarageDoor_C` in `TutHome` at ~10Hz
            // (cached FWeakObjectPtr) when not under remote-apply echo lock.
            if self.in_session
                && self.local_location_id == "TutHome"
                && self.local_load_state == PeerLoadState::Settled
                && self.garage_sync_cooldown_secs <= 0.0
                && self.garage_remote_echo_lock_secs <= 0.0
            {
                self.garage_sync_cooldown_secs = 0.10;
                if let Some(z_cm) = unsafe { self.read_garage_door_z_cached(g) } {
                    self.process_local_garage_door_sample(z_cm, out_msgs);
                }
            }
        }

        // Execute deferred world-entry, rapid local travel, or FollowHost warp ONLY once
        // `is_ready_for_travel(g)` (Settled + post-load settle cooldown expired +
        // `BP_LevelStreamingManager_C` idle) so `ChangeLevelEvent` never re-enters an in-flight
        // transition. Passive `deferred_follow_target` also respects `!in_cutscene`,
        // while explicit local travel (`pending_world_entry_target`/`pending_local_travel`) executes
        // as soon as travel-ready even if an intro sequence auto-started in the departing zone.
        if self.has_pending_travel() && self.is_ready_for_travel(g) {
            if let Some(target) = self.pending_world_entry_target.take() {
                if target != self.local_location_id && is_playable_zone(&target) {
                    if let Some(g) = g {
                        if unsafe { invoke_fast_travel(g, &self.local_location_id, &target) } {
                            self.set_local_zone(target, PeerLoadState::Loading, out_msgs);
                        }
                    } else {
                        self.set_local_zone(target, PeerLoadState::Settled, out_msgs);
                    }
                }
            } else if let Some((target, force_follow_warp)) = self.pending_local_travel.take() {
                if target != self.local_location_id && is_playable_zone(&target) {
                    let prev_loc = self.local_location_id.clone();
                    if let Some(g) = g {
                        if unsafe { invoke_fast_travel(g, &prev_loc, &target) } {
                            self.set_local_zone(target.clone(), PeerLoadState::Loading, out_msgs);
                            if force_follow_warp
                                && self.in_session
                                && self.is_host
                                && self.travel_mode != TravelMode::FollowHost
                            {
                                self.follow_warps_sent = self.follow_warps_sent.saturating_add(1);
                                out_msgs.push((
                                    None,
                                    NetMessage::FollowHostWarp {
                                        target_location_id: target.clone(),
                                    },
                                ));
                            }
                            out_toasts.push((
                                format_travel_ellipsis(
                                    "Traveling to ",
                                    display_name_for_location(&target),
                                ),
                                "info",
                            ));
                        } else {
                            // Never silently drop a deferred redirect if UE5 momentarily rejected
                            // `ChangeLevelEvent`; keep it queued for retry on the next ready tick.
                            self.pending_local_travel = Some((target, force_follow_warp));
                        }
                    } else {
                        self.set_local_zone(target.clone(), PeerLoadState::Settled, out_msgs);
                        if force_follow_warp
                            && self.in_session
                            && self.is_host
                            && self.travel_mode != TravelMode::FollowHost
                        {
                            self.follow_warps_sent = self.follow_warps_sent.saturating_add(1);
                            out_msgs.push((
                                None,
                                NetMessage::FollowHostWarp {
                                    target_location_id: target,
                                },
                            ));
                        }
                    }
                }
            } else if !in_cutscene {
                if let Some(target) = self.deferred_follow_target.take() {
                    if target != self.local_location_id {
                        self.follow_warps_executed = self.follow_warps_executed.saturating_add(1);
                        out_toasts.push((
                            format_travel_ellipsis(
                                "Following Host to ",
                                display_name_for_location(&target),
                            ),
                            "info",
                        ));
                        if let Some(g) = g {
                            if unsafe { invoke_fast_travel(g, &self.local_location_id, &target) } {
                                self.set_local_zone(target, PeerLoadState::Loading, out_msgs);
                            }
                        } else {
                            self.set_local_zone(target, PeerLoadState::Settled, out_msgs);
                        }
                    }
                }
            }
        }
    }

    unsafe fn resolve_gi(&mut self, g: &EngineGlobals) -> Option<*mut UObject> {
        if let Some(p) = ue_ui::resolve_weak(g, self.cached_gi) {
            return Some(p);
        }
        let p = ue_ui::find_live_objects_by_class(g, "GameInstance_LUTT_C")
            .into_iter()
            .next()?;
        self.cached_gi = ue_ui::make_weak(g, p);
        Some(p)
    }

    unsafe fn resolve_level_mgr(&mut self, g: &EngineGlobals) -> Option<*mut UObject> {
        if let Some(p) = ue_ui::resolve_weak(g, self.cached_level_mgr) {
            return Some(p);
        }
        let p = ue_ui::find_live_objects_by_class(g, "BP_LevelStreamingManager_C")
            .into_iter()
            .next()?;
        self.cached_level_mgr = ue_ui::make_weak(g, p);
        Some(p)
    }

    unsafe fn resolve_dec_mgr(&mut self, g: &EngineGlobals) -> Option<*mut UObject> {
        if let Some(p) = ue_ui::resolve_weak(g, self.cached_dec_mgr) {
            return Some(p);
        }
        let p = ue_ui::find_live_objects_by_class(g, "BP_DecorationManager_C")
            .into_iter()
            .next()?;
        self.cached_dec_mgr = ue_ui::make_weak(g, p);
        Some(p)
    }

    unsafe fn read_live_world_location_cached(&mut self, g: &EngineGlobals) -> Option<String> {
        // Authoritative live streamed map first (`BP_LevelStreamingManager_C.CurrentLevelConfig`),
        // since `CurrentUserSave.CurrentLocation` can lag behind `ChangeLevelEvent` / `MainMenu`.
        if let Some(mgr) = self.resolve_level_mgr(g) {
            if let Some(loc) = read_level_streaming_location(g, mgr) {
                return Some(loc);
            }
        }
        if let Some(gi) = self.resolve_gi(g) {
            if let Some(save) = ue_ui::read_obj_prop(g, gi, "CurrentUserSave") {
                if let Some(loc) = read_fstring_prop(g, save, "CurrentLocation") {
                    if !loc.is_empty() {
                        return Some(loc);
                    }
                }
            }
        }
        None
    }

    /// Ensures the local `PlayerController_HolidayDefault_C` possesses a playable `BP_HolidayCharacter_C`
    /// once a playable level has finished streaming and no menu or cutscene is active (recovers from
    /// unpossessed `BP_HolidayCharacter_C` / leftover `BP_CinematicPawn_C` after `ChangeLevelEvent` or
    /// skipping intro sequences like `LS_01a_ArrivingHome`).
    unsafe fn ensure_playable_local_pawn_possessed(
        &mut self,
        g: &EngineGlobals,
        excluded_proxy_ptrs: &[usize],
    ) {
        if is_main_menu_visible(g) || get_local_pawn(g).is_some() {
            return;
        }
        if is_any_live_cutscene_or_movie_playing(g) {
            return;
        }
        if is_loading_movie_playing_cached(g, &mut self.cached_loading_movie_weak) == Some(true) {
            return;
        }
        let Some(mgr) = self.resolve_level_mgr(g) else {
            return;
        };
        if !is_level_streaming_manager_done(g, mgr) {
            return;
        }
        let chars: Vec<*mut UObject> = ue_ui::find_live_objects_by_class(g, "BP_HolidayCharacter_C")
            .into_iter()
            .filter(|&ch| !excluded_proxy_ptrs.contains(&(ch as usize)))
            .collect();
        if chars.is_empty() {
            return;
        }

        // 1. Prefer native `Gamemode_HolidayDefault_C::PossessPawn()` (0-arg BP event).
        for gm in ue_ui::find_live_objects_by_class(g, "Gamemode_HolidayDefault_C") {
            if let Some(f) = ue_ui::find_fn_on_obj(g, gm, "PossessPawn") {
                let mut p = ue_ui::DynParams::new();
                if p.call(g, gm, f).is_ok() && get_local_pawn(g).is_some() {
                    logger::info(
                        "STREAMING_SYNC",
                        "ensure_playable_local_pawn_possessed method=Gamemode.PossessPawn",
                    );
                    return;
                }
            }
        }

        // 2. Fallback: bind `PlayerController::Possess(BP_HolidayCharacter_C)` + view target directly.
        let Some(world) = ue_ui::get_live_gworld(g) else { return };
        let Some(pc) = ue_ui::get_primary_player_controller(g, world) else { return };
        let Some(target_char) = chars
            .into_iter()
            .find(|&ch| ue_ui::read_obj_prop(g, ch, "Controller").is_none())
        else {
            return;
        };
        if let Some(f) = ue_ui::find_fn_on_obj(g, pc, "Possess") {
            let mut p = ue_ui::DynParams::new();
            if p.write_prop(g, f, "InPawn", target_char) && p.call(g, pc, f).is_ok() {
                if let Some(vt) = ue_ui::find_fn_on_obj(g, pc, "SetViewTargetWithBlend") {
                    let mut vp = ue_ui::DynParams::new();
                    let _ = vp.write_prop(g, vt, "NewViewTarget", target_char);
                    let _ = vp.write_prop::<f32>(g, vt, "BlendTime", 0.0);
                    let _ = vp.call(g, pc, vt);
                }
                if let Some(mv) = ue_ui::find_fn_on_obj(g, target_char, "SetMovementEnabled") {
                    let mut mp = ue_ui::DynParams::new();
                    let _ = mp.write_bool(g, mv, "Enabled", true)
                        || mp.write_bool(g, mv, "bEnabled", true);
                    let _ = mp.call(g, target_char, mv);
                }
                logger::info(
                    "STREAMING_SYNC",
                    "ensure_playable_local_pawn_possessed method=PlayerController.Possess",
                );
            }
        }
    }

    unsafe fn is_live_zone_settled_cached(&mut self, g: &EngineGlobals) -> bool {
        // Never report Settled while W_MainMenu_C is visible, loading movie is playing,
        // `BP_LevelStreamingManager_C` is not done, or no live playable pawn exists.
        // Note: post-load fade/overlay suppression for HUD & travel readiness is enforced by
        // `is_loading_hud_hidden` + `POST_LOAD_HUD_FADE_GRACE_SECS` + `is_ready_for_travel`
        // so `TutHome_Default` still settles cleanly before its intro sequence binds `BP_CinematicPawn_C`.
        if is_main_menu_visible(g) {
            return false;
        }
        if is_loading_movie_playing_cached(g, &mut self.cached_loading_movie_weak) == Some(true) {
            return false;
        }
        if get_local_pawn(g).is_none() {
            return false;
        }
        let Some(mgr) = self.resolve_level_mgr(g) else {
            return false;
        };
        if !is_level_streaming_manager_done(g, mgr) {
            return false;
        }
        if let Some(dm) = self.resolve_dec_mgr(g) {
            if let Some(loaded) = read_bool_prop(g, dm, "DecorationsFullyLoaded") {
                return loaded;
            }
        }
        true
    }

    /// Processes a polled `BP_AnimObject_GarageDoor_C` Z height in `TutHome` for Host or Guest
    /// without echoing back to peers.
    ///
    /// Suppressed while `garage_remote_echo_lock_secs > 0.0` so a recently applied remote update
    /// is never echoed back. Emits `GarageDoorSync` to `HOST_PEER_ID` on Guest or broadcasts
    /// (`None`) on Host whenever Z moves >1.5 cm or crosses the open threshold.
    pub(crate) fn process_local_garage_door_sample(
        &mut self,
        z_cm: f32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> bool {
        if !self.in_session
            || self.local_location_id != "TutHome"
            || self.local_load_state != PeerLoadState::Settled
            || self.garage_remote_echo_lock_secs > 0.0
            || !z_cm.is_finite()
        {
            return false;
        }
        let clamped = z_cm.clamp(0.0, GARAGE_DOOR_MAX_Z_CM);
        let open = clamped > GARAGE_DOOR_OPEN_Z_CM;
        if (clamped - self.last_garage_sync_z).abs() > 1.5 || open != self.garage_door_open {
            self.garage_door_z_cm = clamped;
            self.garage_door_open = open;
            self.last_garage_sync_z = clamped;
            self.garage_client_predict_lock_secs = GARAGE_DOOR_PREDICT_LOCK_SECS;
            self.garage_syncs_sent = self.garage_syncs_sent.saturating_add(1);
            let target = if self.is_host {
                None
            } else {
                Some(HOST_PEER_ID)
            };
            out_msgs.push((
                target,
                NetMessage::GarageDoorSync {
                    location_id: self.local_location_id.clone(),
                    z_cm: clamped,
                    open,
                },
            ));
            return true;
        }
        false
    }

    unsafe fn read_garage_door_z_cached(&mut self, g: &EngineGlobals) -> Option<f32> {
        let door = if let Some(p) = ue_ui::resolve_weak(g, self.cached_garage_door) {
            p
        } else {
            if self.garage_scan_cooldown_secs > 0.0 {
                return None;
            }
            self.garage_scan_cooldown_secs = 0.50;
            let found = ue_ui::find_live_objects_by_class(g, "BP_AnimObject_GarageDoor_C")
                .into_iter()
                .next()?;
            self.cached_garage_door = ue_ui::make_weak(g, found);
            found
        };
        let mesh = ue_ui::read_obj_prop(g, door, "StaticMesh")
            .or_else(|| ue_ui::read_obj_prop(g, door, "GarageDoorMesh"))
            .or_else(|| ue_ui::read_obj_prop(g, door, "DoorMesh"))?;
        let pool = global_name_pool(g)?;
        let info = resolve_property_offset(&(*(*mesh).class_private).base, pool, "RelativeLocation")?;
        let v = core::ptr::read_unaligned((mesh as *const u8).add(info.offset) as *const FVector);
        Some(v.z as f32)
    }

    /// Live Gate-2 helper: enters the playable world from `W_MainMenu_C` (or directly via
    /// `GameInstance_LUTT_C::FastTravel` / `ChangeLevelEvent` if already in-world or `location` given).
    pub fn enter_world_from_menu(
        &mut self,
        g: Option<&EngineGlobals>,
        target_location: Option<&str>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> Result<serde_json::Value, String> {
        let normalized_target = match target_location {
            Some(raw) if !raw.trim().is_empty() => Some(
                normalize_location_id(raw)
                    .ok_or_else(|| format!("unknown LUTT location: {raw}"))?
                    .to_string(),
            ),
            _ => None,
        };

        self.world_entries_triggered = self.world_entries_triggered.saturating_add(1);

        let Some(g) = g else {
            let dest = normalized_target.unwrap_or_else(|| "TutHome".to_string());
            self.set_local_zone(dest.clone(), PeerLoadState::Settled, out_msgs);
            out_toasts.push((
                format!("Entered {}!", display_name_for_location(&dest)),
                "success",
            ));
            return Ok(serde_json::json!({
                "triggered": true,
                "method": "headless",
                "location_id": dest,
                "state": "Settled"
            }));
        };

        let mut method = "none";
        // When an explicit playable destination is requested (e.g. `coop_enter_world({location:"TutHome"})`),
        // dismiss `W_MainMenu_C` and stream the playable `*_Default` row directly so co-op entry
        // never stalls in `StartOutro` or an intro-only `*_Dusk_NoInt` sublevel.
        if let Some(ref dest) = normalized_target {
            if is_playable_zone(dest) {
                if is_playable_zone(&self.local_location_id) && !self.is_ready_for_travel(Some(g)) {
                    self.pending_world_entry_target = Some(dest.clone());
                    logger::info(
                        "STREAMING_SYNC",
                        &format!(
                            "enter_world_from_menu deferred target={dest} grace={:.2} state={:?}",
                            self.post_load_hud_grace_secs, self.local_load_state
                        ),
                    );
                    return Ok(serde_json::json!({
                        "triggered": true,
                        "deferred": true,
                        "method": "deferred_settle",
                        "location_id": dest,
                        "state": format!("{:?}", self.local_load_state)
                    }));
                }
                let ok = unsafe { invoke_fast_travel(g, &self.local_location_id, dest) };
                if ok {
                    method = "change_level_direct";
                    self.set_local_zone(dest.clone(), PeerLoadState::Loading, out_msgs);
                    logger::info(
                        "STREAMING_SYNC",
                        &format!("enter_world_from_menu ok=true method={method} target={dest}"),
                    );
                    return Ok(serde_json::json!({
                        "triggered": true,
                        "method": method,
                        "location_id": dest,
                        "state": "Loading"
                    }));
                }
            }
        }

        let menu_clicked = unsafe { try_click_main_menu_play(g, false) };
        if let Some(btn_used) = menu_clicked {
            method = btn_used;
            if let Some(ref dest) = normalized_target {
                if dest != "TutHome" {
                    self.pending_world_entry_target = Some(dest.clone());
                }
            }
            let next_loc = normalized_target
                .clone()
                .unwrap_or_else(|| "TutHome".to_string());
            self.set_local_zone(next_loc.clone(), PeerLoadState::Loading, out_msgs);
            logger::info(
                "STREAMING_SYNC",
                &format!("enter_world_from_menu method={method} target={next_loc}"),
            );
            return Ok(serde_json::json!({
                "triggered": true,
                "method": method,
                "location_id": next_loc,
                "state": "Loading"
            }));
        }

        // Not on W_MainMenu_C (or buttons unavailable): invoke FastTravel / ChangeLevelEvent directly.
        let dest = normalized_target.unwrap_or_else(|| "TutHome".to_string());
        let ok = unsafe { invoke_fast_travel(g, &self.local_location_id, &dest) };
        if ok {
            method = "fast_travel";
            self.set_local_zone(dest.clone(), PeerLoadState::Loading, out_msgs);
        }
        logger::info(
            "STREAMING_SYNC",
            &format!("enter_world_from_menu ok={ok} method={method} target={dest}"),
        );
        Ok(serde_json::json!({
            "triggered": ok,
            "method": method,
            "location_id": dest,
            "state": format!("{:?}", self.local_load_state)
        }))
    }

    pub fn rpc_travel_to(
        &mut self,
        g: Option<&EngineGlobals>,
        target_location_id: &str,
        force_follow_warp: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> Result<serde_json::Value, String> {
        let target = normalize_location_id(target_location_id)
            .ok_or_else(|| format!("unknown LUTT location: {target_location_id}"))?
            .to_string();
        if let Some(g) = g {
            if target == self.local_location_id && self.local_load_state == PeerLoadState::Settled {
                if force_follow_warp && self.in_session && self.is_host {
                    self.follow_warps_sent = self.follow_warps_sent.saturating_add(1);
                    out_msgs.push((
                        None,
                        NetMessage::FollowHostWarp {
                            target_location_id: target.clone(),
                        },
                    ));
                }
                return Ok(serde_json::json!({
                    "ok": true,
                    "location_id": target,
                    "display_name": display_name_for_location(&target),
                    "state": "Settled"
                }));
            }
            if is_playable_zone(&self.local_location_id) && !self.is_ready_for_travel(Some(g)) {
                self.pending_local_travel = Some((target.clone(), force_follow_warp));
                logger::info(
                    "STREAMING_SYNC",
                    &format!(
                        "rpc_travel_to deferred target={target} grace={:.2} state={:?}",
                        self.post_load_hud_grace_secs, self.local_load_state
                    ),
                );
                return Ok(serde_json::json!({
                    "ok": true,
                    "deferred": true,
                    "location_id": target,
                    "display_name": display_name_for_location(&target),
                    "state": format!("{:?}", self.local_load_state)
                }));
            }
            self.pending_local_travel = None;
            let loc_changed = self.local_location_id != target;
            let ok = unsafe { invoke_fast_travel(g, &self.local_location_id, &target) };
            self.set_local_zone(target.clone(), PeerLoadState::Loading, out_msgs);
            let follow_already_sent = self.in_session
                && self.is_host
                && loc_changed
                && self.travel_mode == TravelMode::FollowHost
                && is_playable_zone(&target);
            if force_follow_warp && self.in_session && self.is_host && !follow_already_sent {
                self.follow_warps_sent = self.follow_warps_sent.saturating_add(1);
                out_msgs.push((
                    None,
                    NetMessage::FollowHostWarp {
                        target_location_id: target.clone(),
                    },
                ));
            }
            out_toasts.push((
                format_travel_ellipsis("Traveling to ", display_name_for_location(&target)),
                "info",
            ));
            Ok(serde_json::json!({
                "ok": ok,
                "location_id": target,
                "display_name": display_name_for_location(&target),
                "state": format!("{:?}", self.local_load_state)
            }))
        } else {
            if is_playable_zone(&self.local_location_id) && !self.is_ready_for_travel(None) {
                self.pending_local_travel = Some((target.clone(), force_follow_warp));
                return Ok(serde_json::json!({
                    "ok": true,
                    "deferred": true,
                    "location_id": target,
                    "display_name": display_name_for_location(&target),
                    "state": format!("{:?}", self.local_load_state)
                }));
            }
            let loc_changed = self.local_location_id != target;
            self.set_local_zone(target.clone(), PeerLoadState::Settled, out_msgs);
            let follow_already_sent = self.in_session
                && self.is_host
                && loc_changed
                && self.travel_mode == TravelMode::FollowHost
                && is_playable_zone(&target);
            if force_follow_warp && self.in_session && self.is_host && !follow_already_sent {
                self.follow_warps_sent = self.follow_warps_sent.saturating_add(1);
                out_msgs.push((
                    None,
                    NetMessage::FollowHostWarp {
                        target_location_id: target.clone(),
                    },
                ));
            }
            Ok(serde_json::json!({
                "ok": true,
                "location_id": target,
                "display_name": display_name_for_location(&target),
                "state": "Settled"
            }))
        }
    }

    pub fn rpc_warp_to_peer(
        &mut self,
        g: Option<&EngineGlobals>,
        target_peer_id: PeerId,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> Result<WarpActionResult, String> {
        if target_peer_id == self.local_peer_id {
            return Err("cannot warp to self".to_string());
        }
        let target_loc = self
            .peer_zones
            .get(&target_peer_id)
            .map(|r| r.location_id.clone())
            .ok_or_else(|| format!("peer #{target_peer_id} has no known zone yet"))?;

        if target_loc == self.local_location_id {
            return Ok(WarpActionResult::SameZoneTeleport {
                target_peer_id,
                location_id: target_loc,
            });
        }
        let _ = self.rpc_travel_to(g, &target_loc, false, out_msgs, out_toasts)?;
        Ok(WarpActionResult::CrossZoneTravel {
            target_peer_id,
            target_location_id: target_loc,
        })
    }

    /// Initiates or defers cross-zone travel for an incoming `NetMessage::SummonWarp`.
    /// Returns `Ok(true)` if the local player is already settled in `target_location_id`
    /// (ready for immediate local pawn teleport), or `Ok(false)` if level travel is in progress
    /// / deferred (caller should keep `pending_summon_warp` until settled).
    pub fn request_summon_travel(
        &mut self,
        g: Option<&EngineGlobals>,
        target_location_id: &str,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> Result<bool, String> {
        let target = normalize_location_id(target_location_id)
            .ok_or_else(|| format!("unknown LUTT location: {target_location_id}"))?
            .to_string();
        if !is_playable_zone(&target) {
            return Err(format!("summon target is not a playable zone: {target}"));
        }
        if target == self.local_location_id
            && self.local_load_state == PeerLoadState::Settled
            && !self.has_pending_travel()
        {
            return Ok(true);
        }
        if self.tut_map_lock_active {
            self.tut_host_picked_destination = Some(target.clone());
            self.tut_map_lock_active = false;
            self.follow_warps_executed = self.follow_warps_executed.saturating_add(1);
            if let Some(g_ref) = g {
                unsafe {
                    apply_guest_tut_map_hold(g_ref, false);
                    advance_guest_tut_map_selection(g_ref, &target);
                }
                self.set_local_zone(target, PeerLoadState::Loading, out_msgs);
                return Ok(false);
            }
            self.set_local_zone(target, PeerLoadState::Settled, out_msgs);
            return Ok(true);
        }
        // Explicit summon supersedes any older deferred follow/world-entry target so nothing
        // preempts the redirect once the current load finishes.
        self.deferred_follow_target = None;
        self.pending_world_entry_target = None;
        let _ = self.rpc_travel_to(g, &target, false, out_msgs, out_toasts)?;
        Ok(self.local_location_id == target
            && self.local_load_state == PeerLoadState::Settled
            && !self.has_pending_travel())
    }

    pub fn rpc_trigger_tut_barn_stage(
        &mut self,
        g: Option<&EngineGlobals>,
        stage: TutBarnStageKind,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        self.tut_barn_stage = Some(stage);
        self.tut_barn_syncs = self.tut_barn_syncs.saturating_add(1);
        if self.in_session {
            out_msgs.push((None, NetMessage::TutBarnStage { stage }));
        }
        if !self.is_host {
            if let Some(g) = g {
                unsafe { apply_guest_tut_barn_stage(g, stage) };
            }
        }
        Ok(serde_json::json!({
            "stage": stage,
            "location_id": self.local_location_id,
            "tut_barn_syncs": self.tut_barn_syncs
        }))
    }

    pub fn rpc_set_garage_door(
        &mut self,
        g: Option<&EngineGlobals>,
        z_cm: f32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        let clamped = if z_cm.is_finite() {
            z_cm.clamp(0.0, GARAGE_DOOR_MAX_Z_CM)
        } else {
            return Err("garage door z_cm must be finite".to_string());
        };
        let open = clamped > GARAGE_DOOR_OPEN_Z_CM;
        self.garage_door_z_cm = clamped;
        self.garage_door_open = open;
        self.last_garage_sync_z = clamped;
        self.garage_client_predict_lock_secs = GARAGE_DOOR_PREDICT_LOCK_SECS;
        self.garage_remote_echo_lock_secs = 0.0;
        if let Some(g) = g {
            unsafe { apply_garage_door_state(g, clamped, open) };
        }
        if self.in_session {
            self.garage_syncs_sent = self.garage_syncs_sent.saturating_add(1);
            let target = if self.is_host {
                None
            } else {
                Some(HOST_PEER_ID)
            };
            out_msgs.push((
                target,
                NetMessage::GarageDoorSync {
                    location_id: self.local_location_id.clone(),
                    z_cm: clamped,
                    open,
                },
            ));
        }
        Ok(serde_json::json!({
            "location_id": self.local_location_id,
            "z_cm": clamped,
            "open": open
        }))
    }

    pub fn snapshot(&self) -> StreamingSyncSnapshot {
        let mut peers: Vec<PeerZoneEntry> = self
            .peer_zones
            .iter()
            .map(|(&peer_id, r)| PeerZoneEntry {
                peer_id,
                location_id: r.location_id.clone(),
                display_name: display_name_for_location(&r.location_id).to_string(),
                state: r.state,
                same_zone_as_local: r.location_id == self.local_location_id,
            })
            .collect();
        peers.sort_by_key(|p| p.peer_id);

        StreamingSyncSnapshot {
            in_session: self.in_session,
            is_host: self.is_host,
            local_peer_id: self.local_peer_id,
            travel_mode: self.travel_mode,
            local_location_id: self.local_location_id.clone(),
            local_display_name: display_name_for_location(&self.local_location_id).to_string(),
            local_load_state: self.effective_reported_load_state(),
            decorations_fully_loaded: self.decorations_fully_loaded,
            tut_map_lock_active: self.tut_map_lock_active,
            tut_barn_stage: self.tut_barn_stage,
            chuck_interaction_locked: self.chuck_interaction_locked,
            garage_door_z_cm: self.garage_door_z_cm,
            garage_door_open: self.garage_door_open,
            deferred_follow_target: self.deferred_follow_target.clone(),
            pending_local_travel: self.pending_local_travel.as_ref().map(|(t, _)| t.clone()),
            post_load_hud_grace_secs: self.post_load_hud_grace_secs,
            peers,
            same_zone_peers: self.same_zone_settled_peers(),
            zone_transitions: self.zone_transitions,
            snapshots_triggered: self.snapshots_triggered,
            follow_warps_sent: self.follow_warps_sent,
            follow_warps_executed: self.follow_warps_executed,
            garage_syncs_sent: self.garage_syncs_sent,
            garage_syncs_applied: self.garage_syncs_applied,
            tut_barn_syncs: self.tut_barn_syncs,
            world_entries_triggered: self.world_entries_triggered,
        }
    }
}

// ---------------------------------------------------------------------------
// Live UE 5.4.4 Reflection Helpers (`00_MasterLevel1` Streaming & TutHome)
// ---------------------------------------------------------------------------

unsafe fn object_class_name(g: &EngineGlobals, obj: *mut UObject) -> Option<String> {
    if obj.is_null() || !is_readable_range(obj as usize, core::mem::size_of::<UObject>()) {
        return None;
    }
    let cls = (*obj).class_private;
    if cls.is_null() {
        return None;
    }
    global_name_pool(g)?.resolve_name((*cls).base.base.base.name_private)
}

unsafe fn read_fstring_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Option<String> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
    let ptr = (obj as *const u8).add(info.offset) as *const FString;
    if !is_readable_range(ptr as usize, core::mem::size_of::<FString>()) {
        return None;
    }
    let s = (*ptr).to_rust_string();
    (!s.is_empty()).then_some(s)
}

unsafe fn read_fname_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Option<String> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
    let ptr = (obj as *const u8).add(info.offset) as *const FName;
    if !is_readable_range(ptr as usize, core::mem::size_of::<FName>()) {
        return None;
    }
    let name = *ptr;
    if name.is_none() {
        return None;
    }
    pool.resolve_name(name)
}

unsafe fn read_bool_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Option<bool> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
    read_bool_property(obj as *const u8, &info)
}

unsafe fn write_bool_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str, val: bool) -> bool {
    if obj.is_null() || (*obj).class_private.is_null() {
        return false;
    }
    let Some(pool) = global_name_pool(g) else { return false };
    let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop) else {
        return false;
    };
    write_bool_property(obj as *mut u8, &info, val)
}

unsafe fn read_level_streaming_location(g: &EngineGlobals, mgr: *mut UObject) -> Option<String> {
    for prop in ["CurrentLevelConfig", "CurrentLevelLoadConfigRow", "CurrentLocation"] {
        if let Some(s) = read_fname_prop(g, mgr, prop).or_else(|| read_fstring_prop(g, mgr, prop)) {
            if normalize_location_id(&s).is_some() {
                return Some(s);
            }
        }
    }
    None
}

unsafe fn read_tarray_len_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Option<usize> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
    let addr = (obj as usize).saturating_add(info.offset);
    if !is_readable_range(addr, core::mem::size_of::<TArray<u8>>()) {
        return None;
    }
    Some((*(addr as *const TArray<u8>)).len())
}

/// Strictly verifies `BP_LevelStreamingManager_C` has finished BOTH sublevel streaming and its
/// own `LoadingFinished` transition (AND-gating `LoadingFinished`, `AreAllLevelsFinishedLoading`,
/// and empty `LevelsToLoad`/`LevelsToUnload` queues).
unsafe fn is_level_streaming_manager_done(g: &EngineGlobals, mgr: *mut UObject) -> bool {
    let lf = read_bool_prop(g, mgr, "LoadingFinished");
    if lf == Some(false) {
        return false;
    }
    if read_tarray_len_prop(g, mgr, "LevelsToLoad").is_some_and(|n| n > 0) {
        return false;
    }
    if read_tarray_len_prop(g, mgr, "LevelsToUnload").is_some_and(|n| n > 0) {
        return false;
    }
    let mut all_done: Option<bool> = None;
    if let Some(f) = ue_ui::find_fn_on_obj(g, mgr, "AreAllLevelsFinishedLoading") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, mgr, f).is_ok() {
            if let Some(done) = p
                .read_prop::<u8>(g, f, "Finished")
                .or_else(|| p.read_prop::<u8>(g, f, "ReturnValue"))
            {
                all_done = Some(done != 0);
            }
        }
    }
    if all_done == Some(false) {
        return false;
    }
    lf == Some(true) || all_done == Some(true)
}

unsafe fn is_widget_mounted_on_screen(g: &EngineGlobals, w: *mut UObject) -> bool {
    let on_stack = ue_ui::read_obj_prop(g, w, "OwningStack")
        .and_then(|st| ue_ui::read_obj_prop(g, st, "ActiveStackableWidget"))
        .is_some_and(|active| active == w);
    if on_stack {
        return true;
    }
    let in_viewport = ue_ui::find_fn_on_obj(g, w, "IsInViewport")
        .and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, w, f).ok()?;
            p.read_prop::<u8>(g, f, "ReturnValue").map(|v| v != 0)
        })
        .unwrap_or(false);
    if in_viewport {
        return true;
    }
    ue_ui::find_fn_on_obj(g, w, "GetParent")
        .and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, w, f).ok()?;
            p.read_prop::<*mut UObject>(g, f, "ReturnValue")
                .map(|ptr| !ptr.is_null())
        })
        .unwrap_or(false)
}

unsafe fn read_linear_color_alpha(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Option<f32> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
    if info.element_size != core::mem::size_of::<FLinearColor>() as i32 {
        return None;
    }
    let addr = (obj as usize).saturating_add(info.offset);
    if !is_readable_range(addr, core::mem::size_of::<FLinearColor>()) {
        return None;
    }
    let col = core::ptr::read_unaligned(addr as *const FLinearColor);
    if col.a.is_finite() {
        Some(col.a)
    } else {
        None
    }
}

unsafe fn is_widget_subtree_visibly_opaque(
    g: &EngineGlobals,
    node: *mut UObject,
    depth: usize,
) -> bool {
    if node.is_null() || !is_readable_range(node as usize, core::mem::size_of::<UObject>()) {
        return false;
    }
    let vis = ue_ui::get_widget_visibility(g, node).unwrap_or(slate_visibility::COLLAPSED);
    if vis == slate_visibility::COLLAPSED || vis == slate_visibility::HIDDEN {
        return false;
    }
    let op = ue_ui::get_widget_render_opacity(g, node).unwrap_or(1.0);
    if !op.is_finite() || op <= 0.05 {
        return false;
    }
    // `UImage` linear `ColorAndOpacity.a` (exact 16B `FLinearColor`): transparent fade images are not visible.
    if let Some(a) = read_linear_color_alpha(g, node, "ColorAndOpacity") {
        if a <= 0.05 {
            return false;
        }
    }
    // `UBorder` draws its own solid backdrop whenever `BrushColor.a > 0.05`.
    if let Some(ba) = read_linear_color_alpha(g, node, "BrushColor") {
        if ba > 0.05 {
            return true;
        }
    }
    if depth >= 4 {
        return true;
    }
    // Layout panels draw nothing on their own; require at least one visibly opaque child.
    if let Some(cnt_fn) = ue_ui::find_fn_on_obj(g, node, "GetChildrenCount") {
        if let Some(at_fn) = ue_ui::find_fn_on_obj(g, node, "GetChildAt") {
            let mut cp = ue_ui::DynParams::new();
            if cp.call(g, node, cnt_fn).is_ok() {
                let count = cp
                    .read_prop::<i32>(g, cnt_fn, "ReturnValue")
                    .unwrap_or(0)
                    .clamp(0, 32);
                for idx in 0..count {
                    let mut ap = ue_ui::DynParams::new();
                    ap.write_prop::<i32>(g, at_fn, "Index", idx);
                    if ap.call(g, node, at_fn).is_ok() {
                        if let Some(ch) = ap.read_prop::<*mut UObject>(g, at_fn, "ReturnValue") {
                            if is_widget_subtree_visibly_opaque(g, ch, depth + 1) {
                                return true;
                            }
                        }
                    }
                }
                return false;
            }
        }
    }
    if let Some(get_c) = ue_ui::find_fn_on_obj(g, node, "GetContent") {
        let mut cp = ue_ui::DynParams::new();
        if cp.call(g, node, get_c).is_ok() {
            if let Some(ch) = cp.read_prop::<*mut UObject>(g, get_c, "ReturnValue") {
                return !ch.is_null() && is_widget_subtree_visibly_opaque(g, ch, depth + 1);
            }
        }
        return false;
    }
    true
}

unsafe fn is_loading_overlay_widget_visible(g: &EngineGlobals, w: *mut UObject) -> bool {
    if !is_widget_mounted_on_screen(g, w) {
        return false;
    }
    let vis = ue_ui::get_widget_visibility(g, w).unwrap_or(slate_visibility::COLLAPSED);
    if vis == slate_visibility::COLLAPSED || vis == slate_visibility::HIDDEN {
        return false;
    }
    let op = ue_ui::get_widget_render_opacity(g, w).unwrap_or(1.0);
    if !op.is_finite() || op <= 0.05 {
        return false;
    }
    let Some(wt) = ue_ui::read_obj_prop(g, w, "WidgetTree") else {
        return true;
    };
    let Some(root) = ue_ui::read_obj_prop(g, wt, "RootWidget") else {
        return true;
    };
    is_widget_subtree_visibly_opaque(g, root, 0)
}

unsafe fn is_main_menu_visible(g: &EngineGlobals) -> bool {
    for menu in ue_ui::find_live_objects_by_class(g, "W_MainMenu_C") {
        if !is_widget_mounted_on_screen(g, menu) {
            continue;
        }
        let vis = ue_ui::get_widget_visibility(g, menu).unwrap_or(slate_visibility::COLLAPSED);
        if vis != slate_visibility::COLLAPSED && vis != slate_visibility::HIDDEN {
            let op = ue_ui::get_widget_render_opacity(g, menu).unwrap_or(1.0);
            if op > 0.05 {
                return true;
            }
        }
    }
    false
}

unsafe fn extract_first_name_or_str(g: &EngineGlobals, parms: *mut c_void) -> Option<String> {
    if parms.is_null() {
        return None;
    }
    if is_readable_range(parms as usize, core::mem::size_of::<FName>()) {
        let fnm = *(parms as *const FName);
        if !fnm.is_none() {
            if let Some(pool) = global_name_pool(g) {
                if let Some(s) = pool.resolve_name(fnm) {
                    if !s.is_empty() && !s.eq_ignore_ascii_case("None") {
                        return Some(s);
                    }
                }
            }
        }
    }
    if is_readable_range(parms as usize, core::mem::size_of::<FString>()) {
        let fs = &*(parms as *const FString);
        if fs.data.num > 0 && fs.data.num < 512 {
            let s = fs.to_rust_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

unsafe fn extract_change_level_target(g: &EngineGlobals, parms: *mut c_void) -> Option<String> {
    if parms.is_null() {
        return None;
    }
    // `ChangeLevelEvent` puts `LevelLoadConfigRow` at offset 24; `BeginLoadingFromConfig` puts
    // `NewLevelLoadConfigRow` at offset 24 and `CurrentLevelLoadConfigRow` at offset 32.
    let pool = global_name_pool(g)?;
    for off in [24usize, 0, 8, 16, 32] {
        let addr = (parms as usize).saturating_add(off);
        if !is_readable_range(addr, core::mem::size_of::<FName>()) {
            continue;
        }
        let fnm = *(addr as *const FName);
        if !fnm.is_none() {
            if let Some(s) = pool.resolve_name(fnm) {
                if normalize_location_id(&s).is_some() {
                    return Some(s);
                }
            }
        }
    }
    None
}

unsafe fn extract_map_button_location(g: &EngineGlobals, parms: *mut c_void) -> Option<String> {
    if parms.is_null() {
        return None;
    }
    if is_readable_range(parms as usize, core::mem::size_of::<*mut UObject>()) {
        let btn = *(parms as *const *mut UObject);
        if !btn.is_null() && is_readable_range(btn as usize, core::mem::size_of::<UObject>()) {
            for prop in ["LocationName", "LevelLoadConfigRow", "RowName", "LocationID"] {
                if let Some(s) = read_fname_prop(g, btn, prop).or_else(|| read_fstring_prop(g, btn, prop)) {
                    if normalize_location_id(&s).is_some() {
                        return Some(s);
                    }
                }
            }
        }
    }
    extract_first_name_or_str(g, parms)
}

unsafe fn try_click_main_menu_play(
    g: &EngineGlobals,
    direct_enter: bool,
) -> Option<&'static str> {
    let menus = ue_ui::find_live_objects_by_class(g, "W_MainMenu_C");
    for menu in menus {
        if !is_widget_mounted_on_screen(g, menu) {
            continue;
        }
        let menu_vis = ue_ui::get_widget_visibility(g, menu).unwrap_or(slate_visibility::COLLAPSED);
        if menu_vis == slate_visibility::COLLAPSED || menu_vis == slate_visibility::HIDDEN {
            continue;
        }
        let cont_btn = ue_ui::read_obj_prop(g, menu, "button_continue");
        let cont_vis = cont_btn.and_then(|b| ue_ui::get_widget_visibility(g, b));
        let new_btn = ue_ui::read_obj_prop(g, menu, "button_new");
        let new_vis = new_btn.and_then(|b| ue_ui::get_widget_visibility(g, b));
        let has_story = ue_ui::find_fn_on_obj(g, menu, "HasStoryProgress").and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, menu, f).ok()?;
            p.read_prop::<u8>(g, f, "ReturnValue").map(|v| v != 0)
        });
        logger::info(
            "STREAMING_SYNC",
            &format!(
                "main_menu_probe direct={direct_enter} cont_vis={cont_vis:?} new_vis={new_vis:?} has_story={has_story:?}"
            ),
        );

        // 1. Prefer `button_continue` when visible OR when the active co-op campaign has a saved
        //    `MasterSaveData.sav` (e.g. a guest with no local solo saves who just unpacked the
        //    host's co-op bootstrap bundle). Invoking `button_continue` tears down `W_MainMenu_C`
        //    and switches the game's input layer cleanly into Gameplay mode so `Esc` opens Pause.
        if let Some(btn) = cont_btn {
            let vis = cont_vis.unwrap_or(slate_visibility::COLLAPSED);
            let coop_has_save = crate::sync::active_coop_has_master_save();
            let can_continue = (vis != slate_visibility::COLLAPSED
                && vis != slate_visibility::HIDDEN)
                || has_story == Some(true)
                || coop_has_save;
            if can_continue {
                if vis == slate_visibility::COLLAPSED || vis == slate_visibility::HIDDEN {
                    ue_ui::set_widget_visibility(g, btn, slate_visibility::VISIBLE);
                }
                for fn_name in ["HandleButtonClicked", "BP_OnClicked", "OnClicked"] {
                    if let Some(f) = ue_ui::find_fn_on_obj(g, btn, fn_name) {
                        let mut p = ue_ui::DynParams::new();
                        if p.call(g, btn, f).is_ok() {
                            return Some("button_continue");
                        }
                    }
                }
            }
        }

        // 2. When direct entry was explicitly requested without `button_continue`, use
        //    `OpeningCutsceneFinished` (never `StartOutro`, which stays on `MainMenu`).
        if direct_enter {
            if let Some(f) = ue_ui::find_fn_on_obj(g, menu, "OpeningCutsceneFinished") {
                let mut p = ue_ui::DynParams::new();
                if p.call(g, menu, f).is_ok() {
                    return Some("menu_opening_cutscene_finished");
                }
            }
        }

        // 3. Fallback to `button_new` (starts `Lutt_OpeningDrive_v04` -> consensus skip calls
        //    `W_MainMenu_C::OpeningCutsceneFinished()` and proceeds cleanly into `TutHome`).
        if let Some(btn) = new_btn {
            let vis = new_vis.unwrap_or(slate_visibility::COLLAPSED);
            if vis != slate_visibility::COLLAPSED && vis != slate_visibility::HIDDEN {
                for fn_name in ["HandleButtonClicked", "BP_OnClicked", "OnClicked"] {
                    if let Some(f) = ue_ui::find_fn_on_obj(g, btn, fn_name) {
                        let mut p = ue_ui::DynParams::new();
                        if p.call(g, btn, f).is_ok() {
                            return Some("button_new");
                        }
                    }
                }
            }
        }

        // 4. Final fallback on `W_MainMenu_C`: `OpeningCutsceneFinished` directly.
        if let Some(f) = ue_ui::find_fn_on_obj(g, menu, "OpeningCutsceneFinished") {
            let mut p = ue_ui::DynParams::new();
            if p.call(g, menu, f).is_ok() {
                return Some("menu_opening_cutscene_finished");
            }
        }
    }
    None
}

unsafe fn is_any_live_cutscene_or_movie_playing(g: &EngineGlobals) -> bool {
    for movie in ue_ui::find_live_objects_by_class(g, "UI_MovieCutscenePlayer_C") {
        if is_widget_mounted_on_screen(g, movie) {
            return true;
        }
    }
    for cm in ue_ui::find_live_objects_by_class(g, "BP_CinematicManager_C") {
        if let Some(f) = ue_ui::find_fn_on_obj(g, cm, "GetIsCinematicPlaying") {
            let mut p = ue_ui::DynParams::new();
            if p.call(g, cm, f).is_ok() {
                if p.read_prop::<u8>(g, f, "Playing")
                    .or_else(|| p.read_prop::<u8>(g, f, "ReturnValue"))
                    .is_some_and(|v| v != 0)
                {
                    return true;
                }
            }
        }
    }
    false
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

unsafe fn is_camera_faded_to_black(g: &EngineGlobals) -> bool {
    let Some(world) = ue_ui::get_live_gworld(g) else {
        return false;
    };
    let Some(pc) = ue_ui::get_primary_player_controller(g, world) else {
        return false;
    };
    let Some(cam_mgr) = ue_ui::read_obj_prop(g, pc, "PlayerCameraManager") else {
        return false;
    };
    if cam_mgr.is_null() || (*cam_mgr).class_private.is_null() {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let Some(info) = resolve_property_offset(&(*(*cam_mgr).class_private).base, pool, "FadeAmount")
    else {
        return false;
    };
    let addr = (cam_mgr as usize).saturating_add(info.offset);
    if !is_readable_range(addr, core::mem::size_of::<f32>()) {
        return false;
    }
    let fade = core::ptr::read_unaligned(addr as *const f32);
    fade.is_finite() && fade > 0.08
}

unsafe fn dismiss_main_menu_widgets(g: &EngineGlobals) {
    for menu in ue_ui::find_live_objects_by_class(g, "W_MainMenu_C") {
        if !is_widget_mounted_on_screen(g, menu) {
            continue;
        }
        if let Some(f) = ue_ui::find_fn_on_obj(g, menu, "RemoveSelfWidgetFromStack") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.call(g, menu, f);
        } else {
            let _ = ue_ui::remove_from_parent(g, menu);
        }
    }
}

unsafe fn invoke_fast_travel(g: &EngineGlobals, current_loc: &str, target_loc: &str) -> bool {
    let target_row = level_load_config_row_for_location(target_loc).unwrap_or(target_loc);
    let current_row = level_load_config_row_for_location(current_loc).unwrap_or(current_loc);
    let target_row_fname = fname_from_str(g, target_row, EFindName::Add).ok();
    let current_row_fname = fname_from_str(g, current_row, EFindName::Add).ok();
    let target_fname = fname_from_str(g, target_loc, EFindName::Add).ok();

    dismiss_main_menu_widgets(g);

    // 1. Primary: `BP_LevelStreamingManager_C::ChangeLevelEvent(FadeToLoadingScreen: bool,
    //    FadeToBlackLength: f64, FadeFromBlackLength: f64, LevelLoadConfigRow: FName)` using the
    //    exact playable `DT_LevelLoadConfigs` row name (e.g. `Suburb01_Default`, `TutHome_Default`),
    //    bypassing unpossessed `*_CinematicIntro` / `*_Dusk_NoInt` rows on fresh saves.
    for mgr in ue_ui::find_live_objects_by_class(g, "BP_LevelStreamingManager_C") {
        if let Some(f) = ue_ui::find_fn_on_obj(g, mgr, "ChangeLevelEvent") {
            if let Some(tf) = target_row_fname {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "FadeToLoadingScreen", false);
                let _ = p.write_prop::<f64>(g, f, "FadeToBlackLength", 0.05);
                let _ = p.write_prop::<f64>(g, f, "FadeFromBlackLength", 0.05);
                if p.write_prop::<FName>(g, f, "LevelLoadConfigRow", tf) && p.call(g, mgr, f).is_ok()
                {
                    logger::info(
                        "STREAMING_SYNC",
                        &format!(
                            "invoke_fast_travel method=ChangeLevelEvent target={target_loc} row={target_row}"
                        ),
                    );
                    return true;
                }
            }
        }
    }

    // 2. Fallback: `GameInstance_LUTT_C::FastTravel(NewMapLocation: FName)` (live-verified signature).
    for gi in ue_ui::find_live_objects_by_class(g, "GameInstance_LUTT_C") {
        if let Some(f) = ue_ui::find_fn_on_obj(g, gi, "FastTravel") {
            let mut p = ue_ui::DynParams::new();
            let mut wrote = false;
            if let Some(fnm) = target_fname {
                for pname in [
                    "NewMapLocation",
                    "Location",
                    "LocationName",
                    "TargetLocation",
                    "LevelRow",
                    "RowName",
                ] {
                    if p.write_prop(g, f, pname, fnm) {
                        wrote = true;
                        break;
                    }
                }
            }
            let _temp_fstr = if !wrote {
                let s = UeFString::from_str(FMemory::from_globals(g), target_loc).ok();
                if let Some(ref ues) = s {
                    for pname in [
                        "NewMapLocation",
                        "Location",
                        "LocationName",
                        "TargetLocation",
                        "LevelName",
                    ] {
                        if p.write_prop(g, f, pname, *ues.as_raw()) {
                            wrote = true;
                            break;
                        }
                    }
                }
                s
            } else {
                None
            };
            if wrote && p.call(g, gi, f).is_ok() {
                logger::info(
                    "STREAMING_SYNC",
                    &format!("invoke_fast_travel method=FastTravel target={target_loc}"),
                );
                return true;
            }
        }
    }

    // 3. Secondary fallback: `BP_LevelStreamingManager_C::BeginLoadingFromConfig(Struct_ChangeLevelInstructions)`.
    for mgr in ue_ui::find_live_objects_by_class(g, "BP_LevelStreamingManager_C") {
        if let Some(f) = ue_ui::find_fn_on_obj(g, mgr, "BeginLoadingFromConfig") {
            let Some(pool) = global_name_pool(g) else { continue };
            let mut p = ue_ui::DynParams::new();
            let mut field = (*f).base.child_properties;
            let mut wrote = false;
            while !field.is_null() {
                let sp = field as *const FStructProperty;
                let s_ptr = (*sp).struct_type;
                if !s_ptr.is_null() {
                    let base_off = (*sp).base.offset_internal.max(0) as usize;
                    let mut sf = (*(s_ptr as *const UStruct)).child_properties;
                    while !sf.is_null() {
                        if let Some(sname) = pool.resolve_name((*sf).name_private) {
                            let sprop = sf as *const lutt_ue5::FProperty;
                            let off = base_off + (*sprop).offset_internal.max(0) as usize;
                            if sname.contains("CurrentLevelLoadConfigRow") {
                                if let Some(cf) = current_row_fname {
                                    if off + core::mem::size_of::<FName>() <= 512 {
                                        let raw_ptr = (&mut p as *mut ue_ui::DynParams as *mut u8).add(off);
                                        core::ptr::write_unaligned(raw_ptr as *mut FName, cf);
                                    }
                                }
                            } else if sname.contains("NewLevelLoadConfigRow") {
                                if let Some(tf) = target_row_fname {
                                    if off + core::mem::size_of::<FName>() <= 512 {
                                        let raw_ptr = (&mut p as *mut ue_ui::DynParams as *mut u8).add(off);
                                        core::ptr::write_unaligned(raw_ptr as *mut FName, tf);
                                        wrote = true;
                                    }
                                }
                            }
                        }
                        sf = (*sf).next;
                    }
                    break;
                }
                field = (*field).next;
            }
            if wrote && p.call(g, mgr, f).is_ok() {
                logger::info(
                    "STREAMING_SYNC",
                    &format!(
                        "invoke_fast_travel method=BeginLoadingFromConfig target={target_loc} row={target_row}"
                    ),
                );
                return true;
            }
        }
    }
    false
}

unsafe fn get_local_pawn(g: &EngineGlobals) -> Option<*mut UObject> {
    let world = ue_ui::get_live_gworld(g)?;
    let pc = ue_ui::get_primary_player_controller(g, world)?;
    let pawn = ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
        .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))?;
    if (*pawn).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let cls = pool.resolve_name((*(*pawn).class_private).base.base.base.name_private)?;
    if cls == "BP_HolidayCharacter_C"
        || (!cls.contains("Cinematic") && !cls.contains("Spectator") && !cls.contains("DefaultPawn"))
    {
        Some(pawn)
    } else {
        None
    }
}

unsafe fn apply_guest_tut_map_hold(g: &EngineGlobals, hold: bool) {
    if let Some(pawn) = get_local_pawn(g) {
        let _ = write_bool_prop(g, pawn, "CanOpenMap", !hold);
    }
    for map_w in ue_ui::find_live_objects_by_class(g, "UI_Map_C") {
        if let Some(tut) = ue_ui::read_obj_prop(g, map_w, "MapTut") {
            ue_ui::set_widget_render_opacity(g, tut, if hold { 0.0 } else { 1.0 });
        }
    }
}

unsafe fn advance_guest_tut_map_selection(g: &EngineGlobals, target_loc: &str) {
    // Mirror verified safeguard: `pawn->SwitchPlayerMode(2, false)` -> `UI_Map_C::LocationButtonPressed(btn)`.
    if let Some(pawn) = get_local_pawn(g) {
        if let Some(f) = ue_ui::find_fn_on_obj(g, pawn, "SwitchPlayerMode") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_prop::<u8>(g, f, "NewMode", 2);
            let _ = p.write_prop::<u8>(g, f, "Mode", 2);
            let _ = p.write_bool(g, f, "bForce", false);
            let _ = p.call(g, pawn, f);
        }
    }
    let mut pressed = false;
    let map_btns = ue_ui::find_live_objects_by_class(g, "UI_MapLocation_C");
    let matching_btn = map_btns.into_iter().find(|&btn| {
        for prop in ["LocationName", "LevelLoadConfigRow", "RowName", "LocationID"] {
            if let Some(s) = read_fname_prop(g, btn, prop).or_else(|| read_fstring_prop(g, btn, prop)) {
                if normalize_location_id(&s) == Some(target_loc) {
                    return true;
                }
            }
        }
        false
    });
    if let Some(btn) = matching_btn {
        for map_w in ue_ui::find_live_objects_by_class(g, "UI_Map_C") {
            if let Some(f) = ue_ui::find_fn_on_obj(g, map_w, "LocationButtonPressed") {
                let mut p = ue_ui::DynParams::new();
                if p.write_prop(g, f, "LocationButton", btn)
                    || p.write_prop(g, f, "Button", btn)
                    || p.write_prop(g, f, "MapLocation", btn)
                {
                    if p.call(g, map_w, f).is_ok() {
                        pressed = true;
                        break;
                    }
                }
            }
        }
    }
    if !pressed {
        let _ = invoke_fast_travel(g, "TutHome", target_loc);
    }
}

unsafe fn set_chuck_interaction_enabled(g: &EngineGlobals, enabled: bool) -> bool {
    let mut touched = false;
    for chuck in ue_ui::find_live_objects_by_class(g, "Character_Chuck_C") {
        let targets = [
            Some(chuck),
            ue_ui::read_obj_prop(g, chuck, "DialogueComponent"),
        ];
        for t in targets.into_iter().flatten() {
            if let Some(f) = ue_ui::find_fn_on_obj(g, t, "ToggleInteractionEnabled") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "Enabled", enabled)
                    || p.write_bool(g, f, "bEnabled", enabled)
                    || p.write_bool(g, f, "NewEnabled", enabled);
                if p.call(g, t, f).is_ok() {
                    touched = true;
                }
            }
        }
    }
    touched
}

/// Resolves the UE5 asset path for a `TutHome` barn camera sequence.
pub fn resolve_tut_barn_sequence_path(seq_name: &str) -> String {
    crate::sync::cinematics::resolve_story_sequence_asset_path(seq_name)
}

/// Returns `true` when a Guest still appears camera-locked
/// during `TutHome` barn departure/completion and should play `LS_01_ReturnCamToPlayer` before `Walk`.
pub fn should_play_barn_return_cam_fallback(
    cinematic_playing: bool,
    has_playable_pawn: bool,
    view_target_matches_pawn: bool,
) -> bool {
    cinematic_playing || !has_playable_pawn || !view_target_matches_pawn
}

/// Returns whether nearby garage `BP_InteractionTrigger_C` prompts
/// should be enabled for a given garage door open state (`open == true` -> `false`, `open == false` -> `true`).
pub fn garage_trigger_enabled_for_open_state(open: bool) -> bool {
    !open
}

/// Validates that a Guest-reported `TutHome` garage door Z height is finite and within
/// reasonable physical bounds before clamping to `[0.0, GARAGE_DOOR_MAX_Z_CM]`.
pub fn is_valid_guest_garage_door_z(z_cm: f32) -> bool {
    z_cm.is_finite() && (-10.0..=(GARAGE_DOOR_MAX_Z_CM + 50.0)).contains(&z_cm)
}

unsafe fn is_guest_barn_camera_locked(g: &EngineGlobals) -> bool {
    let cinematic_playing = is_any_live_cutscene_or_movie_playing(g);
    let pawn = get_local_pawn(g);
    let has_playable_pawn = pawn.is_some();
    let mut view_target_matches_pawn = has_playable_pawn;
    if let Some(pawn_ptr) = pawn {
        if let Some(world) = ue_ui::get_live_gworld(g) {
            if let Some(pc) = ue_ui::get_primary_player_controller(g, world) {
                if let Some(f) = ue_ui::find_fn_on_obj(g, pc, "GetViewTarget") {
                    let mut p = ue_ui::DynParams::new();
                    if with_mod_call_guard(|| p.call(g, pc, f).is_ok()) {
                        if let Some(vt) = p.read_prop::<*mut UObject>(g, f, "ReturnValue") {
                            if !vt.is_null() {
                                view_target_matches_pawn = vt == pawn_ptr;
                            }
                        }
                    }
                }
            }
        }
    }
    should_play_barn_return_cam_fallback(
        cinematic_playing,
        has_playable_pawn,
        view_target_matches_pawn,
    )
}

unsafe fn try_play_tut_barn_sequence(g: &EngineGlobals, seq_name: &str) -> bool {
    let path = resolve_tut_barn_sequence_path(seq_name);
    let mut seq_asset = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &path,
        false,
    );
    if seq_asset.is_null() {
        seq_asset = static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), &path);
    }
    if seq_asset.is_null() {
        logger::warn(
            "STREAMING_SYNC",
            &format!(
                "apply_guest_tut_barn_stage: LevelSequence `{seq_name}` returned null at `{path}`; skipping PlayCinematicSequence"
            ),
        );
        return false;
    }
    let mut played = false;
    for cm in ue_ui::find_live_objects_by_class(g, "BP_CinematicManager_C") {
        if let Some(f) = ue_ui::find_fn_on_obj(g, cm, "PlayCinematicSequence") {
            let mut p = ue_ui::DynParams::new();
            let wrote_seq = p.write_prop(g, f, "LevelSequence", seq_asset)
                || p.write_prop(g, f, "Sequence", seq_asset);
            if !wrote_seq {
                logger::warn(
                    "STREAMING_SYNC",
                    &format!(
                        "apply_guest_tut_barn_stage: PlayCinematicSequence missing LevelSequence param for `{seq_name}`"
                    ),
                );
                continue;
            }
            let settings_buf = [0u8; 24];
            let _ = p.write_prop(g, f, "Settings", settings_buf);
            let _ = p.write_bool(g, f, "Skip", false);
            let _ = p.write_bool(g, f, "CreateCinematicPawn", false);
            if with_mod_call_guard(|| p.call(g, cm, f).is_ok()) {
                played = true;
            }
        }
    }
    if !played {
        logger::warn(
            "STREAMING_SYNC",
            &format!(
                "apply_guest_tut_barn_stage: PlayCinematicSequence did not execute for `{seq_name}` (`{path}`)"
            ),
        );
    }
    played
}

unsafe fn apply_guest_tut_barn_stage(g: &EngineGlobals, stage: TutBarnStageKind) {
    match stage {
        TutBarnStageKind::Confirmed => {
            for tut in ue_ui::find_live_objects_by_class(g, "Tutorial_Home_C") {
                if let Some(f) = ue_ui::find_fn_on_obj(g, tut, "Interactable_DoneInBarn") {
                    let mut p = ue_ui::DynParams::new();
                    let _ = with_mod_call_guard(|| p.call(g, tut, f).is_ok());
                }
                if let Some(f) = ue_ui::find_fn_on_obj(g, tut, "PromptAnswered") {
                    let mut p = ue_ui::DynParams::new();
                    let _ = p.write_bool(g, f, "Confirmed", true)
                        || p.write_bool(g, f, "Answer", true)
                        || p.write_bool(g, f, "bConfirmed", true);
                    let _ = with_mod_call_guard(|| p.call(g, tut, f).is_ok());
                }
            }
        }
        TutBarnStageKind::Leaving => {
            let played = try_play_tut_barn_sequence(g, TUT_BARN_LEAVE_SEQUENCE);
            if !played && is_guest_barn_camera_locked(g) {
                let _ = try_play_tut_barn_sequence(g, TUT_BARN_RETURN_CAM_SEQUENCE);
            }
        }
        TutBarnStageKind::Walk => {
            // Fallback: if Guest is still camera-locked on barn completion/departure,
            // play `LS_01_ReturnCamToPlayer` (resolved via `.utoc`-verified `/Game/Sequences/...`
            // path, guarded non-null) before `OutOfBarnCamMoveDone` and `SetMovementEnabled(true)`.
            if is_guest_barn_camera_locked(g) {
                let returned = try_play_tut_barn_sequence(g, TUT_BARN_RETURN_CAM_SEQUENCE);
                if !returned {
                    if let (Some(pawn), Some(world)) = (get_local_pawn(g), ue_ui::get_live_gworld(g))
                    {
                        if let Some(pc) = ue_ui::get_primary_player_controller(g, world) {
                            if let Some(vt) =
                                ue_ui::find_fn_on_obj(g, pc, "SetViewTargetWithBlend")
                            {
                                let mut vp = ue_ui::DynParams::new();
                                let _ = vp.write_prop(g, vt, "NewViewTarget", pawn);
                                let _ = vp.write_prop::<f32>(g, vt, "BlendTime", 0.25);
                                let _ = with_mod_call_guard(|| vp.call(g, pc, vt).is_ok());
                            }
                        }
                    }
                }
            }
            for tut in ue_ui::find_live_objects_by_class(g, "Tutorial_Home_C") {
                if let Some(f) = ue_ui::find_fn_on_obj(g, tut, "SendMessage") {
                    let mut p = ue_ui::DynParams::new();
                    if let Ok(ues) =
                        UeFString::from_str(FMemory::from_globals(g), "OutOfBarnCamMoveDone")
                    {
                        let _ = p.write_prop(g, f, "Message", *ues.as_raw())
                            || p.write_prop(g, f, "InMessage", *ues.as_raw());
                        let _ = with_mod_call_guard(|| p.call(g, tut, f).is_ok());
                    }
                }
            }
            if let Some(pawn) = get_local_pawn(g) {
                if let Some(f) = ue_ui::find_fn_on_obj(g, pawn, "SetMovementEnabled") {
                    let mut p = ue_ui::DynParams::new();
                    let _ = p.write_bool(g, f, "Enabled", true)
                        || p.write_bool(g, f, "bEnabled", true);
                    let _ = with_mod_call_guard(|| p.call(g, pawn, f).is_ok());
                }
            }
        }
    }
}

unsafe fn apply_garage_door_state(g: &EngineGlobals, z_cm: f32, open: bool) {
    let mut door_pos = None;
    for door in ue_ui::find_live_objects_by_class(g, "BP_AnimObject_GarageDoor_C") {
        if let Some(mesh) = ue_ui::read_obj_prop(g, door, "StaticMesh")
            .or_else(|| ue_ui::read_obj_prop(g, door, "GarageDoorMesh"))
            .or_else(|| ue_ui::read_obj_prop(g, door, "DoorMesh"))
        {
            if let Some(pool) = global_name_pool(g) {
                if let Some(info) =
                    resolve_property_offset(&(*(*mesh).class_private).base, pool, "RelativeLocation")
                {
                    let mut rel = core::ptr::read_unaligned(
                        (mesh as *const u8).add(info.offset) as *const FVector,
                    );
                    rel.z = z_cm as f64;
                    if let Some(f) = ue_ui::find_fn_on_obj(g, mesh, "K2_SetRelativeLocation") {
                        let mut p = ue_ui::DynParams::new();
                        let _ = p.write_prop(g, f, "NewLocation", rel);
                        let _ = p.write_bool(g, f, "bSweep", false);
                        let _ = p.write_bool(g, f, "bTeleport", true);
                        let _ = with_mod_call_guard(|| p.call(g, mesh, f).is_ok());
                    } else {
                        core::ptr::write_unaligned(
                            (mesh as *mut u8).add(info.offset) as *mut FVector,
                            rel,
                        );
                    }
                }
            }
        }
        if let Some(f) = ue_ui::find_fn_on_obj(g, door, "K2_GetActorLocation") {
            let mut p = ue_ui::DynParams::new();
            if with_mod_call_guard(|| p.call(g, door, f).is_ok()) {
                door_pos = p.read_prop::<FVector>(g, f, "ReturnValue");
            }
        }
    }

    // Sync nearby `BP_InteractionTrigger_C`: disable and hide while open (`z_cm > 5cm`),
    // and restore `InteractionEnabled`, visibility, and collision when closed (`open == false`).
    let trigger_enabled = garage_trigger_enabled_for_open_state(open);
    for trig in ue_ui::find_live_objects_by_class(g, "BP_InteractionTrigger_C") {
        let near = if let (Some(dp), Some(f)) =
            (door_pos, ue_ui::find_fn_on_obj(g, trig, "K2_GetActorLocation"))
        {
            let mut p = ue_ui::DynParams::new();
            if with_mod_call_guard(|| p.call(g, trig, f).is_ok()) {
                if let Some(tp) = p.read_prop::<FVector>(g, f, "ReturnValue") {
                    let dx = tp.x - dp.x;
                    let dy = tp.y - dp.y;
                    let dz = tp.z - dp.z;
                    (dx * dx + dy * dy + dz * dz).sqrt() <= 600.0
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        if near {
            let _ = write_bool_prop(g, trig, "InteractionEnabled", trigger_enabled);
            if let Some(f) = ue_ui::find_fn_on_obj(g, trig, "ToggleInteractionEnabled") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "Enabled", trigger_enabled)
                    || p.write_bool(g, f, "bEnabled", trigger_enabled)
                    || p.write_bool(g, f, "NewEnabled", trigger_enabled);
                let _ = with_mod_call_guard(|| p.call(g, trig, f).is_ok());
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, trig, "SetActorHiddenInGame") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bNewHidden", !trigger_enabled);
                let _ = with_mod_call_guard(|| p.call(g, trig, f).is_ok());
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, trig, "SetActorEnableCollision") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bNewActorEnableCollision", trigger_enabled);
                let _ = with_mod_call_guard(|| p.call(g, trig, f).is_ok());
            }
        }
    }
    let _ = find_property; // keep import explicit for reflection symmetry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_21_campaign_locations_and_5_non_map_normalize_cleanly() {
        assert_eq!(CAMPAIGN_LOCATIONS.len(), 21);
        for &(id, disp, sav) in CAMPAIGN_LOCATIONS {
            assert_eq!(normalize_location_id(id), Some(id));
            assert_eq!(normalize_location_id(disp), Some(id));
            assert_eq!(normalize_location_id(sav), Some(id));
            assert_eq!(sav_prefix_for_location(id), Some(sav));
            assert!(is_playable_zone(id), "{id} must be playable");
            let row = level_load_config_row_for_location(id)
                .expect("every campaign location must have a DT_LevelLoadConfigs row");
            assert_eq!(
                normalize_location_id(row),
                Some(id),
                "DT_LevelLoadConfigs row {row} must round-trip to {id}"
            );
        }
        assert_eq!(level_load_config_row_for_location("TutHome"), Some("TutHome_Default"));
        assert_eq!(level_load_config_row_for_location("Suburb01"), Some("Suburb01_Default"));
        assert_eq!(
            level_load_config_row_for_location("Public"),
            Some("PublicBuildings01_Default")
        );
        assert_eq!(normalize_location_id("PublicBuildings01_Default"), Some("Public"));
        assert_eq!(normalize_location_id("Market_PostGame"), Some("MarketPOSTGAME"));
        assert_eq!(normalize_location_id("Home_Int_MENU"), Some("Home_Int_MENU"));
        assert!(!is_playable_zone("Home_Int_MENU"));
        assert!(!is_playable_zone("Credits"));
        assert!(is_playable_zone("Windmill01"));
    }

    #[test]
    fn guest_arriving_before_host_triggers_host_zone_snapshot_and_split_map_isolation() {
        let mut host = StreamingSyncManager::default();
        let mut msgs = Vec::new();
        let mut toasts = Vec::new();

        host.set_session(true, true, HOST_PEER_ID, TravelMode::FreeRoam, &mut msgs);
        host.enter_world_from_menu(None, Some("TutHome"), &mut msgs, &mut toasts)
            .unwrap();
        msgs.clear();

        // Guest arrives in Suburb01 BEFORE Host leaves TutHome.
        host.on_net_message(
            None,
            1,
            &NetMessage::PeerLocation {
                peer_id: 1,
                location_id: "Suburb01Edit".to_string(),
                state: PeerLoadState::Loading,
            },
            &mut msgs,
            &mut toasts,
        );
        assert!(host.take_pending_zone_snapshots().is_empty());

        host.on_net_message(
            None,
            1,
            &NetMessage::PeerLocation {
                peer_id: 1,
                location_id: "Suburb01".to_string(),
                state: PeerLoadState::Settled,
            },
            &mut msgs,
            &mut toasts,
        );
        let snaps = host.take_pending_zone_snapshots();
        assert_eq!(snaps, vec![(1, "Suburb01".to_string())]);
        // Split-map: guest is in Suburb01, host is in TutHome -> NOT same zone.
        assert!(host.same_zone_remote_peers().is_empty());
        assert_eq!(host.peer_zone(1), Some(("Suburb01", PeerLoadState::Settled)));
    }

    #[test]
    fn follow_host_mode_defers_during_cutscene_and_warps_when_clear() {
        let mut guest = StreamingSyncManager::default();
        let mut msgs = Vec::new();
        let mut toasts = Vec::new();

        guest.set_session(true, false, 1, TravelMode::FollowHost, &mut msgs);
        guest
            .enter_world_from_menu(None, Some("TutHome"), &mut msgs, &mut toasts)
            .unwrap();
        msgs.clear();

        guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::FollowHostWarp {
                target_location_id: "Midtown".to_string(),
            },
            &mut msgs,
            &mut toasts,
        );
        // While in cutscene, warp must defer safely.
        guest.tick(None, 0.1, true, &[], &mut msgs, &mut toasts);
        assert_eq!(guest.local_location_id(), "TutHome");

        // Once cutscene ends, FollowHostWarp executes!
        guest.tick(None, 0.1, false, &[], &mut msgs, &mut toasts);
        assert_eq!(guest.local_location_id(), "Midtown");
        assert!(msgs.iter().any(|(_, m)| matches!(
            m,
            NetMessage::PeerLocation { location_id, state: PeerLoadState::Settled, .. }
            if location_id == "Midtown"
        )));
    }

    #[test]
    fn tut_home_barn_stages_map_lock_and_garage_door_prediction_lock() {
        let mut host = StreamingSyncManager::default();
        let mut guest = StreamingSyncManager::default();
        let mut h_msgs = Vec::new();
        let mut g_msgs = Vec::new();
        let mut toasts = Vec::new();

        host.set_session(true, true, HOST_PEER_ID, TravelMode::FreeRoam, &mut h_msgs);
        guest.set_session(true, false, 1, TravelMode::FreeRoam, &mut g_msgs);
        host.enter_world_from_menu(None, Some("TutHome"), &mut h_msgs, &mut toasts)
            .unwrap();
        guest
            .enter_world_from_menu(None, Some("TutHome"), &mut g_msgs, &mut toasts)
            .unwrap();
        h_msgs.clear();

        // Host Chuck plays seq01_chuck_wowbean -> TutBarnStage::Confirmed.
        host.on_chuck_wowbean_dialogue(&mut h_msgs);
        assert!(h_msgs.iter().any(|(_, m)| matches!(
            m,
            NetMessage::TutBarnStage {
                stage: TutBarnStageKind::Confirmed
            }
        )));
        for (_, m) in h_msgs.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, &m, &mut g_msgs, &mut toasts);
        }
        assert_eq!(guest.snapshot().tut_barn_stage, Some(TutBarnStageKind::Confirmed));

        // LS_HomeTutEnd map lock -> Host picks Suburb01 -> Guest advances cleanly.
        guest.activate_tut_map_lock(None, &mut toasts);
        assert!(guest.snapshot().tut_map_lock_active);
        guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::FollowHostWarp {
                target_location_id: "Suburb01".to_string(),
            },
            &mut g_msgs,
            &mut toasts,
        );
        assert!(!guest.snapshot().tut_map_lock_active);
        assert_eq!(guest.local_location_id(), "Suburb01");

        // Garage door clamp + open threshold + client prediction lock.
        guest
            .enter_world_from_menu(None, Some("TutHome"), &mut g_msgs, &mut toasts)
            .unwrap();
        guest.garage_client_predict_lock_secs = 1.5;
        guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::GarageDoorSync {
                location_id: "TutHome".to_string(),
                z_cm: 200.0,
                open: true,
            },
            &mut g_msgs,
            &mut toasts,
        );
        // Ignored while prediction lock active.
        assert_eq!(guest.snapshot().garage_door_z_cm, 0.0);
        guest.tick(None, 1.6, false, &[], &mut g_msgs, &mut toasts);
        guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::GarageDoorSync {
                location_id: "TutHome".to_string(),
                z_cm: 999.0,
                open: true,
            },
            &mut g_msgs,
            &mut toasts,
        );
        assert_eq!(guest.snapshot().garage_door_z_cm, GARAGE_DOOR_MAX_Z_CM);
        assert!(guest.snapshot().garage_door_open);
    }

    #[test]
    fn mid_loading_guard_blocks_departing_world_revert_until_grace_expires() {
        let mut mgr = StreamingSyncManager::default();
        let mut msgs = Vec::new();
        mgr.set_local_zone("Suburb01".to_string(), PeerLoadState::Loading, &mut msgs);

        // Immediately after travel starts, stale reads of departing "TutHome" must be ignored,
        // while reads of the destination "Suburb01" are never ignored.
        assert!(mgr.should_ignore_departing_world_poll("TutHome"));
        assert!(!mgr.should_ignore_departing_world_poll("Suburb01"));

        // Still guarded mid-load (4.5s < 8.0s).
        mgr.loading_elapsed_secs = 4.5;
        assert!(mgr.should_ignore_departing_world_poll("TutHome"));
        assert!(!mgr.should_ignore_departing_world_poll("Suburb01"));

        // Once the 8.0s grace window expires, allow recovery if UE never left the departing map.
        mgr.loading_elapsed_secs = LOADING_REVERT_GUARD_SECS;
        assert!(!mgr.should_ignore_departing_world_poll("TutHome"));

        // Once Settled, polls are never ignored.
        mgr.set_local_zone("Suburb01".to_string(), PeerLoadState::Settled, &mut msgs);
        assert!(!mgr.should_ignore_departing_world_poll("TutHome"));
        // Post-load fade grace (>=2.2s) keeps HUD hidden past LUTT's ~1.5-2.0s UMG loading widget,
        // then expires cleanly once grace completes.
        assert!(POST_LOAD_HUD_FADE_GRACE_SECS >= 2.2);
        assert!(LOADING_OVERLAY_WIDGET_CLASSES.contains(&"Widget_LoadingScreen_C"));
        assert!(LOADING_OVERLAY_WIDGET_CLASSES.contains(&"UI_SimpleScreenFade_C"));
        assert!(mgr.is_loading_hud_hidden(None));
        let mut toasts = Vec::new();
        mgr.tick(None, 1.80, false, &[], &mut msgs, &mut toasts);
        assert!(mgr.is_loading_hud_hidden(None));
        mgr.tick(
            None,
            POST_LOAD_HUD_FADE_GRACE_SECS - 1.80 + 0.05,
            false,
            &[],
            &mut msgs,
            &mut toasts,
        );
        assert!(!mgr.is_loading_hud_hidden(None));

        // Live loading/fade UMG overlay keeps HUD hidden even after the initial 2.2s grace expires,
        // and holds a 0.35s post-unmount grace after the widget disappears to prevent fade flicker.
        assert!(mgr.evaluate_loading_hud_hidden(false, false, true));
        assert!(mgr.evaluate_loading_hud_hidden(false, false, false));
        mgr.tick(None, POST_LOADING_WIDGET_GRACE_SECS * 0.5, false, &[], &mut msgs, &mut toasts);
        assert!(mgr.is_loading_hud_hidden(None));
        mgr.tick(None, POST_LOADING_WIDGET_GRACE_SECS, false, &[], &mut msgs, &mut toasts);
        assert!(!mgr.is_loading_hud_hidden(None));
    }

    #[test]
    fn reconnecting_settled_peer_emits_dirty_peer_zone_for_proxy_respawn() {
        let mut host = StreamingSyncManager::default();
        let mut msgs = Vec::new();
        let mut toasts = Vec::new();
        host.set_session(true, true, HOST_PEER_ID, TravelMode::FreeRoam, &mut msgs);
        host.enter_world_from_menu(None, Some("Suburb01"), &mut msgs, &mut toasts)
            .unwrap();
        let _ = host.take_dirty_zone_events();

        // Peer 1 disconnects and later reconnects already Settled in Suburb01.
        host.on_peer_disconnected(1);
        host.on_net_message(
            None,
            1,
            &NetMessage::PeerLocation {
                peer_id: 1,
                location_id: "Suburb01".to_string(),
                state: PeerLoadState::Settled,
            },
            &mut msgs,
            &mut toasts,
        );
        let (_, dirty_peers) = host.take_dirty_zone_events();
        assert_eq!(dirty_peers, vec![(1, "Suburb01".to_string(), true)]);
    }

    #[test]
    fn steady_state_settled_never_scans_loading_widgets_and_transition_throttles_single_pass() {
        assert!(LOADING_WIDGET_SCAN_COOLDOWN_SECS >= 0.35);

        let mut mgr = StreamingSyncManager::default();
        let mut msgs = Vec::new();
        let mut toasts = Vec::new();
        let mut scans = 0usize;

        // 1. Steady-state Settled gameplay (grace == 0, no movie/fade): 0 GUObjectArray scans
        // across 600 ticks (30s) even with expired cooldown.
        assert_eq!(mgr.local_load_state(), PeerLoadState::Settled);
        assert!(!mgr.should_scan_loading_widgets(false, false));
        for _ in 0..600 {
            mgr.tick(None, 0.05, false, &[], &mut msgs, &mut toasts);
            let vis = mgr.probe_loading_widget_visible(
                false,
                false,
                |_| false,
                || {
                    scans += 1;
                    None
                },
            );
            assert!(!vis);
            assert!(!mgr.evaluate_loading_hud_hidden(false, false, vis));
        }
        assert_eq!(scans, 0, "steady-state Settled gameplay must execute 0 GUObjectArray scans");

        // 2. O(1) cached weak pointer still resolves in steady-state with 0 scans.
        let fake_weak = FWeakObjectPtr {
            object_index: 123,
            object_serial_number: 7,
        };
        mgr.cached_loading_widget_weak = fake_weak;
        let vis_cached = mgr.probe_loading_widget_visible(
            false,
            false,
            |w| *w == fake_weak,
            || {
                scans += 1;
                None
            },
        );
        assert!(vis_cached);
        assert_eq!(scans, 0);
        // Clear cached widget and let grace expire back to steady-state.
        mgr.cached_loading_widget_weak = FWeakObjectPtr::INVALID;
        mgr.post_load_hud_grace_secs = 0.0;

        // 3. Loading -> Settled opens post-load grace: first tick runs 1 single-pass scan, caches
        // the visible loading widget, then stays O(1) with 0 additional scans while visible.
        mgr.set_local_zone("Suburb01".to_string(), PeerLoadState::Loading, &mut msgs);
        assert!(mgr.should_scan_loading_widgets(false, false));
        mgr.set_local_zone("Suburb01".to_string(), PeerLoadState::Settled, &mut msgs);
        assert!(mgr.should_scan_loading_widgets(false, false));

        let vis1 = mgr.probe_loading_widget_visible(
            false,
            false,
            |_| true,
            || {
                scans += 1;
                Some(fake_weak)
            },
        );
        assert!(vis1);
        assert_eq!(scans, 1);
        assert!(mgr.evaluate_loading_hud_hidden(false, false, vis1));

        // While the cached widget remains visible for 2.5s (past initial 2.2s grace), O(1) weak
        // lookup keeps HUD hidden with 0 extra scans.
        for _ in 0..50 {
            mgr.tick(None, 0.05, false, &[], &mut msgs, &mut toasts);
            let vis = mgr.probe_loading_widget_visible(
                false,
                false,
                |_| true,
                || {
                    scans += 1;
                    Some(fake_weak)
                },
            );
            assert!(vis);
            assert!(mgr.evaluate_loading_hud_hidden(false, false, vis));
        }
        assert_eq!(scans, 1);

        // Widget unmounts -> at most 1 single-pass check during remaining 0.35s grace, throttled
        // by LOADING_WIDGET_SCAN_COOLDOWN_SECS (>=0.35s), then 0 scans forever once grace expires.
        let vis_unmount = mgr.probe_loading_widget_visible(
            false,
            false,
            |w| {
                *w = FWeakObjectPtr::INVALID;
                false
            },
            || {
                scans += 1;
                None
            },
        );
        assert!(!vis_unmount);
        assert_eq!(scans, 2);
        assert!(mgr.evaluate_loading_hud_hidden(false, false, vis_unmount));
        // Still on cooldown before 0.35s elapses, so no scan occurs during tail grace.
        mgr.tick(None, 0.20, false, &[], &mut msgs, &mut toasts);
        assert!(!mgr.should_scan_loading_widgets(false, false));
        assert!(mgr.evaluate_loading_hud_hidden(false, false, false));
        // Expire remaining tail grace -> back to steady-state 0 scans.
        mgr.tick(None, 0.30, false, &[], &mut msgs, &mut toasts);
        assert!(!mgr.evaluate_loading_hud_hidden(false, false, false));
        for _ in 0..200 {
            mgr.tick(None, 0.05, false, &[], &mut msgs, &mut toasts);
            let _ = mgr.probe_loading_widget_visible(
                false,
                false,
                |_| false,
                || {
                    scans += 1;
                    None
                },
            );
        }
        assert_eq!(scans, 2);

        // 4. Live movie or camera fade in Settled also permits throttled (>=0.35s) single-pass scan.
        assert!(mgr.should_scan_loading_widgets(true, false));
        assert!(mgr.should_scan_loading_widgets(false, true));
        let _ = mgr.probe_loading_widget_visible(
            true,
            false,
            |_| false,
            || {
                scans += 1;
                None
            },
        );
        assert_eq!(scans, 3);
        // Cooldown blocks immediate re-scan even while movie/fade stays active.
        assert!(!mgr.should_scan_loading_widgets(true, true));
        mgr.tick(None, 0.30, false, &[], &mut msgs, &mut toasts);
        assert!(!mgr.should_scan_loading_widgets(true, true));
        mgr.tick(None, LOADING_WIDGET_SCAN_COOLDOWN_SECS, false, &[], &mut msgs, &mut toasts);
        assert!(mgr.should_scan_loading_widgets(false, true));
    }

    #[test]
    fn bug_live_01_rapid_travel_defers_during_post_load_grace_and_bug_live_02_ellipsis() {
        assert_eq!(
            format_travel_ellipsis("Traveling to ", "Yellowwood Dr."),
            "Traveling to Yellowwood Dr..."
        );
        assert_eq!(
            format_travel_ellipsis("Following Host to ", "Downtown"),
            "Following Host to Downtown..."
        );

        let mut host = StreamingSyncManager::default();
        let mut msgs = Vec::new();
        let mut toasts = Vec::new();
        host.set_session(true, true, HOST_PEER_ID, TravelMode::FollowHost, &mut msgs);
        host.set_local_zone("Downtown".to_string(), PeerLoadState::Loading, &mut msgs);
        host.set_local_zone("Downtown".to_string(), PeerLoadState::Settled, &mut msgs);
        msgs.clear();
        assert!(host.post_load_hud_grace_secs >= POST_LOAD_HUD_FADE_GRACE_SECS - 1e-4);

        // Rapid travel right after settling in Downtown must defer until post-load grace expires.
        let res = host
            .rpc_travel_to(None, "TutHome", true, &mut msgs, &mut toasts)
            .unwrap();
        assert_eq!(res["deferred"], true);
        assert_eq!(host.local_location_id(), "Downtown");
        assert!(host.has_pending_travel());
        assert!(msgs.is_empty(), "deferred travel must not emit FollowHostWarp prematurely");

        // Halfway through grace -> still deferred.
        host.tick(None, 1.0, false, &[], &mut msgs, &mut toasts);
        assert_eq!(host.local_location_id(), "Downtown");
        assert!(host.has_pending_travel());

        // Once post-load settle grace expires -> executes cleanly and broadcasts FollowHostWarp.
        host.tick(
            None,
            POST_LOAD_HUD_FADE_GRACE_SECS,
            false,
            &[],
            &mut msgs,
            &mut toasts,
        );
        assert_eq!(host.local_location_id(), "TutHome");
        assert!(!host.has_pending_travel());
        assert!(msgs.iter().any(|(_, m)| matches!(
            m,
            NetMessage::FollowHostWarp { target_location_id } if target_location_id == "TutHome"
        )));

        // Guest FollowHostWarp also defers during Guest's own post-load settle grace.
        let mut guest = StreamingSyncManager::default();
        let mut g_msgs = Vec::new();
        let mut g_toasts = Vec::new();
        guest.set_session(true, false, 1, TravelMode::FollowHost, &mut g_msgs);
        guest.set_local_zone("Downtown".to_string(), PeerLoadState::Loading, &mut g_msgs);
        guest.set_local_zone("Downtown".to_string(), PeerLoadState::Settled, &mut g_msgs);
        guest.on_net_message(
            None,
            HOST_PEER_ID,
            &NetMessage::FollowHostWarp {
                target_location_id: "TutHome".to_string(),
            },
            &mut g_msgs,
            &mut g_toasts,
        );
        guest.tick(None, 0.5, false, &[], &mut g_msgs, &mut g_toasts);
        assert_eq!(guest.local_location_id(), "Downtown");
        guest.tick(
            None,
            POST_LOAD_HUD_FADE_GRACE_SECS,
            false,
            &[],
            &mut g_msgs,
            &mut g_toasts,
        );
        assert_eq!(guest.local_location_id(), "TutHome");
    }

    #[test]
    fn bug_bs_02_barn_sequence_paths_use_verified_sequences_dir_and_return_cam_fallback() {
        let forbidden = concat!("/Game/", "Cinematics/");

        let leave_path =
            crate::sync::cinematics::resolve_story_sequence_asset_path(TUT_BARN_LEAVE_SEQUENCE);
        let return_path = crate::sync::cinematics::resolve_story_sequence_asset_path(
            TUT_BARN_RETURN_CAM_SEQUENCE,
        );
        assert_eq!(
            leave_path,
            "/Game/Sequences/01_BarnTutorial/LS_01_CamMoveFromBarn.LS_01_CamMoveFromBarn"
        );
        assert_eq!(
            return_path,
            "/Game/Sequences/01_BarnTutorial/LS_01_ReturnCamToPlayer.LS_01_ReturnCamToPlayer"
        );
        assert_eq!(resolve_tut_barn_sequence_path(TUT_BARN_LEAVE_SEQUENCE), leave_path);
        assert_eq!(resolve_tut_barn_sequence_path(TUT_BARN_RETURN_CAM_SEQUENCE), return_path);
        assert!(!leave_path.contains(forbidden));
        assert!(!return_path.contains(forbidden));

        // Zero legacy wrong-directory asset paths may remain anywhere in streaming.rs.
        let src = include_str!("streaming.rs");
        assert!(
            !src.contains(forbidden),
            "streaming.rs must contain zero `{forbidden}` strings"
        );

        // Camera-lock fallback triggers whenever cinematic is still playing, pawn is not
        // possessed, or camera view target does not yet match the player pawn.
        assert!(should_play_barn_return_cam_fallback(true, true, true));
        assert!(should_play_barn_return_cam_fallback(false, false, true));
        assert!(should_play_barn_return_cam_fallback(false, true, false));
        assert!(!should_play_barn_return_cam_fallback(false, true, true));
    }

    #[test]
    fn bug_bs_08_bidirectional_garage_door_sync_echo_lock_and_trigger_restore() {
        // Pure trigger-enable mapping used by `apply_garage_door_state`.
        assert!(!garage_trigger_enabled_for_open_state(true));
        assert!(garage_trigger_enabled_for_open_state(false));
        assert!(is_valid_guest_garage_door_z(0.0));
        assert!(is_valid_guest_garage_door_z(GARAGE_DOOR_MAX_Z_CM));
        assert!(!is_valid_guest_garage_door_z(f32::NAN));
        assert!(!is_valid_guest_garage_door_z(f32::INFINITY));
        assert!(!is_valid_guest_garage_door_z(9999.0));
        assert!(!is_valid_guest_garage_door_z(-500.0));

        let mut host = StreamingSyncManager::default();
        let mut guest1 = StreamingSyncManager::default();
        let mut guest2 = StreamingSyncManager::default();
        let mut h_msgs = Vec::new();
        let mut g1_msgs = Vec::new();
        let mut g2_msgs = Vec::new();
        let mut toasts = Vec::new();

        host.set_session(true, true, HOST_PEER_ID, TravelMode::FreeRoam, &mut h_msgs);
        guest1.set_session(true, false, 1, TravelMode::FreeRoam, &mut g1_msgs);
        guest2.set_session(true, false, 2, TravelMode::FreeRoam, &mut g2_msgs);
        host.enter_world_from_menu(None, Some("TutHome"), &mut h_msgs, &mut toasts)
            .unwrap();
        guest1
            .enter_world_from_menu(None, Some("TutHome"), &mut g1_msgs, &mut toasts)
            .unwrap();
        guest2
            .enter_world_from_menu(None, Some("TutHome"), &mut g2_msgs, &mut toasts)
            .unwrap();
        h_msgs.clear();
        g1_msgs.clear();
        g2_msgs.clear();

        // Rest position (0.0 cm) on initial poll emits nothing on Guest.
        assert!(!guest1.process_local_garage_door_sample(0.0, &mut g1_msgs));
        assert!(g1_msgs.is_empty());

        // 1. Guest 1 opens garage door -> emits GarageDoorSync directly to Host.
        assert!(guest1.process_local_garage_door_sample(180.0, &mut g1_msgs));
        assert_eq!(g1_msgs.len(), 1);
        assert_eq!(g1_msgs[0].0, Some(HOST_PEER_ID));
        assert!(matches!(
            &g1_msgs[0].1,
            NetMessage::GarageDoorSync { location_id, z_cm, open }
            if location_id == "TutHome" && (*z_cm - 180.0).abs() < 1e-3 && *open
        ));
        assert!(guest1.garage_client_predict_lock_secs > 0.0);

        // 2. Host receives Guest 1 GarageDoorSync -> updates local state, activates remote echo
        //    lock (blocking poll bounce-back), and broadcasts to all peers (`None`).
        let open_msg = g1_msgs.remove(0).1;
        host.on_net_message(None, 1, &open_msg, &mut h_msgs, &mut toasts);
        assert_eq!(host.snapshot().garage_door_z_cm, 180.0);
        assert!(host.snapshot().garage_door_open);
        assert_eq!(host.snapshot().garage_syncs_applied, 1);
        assert!(host.garage_remote_echo_lock_secs > 0.0);
        assert_eq!(h_msgs.len(), 1);
        assert_eq!(h_msgs[0].0, None, "Host must broadcast GarageDoorSync to all peers");
        assert!(matches!(
            &h_msgs[0].1,
            NetMessage::GarageDoorSync { location_id, z_cm, open }
            if location_id == "TutHome" && (*z_cm - 180.0).abs() < 1e-3 && *open
        ));

        // While Host echo lock is active, Host poll must NOT bounce a duplicate packet back.
        let mut bounce = Vec::new();
        assert!(!host.process_local_garage_door_sample(185.0, &mut bounce));
        assert!(bounce.is_empty());

        // 3. Host rebroadcast reaches Guest 1 (ignored under predict lock) and Guest 2 (applied
        //    cleanly with remote echo lock so Guest 2 never echoes back).
        let host_bcast = h_msgs.remove(0).1;
        guest1.on_net_message(None, HOST_PEER_ID, &host_bcast, &mut g1_msgs, &mut toasts);
        assert_eq!(guest1.snapshot().garage_syncs_applied, 0);
        guest2.on_net_message(None, HOST_PEER_ID, &host_bcast, &mut g2_msgs, &mut toasts);
        assert_eq!(guest2.snapshot().garage_door_z_cm, 180.0);
        assert!(guest2.snapshot().garage_door_open);
        assert_eq!(guest2.snapshot().garage_syncs_applied, 1);
        assert!(guest2.garage_remote_echo_lock_secs > 0.0);
        assert!(!guest2.process_local_garage_door_sample(180.0, &mut g2_msgs));
        assert!(g2_msgs.is_empty());

        // 4. Guest 1 closes garage door -> Host accepts close (`open = false`), updates state,
        //    and rebroadcasts close so peers restore `InteractionEnabled = true`.
        assert!(guest1.process_local_garage_door_sample(0.0, &mut g1_msgs));
        assert_eq!(g1_msgs.len(), 1);
        assert_eq!(g1_msgs[0].0, Some(HOST_PEER_ID));
        assert!(matches!(
            &g1_msgs[0].1,
            NetMessage::GarageDoorSync { location_id, z_cm, open }
            if location_id == "TutHome" && z_cm.abs() < 1e-3 && !*open
        ));
        let close_msg = g1_msgs.remove(0).1;
        host.on_net_message(None, 1, &close_msg, &mut h_msgs, &mut toasts);
        assert_eq!(host.snapshot().garage_door_z_cm, 0.0);
        assert!(!host.snapshot().garage_door_open);
        assert_eq!(h_msgs.len(), 1);
        assert_eq!(h_msgs[0].0, None);
        assert!(matches!(
            &h_msgs[0].1,
            NetMessage::GarageDoorSync { location_id, z_cm, open }
            if location_id == "TutHome" && z_cm.abs() < 1e-3 && !*open
        ));
        let host_close_bcast = h_msgs.remove(0).1;
        guest2.on_net_message(None, HOST_PEER_ID, &host_close_bcast, &mut g2_msgs, &mut toasts);
        assert_eq!(guest2.snapshot().garage_door_z_cm, 0.0);
        assert!(!guest2.snapshot().garage_door_open);

        // 5. Host rejects out-of-range/non-finite Guest values and honors Host's own predict lock.
        let prev_applied = host.snapshot().garage_syncs_applied;
        for bad_z in [f32::NAN, f32::INFINITY, -200.0, 5000.0] {
            host.on_net_message(
                None,
                1,
                &NetMessage::GarageDoorSync {
                    location_id: "TutHome".to_string(),
                    z_cm: bad_z,
                    open: true,
                },
                &mut h_msgs,
                &mut toasts,
            );
        }
        assert_eq!(host.snapshot().garage_syncs_applied, prev_applied);
        assert!(h_msgs.is_empty());

        // Host actively moves door -> arms Host predict lock -> stale Guest sync ignored.
        host.tick(None, GARAGE_DOOR_ECHO_LOCK_SECS + 0.1, false, &[], &mut h_msgs, &mut toasts);
        assert!(host.process_local_garage_door_sample(250.0, &mut h_msgs));
        assert!(host.garage_client_predict_lock_secs > 0.0);
        h_msgs.clear();
        host.on_net_message(
            None,
            1,
            &NetMessage::GarageDoorSync {
                location_id: "TutHome".to_string(),
                z_cm: 20.0,
                open: true,
            },
            &mut h_msgs,
            &mut toasts,
        );
        assert_eq!(host.snapshot().garage_door_z_cm, 250.0);
        assert!(h_msgs.is_empty());
    }
}
