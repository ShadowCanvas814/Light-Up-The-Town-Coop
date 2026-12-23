//! Domain 5: Spatial NPC Voice Line Relay (`PlayDialogueFromID` <=1500cm, 0 remote
//! `ExecutePostConvoActions`), 15 story `LS_*` + Bink `UI_MovieCutscenePlayer` sync
//! (strict `is_story_cutscene_allowed` blacklist, never locking ambient `BPSequences`),
//! 800ms Ready Barrier + Wwise-safe drift policy, and `IS_EXECUTING_CONSENSUS_SKIP`
//! bridge with `UI_SkipCutsceneOverlay_C` Vote-to-Skip.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::{BTreeSet, HashMap};

use lutt_protocol::messages::NetMessage;
use lutt_protocol::{
    is_story_cutscene_allowed, PeerId, AMBIENT_BP_SEQUENCES, HOST_PEER_ID,
};
use lutt_ue5::{
    fname_from_str, global_name_pool, is_readable_range, read_bool_property,
    resolve_property_offset, static_find_object, static_load_object, with_mod_call_guard,
    EFindName, EngineGlobals, FMemory, FName, FString, FVector, UObject, UeFString,
};
use serde::Serialize;

use crate::logger;
use crate::ui::registry::ue_ui;

/// Global consensus-skip passthrough flag checked by `BP_CinematicManager_C::SkipCutscene`
/// & `UI_MovieCutscenePlayer_C` ProcessEvent hooks.
pub static IS_EXECUTING_CONSENSUS_SKIP: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn is_executing_consensus_skip() -> bool {
    IS_EXECUTING_CONSENSUS_SKIP.load(Ordering::Acquire)
}

#[inline]
pub fn set_executing_consensus_skip(val: bool) {
    IS_EXECUTING_CONSENSUS_SKIP.store(val, Ordering::SeqCst);
}

/// Local NPC interaction active window (seconds) for relaying `PlayDialogueFromID`.
pub const LOCAL_INTERACTION_WINDOW_SECS: f32 = 12.0;
/// Maximum distance (cm) between remote speaker NPC and local pawn to replay spatial voice.
pub const VOICE_RELAY_MAX_DIST_CM: f32 = 1500.0;
/// Maximum search radius (cm) when matching a loaded `Character_*_C` actor to `npc_pos`.
pub const NPC_MATCH_MAX_DIST_CM: f32 = 500.0;
/// Maximum Ready Barrier wait (800 ms) so same-zone peers start at `t = 0.0s` together.
pub const READY_BARRIER_MAX_SECS: f32 = 0.80;
/// Host `CutsceneClock` broadcast cadence (2 Hz).
pub const CLOCK_BROADCAST_INTERVAL_SECS: f32 = 0.50;

/// Returns `true` for local-only tutorial prompts (Bellflower Hardware, Nora shop/control
/// prompts) that MUST NEVER inherit stale cutscene locks or sync.
pub fn is_local_only_tutorial_prompt(name_or_path: &str) -> bool {
    let lower = name_or_path.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("bellflower")
        || lower.contains("hardware")
        || lower.contains("nora")
        || lower.contains("tutorialprompt")
        || lower.contains("tutprompt")
        || lower.contains("shoptutorial")
        || lower.contains("ui_tutorial")
}

/// Returns `true` if `seq_name` is an ambient world `BPSequence` (`Sequence_Bathroom`,
/// `Sequence_Sledding`, `Skating01`, or `/BPSequences/`). These MUST NEVER lock input or vote.
pub fn is_ambient_bp_sequence(seq_name_or_path: &str) -> bool {
    let trimmed = seq_name_or_path.trim();
    if trimmed.contains("/BPSequences/") {
        return true;
    }
    let leaf = extract_sequence_leaf(trimmed);
    AMBIENT_BP_SEQUENCES.contains(&leaf)
}

/// Decision returned when classifying a live sequence observed on `BP_CinematicManager_C`
/// while `GetIsCinematicPlaying == true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolledCinematicAction {
    StartShared(String),
    LocalPersonalOnly,
    IgnoreAmbient,
}

/// Pure classifier for live sequences observed on `BP_CinematicManager_C`.
///
/// Only verified story sequences enter shared cutscene sync (`StartShared`); ambient world
/// `BPSequences` are ignored without hiding proxies (`IgnoreAmbient`); local-only personal
/// encounters (Nora, Bellflower Hardware, tutorial prompts) as well as unknown/empty/disallowed
/// live sequences stay strictly local (`LocalPersonalOnly`), hiding remote proxies locally
/// without ever broadcasting `CutsceneStart`.
pub fn classify_polled_cinematic(seq_name: Option<&str>) -> PolledCinematicAction {
    if let Some(raw) = seq_name {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if is_ambient_bp_sequence(trimmed) {
                return PolledCinematicAction::IgnoreAmbient;
            }
            if !is_local_only_tutorial_prompt(trimmed) && is_story_cutscene_allowed(trimmed) {
                return PolledCinematicAction::StartShared(trimmed.to_string());
            }
        }
    }
    PolledCinematicAction::LocalPersonalOnly
}

fn is_player_greeting_line_id(line_id: &str) -> bool {
    let lower = line_id.to_ascii_lowercase();
    lower.contains("beanhi") || lower.contains("bean_hi")
}

/// Pure guard for spatial `PlayDialogueFromID` voice relay:
/// - Requires an active local NPC interaction window (`local_interaction_remaining_secs > 0.0`).
/// - Never relays dialogue emitted by a remote proxy `BP_HolidayCharacter_C`.
/// - Never relays empty IDs or player-to-player greeting cues (`BeanHi`).
pub fn should_relay_dialogue_voice_line(
    local_interaction_remaining_secs: f32,
    owner_is_remote_proxy: bool,
    speaker_is_bean: bool,
    line_id: &str,
) -> bool {
    let trimmed = line_id.trim();
    if trimmed.is_empty()
        || !local_interaction_remaining_secs.is_finite()
        || local_interaction_remaining_secs <= 0.0
        || owner_is_remote_proxy
    {
        return false;
    }
    if speaker_is_bean && is_player_greeting_line_id(trimmed) {
        return false;
    }
    true
}

/// Extracts the clean asset stem (e.g. `"/Game/Sequences/02_HomeTutEnd/LS_HomeTutEnd.LS_HomeTutEnd"` -> `"LS_HomeTutEnd"`).
pub fn extract_sequence_leaf(seq_name_or_path: &str) -> &str {
    let trimmed = seq_name_or_path.trim();
    trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .split('.')
        .next()
        .unwrap_or(trimmed)
}

/// Returns `true` for Wwise-synced dialogue sequences that require subtle `±4%` drift recovery
/// (never aggressive stretching or blind seeking mid-dialogue).
pub fn is_wwise_dialogue_sequence(seq_name_or_path: &str) -> bool {
    let leaf = extract_sequence_leaf(seq_name_or_path);
    matches!(
        leaf,
        "LS_01a_ArrivingHome"
            | "LS_01b_BarnScene"
            | "LS_HomeTutEnd"
            | "LS_Suburb01Intro"
            | "LS_EmileMeet"
            | "LS_Market_EmileStandInteraction"
            | "LS_PowersOut"
            | "LS_TreeDecorateStart"
            | "LS_StormHome"
            | "LS_Tower"
            | "LS_Market02_Intro"
            | "LS_TowerIntro"
            | "Lutt_OpeningDrive_v03"
            | "Lutt_OpeningDrive_v04"
            | "FMS_OpeningDrive_Bnk"
    )
}

/// Wwise-safe PlayRate drift controller:
/// - Deadband `|drift| < 0.05s` -> `1.0`
/// - Wwise-locked dialogue sequences -> subtle `±4%` (`0.96..=1.04`)
/// - Non-dialogue story sequences -> gentle `0.95..=1.05` for `|drift| in [0.15s, 2.0s]` (and clamped beyond).
pub fn compute_play_rate_for_drift(seq_name: &str, drift_sec: f32) -> f32 {
    if !drift_sec.is_finite() || drift_sec.abs() < 0.05 {
        return 1.0;
    }
    if is_wwise_dialogue_sequence(seq_name) {
        if drift_sec.abs() < 0.15 {
            return 1.0;
        }
        let delta = (drift_sec * 0.04).clamp(-0.04, 0.04);
        (1.0 + delta).clamp(0.96, 1.04)
    } else {
        if drift_sec.abs() < 0.15 {
            return 1.0;
        }
        let delta = (drift_sec * 0.05).clamp(-0.05, 0.05);
        (1.0 + delta).clamp(0.95, 1.05)
    }
}

/// Commands pushed from `CinematicsSyncManager` to `ui::CutsceneVoteController`
/// (preserving strict lock order `ui::state_lock -> sync::gameplay_state_lock`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CutsceneUiCommand {
    StartVote {
        seq_name: String,
        skippable: bool,
        eligible_peers: Vec<PeerId>,
    },
    EndVote,
}

/// Resolves a story `LS_*` sequence leaf or path to its exact `.utoc`-verified `/Game/Sequences/...`
/// UE5 asset path in Steam Build `3419910`.
pub fn resolve_story_sequence_asset_path(seq_raw: &str) -> String {
    let trimmed = seq_raw.trim();
    if trimmed.starts_with("/Game/") && trimmed.contains('.') {
        return trimmed.to_string();
    }
    let leaf = extract_sequence_leaf(trimmed);
    let known = match leaf {
        "LS_01_CamMoveFromBarn" => Some("/Game/Sequences/01_BarnTutorial/LS_01_CamMoveFromBarn.LS_01_CamMoveFromBarn"),
        "LS_01_ReturnCamToPlayer" => Some("/Game/Sequences/01_BarnTutorial/LS_01_ReturnCamToPlayer.LS_01_ReturnCamToPlayer"),
        "LS_01a_ArrivingHome" => Some("/Game/Sequences/01_BarnTutorial/LS_01a_ArrivingHome.LS_01a_ArrivingHome"),
        "LS_01b_BarnScene" => Some("/Game/Sequences/01_BarnTutorial/LS_01b_BarnScene.LS_01b_BarnScene"),
        "LS_HomeTutEnd" => Some("/Game/Sequences/02_HomeTutEnd/LS_HomeTutEnd.LS_HomeTutEnd"),
        "LS_Suburb01Intro" => Some("/Game/Sequences/04_Suburb01Intro/LS_Suburb01Intro.LS_Suburb01Intro"),
        "LS_EmileMeet" => Some("/Game/Sequences/05_EmileMeet/LS_EmileMeet.LS_EmileMeet"),
        "LS_Market_EmileStandInteraction" => Some("/Game/Sequences/06_Market/EmileStandInteraction/LS_Market_EmileStandInteraction.LS_Market_EmileStandInteraction"),
        "LS_PowersOut" => Some("/Game/Sequences/06_Market/PowersOut/LS_PowersOut.LS_PowersOut"),
        "LS_TreeDecorateStart" => Some("/Game/Sequences/06_Market/TreeDecorateStart/LS_TreeDecorateStart.LS_TreeDecorateStart"),
        "LS_StormHome" => Some("/Game/Sequences/07_StormHome/LS_StormHome.LS_StormHome"),
        "LS_Tower" => Some("/Game/Sequences/08_Tower/LS_Tower.LS_Tower"),
        "LS_Market02_Intro" => Some("/Game/Sequences/09_Market02Intro/LS_Market02_Intro.LS_Market02_Intro"),
        "LS_TowerIntro" => Some("/Game/Sequences/10_TowerIntro/LS_TowerIntro.LS_TowerIntro"),
        _ => None,
    };
    known
        .map(str::to_string)
        .unwrap_or_else(|| format!("/Game/Sequences/{leaf}.{leaf}"))
}

#[derive(Debug, Clone)]
struct ActiveCutsceneState {
    seq_name: String,
    location_id: String,
    is_bink: bool,
    skippable: bool,
    seen_live_engine_playback: bool,
    rpc_triggered: bool,
    barrier_waiting: bool,
    barrier_elapsed_secs: f32,
    expected_peers: BTreeSet<PeerId>,
    ready_peers: BTreeSet<PeerId>,
    playback_time_sec: f32,
    current_play_rate: f32,
    clock_broadcast_accum: f32,
    last_host_clock_sec: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CinematicsSyncSnapshot {
    pub in_session: bool,
    pub is_host: bool,
    pub local_peer_id: PeerId,
    pub local_location_id: String,
    pub cutscene_active: bool,
    pub local_personal_scene_active: bool,
    pub active_seq_name: Option<String>,
    pub active_is_bink: bool,
    pub active_skippable: bool,
    pub barrier_waiting: bool,
    pub barrier_ready_count: usize,
    pub barrier_expected_count: usize,
    pub playback_time_sec: f32,
    pub current_play_rate: f32,
    pub executing_consensus_skip: bool,
    pub local_interaction_active: bool,
    pub voice_lines_sent: u64,
    pub voice_lines_replayed: u64,
    pub voice_lines_out_of_range: u64,
    pub remote_post_convo_suppressed: u64,
    pub cutscenes_started: u64,
    pub cutscenes_blocked_blacklist: u64,
    pub ambient_sequences_ignored: u64,
    pub clock_syncs_applied: u64,
    pub game_paused_during_cutscene: bool,
    pub pause_recoveries: u64,
    pub played_cinematics: Vec<String>,
}

pub struct CinematicsSyncManager {
    in_session: bool,
    is_host: bool,
    local_peer_id: PeerId,
    local_location_id: String,
    local_loading: bool,
    same_zone_settled_peers: Vec<PeerId>,
    connected_peers: Vec<PeerId>,
    local_pawn_pos: Option<[f32; 3]>,
    active: Option<ActiveCutsceneState>,
    local_personal_scene_active: bool,
    movie_poll_cooldown_secs: f32,
    post_skip_movie_suppress_secs: f32,
    post_skip_seq_suppress_secs: f32,
    local_interaction_remaining_secs: f32,
    is_replaying_voice: bool,
    is_replaying_cutscene: bool,
    remote_voice_suppress_post_convo_secs: f32,
    next_voice_seq: u32,
    last_voice_seq_by_peer: HashMap<PeerId, u32>,
    pending_chuck_wowbean: bool,
    pending_tut_end_started: bool,
    pending_ui_cmds: Vec<CutsceneUiCommand>,
    played_cinematics: BTreeSet<String>,
    voice_lines_sent: u64,
    voice_lines_replayed: u64,
    voice_lines_out_of_range: u64,
    remote_post_convo_suppressed: u64,
    cutscenes_started: u64,
    cutscenes_blocked_blacklist: u64,
    ambient_sequences_ignored: u64,
    clock_syncs_applied: u64,
    game_paused_during_cutscene: bool,
    sequence_unpauses: u64,
    pause_recoveries: u64,
    tutorial_prompts_isolated: u64,
}

impl Default for CinematicsSyncManager {
    fn default() -> Self {
        Self {
            in_session: false,
            is_host: true,
            local_peer_id: HOST_PEER_ID,
            local_location_id: "Home_Int_MENU".to_string(),
            local_loading: false,
            same_zone_settled_peers: Vec::new(),
            connected_peers: Vec::new(),
            local_pawn_pos: None,
            active: None,
            local_personal_scene_active: false,
            movie_poll_cooldown_secs: 0.0,
            post_skip_movie_suppress_secs: 0.0,
            post_skip_seq_suppress_secs: 0.0,
            local_interaction_remaining_secs: 0.0,
            is_replaying_voice: false,
            is_replaying_cutscene: false,
            remote_voice_suppress_post_convo_secs: 0.0,
            next_voice_seq: 1,
            last_voice_seq_by_peer: HashMap::new(),
            pending_chuck_wowbean: false,
            pending_tut_end_started: false,
            pending_ui_cmds: Vec::new(),
            played_cinematics: BTreeSet::new(),
            voice_lines_sent: 0,
            voice_lines_replayed: 0,
            voice_lines_out_of_range: 0,
            remote_post_convo_suppressed: 0,
            cutscenes_started: 0,
            cutscenes_blocked_blacklist: 0,
            ambient_sequences_ignored: 0,
            clock_syncs_applied: 0,
            game_paused_during_cutscene: false,
            sequence_unpauses: 0,
            pause_recoveries: 0,
            tutorial_prompts_isolated: 0,
        }
    }
}

impl CinematicsSyncManager {
    fn unpause_active_sequence(&mut self, g: Option<&EngineGlobals>) {
        self.sequence_unpauses = self.sequence_unpauses.saturating_add(1);
        if let Some(g) = g {
            unsafe { set_active_sequence_paused(g, false) };
        }
    }

    pub fn sequence_unpauses(&self) -> u64 {
        self.sequence_unpauses
    }

    pub fn pause_recoveries(&self) -> u64 {
        self.pause_recoveries
    }

    pub fn tutorial_prompts_isolated(&self) -> u64 {
        self.tutorial_prompts_isolated
    }

    pub fn is_game_paused_during_cutscene(&self) -> bool {
        self.game_paused_during_cutscene
    }

    pub fn reset(&mut self) {
        let loc = self.local_location_id.clone();
        *self = Self::default();
        self.local_location_id = loc;
        set_executing_consensus_skip(false);
    }

    pub fn set_session(
        &mut self,
        in_session: bool,
        is_host: bool,
        local_peer_id: PeerId,
        g: Option<&EngineGlobals>,
    ) {
        let role_or_peer_changed = self.in_session
            && in_session
            && (self.is_host != is_host || self.local_peer_id != local_peer_id);
        self.in_session = in_session;
        self.is_host = is_host;
        self.local_peer_id = local_peer_id;
        if !in_session {
            if self.active.as_ref().is_some_and(|a| !a.is_bink)
                || self.game_paused_during_cutscene
            {
                self.unpause_active_sequence(g);
            }
            self.active = None;
            self.local_personal_scene_active = false;
            self.game_paused_during_cutscene = false;
            self.last_voice_seq_by_peer.clear();
            self.pending_ui_cmds.push(CutsceneUiCommand::EndVote);
            set_executing_consensus_skip(false);
        } else if role_or_peer_changed {
            // Host migration: immediately release & unpause any active cutscene barrier or
            // non-Bink sequence pause/drift state.
            self.last_voice_seq_by_peer.clear();
            let mut need_unpause = self.game_paused_during_cutscene;
            self.game_paused_during_cutscene = false;
            if let Some(ref mut act) = self.active {
                act.barrier_waiting = false;
                act.current_play_rate = 1.0;
                if !act.is_bink {
                    need_unpause = true;
                }
            }
            if need_unpause {
                self.unpause_active_sequence(g);
                if let Some(g_ref) = g {
                    unsafe { set_active_sequence_play_rate(g_ref, 1.0) };
                }
            }
        }
    }

    pub fn set_connected_peers(&mut self, peers: Vec<PeerId>) {
        self.connected_peers = peers;
    }

    /// Immediately clears any non-Bink active story cutscene when a level transition / loading
    /// screen starts so departing-zone vote overlays never linger onto loading screens, and
    /// explicitly unpauses any paused `ULevelSequencePlayer`.
    pub fn on_local_loading_started(&mut self, g: Option<&EngineGlobals>) {
        self.local_loading = true;
        self.local_personal_scene_active = false;
        if self.active.as_ref().is_some_and(|a| !a.is_bink) {
            self.unpause_active_sequence(g);
            self.active = None;
            self.game_paused_during_cutscene = false;
            self.pending_ui_cmds.push(CutsceneUiCommand::EndVote);
        }
    }

    /// Detects and recovers `SetGamePaused(true/false)` opened mid-synced-cutscene (e.g. Guest
    /// opening the Pause menu during `LS_HomeTutEnd`).
    pub fn on_game_paused_changed(&mut self, g: Option<&EngineGlobals>, paused: bool) {
        if paused {
            if self.active.as_ref().is_some_and(|a| !a.is_bink) {
                self.game_paused_during_cutscene = true;
            }
        } else if self.game_paused_during_cutscene {
            self.game_paused_during_cutscene = false;
            self.pause_recoveries = self.pause_recoveries.saturating_add(1);
            if let Some(ref mut act) = self.active {
                act.current_play_rate = 1.0;
                act.barrier_waiting = false;
            }
            self.unpause_active_sequence(g);
            if let Some(g_ref) = g {
                unsafe { set_active_sequence_play_rate(g_ref, 1.0) };
            }
        }
    }

    /// Guards local-only tutorial prompts (Bellflower Hardware / Nora, `#61/#63`) so they never
    /// inherit stale cutscene locks or emit stray cutscene sync packets.
    pub fn on_local_tutorial_prompt(&mut self, g: Option<&EngineGlobals>, prompt_name: &str) -> bool {
        if !is_local_only_tutorial_prompt(prompt_name) {
            return false;
        }
        self.tutorial_prompts_isolated = self.tutorial_prompts_isolated.saturating_add(1);
        if let Some(ref act) = self.active {
            if !act.is_bink && !act.seen_live_engine_playback {
                self.unpause_active_sequence(g);
                self.active = None;
                self.game_paused_during_cutscene = false;
                self.pending_ui_cmds.push(CutsceneUiCommand::EndVote);
            }
        }
        true
    }

    pub fn set_zone_context(
        &mut self,
        g: Option<&EngineGlobals>,
        location_id: &str,
        local_settled: bool,
        same_zone_settled_peers: Vec<PeerId>,
        local_pawn_pos: Option<[f32; 3]>,
    ) {
        self.local_loading = !local_settled;
        if self.local_location_id != location_id {
            self.local_location_id = location_id.to_string();
            self.local_personal_scene_active = false;
            let should_clear = self.active.as_ref().is_some_and(|act| {
                let bink_intro_transition = act.is_bink
                    && matches!(act.location_id.as_str(), "Home_Int_MENU" | "TutHome")
                    && matches!(location_id, "Home_Int_MENU" | "TutHome");
                act.location_id != location_id && !bink_intro_transition
            });
            if should_clear {
                if self.active.as_ref().is_some_and(|a| !a.is_bink) {
                    self.unpause_active_sequence(g);
                }
                self.active = None;
                self.game_paused_during_cutscene = false;
                self.pending_ui_cmds.push(CutsceneUiCommand::EndVote);
            }
        }
        if self.local_loading {
            self.local_personal_scene_active = false;
        }
        if self.local_loading && self.active.as_ref().is_some_and(|a| !a.is_bink) {
            self.unpause_active_sequence(g);
            self.active = None;
            self.game_paused_during_cutscene = false;
            self.pending_ui_cmds.push(CutsceneUiCommand::EndVote);
        }
        self.same_zone_settled_peers = same_zone_settled_peers;
        if local_pawn_pos.is_some() {
            self.local_pawn_pos = local_pawn_pos;
        }
    }

    pub fn is_cutscene_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn is_local_personal_scene_active(&self) -> bool {
        self.local_personal_scene_active
    }

    pub fn should_hide_proxies(&self) -> bool {
        self.is_cutscene_active() || self.local_personal_scene_active
    }

    pub fn active_seq_name(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.seq_name.as_str())
    }

    pub fn take_chuck_wowbean_triggered(&mut self) -> bool {
        std::mem::take(&mut self.pending_chuck_wowbean)
    }

    pub fn take_tut_end_started(&mut self) -> bool {
        std::mem::take(&mut self.pending_tut_end_started)
    }

    pub fn take_ui_commands(&mut self) -> Vec<CutsceneUiCommand> {
        std::mem::take(&mut self.pending_ui_cmds)
    }

    pub fn on_peer_disconnected(&mut self, g: Option<&EngineGlobals>, peer_id: PeerId) {
        self.last_voice_seq_by_peer.remove(&peer_id);
        self.same_zone_settled_peers.retain(|&p| p != peer_id);
        let mut need_unpause = false;
        if let Some(ref mut act) = self.active {
            act.expected_peers.remove(&peer_id);
            act.ready_peers.remove(&peer_id);
            let host_dropped = peer_id == HOST_PEER_ID && !self.is_host;
            if (act.barrier_waiting && act.ready_peers.is_superset(&act.expected_peers))
                || host_dropped
            {
                act.barrier_waiting = false;
                need_unpause = !act.is_bink;
            }
        }
        if need_unpause {
            self.unpause_active_sequence(g);
        }
    }

    /// `ProcessEvent` pre-hook for NPC dialogue, post-convo suppression, story `LS_*` & Bink cutscenes.
    /// Returns `true` to suppress the original UE call (e.g. remote `ExecutePostConvoActionsFromConfig`).
    pub fn on_process_event(
        &mut self,
        g: &EngineGlobals,
        obj: *mut c_void,
        func_name: &str,
        parms: *mut c_void,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> bool {
        if obj.is_null() {
            return false;
        }
        let uobj = obj as *mut UObject;
        let class_name = unsafe { object_class_name(g, uobj) };
        let cls = class_name.as_deref().unwrap_or("");

        match func_name {
            "CharacterInteracted"
                if cls.contains("CharacterVoiceComponent")
                    || cls.contains("CharacterInteractionTrigger") =>
            {
                let owner = unsafe { read_voice_component_owner_info(g, uobj) };
                if !owner.is_remote_proxy {
                    self.local_interaction_remaining_secs = LOCAL_INTERACTION_WINDOW_SECS;
                }
            }
            "ExecutePostConvoActionsFromConfig" if cls.contains("BP_Conversation") => {
                if self.is_replaying_voice || self.remote_voice_suppress_post_convo_secs > 0.0 {
                    self.remote_post_convo_suppressed =
                        self.remote_post_convo_suppressed.saturating_add(1);
                    return true;
                }
            }
            "PlayDialogueFromID" if cls.contains("CharacterVoiceComponent") => {
                if self.is_replaying_voice || !self.in_session {
                    return false;
                }
                let Some(line_id) = (unsafe { extract_fname_param(g, parms) }) else {
                    return false;
                };
                if self.is_host && line_id.eq_ignore_ascii_case("seq01_chuck_wowbean") {
                    self.pending_chuck_wowbean = true;
                }
                if self.local_interaction_remaining_secs <= 0.0 {
                    return false;
                }
                let owner = unsafe { read_voice_component_owner_info(g, uobj) };
                if should_relay_dialogue_voice_line(
                    self.local_interaction_remaining_secs,
                    owner.is_remote_proxy,
                    owner.speaker_is_bean,
                    &line_id,
                ) {
                    let seq = self.next_voice_seq;
                    self.next_voice_seq = self.next_voice_seq.wrapping_add(1).max(1);
                    self.voice_lines_sent = self.voice_lines_sent.saturating_add(1);
                    out_msgs.push((
                        None,
                        NetMessage::NpcVoiceLine {
                            location_id: self.local_location_id.clone(),
                            seq,
                            npc_class: owner.npc_class,
                            speaker_is_bean: owner.speaker_is_bean,
                            peer_id: self.local_peer_id,
                            npc_pos: owner.npc_pos,
                            line_id,
                        },
                    ));
                }
            }
            "PlayCinematicSequence" if cls == "BP_CinematicManager_C" => {
                if self.is_replaying_cutscene
                    || !self.in_session
                    || self.local_loading
                    || self.local_location_id == "Home_Int_MENU"
                    || unsafe { is_on_main_menu_level(g) }
                {
                    return false;
                }
                let seq_opt = unsafe { extract_cutscene_seq_name(g, uobj, parms) };
                match classify_polled_cinematic(seq_opt.as_deref()) {
                    PolledCinematicAction::StartShared(seq) => {
                        self.handle_local_cutscene_start(
                            Some(g),
                            &seq,
                            false,
                            true,
                            true,
                            false,
                            out_msgs,
                        );
                    }
                    PolledCinematicAction::LocalPersonalOnly => {
                        self.local_personal_scene_active = true;
                        if seq_opt.as_deref().is_some_and(is_local_only_tutorial_prompt) {
                            self.tutorial_prompts_isolated =
                                self.tutorial_prompts_isolated.saturating_add(1);
                        } else if seq_opt.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                            self.cutscenes_blocked_blacklist =
                                self.cutscenes_blocked_blacklist.saturating_add(1);
                        }
                    }
                    PolledCinematicAction::IgnoreAmbient => {
                        self.ambient_sequences_ignored =
                            self.ambient_sequences_ignored.saturating_add(1);
                    }
                }
            }
            "Construct" if cls == "UI_MovieCutscenePlayer_C" => {
                if self.is_replaying_cutscene || !self.in_session {
                    return false;
                }
                self.handle_local_cutscene_start(
                    Some(g),
                    "Lutt_OpeningDrive_v04",
                    true,
                    true,
                    true,
                    false,
                    out_msgs,
                );
            }
            "SetGamePaused" => {
                if !parms.is_null() && is_readable_range(parms as usize, 16) {
                    let paused = if cls.contains("GameplayStatics") {
                        unsafe { *((parms as *const u8).add(8)) != 0 }
                    } else {
                        unsafe { *(parms as *const u8) != 0 }
                    };
                    self.on_game_paused_changed(Some(g), paused);
                }
            }
            "PromptAnswered" => {
                if is_local_only_tutorial_prompt(cls) {
                    self.on_local_tutorial_prompt(Some(g), cls);
                }
            }
            "OnCutsceneFinished" | "OnFinished"
                if cls == "BP_CinematicManager_C" || cls == "UI_MovieCutscenePlayer_C" =>
            {
                self.local_personal_scene_active = false;
                if let Some(act) = self.active.take() {
                    self.finish_cutscene_locally(Some(g), &act.seq_name, out_msgs);
                }
            }
            _ => {}
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_local_cutscene_start(
        &mut self,
        g: Option<&EngineGlobals>,
        seq_raw: &str,
        is_bink: bool,
        skippable: bool,
        seen_live_engine_playback: bool,
        rpc_triggered: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> bool {
        let leaf = extract_sequence_leaf(seq_raw).to_string();
        if is_local_only_tutorial_prompt(seq_raw) {
            self.local_personal_scene_active = true;
            self.tutorial_prompts_isolated = self.tutorial_prompts_isolated.saturating_add(1);
            return false;
        }
        if is_ambient_bp_sequence(seq_raw) {
            self.ambient_sequences_ignored = self.ambient_sequences_ignored.saturating_add(1);
            return false;
        }
        if !is_story_cutscene_allowed(seq_raw) {
            self.cutscenes_blocked_blacklist = self.cutscenes_blocked_blacklist.saturating_add(1);
            return false;
        }
        if leaf == "LS_HomeTutEnd" {
            self.pending_tut_end_started = true;
        }

        if let Some(ref mut act) = self.active {
            if act.seq_name.eq_ignore_ascii_case(&leaf) {
                if seen_live_engine_playback {
                    act.seen_live_engine_playback = true;
                }
                for &p in &self.same_zone_settled_peers {
                    act.expected_peers.insert(p);
                }
                act.expected_peers.insert(self.local_peer_id);
                if is_bink {
                    act.expected_peers.extend(self.connected_peers.iter().copied());
                }
                return true;
            }
            // Never let a background/menu LevelSequence poll clobber an active Bink vote.
            if act.is_bink && !is_bink {
                return false;
            }
        }

        let mut expected: BTreeSet<PeerId> = self.same_zone_settled_peers.iter().copied().collect();
        let has_remote_settled = expected.iter().any(|&p| p != self.local_peer_id);
        if is_bink || !has_remote_settled {
            expected.extend(self.connected_peers.iter().copied());
        }
        expected.insert(self.local_peer_id);
        let mut ready = BTreeSet::new();
        ready.insert(self.local_peer_id);
        let needs_barrier = self.is_host && expected.len() > 1;

        // If Host triggered a story LS_* via RPC, attempt to start it on Host's live BP_CinematicManager_C
        // as well (using the real /Game/Sequences/... asset path & PlayCinematicSequence params).
        let mut live_started = seen_live_engine_playback;
        if rpc_triggered && !is_bink {
            if let Some(g_ref) = g {
                self.is_replaying_cutscene = true;
                let ok = unsafe { start_story_sequence_locally(g_ref, seq_raw, skippable) };
                self.is_replaying_cutscene = false;
                if ok && unsafe { is_cinematic_manager_playing(g_ref) } {
                    live_started = true;
                }
            }
        }

        self.local_personal_scene_active = false;
        self.active = Some(ActiveCutsceneState {
            seq_name: leaf.clone(),
            location_id: self.local_location_id.clone(),
            is_bink,
            skippable,
            seen_live_engine_playback: live_started,
            rpc_triggered,
            barrier_waiting: needs_barrier,
            barrier_elapsed_secs: 0.0,
            expected_peers: expected.clone(),
            ready_peers: ready,
            playback_time_sec: 0.0,
            current_play_rate: 1.0,
            clock_broadcast_accum: 0.0,
            last_host_clock_sec: 0.0,
        });
        self.cutscenes_started = self.cutscenes_started.saturating_add(1);
        self.pending_ui_cmds.push(CutsceneUiCommand::StartVote {
            seq_name: leaf.clone(),
            skippable,
            eligible_peers: expected.into_iter().collect(),
        });

        if self.in_session && self.is_host {
            if needs_barrier {
                if let Some(g) = g {
                    unsafe { set_active_sequence_paused(g, true) };
                }
            }
            out_msgs.push((
                None,
                NetMessage::CutsceneStart {
                    location_id: self.local_location_id.clone(),
                    seq_name: leaf,
                    skippable,
                },
            ));
        }
        true
    }

    pub fn finish_cutscene_locally(
        &mut self,
        g: Option<&EngineGlobals>,
        seq_name: &str,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let leaf = extract_sequence_leaf(seq_name).to_string();
        let was_bink = self
            .active
            .as_ref()
            .map(|a| a.is_bink)
            .unwrap_or_else(|| leaf.starts_with("Lutt_OpeningDrive") || leaf.ends_with("_Bnk"));
        if self.game_paused_during_cutscene {
            self.game_paused_during_cutscene = false;
            self.pause_recoveries = self.pause_recoveries.saturating_add(1);
            if !was_bink {
                self.unpause_active_sequence(g);
            }
        }
        self.active = None;
        if was_bink {
            self.post_skip_movie_suppress_secs = 2.0;
        } else {
            self.post_skip_seq_suppress_secs = 1.5;
        }
        self.pending_ui_cmds.push(CutsceneUiCommand::EndVote);
        if !leaf.is_empty() && is_story_cutscene_allowed(&leaf) {
            if self.played_cinematics.insert(leaf.clone()) {
                if let Some(g) = g {
                    unsafe { mark_has_played_cinematic(g, &leaf) };
                }
            }
            if self.in_session && self.is_host {
                out_msgs.push((None, NetMessage::CutsceneEnded { seq_name: leaf }));
            }
        }
    }

    pub fn on_net_message(
        &mut self,
        g: Option<&EngineGlobals>,
        from: PeerId,
        msg: &NetMessage,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> bool {
        match msg {
            NetMessage::NpcVoiceLine {
                location_id,
                seq,
                npc_class,
                speaker_is_bean,
                peer_id,
                npc_pos,
                line_id,
            } => {
                if *peer_id == self.local_peer_id {
                    return true;
                }
                if !npc_pos.iter().all(|c| c.is_finite()) {
                    return true;
                }
                let prev = self.last_voice_seq_by_peer.get(peer_id).copied().unwrap_or(0);
                if *seq <= prev {
                    return true;
                }
                self.last_voice_seq_by_peer.insert(*peer_id, *seq);

                // Star-topology relay on Host for 3..8p sessions.
                if self.is_host && from != HOST_PEER_ID {
                    out_msgs.push((None, msg.clone()));
                }

                if *location_id != self.local_location_id {
                    return true;
                }
                if let Some(lp) = self.local_pawn_pos {
                    let dist = dist_3d(lp, *npc_pos);
                    if dist > VOICE_RELAY_MAX_DIST_CM {
                        self.voice_lines_out_of_range =
                            self.voice_lines_out_of_range.saturating_add(1);
                        return true;
                    }
                }

                // Spatial replay without EVER triggering remote `ExecutePostConvoActionsFromConfig`.
                self.is_replaying_voice = true;
                self.remote_voice_suppress_post_convo_secs = 0.5;
                let replayed = if let Some(g) = g {
                    unsafe {
                        replay_spatial_npc_voice(
                            g,
                            npc_class,
                            *speaker_is_bean,
                            *npc_pos,
                            line_id,
                        )
                    }
                } else {
                    true
                };
                self.is_replaying_voice = false;
                if replayed {
                    self.voice_lines_replayed = self.voice_lines_replayed.saturating_add(1);
                }
                true
            }
            NetMessage::CutsceneStart {
                location_id,
                seq_name,
                skippable,
            } => {
                if is_local_only_tutorial_prompt(seq_name) {
                    self.tutorial_prompts_isolated = self.tutorial_prompts_isolated.saturating_add(1);
                    return true;
                }
                if is_ambient_bp_sequence(seq_name) {
                    self.ambient_sequences_ignored =
                        self.ambient_sequences_ignored.saturating_add(1);
                    return true;
                }
                if !is_story_cutscene_allowed(seq_name) {
                    self.cutscenes_blocked_blacklist =
                        self.cutscenes_blocked_blacklist.saturating_add(1);
                    return true;
                }
                let leaf = extract_sequence_leaf(seq_name).to_string();
                let is_bink = leaf.starts_with("Lutt_OpeningDrive") || leaf.ends_with("_Bnk");
                let bink_zone_ok = is_bink
                    && matches!(location_id.as_str(), "Home_Int_MENU" | "TutHome")
                    && matches!(self.local_location_id.as_str(), "Home_Int_MENU" | "TutHome");
                if *location_id != self.local_location_id && !bink_zone_ok {
                    return true;
                }
                if leaf == "LS_HomeTutEnd" {
                    self.pending_tut_end_started = true;
                }

                if let Some(ref mut act) = self.active {
                    if act.seq_name.eq_ignore_ascii_case(&leaf) {
                        act.expected_peers.insert(from);
                        act.expected_peers.insert(self.local_peer_id);
                        if is_bink {
                            act.expected_peers.extend(self.connected_peers.iter().copied());
                        }
                        out_msgs.push((
                            Some(HOST_PEER_ID),
                            NetMessage::CutsceneReady {
                                peer_id: self.local_peer_id,
                                seq_name: leaf,
                            },
                        ));
                        return true;
                    }
                    if act.is_bink && !is_bink {
                        return true;
                    }
                }

                let mut expected: BTreeSet<PeerId> =
                    self.same_zone_settled_peers.iter().copied().collect();
                if is_bink {
                    expected.extend(self.connected_peers.iter().copied());
                }
                expected.insert(self.local_peer_id);
                expected.insert(from);
                let mut ready = BTreeSet::new();
                ready.insert(self.local_peer_id);

                let mut live_started = false;
                if let Some(g) = g {
                    if !is_bink {
                        self.is_replaying_cutscene = true;
                        let ok = unsafe { start_story_sequence_locally(g, &leaf, *skippable) };
                        self.is_replaying_cutscene = false;
                        live_started = ok && unsafe { is_cinematic_manager_playing(g) };
                    }
                }

                self.local_personal_scene_active = false;
                self.active = Some(ActiveCutsceneState {
                    seq_name: leaf.clone(),
                    location_id: location_id.clone(),
                    is_bink,
                    skippable: *skippable,
                    seen_live_engine_playback: live_started,
                    rpc_triggered: false,
                    barrier_waiting: false,
                    barrier_elapsed_secs: 0.0,
                    expected_peers: expected.clone(),
                    ready_peers: ready,
                    playback_time_sec: 0.0,
                    current_play_rate: 1.0,
                    clock_broadcast_accum: 0.0,
                    last_host_clock_sec: 0.0,
                });
                self.cutscenes_started = self.cutscenes_started.saturating_add(1);
                self.pending_ui_cmds.push(CutsceneUiCommand::StartVote {
                    seq_name: leaf.clone(),
                    skippable: *skippable,
                    eligible_peers: expected.into_iter().collect(),
                });

                // Immediately signal Ready Barrier to Host.
                out_msgs.push((
                    Some(HOST_PEER_ID),
                    NetMessage::CutsceneReady {
                        peer_id: self.local_peer_id,
                        seq_name: leaf,
                    },
                ));
                true
            }
            NetMessage::CutsceneReady { peer_id, seq_name } => {
                if let Some(ref mut act) = self.active {
                    if act.seq_name == extract_sequence_leaf(seq_name) {
                        act.ready_peers.insert(*peer_id);
                        if act.expected_peers.insert(*peer_id) {
                            self.pending_ui_cmds.push(CutsceneUiCommand::StartVote {
                                seq_name: act.seq_name.clone(),
                                skippable: act.skippable,
                                eligible_peers: act.expected_peers.iter().copied().collect(),
                            });
                        }
                        if act.barrier_waiting && act.ready_peers.is_superset(&act.expected_peers) {
                            act.barrier_waiting = false;
                            if let Some(g) = g {
                                unsafe { set_active_sequence_paused(g, false) };
                            }
                            logger::info(
                                "CINEMATICS_SYNC",
                                &format!(
                                    "ready_barrier_released seq={} waited_ms={} ready={}/{}",
                                    act.seq_name,
                                    (act.barrier_elapsed_secs * 1000.0) as u32,
                                    act.ready_peers.len(),
                                    act.expected_peers.len()
                                ),
                            );
                        }
                    }
                }
                true
            }
            NetMessage::CutsceneClock { seq_name, time_sec } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                if !time_sec.is_finite() || *time_sec < 0.0 {
                    return true;
                }
                if let Some(ref mut act) = self.active {
                    let leaf = extract_sequence_leaf(seq_name);
                    if act.seq_name == leaf {
                        act.last_host_clock_sec = *time_sec;
                        let local_time = g
                            .and_then(|g| unsafe { read_active_sequence_time_sec(g) })
                            .unwrap_or(act.playback_time_sec);
                        let drift = *time_sec - local_time;
                        let rate = compute_play_rate_for_drift(&act.seq_name, drift);
                        act.current_play_rate = rate;
                        self.clock_syncs_applied = self.clock_syncs_applied.saturating_add(1);
                        if let Some(g) = g {
                            unsafe { set_active_sequence_play_rate(g, rate) };
                        }
                    }
                }
                true
            }
            NetMessage::CutsceneEnded { seq_name } => {
                let leaf = extract_sequence_leaf(seq_name).to_string();
                let mut was_bink = leaf.starts_with("Lutt_OpeningDrive") || leaf.ends_with("_Bnk");
                if self
                    .active
                    .as_ref()
                    .is_some_and(|a| a.seq_name == leaf)
                {
                    was_bink = self.active.as_ref().is_some_and(|a| a.is_bink);
                    if self.game_paused_during_cutscene {
                        self.game_paused_during_cutscene = false;
                        self.pause_recoveries = self.pause_recoveries.saturating_add(1);
                        if !was_bink {
                            self.unpause_active_sequence(g);
                        }
                    } else if !was_bink
                        && self.active.as_ref().is_some_and(|a| a.barrier_waiting)
                    {
                        self.unpause_active_sequence(g);
                    }
                    self.active = None;
                    self.pending_ui_cmds.push(CutsceneUiCommand::EndVote);
                }
                if was_bink {
                    self.post_skip_movie_suppress_secs = self.post_skip_movie_suppress_secs.max(2.5);
                } else {
                    self.post_skip_seq_suppress_secs = self.post_skip_seq_suppress_secs.max(2.5);
                }
                if !leaf.is_empty() && is_story_cutscene_allowed(&leaf) {
                    if self.played_cinematics.insert(leaf.clone()) {
                        if let Some(g) = g {
                            unsafe { mark_has_played_cinematic(g, &leaf) };
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// Applies a 5Hz `BP_CinematicManager_C` poll observation (`GetIsCinematicPlaying` + live
    /// `CurrentSequenceName`) without ever fabricating synthetic fallback sequence names.
    pub fn apply_polled_cinematic_manager_state(
        &mut self,
        g: Option<&EngineGlobals>,
        is_playing: bool,
        seq_name: Option<&str>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if is_playing {
            if let Some(ref mut act) = self.active {
                if !act.is_bink {
                    act.seen_live_engine_playback = true;
                }
            } else if self.post_skip_seq_suppress_secs <= 0.0 {
                match classify_polled_cinematic(seq_name) {
                    PolledCinematicAction::StartShared(seq) => {
                        self.local_personal_scene_active = false;
                        self.handle_local_cutscene_start(
                            g, &seq, false, true, true, false, out_msgs,
                        );
                    }
                    PolledCinematicAction::LocalPersonalOnly => {
                        if !self.local_personal_scene_active {
                            if seq_name.is_some_and(is_local_only_tutorial_prompt) {
                                self.tutorial_prompts_isolated =
                                    self.tutorial_prompts_isolated.saturating_add(1);
                            } else if seq_name.is_some_and(|s| !s.trim().is_empty()) {
                                self.cutscenes_blocked_blacklist =
                                    self.cutscenes_blocked_blacklist.saturating_add(1);
                            }
                        }
                        self.local_personal_scene_active = true;
                    }
                    PolledCinematicAction::IgnoreAmbient => {
                        self.local_personal_scene_active = false;
                        self.ambient_sequences_ignored =
                            self.ambient_sequences_ignored.saturating_add(1);
                    }
                }
            }
        } else {
            self.local_personal_scene_active = false;
            // Only auto-end when live `BP_CinematicManager_C` playback was ACTUALLY observed
            // running and then stopped naturally; never auto-abort an RPC-triggered / vote-active
            // cutscene at 0.75s before peers finish 2/2 consensus skip!
            let finish_seq = self
                .active
                .as_ref()
                .filter(|a| {
                    !a.is_bink
                        && a.seen_live_engine_playback
                        && !a.rpc_triggered
                        && a.playback_time_sec > 0.75
                })
                .map(|a| a.seq_name.clone());
            if let Some(seq) = finish_seq {
                self.finish_cutscene_locally(g, &seq, out_msgs);
            }
        }
    }

    pub fn tick(
        &mut self,
        g: Option<&EngineGlobals>,
        dt: f32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let dt = crate::sync::sanitize_dt(dt, 1.0);
        self.local_interaction_remaining_secs =
            (self.local_interaction_remaining_secs - dt).max(0.0);
        self.remote_voice_suppress_post_convo_secs =
            (self.remote_voice_suppress_post_convo_secs - dt).max(0.0);
        self.movie_poll_cooldown_secs = (self.movie_poll_cooldown_secs - dt).max(0.0);
        self.post_skip_movie_suppress_secs = (self.post_skip_movie_suppress_secs - dt).max(0.0);
        self.post_skip_seq_suppress_secs = (self.post_skip_seq_suppress_secs - dt).max(0.0);

        // Poll at 5Hz (fast cached FName scan) for live `UI_MovieCutscenePlayer_C` and
        // `BP_CinematicManager_C::GetIsCinematicPlaying` so story/intro cutscenes spawned
        // during level load or synchronous RPCs always activate Vote-to-Skip cleanly.
        if let Some(g) = g {
            if self.in_session && self.movie_poll_cooldown_secs <= 0.0 {
                self.movie_poll_cooldown_secs = 0.20;
                let has_live_movie = unsafe { has_mounted_movie_player(g) };
                if has_live_movie {
                    if let Some(ref mut act) = self.active {
                        if act.is_bink {
                            act.seen_live_engine_playback = true;
                        }
                    } else if self.post_skip_movie_suppress_secs <= 0.0 {
                        self.handle_local_cutscene_start(
                            Some(g),
                            "Lutt_OpeningDrive_v04",
                            true,
                            true,
                            true,
                            false,
                            out_msgs,
                        );
                    }
                } else {
                    let finish_bink = self
                        .active
                        .as_ref()
                        .filter(|a| {
                            a.is_bink && a.seen_live_engine_playback && a.playback_time_sec > 0.75
                        })
                        .map(|a| a.seq_name.clone());
                    if let Some(seq) = finish_bink {
                        self.finish_cutscene_locally(Some(g), &seq, out_msgs);
                    }
                }

                // Also detect active `BP_CinematicManager_C` story sequences in playable zones
                // (never on `MainMenu`, where `BP_CinematicManager_C` only plays the menu camera fade-out
                // before `UI_MovieCutscenePlayer_C` (`Lutt_OpeningDrive_v04`) spawns).
                let on_main_menu = self.local_location_id == "Home_Int_MENU"
                    || unsafe { is_on_main_menu_level(g) };
                let playing_cm = if !has_live_movie && !on_main_menu && !self.local_loading {
                    unsafe { find_playing_cinematic_manager(g) }
                } else {
                    None
                };
                let polled_seq = playing_cm.and_then(|cm| unsafe {
                    extract_cutscene_seq_name(g, cm, core::ptr::null_mut())
                });
                self.apply_polled_cinematic_manager_state(
                    Some(g),
                    playing_cm.is_some(),
                    polled_seq.as_deref(),
                    out_msgs,
                );
            }
        }

        let Some(ref mut act) = self.active else {
            return;
        };

        if act.barrier_waiting {
            act.barrier_elapsed_secs += dt;
            if act.barrier_elapsed_secs >= READY_BARRIER_MAX_SECS
                || act.ready_peers.is_superset(&act.expected_peers)
            {
                act.barrier_waiting = false;
                if let Some(g) = g {
                    unsafe { set_active_sequence_paused(g, false) };
                }
            }
            return;
        }

        act.playback_time_sec += dt * act.current_play_rate;

        if self.in_session && self.is_host && !act.is_bink {
            act.clock_broadcast_accum += dt;
            if act.clock_broadcast_accum >= CLOCK_BROADCAST_INTERVAL_SECS {
                act.clock_broadcast_accum = 0.0;
                let time_sec = g
                    .and_then(|g| unsafe { read_active_sequence_time_sec(g) })
                    .unwrap_or(act.playback_time_sec);
                act.playback_time_sec = time_sec;
                out_msgs.push((
                    None,
                    NetMessage::CutsceneClock {
                        seq_name: act.seq_name.clone(),
                        time_sec,
                    },
                ));
            }
        }
    }

    pub fn rpc_relay_npc_voice(
        &mut self,
        npc_class: String,
        line_id: String,
        npc_pos: [f32; 3],
        speaker_is_bean: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        if line_id.trim().is_empty() {
            return Err("line_id must not be empty".to_string());
        }
        if self.is_host && line_id.eq_ignore_ascii_case("seq01_chuck_wowbean") {
            self.pending_chuck_wowbean = true;
        }
        let seq = self.next_voice_seq;
        self.next_voice_seq = self.next_voice_seq.wrapping_add(1).max(1);
        self.voice_lines_sent = self.voice_lines_sent.saturating_add(1);
        if self.in_session {
            out_msgs.push((
                None,
                NetMessage::NpcVoiceLine {
                    location_id: self.local_location_id.clone(),
                    seq,
                    npc_class: npc_class.clone(),
                    speaker_is_bean,
                    peer_id: self.local_peer_id,
                    npc_pos,
                    line_id: line_id.clone(),
                },
            ));
        }
        Ok(serde_json::json!({
            "sent": self.in_session,
            "seq": seq,
            "location_id": self.local_location_id,
            "npc_class": npc_class,
            "line_id": line_id,
            "npc_pos": npc_pos
        }))
    }

    pub fn rpc_trigger_cutscene(
        &mut self,
        g: Option<&EngineGlobals>,
        seq_name: &str,
        skippable: bool,
        is_bink: bool,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        let allowed = is_story_cutscene_allowed(seq_name);
        let ambient = is_ambient_bp_sequence(seq_name);
        let started = self.handle_local_cutscene_start(
            g,
            seq_name,
            is_bink,
            skippable,
            false,
            true,
            out_msgs,
        );
        Ok(serde_json::json!({
            "seq_name": extract_sequence_leaf(seq_name),
            "asset_path": resolve_story_sequence_asset_path(seq_name),
            "allowed": allowed,
            "ambient_bp_sequence": ambient,
            "started": started,
            "seen_live_engine_playback": self.active.as_ref().is_some_and(|a| a.seen_live_engine_playback),
            "barrier_waiting": self.active.as_ref().is_some_and(|a| a.barrier_waiting)
        }))
    }

    pub fn rpc_end_cutscene(
        &mut self,
        g: Option<&EngineGlobals>,
        seq_name: Option<&str>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        let name = seq_name
            .map(str::to_string)
            .or_else(|| self.active.as_ref().map(|a| a.seq_name.clone()))
            .unwrap_or_default();
        self.finish_cutscene_locally(g, &name, out_msgs);
        Ok(serde_json::json!({
            "ended": true,
            "seq_name": name,
            "played_cinematics_count": self.played_cinematics.len()
        }))
    }

    pub fn rpc_sync_cutscene_clock(
        &mut self,
        g: Option<&EngineGlobals>,
        seq_name: Option<&str>,
        time_sec: f32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        let target_seq = seq_name
            .map(str::to_string)
            .or_else(|| self.active.as_ref().map(|a| a.seq_name.clone()))
            .ok_or_else(|| "no active cutscene to sync clock".to_string())?;
        if self.is_host {
            if let Some(ref mut act) = self.active {
                act.playback_time_sec = time_sec;
            }
            if self.in_session {
                out_msgs.push((
                    None,
                    NetMessage::CutsceneClock {
                        seq_name: target_seq.clone(),
                        time_sec,
                    },
                ));
            }
            Ok(serde_json::json!({
                "role": "host",
                "seq_name": target_seq,
                "time_sec": time_sec
            }))
        } else {
            let msg = NetMessage::CutsceneClock {
                seq_name: target_seq.clone(),
                time_sec,
            };
            self.on_net_message(g, HOST_PEER_ID, &msg, out_msgs);
            Ok(serde_json::json!({
                "role": "guest",
                "seq_name": target_seq,
                "time_sec": time_sec,
                "play_rate": self.active.as_ref().map(|a| a.current_play_rate).unwrap_or(1.0)
            }))
        }
    }

    pub fn snapshot(&self) -> CinematicsSyncSnapshot {
        CinematicsSyncSnapshot {
            in_session: self.in_session,
            is_host: self.is_host,
            local_peer_id: self.local_peer_id,
            local_location_id: self.local_location_id.clone(),
            cutscene_active: self.active.is_some(),
            local_personal_scene_active: self.local_personal_scene_active,
            active_seq_name: self.active.as_ref().map(|a| a.seq_name.clone()),
            active_is_bink: self.active.as_ref().is_some_and(|a| a.is_bink),
            active_skippable: self.active.as_ref().is_some_and(|a| a.skippable),
            barrier_waiting: self.active.as_ref().is_some_and(|a| a.barrier_waiting),
            barrier_ready_count: self.active.as_ref().map_or(0, |a| a.ready_peers.len()),
            barrier_expected_count: self.active.as_ref().map_or(0, |a| a.expected_peers.len()),
            playback_time_sec: self.active.as_ref().map_or(0.0, |a| a.playback_time_sec),
            current_play_rate: self.active.as_ref().map_or(1.0, |a| a.current_play_rate),
            executing_consensus_skip: is_executing_consensus_skip(),
            local_interaction_active: self.local_interaction_remaining_secs > 0.0,
            voice_lines_sent: self.voice_lines_sent,
            voice_lines_replayed: self.voice_lines_replayed,
            voice_lines_out_of_range: self.voice_lines_out_of_range,
            remote_post_convo_suppressed: self.remote_post_convo_suppressed,
            cutscenes_started: self.cutscenes_started,
            cutscenes_blocked_blacklist: self.cutscenes_blocked_blacklist,
            ambient_sequences_ignored: self.ambient_sequences_ignored,
            clock_syncs_applied: self.clock_syncs_applied,
            game_paused_during_cutscene: self.game_paused_during_cutscene,
            pause_recoveries: self.pause_recoveries,
            played_cinematics: self.played_cinematics.iter().cloned().collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Live UE 5.4.4 Reflection Helpers (NPC Voice, LevelSequencePlayer, Cinematics)
// ---------------------------------------------------------------------------

#[inline]
fn dist_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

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

unsafe fn extract_fname_param(g: &EngineGlobals, parms: *mut c_void) -> Option<String> {
    if parms.is_null() || !is_readable_range(parms as usize, core::mem::size_of::<FName>()) {
        return None;
    }
    let fnm = *(parms as *const FName);
    if fnm.is_none() {
        return None;
    }
    global_name_pool(g)?.resolve_name(fnm)
}

unsafe fn read_bool_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Option<bool> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*obj).class_private).base, pool, prop)?;
    read_bool_property(obj as *const u8, &info)
}

unsafe fn get_actor_location(g: &EngineGlobals, actor: *mut UObject) -> Option<[f32; 3]> {
    let f = ue_ui::find_fn_on_obj(g, actor, "K2_GetActorLocation")?;
    let mut p = ue_ui::DynParams::new();
    p.call(g, actor, f).ok()?;
    let v = p.read_prop::<FVector>(g, f, "ReturnValue")?;
    Some([v.x as f32, v.y as f32, v.z as f32])
}

struct VoiceComponentOwnerInfo {
    npc_class: String,
    speaker_is_bean: bool,
    is_remote_proxy: bool,
    npc_pos: [f32; 3],
}

unsafe fn read_voice_component_owner_info(
    g: &EngineGlobals,
    voice_comp: *mut UObject,
) -> VoiceComponentOwnerInfo {
    let owner = if let Some(f) = ue_ui::find_fn_on_obj(g, voice_comp, "GetOwner") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, voice_comp, f).is_ok() {
            p.read_prop::<*mut UObject>(g, f, "ReturnValue")
                .filter(|p| !p.is_null())
        } else {
            None
        }
    } else {
        None
    }
    .or_else(|| {
        if !voice_comp.is_null()
            && is_readable_range(voice_comp as usize, core::mem::size_of::<UObject>())
        {
            let outer = (*voice_comp).outer_private;
            if !outer.is_null() && is_readable_range(outer as usize, core::mem::size_of::<UObject>())
            {
                Some(outer)
            } else {
                None
            }
        } else {
            None
        }
    });
    let Some(actor) = owner else {
        return VoiceComponentOwnerInfo {
            npc_class: "Character_Unknown_C".to_string(),
            speaker_is_bean: false,
            is_remote_proxy: false,
            npc_pos: [0.0; 3],
        };
    };
    let cls = object_class_name(g, actor).unwrap_or_else(|| "Character_Unknown_C".to_string());
    let is_bean = cls.contains("HolidayCharacter");
    let is_remote_proxy = if is_bean {
        let local_pawn = ue_ui::get_live_gworld(g)
            .and_then(|w| ue_ui::get_primary_player_controller(g, w))
            .and_then(|pc| {
                ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
                    .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))
            });
        match local_pawn {
            Some(lp) if lp == actor => false,
            Some(_) => true,
            None => ue_ui::read_obj_prop(g, actor, "Controller").is_none(),
        }
    } else {
        false
    };
    let pos = get_actor_location(g, actor).unwrap_or([0.0; 3]);
    VoiceComponentOwnerInfo {
        npc_class: cls,
        speaker_is_bean: is_bean,
        is_remote_proxy,
        npc_pos: pos,
    }
}

/// Replays a spatial NPC or remote-Bean voice line without EVER invoking
/// `ExecutePostConvoActionsFromConfig`.
unsafe fn replay_spatial_npc_voice(
    g: &EngineGlobals,
    npc_class: &str,
    speaker_is_bean: bool,
    npc_pos: [f32; 3],
    line_id: &str,
) -> bool {
    let Ok(line_fname) = fname_from_str(g, line_id, EFindName::Add) else {
        return false;
    };
    let search_class = if speaker_is_bean {
        "BP_HolidayCharacter_C"
    } else {
        npc_class
    };
    let local_pawn = ue_ui::get_live_gworld(g)
        .and_then(|w| ue_ui::get_primary_player_controller(g, w))
        .and_then(|pc| {
            ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
                .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))
        });

    let mut best_comp: Option<*mut UObject> = None;
    let mut best_dist = NPC_MATCH_MAX_DIST_CM;
    for actor in ue_ui::find_live_objects_by_class(g, search_class) {
        if speaker_is_bean && local_pawn == Some(actor) {
            continue;
        }
        let Some(pos) = get_actor_location(g, actor) else {
            continue;
        };
        let d = dist_3d(pos, npc_pos);
        if d <= best_dist {
            if let Some(comp) = ue_ui::read_obj_prop(g, actor, "DialogueComponent") {
                best_dist = d;
                best_comp = Some(comp);
            }
        }
    }

    let Some(comp) = best_comp else {
        return false;
    };
    if read_bool_prop(g, comp, "IsSpeaking").unwrap_or(false)
        || read_bool_prop(g, comp, "InConversation").unwrap_or(false)
    {
        return false;
    }
    let Some(f) = ue_ui::find_fn_on_obj(g, comp, "PlayDialogueFromID") else {
        return false;
    };
    let mut p = ue_ui::DynParams::new();
    let wrote = p.write_prop(g, f, "LineId", line_fname)
        || p.write_prop(g, f, "LineID", line_fname)
        || p.write_prop(g, f, "DialogueID", line_fname)
        || p.write_prop(g, f, "ID", line_fname);
    if !wrote {
        core::ptr::write_unaligned((&mut p as *mut ue_ui::DynParams) as *mut FName, line_fname);
    }
    p.call(g, comp, f).is_ok()
}

/// Extracts the active sequence name from `BP_CinematicManager_C` properties or `PlayCinematicSequence` params.
pub unsafe fn extract_cutscene_seq_name(
    g: &EngineGlobals,
    cm: *mut UObject,
    parms: *mut c_void,
) -> Option<String> {
    let pool = global_name_pool(g)?;
    // 1. Check first UObject* param in `PlayCinematicSequence(ULevelSequence* ...)`
    if !parms.is_null() && is_readable_range(parms as usize, core::mem::size_of::<*mut UObject>()) {
        let maybe_seq = *(parms as *const *mut UObject);
        if !maybe_seq.is_null()
            && is_readable_range(maybe_seq as usize, core::mem::size_of::<UObject>())
        {
            if let Some(name) = pool.resolve_name((*maybe_seq).name_private) {
                if !name.is_empty() && !name.eq_ignore_ascii_case("None") {
                    return Some(name);
                }
            }
        }
    }
    // 2. Fallback: `BP_CinematicManager_C.CurrentSequenceName` (`FName` or `FString`),
    //    or active `ULevelSequence` object reference on `cm` / `CurrentSequencePlayer`.
    if !cm.is_null() && !(*cm).class_private.is_null() {
        if let Some(info) =
            resolve_property_offset(&(*(*cm).class_private).base, pool, "CurrentSequenceName")
        {
            let ptr = (cm as *const u8).add(info.offset);
            if info.element_size == core::mem::size_of::<FName>() as i32 {
                let fnm = *(ptr as *const FName);
                if let Some(s) = pool.resolve_name(fnm) {
                    if !s.is_empty() && !s.eq_ignore_ascii_case("None") {
                        return Some(s);
                    }
                }
            } else if info.element_size == core::mem::size_of::<FString>() as i32 {
                let s = (*(ptr as *const FString)).to_rust_string();
                if !s.is_empty() && !s.eq_ignore_ascii_case("None") {
                    return Some(s);
                }
            }
        }
        for prop in ["CurrentSequence", "CurrentLevelSequence", "CurrentSequenceAsset"] {
            if let Some(seq_obj) = ue_ui::read_obj_prop(g, cm, prop) {
                if let Some(name) = pool.resolve_name((*seq_obj).name_private) {
                    if !name.is_empty() && !name.eq_ignore_ascii_case("None") {
                        return Some(name);
                    }
                }
            }
        }
        if let Some(player) = ue_ui::read_obj_prop(g, cm, "CurrentSequencePlayer") {
            if let Some(seq_obj) = ue_ui::read_obj_prop(g, player, "Sequence") {
                if let Some(name) = pool.resolve_name((*seq_obj).name_private) {
                    if !name.is_empty() && !name.eq_ignore_ascii_case("None") {
                        return Some(name);
                    }
                }
            }
        }
    }
    extract_fname_param(g, parms)
}

unsafe fn has_mounted_movie_player(g: &EngineGlobals) -> bool {
    for movie in ue_ui::find_live_objects_by_class(g, "UI_MovieCutscenePlayer_C") {
        let on_stack = ue_ui::read_obj_prop(g, movie, "OwningStack")
            .and_then(|st| ue_ui::read_obj_prop(g, st, "ActiveStackableWidget"))
            .is_some_and(|active| active == movie);
        let in_vp = ue_ui::find_fn_on_obj(g, movie, "IsInViewport")
            .and_then(|f| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, movie, f).ok()?;
                p.read_prop::<u8>(g, f, "ReturnValue").map(|v| v != 0)
            })
            .unwrap_or(false);
        let has_parent = ue_ui::find_fn_on_obj(g, movie, "GetParent")
            .and_then(|f| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, movie, f).ok()?;
                p.read_prop::<*mut UObject>(g, f, "ReturnValue")
                    .map(|ptr| !ptr.is_null())
            })
            .unwrap_or(false);
        if on_stack || in_vp || has_parent {
            return true;
        }
    }
    false
}

unsafe fn is_on_main_menu_level(g: &EngineGlobals) -> bool {
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    for mgr in ue_ui::find_live_objects_by_class(g, "BP_LevelStreamingManager_C") {
        if let Some(info) =
            resolve_property_offset(&(*(*mgr).class_private).base, pool, "CurrentLevelConfig")
        {
            let ptr = (mgr as *const u8).add(info.offset) as *const FName;
            if is_readable_range(ptr as usize, core::mem::size_of::<FName>()) {
                if let Some(s) = pool.resolve_name(*ptr) {
                    if s.eq_ignore_ascii_case("MainMenu") || s.eq_ignore_ascii_case("Home_Int_MENU") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

unsafe fn find_playing_cinematic_manager(g: &EngineGlobals) -> Option<*mut UObject> {
    for cm in ue_ui::find_live_objects_by_class(g, "BP_CinematicManager_C") {
        if let Some(f) = ue_ui::find_fn_on_obj(g, cm, "GetIsCinematicPlaying") {
            let mut p = ue_ui::DynParams::new();
            if p.call(g, cm, f).is_ok() {
                if let Some(v) = p
                    .read_prop::<u8>(g, f, "Playing")
                    .or_else(|| p.read_prop::<u8>(g, f, "ReturnValue"))
                {
                    if v != 0 {
                        return Some(cm);
                    }
                }
            }
        }
    }
    None
}

unsafe fn is_cinematic_manager_playing(g: &EngineGlobals) -> bool {
    find_playing_cinematic_manager(g).is_some()
}

unsafe fn find_active_sequence_player(g: &EngineGlobals) -> Option<*mut UObject> {
    for cm in ue_ui::find_live_objects_by_class(g, "BP_CinematicManager_C") {
        if let Some(player) = ue_ui::read_obj_prop(g, cm, "CurrentSequencePlayer") {
            return Some(player);
        }
    }
    None
}

unsafe fn set_active_sequence_paused(g: &EngineGlobals, paused: bool) {
    if let Some(player) = find_active_sequence_player(g) {
        let fn_name = if paused { "Pause" } else { "Play" };
        if let Some(f) = ue_ui::find_fn_on_obj(g, player, fn_name) {
            let mut p = ue_ui::DynParams::new();
            let _ = p.call(g, player, f);
        }
    }
}

unsafe fn set_active_sequence_play_rate(g: &EngineGlobals, rate: f32) {
    if let Some(player) = find_active_sequence_player(g) {
        if let Some(f) = ue_ui::find_fn_on_obj(g, player, "SetPlayRate") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_prop(g, f, "PlayRate", rate) || p.write_prop(g, f, "InPlayRate", rate);
            let _ = p.call(g, player, f);
        }
    }
}

unsafe fn read_active_sequence_time_sec(g: &EngineGlobals) -> Option<f32> {
    let player = find_active_sequence_player(g)?;
    let f = ue_ui::find_fn_on_obj(g, player, "GetCurrentTime")?;
    let mut p = ue_ui::DynParams::new();
    p.call(g, player, f).ok()?;
    // `FQualifiedFrameTime`: `FFrameTime (i32 frame, f32 sub)` + `FFrameRate (i32 num, i32 den)`.
    let raw = &p as *const ue_ui::DynParams as *const i32;
    let frame = *raw;
    let sub = *((raw as *const f32).add(1));
    let num = *raw.add(2);
    let den = *raw.add(3);
    if num > 0 && den > 0 {
        Some(((frame as f32) + sub) * (den as f32) / (num as f32))
    } else {
        None
    }
}

/// Starts a story `LS_*` LevelSequence on the local `BP_CinematicManager_C` (Host or Guest)
/// using the exact `.utoc`-verified `/Game/Sequences/...` asset path and verified UE 5.4.4
/// `PlayCinematicSequence(LevelSequence, Settings, Skip, CreateCinematicPawn)` signature.
unsafe fn start_story_sequence_locally(
    g: &EngineGlobals,
    seq_raw: &str,
    skippable: bool,
) -> bool {
    let path = resolve_story_sequence_asset_path(seq_raw);
    let mut seq_obj = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &path,
        false,
    );
    if seq_obj.is_null() {
        seq_obj = static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), &path);
    }
    if seq_obj.is_null() {
        return false;
    }
    for cm in ue_ui::find_live_objects_by_class(g, "BP_CinematicManager_C") {
        if let Some(f) = ue_ui::find_fn_on_obj(g, cm, "PlayCinematicSequence") {
            let mut p = ue_ui::DynParams::new();
            let wrote_seq = p.write_prop(g, f, "LevelSequence", seq_obj)
                || p.write_prop(g, f, "Sequence", seq_obj);
            if !wrote_seq {
                continue;
            }
            // Write `Settings.Skippable` (first bool in `Struct_CinematicSettings`, 24B @ offset 8).
            let mut settings_buf = [0u8; 24];
            settings_buf[0] = u8::from(skippable);
            let _ = p.write_prop(g, f, "Settings", settings_buf);
            let _ = p.write_bool(g, f, "Skip", false);
            let _ = p.write_bool(g, f, "CreateCinematicPawn", false);
            let ok = with_mod_call_guard(|| p.call(g, cm, f).is_ok());
            if ok {
                return true;
            }
        }
    }
    false
}

unsafe fn mark_has_played_cinematic(g: &EngineGlobals, seq_leaf: &str) {
    for gi in ue_ui::find_live_objects_by_class(g, "GameInstance_LUTT_C") {
        let Some(save) = ue_ui::read_obj_prop(g, gi, "CurrentUserSave") else {
            continue;
        };
        let Some(f) = ue_ui::find_fn_on_obj(g, save, "MarkHasPlayedCinematic") else {
            continue;
        };
        let mut p = ue_ui::DynParams::new();
        let mut wrote = false;
        if let Ok(fnm) = fname_from_str(g, seq_leaf, EFindName::Add) {
            for pname in ["CinematicName", "SequenceName", "Name", "Cinematic"] {
                if p.write_prop(g, f, pname, fnm) {
                    wrote = true;
                    break;
                }
            }
        }
        let _tmp = if !wrote {
            let s = UeFString::from_str(FMemory::from_globals(g), seq_leaf).ok();
            if let Some(ref ues) = s {
                for pname in ["CinematicName", "SequenceName", "Name", "Cinematic"] {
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
        if wrote {
            let _ = p.call(g, save, f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_blacklist_and_ambient_bp_sequences_never_lock() {
        let mut mgr = CinematicsSyncManager::default();
        let mut msgs = Vec::new();
        mgr.set_session(true, true, HOST_PEER_ID, None);
        mgr.set_zone_context(None, "Suburb01", true, vec![0, 1], Some([0.0, 0.0, 0.0]));

        // Blacklisted inactive/cinema/snoring & ambient BPSequences must NEVER start/broadcast.
        for blocked in [
            "LS_Inactive_Suburb01",
            "CinemaLoop_Midtown01",
            "Seq_Snoring",
            "LS_MainMenu_Continue",
            "Sequence_Bathroom",
            "Sequence_Sledding",
            "Skating01",
            "/Game/Blueprints/BPSequences/Sequence_Sledding.Sequence_Sledding",
        ] {
            let res = mgr
                .rpc_trigger_cutscene(None, blocked, true, false, &mut msgs)
                .unwrap();
            assert_eq!(res["started"], false, "{blocked} must NOT trigger cutscene sync");
            assert!(!mgr.is_cutscene_active());
        }
        assert!(msgs.is_empty());
        assert!(mgr.snapshot().ambient_sequences_ignored >= 4);
        assert!(mgr.snapshot().cutscenes_blocked_blacklist >= 4);

        // Real story LS_* starts & enters 800ms Ready Barrier when 2 peers in zone.
        let res = mgr
            .rpc_trigger_cutscene(None, "LS_Suburb01Intro", true, false, &mut msgs)
            .unwrap();
        assert_eq!(res["started"], true);
        assert_eq!(res["barrier_waiting"], true);
        assert!(msgs.iter().any(|(_, m)| matches!(
            m,
            NetMessage::CutsceneStart { seq_name, .. } if seq_name == "LS_Suburb01Intro"
        )));
    }

    #[test]
    fn ready_barrier_releases_on_peer_ready_or_800ms_timeout_and_wwise_drift_policy_holds() {
        let mut host = CinematicsSyncManager::default();
        let mut guest = CinematicsSyncManager::default();
        let mut h_msgs = Vec::new();
        let mut g_msgs = Vec::new();

        host.set_session(true, true, HOST_PEER_ID, None);
        guest.set_session(true, false, 1, None);
        host.set_zone_context(None, "TutHome", true, vec![0, 1], Some([0.0, 0.0, 0.0]));
        guest.set_zone_context(None, "TutHome", true, vec![0, 1], Some([100.0, 0.0, 0.0]));

        host.rpc_trigger_cutscene(None, "LS_01a_ArrivingHome", true, false, &mut h_msgs)
            .unwrap();
        assert!(host.snapshot().barrier_waiting);

        // Deliver CutsceneStart to Guest -> Guest sends CutsceneReady immediately.
        for (_, m) in h_msgs.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, &m, &mut g_msgs);
        }
        assert!(guest.is_cutscene_active());
        assert!(g_msgs.iter().any(|(_, m)| matches!(m, NetMessage::CutsceneReady { peer_id: 1, .. })));

        // Deliver CutsceneReady back to Host -> Ready Barrier releases immediately!
        for (_, m) in g_msgs.drain(..) {
            host.on_net_message(None, 1, &m, &mut h_msgs);
        }
        assert!(!host.snapshot().barrier_waiting);

        // Wwise dialogue sequence drift stays strictly within +-4% (0.96..=1.04).
        assert_eq!(compute_play_rate_for_drift("LS_01a_ArrivingHome", 0.02), 1.0);
        let rate_pos = compute_play_rate_for_drift("LS_01a_ArrivingHome", 1.5);
        assert!((0.96..=1.04).contains(&rate_pos) && rate_pos > 1.0);
        let rate_neg = compute_play_rate_for_drift("LS_01a_ArrivingHome", -2.5);
        assert!((0.96..=1.04).contains(&rate_neg) && rate_neg < 1.0);

        // Non-dialogue camera move allows gentle 0.95..=1.05.
        let cam_rate = compute_play_rate_for_drift("LS_01_CamMoveFromBarn", 1.5);
        assert!((0.95..=1.05).contains(&cam_rate) && cam_rate > 1.04);

        // 800ms timeout releases barrier even if peer disconnects/stalls.
        host.rpc_end_cutscene(None, None, &mut h_msgs).unwrap();
        host.rpc_trigger_cutscene(None, "LS_Tower", true, false, &mut h_msgs)
            .unwrap();
        assert!(host.snapshot().barrier_waiting);
        host.tick(None, 0.85, &mut h_msgs);
        assert!(!host.snapshot().barrier_waiting);
    }

    #[test]
    fn spatial_npc_voice_relay_enforces_1500cm_radius_and_dedup() {
        let mut guest = CinematicsSyncManager::default();
        let mut msgs = Vec::new();
        guest.set_session(true, false, 1, None);
        guest.set_zone_context(None, "TutHome", true, vec![0, 1], Some([0.0, 0.0, 0.0]));

        // Within 1500cm -> replayed.
        let near = NetMessage::NpcVoiceLine {
            location_id: "TutHome".to_string(),
            seq: 1,
            npc_class: "Character_Chuck_C".to_string(),
            speaker_is_bean: false,
            peer_id: HOST_PEER_ID,
            npc_pos: [600.0, 0.0, 0.0],
            line_id: "seq01_chuck_hi".to_string(),
        };
        guest.on_net_message(None, HOST_PEER_ID, &near, &mut msgs);
        assert_eq!(guest.snapshot().voice_lines_replayed, 1);

        // Duplicate seq -> ignored.
        guest.on_net_message(None, HOST_PEER_ID, &near, &mut msgs);
        assert_eq!(guest.snapshot().voice_lines_replayed, 1);

        // Outside 1500cm -> rejected as out of range.
        let far = NetMessage::NpcVoiceLine {
            location_id: "TutHome".to_string(),
            seq: 2,
            npc_class: "Character_Chuck_C".to_string(),
            speaker_is_bean: false,
            peer_id: HOST_PEER_ID,
            npc_pos: [2200.0, 0.0, 0.0],
            line_id: "seq01_chuck_far".to_string(),
        };
        guest.on_net_message(None, HOST_PEER_ID, &far, &mut msgs);
        assert_eq!(guest.snapshot().voice_lines_replayed, 1);
        assert_eq!(guest.snapshot().voice_lines_out_of_range, 1);
    }

    #[test]
    fn story_sequence_asset_paths_and_rpc_cutscene_survives_past_075s_for_consensus_skip() {
        assert_eq!(
            resolve_story_sequence_asset_path("LS_Suburb01Intro"),
            "/Game/Sequences/04_Suburb01Intro/LS_Suburb01Intro.LS_Suburb01Intro"
        );
        assert_eq!(
            resolve_story_sequence_asset_path("LS_01a_ArrivingHome"),
            "/Game/Sequences/01_BarnTutorial/LS_01a_ArrivingHome.LS_01a_ArrivingHome"
        );
        assert_eq!(
            resolve_story_sequence_asset_path("LS_TowerIntro"),
            "/Game/Sequences/10_TowerIntro/LS_TowerIntro.LS_TowerIntro"
        );

        let mut host = CinematicsSyncManager::default();
        let mut h_msgs = Vec::new();
        host.set_session(true, true, HOST_PEER_ID, None);
        host.set_zone_context(None, "Suburb01", true, vec![0, 1], Some([0.0, 0.0, 0.0]));

        let res = host
            .rpc_trigger_cutscene(None, "LS_Suburb01Intro", true, false, &mut h_msgs)
            .unwrap();
        assert_eq!(res["started"], true);
        assert!(host.is_cutscene_active());

        // Release Ready Barrier & advance well past 0.75s without live engine playback:
        // Host MUST NOT auto-abort with CutsceneEnded before peers cast 2/2 skip votes!
        host.on_net_message(
            None,
            1,
            &NetMessage::CutsceneReady {
                peer_id: 1,
                seq_name: "LS_Suburb01Intro".to_string(),
            },
            &mut h_msgs,
        );
        h_msgs.clear();
        for _ in 0..10 {
            host.tick(None, 0.25, &mut h_msgs);
        }
        assert!(host.is_cutscene_active());
        assert!(
            !h_msgs.iter().any(|(_, m)| matches!(m, NetMessage::CutsceneEnded { .. })),
            "RPC-triggered cutscene must NOT prematurely broadcast CutsceneEnded at 0.75s"
        );

        // Entering Loading state immediately ends story cutscene & emits EndVote so vote HUD never bleeds.
        let _ = host.take_ui_commands();
        host.set_zone_context(None, "Suburb01", false, vec![], Some([0.0, 0.0, 0.0]));
        assert!(!host.is_cutscene_active());
        assert_eq!(host.take_ui_commands(), vec![CutsceneUiCommand::EndVote]);
        assert!(host.sequence_unpauses() >= 1);
    }

    #[test]
    fn classify_polled_cinematic_routes_story_personal_ambient_and_unknown() {
        assert_eq!(
            classify_polled_cinematic(Some("LS_Suburb01Intro")),
            PolledCinematicAction::StartShared("LS_Suburb01Intro".to_string())
        );
        assert_eq!(
            classify_polled_cinematic(Some("LS_01_CamMoveFromBarn")),
            PolledCinematicAction::StartShared("LS_01_CamMoveFromBarn".to_string())
        );
        assert_eq!(
            classify_polled_cinematic(Some(
                "/Game/Sequences/10_TowerIntro/LS_TowerIntro.LS_TowerIntro"
            )),
            PolledCinematicAction::StartShared(
                "/Game/Sequences/10_TowerIntro/LS_TowerIntro.LS_TowerIntro".to_string()
            )
        );

        assert_eq!(
            classify_polled_cinematic(Some("Sequence_Bathroom")),
            PolledCinematicAction::IgnoreAmbient
        );
        assert_eq!(
            classify_polled_cinematic(Some("Skating01")),
            PolledCinematicAction::IgnoreAmbient
        );
        assert_eq!(
            classify_polled_cinematic(Some(
                "/Game/Blueprints/BPSequences/Sequence_Sledding.Sequence_Sledding"
            )),
            PolledCinematicAction::IgnoreAmbient
        );

        for personal_or_unknown in [
            Some("LS_NoraIntro"),
            Some("NoraShopTutorial"),
            Some("LS_BellflowerHardwareIntro"),
            Some("BellflowerTutorial"),
            Some("LS_StoryCutscene"),
            Some("LS_Unknown"),
            Some(""),
            Some("   "),
            None,
        ] {
            assert_eq!(
                classify_polled_cinematic(personal_or_unknown),
                PolledCinematicAction::LocalPersonalOnly,
                "expected LocalPersonalOnly for {personal_or_unknown:?}"
            );
        }
    }

    #[test]
    fn polled_personal_and_unknown_scenes_hide_proxies_without_broadcasting_cutscene_start() {
        let mut host = CinematicsSyncManager::default();
        let mut msgs = Vec::new();
        host.set_session(true, true, HOST_PEER_ID, None);
        host.set_zone_context(None, "Suburb01", true, vec![0, 1], Some([0.0; 3]));

        // Nora on Suburb01, Bellflower on Midtown, synthetic LS_StoryCutscene, and unknown/None:
        // all must hide local proxies (`should_hide_proxies() == true`), keep `is_cutscene_active() == false`,
        // emit ZERO `CutsceneStart` messages, and clear cleanly when playback ends.
        for (zone, seq) in [
            ("Suburb01", Some("LS_NoraIntro")),
            ("Midtown", Some("LS_BellflowerHardwareIntro")),
            ("Midtown", Some("LS_StoryCutscene")),
            ("Suburb01", None),
            ("Midtown", Some("")),
        ] {
            host.set_zone_context(None, zone, true, vec![0, 1], Some([0.0; 3]));
            msgs.clear();

            host.apply_polled_cinematic_manager_state(None, true, seq, &mut msgs);
            assert!(
                host.is_local_personal_scene_active(),
                "personal flag must activate for zone={zone} seq={seq:?}"
            );
            assert!(
                host.should_hide_proxies(),
                "proxies must hide locally for zone={zone} seq={seq:?}"
            );
            assert!(
                !host.is_cutscene_active(),
                "shared cutscene must stay inactive for zone={zone} seq={seq:?}"
            );
            assert!(
                !msgs
                    .iter()
                    .any(|(_, m)| matches!(m, NetMessage::CutsceneStart { .. })),
                "must NEVER broadcast CutsceneStart for zone={zone} seq={seq:?}"
            );

            // Playback ends -> immediately un-hides proxies.
            host.apply_polled_cinematic_manager_state(None, false, None, &mut msgs);
            assert!(!host.is_local_personal_scene_active());
            assert!(!host.should_hide_proxies());
        }

        // Ambient BPSequence observed on poll: do NOT hide proxies and do NOT broadcast.
        msgs.clear();
        host.apply_polled_cinematic_manager_state(None, true, Some("Sequence_Sledding"), &mut msgs);
        assert!(!host.is_local_personal_scene_active());
        assert!(!host.should_hide_proxies());
        assert!(!host.is_cutscene_active());
        assert!(msgs.is_empty());

        // Local tutorial prompt via handle_local_cutscene_start sets local_personal_scene_active
        // without broadcasting CutsceneStart, and zone change / session stop resets it.
        let res = host
            .rpc_trigger_cutscene(None, "LS_NoraIntro", true, false, &mut msgs)
            .unwrap();
        assert_eq!(res["started"], false);
        assert!(host.is_local_personal_scene_active());
        assert!(host.should_hide_proxies());
        assert!(!host.is_cutscene_active());
        assert!(msgs.is_empty());

        host.set_zone_context(None, "Park01", true, vec![0, 1], Some([0.0; 3]));
        assert!(!host.is_local_personal_scene_active());
        assert!(!host.should_hide_proxies());

        // Verified story sequence observed on poll DOES start shared cutscene & broadcast once.
        host.set_zone_context(None, "Suburb01", true, vec![0, 1], Some([0.0; 3]));
        host.apply_polled_cinematic_manager_state(
            None,
            true,
            Some("LS_Suburb01Intro"),
            &mut msgs,
        );
        assert!(host.is_cutscene_active());
        assert!(host.should_hide_proxies());
        assert!(!host.is_local_personal_scene_active());
        assert!(msgs.iter().any(|(_, m)| matches!(
            m,
            NetMessage::CutsceneStart { seq_name, .. } if seq_name == "LS_Suburb01Intro"
        )));
    }

    #[test]
    fn voice_relay_guard_blocks_remote_proxy_and_unprompted_greetings() {
        assert!(!should_relay_dialogue_voice_line(
            0.0,
            false,
            false,
            "seq01_chuck_hi"
        ));
        assert!(!should_relay_dialogue_voice_line(
            -1.0,
            false,
            true,
            "seq01_bean_reply"
        ));
        assert!(!should_relay_dialogue_voice_line(
            10.0,
            true,
            true,
            "seq01_bean_reply"
        ));
        assert!(!should_relay_dialogue_voice_line(
            10.0,
            false,
            true,
            "BeanHi"
        ));
        assert!(!should_relay_dialogue_voice_line(
            10.0,
            false,
            true,
            "VO_bean_hi_01"
        ));
        assert!(!should_relay_dialogue_voice_line(10.0, false, false, "   "));
        assert!(should_relay_dialogue_voice_line(
            10.0,
            false,
            false,
            "seq01_chuck_hi"
        ));
        assert!(should_relay_dialogue_voice_line(
            10.0,
            false,
            true,
            "seq01_bean_reply"
        ));
    }

    #[test]
    fn new_game_cutscene_includes_connected_peers_before_remote_settles() {
        let mut host = CinematicsSyncManager::default();
        let mut msgs = Vec::new();
        host.set_session(true, true, HOST_PEER_ID, None);
        host.set_connected_peers(vec![1]);
        // Only Host (peer 0) is settled in TutHome while Guest (peer 1) is still finishing load.
        host.set_zone_context(None, "TutHome", true, vec![0], Some([0.0; 3]));

        host.apply_polled_cinematic_manager_state(
            None,
            true,
            Some("LS_01a_ArrivingHome"),
            &mut msgs,
        );
        let ui_cmds = host.take_ui_commands();
        assert!(ui_cmds.iter().any(|c| matches!(
            c,
            CutsceneUiCommand::StartVote { seq_name, eligible_peers, .. }
                if seq_name == "LS_01a_ArrivingHome" && eligible_peers == &vec![0, 1]
        )));

        // Late-arriving peer 2 signaling CutsceneReady merges cleanly into eligible_peers.
        host.on_net_message(
            None,
            2,
            &NetMessage::CutsceneReady {
                peer_id: 2,
                seq_name: "LS_01a_ArrivingHome".to_string(),
            },
            &mut msgs,
        );
        let merge_cmds = host.take_ui_commands();
        assert!(merge_cmds.iter().any(|c| matches!(
            c,
            CutsceneUiCommand::StartVote { eligible_peers, .. }
                if eligible_peers == &vec![0, 1, 2]
        )));
    }
}
