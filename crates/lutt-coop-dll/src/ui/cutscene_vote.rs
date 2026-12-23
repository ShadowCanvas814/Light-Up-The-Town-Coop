//! Native Cutscene Vote-to-Skip Overlay (`UI_SkipCutsceneOverlay_C` & `UI_MovieCutscenePlayer_C`)
//! backed by `lutt_protocol::cutscene_vote::CutsceneVoteFsm`.

use core::ffi::c_void;

use lutt_protocol::cutscene_vote::{CutsceneVoteFsm, VoteDecision};
use lutt_protocol::messages::{CutsceneSkipMode, NetMessage};
use lutt_protocol::{PeerId, HOST_PEER_ID};
use lutt_ue5::{
    global_name_pool, slate_visibility, text_justify, EngineGlobals, FWeakObjectPtr, UObject,
};
use serde::Serialize;

use crate::sync::cinematics::{
    extract_cutscene_seq_name, is_executing_consensus_skip, set_executing_consensus_skip,
};
use crate::ui::registry::{
    color_amber, color_coral, color_mint, ue_ui, COLOR_PILL_INACTIVE,
    COLOR_TEXT_STARLIGHT, COLOR_TEXT_WARM_GOLD, COLOR_TWILIGHT_CARD, COOP_FNAME_IDS,
    PATH_MAT_BORDER_TEXTBG, PATH_SKIP_CUTSCENE_OVERLAY, SFX_POP,
};

pub const MAX_VOTE_PIPS: usize = 8;
/// Minimum interval (seconds) between `GUObjectArray` rescans for `UI_SkipCutsceneOverlay_C`
/// when cached weak pointers are empty.
pub const OVERLAY_SCAN_INTERVAL_SECS: f32 = 0.5;

/// Returns `true` when `seq_name` refers to a Bink video cutscene (`UI_MovieCutscenePlayer_C`)
/// rather than a `BP_CinematicManager_C` `ULevelSequence`.
pub fn is_bink_movie_sequence(seq_name: &str) -> bool {
    let leaf = crate::sync::cinematics::extract_sequence_leaf(seq_name);
    let check = if leaf.is_empty() {
        seq_name.trim()
    } else {
        leaf
    };
    check.starts_with("Lutt_OpeningDrive") || check.ends_with("_Bnk")
}

/// Inputs for the `UE-223753` native-skip safety guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeSkipGuardInput {
    /// `Some(true)` = active Bink movie, `Some(false)` = active LevelSequence, `None` = no active skip target.
    pub active_seq_is_bink: Option<bool>,
    /// Live result of `BP_CinematicManager_C::GetIsCinematicPlaying()`.
    pub cinematic_manager_playing: bool,
    /// Live result of `CurrentSequencePlayer::IsPlaying()` (false on final-frame teardown).
    pub sequence_player_playing: bool,
    /// True only if a live `UI_MovieCutscenePlayer_C` passes `is_movie_player_visible()`.
    pub has_visible_movie_player: bool,
    /// True if a level transition / loading screen is currently active.
    pub loading_screen: bool,
}

/// Guarded actions permitted during `execute_native_skip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeSkipDecision {
    pub invoke_cinematic_skip: bool,
    pub close_visible_movie_players: bool,
    pub invoke_opening_cutscene_finished: bool,
}

/// Pure, unit-testable `UE-223753` guard ensuring:
/// 1. `BP_CinematicManager_C::SkipCutscene` is ONLY invoked for an active non-Bink sequence while
///    `GetIsCinematicPlaying() == true` AND the sequence player is still actively playing (never
///    post-`OnFinished` or on final-frame teardown).
/// 2. `UI_MovieCutscenePlayer_C` teardown + `W_MainMenu_C::OpeningCutsceneFinished()` ONLY fire
///    when an active Bink cutscene has a genuinely visible movie widget (never for un-GC'd stale
///    Bink widgets during later `LS_*` story cutscenes).
pub const fn decide_native_skip_targets(input: NativeSkipGuardInput) -> NativeSkipDecision {
    if input.loading_screen {
        return NativeSkipDecision {
            invoke_cinematic_skip: false,
            close_visible_movie_players: false,
            invoke_opening_cutscene_finished: false,
        };
    }
    let invoke_cinematic_skip = matches!(input.active_seq_is_bink, Some(false))
        && input.cinematic_manager_playing
        && input.sequence_player_playing;
    let close_visible_movie_players =
        matches!(input.active_seq_is_bink, Some(true)) && input.has_visible_movie_player;
    NativeSkipDecision {
        invoke_cinematic_skip,
        close_visible_movie_players,
        invoke_opening_cutscene_finished: close_visible_movie_players,
    }
}

/// Returns `true` iff a `UUserWidget` is currently attached to the viewport or a parent widget
/// (`IsInViewport() || GetParent() != null`), filtering out detached un-GC'd widgets after
/// `RemoveFromParent()`.
unsafe fn is_widget_mounted_in_viewport_or_parent(
    g: &EngineGlobals,
    widget: *mut UObject,
) -> bool {
    if widget.is_null() {
        return false;
    }
    let in_vp = ue_ui::find_fn_on_obj(g, widget, "IsInViewport")
        .and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, widget, f).ok()?;
            p.read_prop::<u8>(g, f, "ReturnValue").map(|v| v != 0)
        })
        .unwrap_or(false);
    if in_vp {
        return true;
    }
    ue_ui::find_fn_on_obj(g, widget, "GetParent")
        .and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, widget, f).ok()?;
            p.read_prop::<*mut UObject>(g, f, "ReturnValue")
                .map(|ptr| !ptr.is_null())
        })
        .unwrap_or(false)
}

/// Returns `true` iff a live `UI_MovieCutscenePlayer_C` widget is actually mounted/visible
/// (`OwningStack.ActiveStackableWidget == movie || IsInViewport() || GetParent() != null`),
/// filtering out un-GC'd stale Bink widgets from earlier in the session.
pub unsafe fn is_movie_player_visible(g: &EngineGlobals, movie: *mut UObject) -> bool {
    if movie.is_null() {
        return false;
    }
    let on_stack = ue_ui::read_obj_prop(g, movie, "OwningStack")
        .and_then(|st| ue_ui::read_obj_prop(g, st, "ActiveStackableWidget"))
        .is_some_and(|active| active == movie);
    if on_stack {
        return true;
    }
    is_widget_mounted_in_viewport_or_parent(g, movie)
}

unsafe fn is_cinematic_manager_playing(g: &EngineGlobals, cm: *mut UObject) -> bool {
    let Some(f) = ue_ui::find_fn_on_obj(g, cm, "GetIsCinematicPlaying") else {
        return false;
    };
    let mut p = ue_ui::DynParams::new();
    if p.call(g, cm, f).is_err() {
        return false;
    }
    p.read_prop::<u8>(g, f, "Playing")
        .or_else(|| p.read_prop::<u8>(g, f, "ReturnValue"))
        .is_some_and(|v| v != 0)
}

unsafe fn is_sequence_player_still_playing(g: &EngineGlobals, cm: *mut UObject) -> bool {
    let Some(player) = ue_ui::read_obj_prop(g, cm, "CurrentSequencePlayer") else {
        // Sequence player already tore down on final frame (`UE-223753`).
        return false;
    };
    let Some(f) = ue_ui::find_fn_on_obj(g, player, "IsPlaying") else {
        return true;
    };
    let mut p = ue_ui::DynParams::new();
    if p.call(g, player, f).is_err() {
        return false;
    }
    p.read_prop::<u8>(g, f, "ReturnValue")
        .is_some_and(|v| v != 0)
}

#[derive(Debug, Clone, Serialize)]
pub struct VotePipView {
    pub peer_id: PeerId,
    pub voted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CutsceneVoteSnapshot {
    pub active: bool,
    pub seq_name: Option<String>,
    pub mode: CutsceneSkipMode,
    pub local_peer: PeerId,
    pub votes_cast: usize,
    pub votes_required: u8,
    pub local_voted: bool,
    pub hold_text: String,
    pub to_skip_text: String,
    pub pill_text: String,
    pub pips: Vec<VotePipView>,
    pub overlay_mounted: bool,
    pub native_overlays_updated: u64,
    pub suppressed_skips: u64,
    pub commits_count: u64,
}

#[derive(Debug, Clone)]
pub enum CutsceneVoteSideEffect {
    SendNet(NetMessage),
    ShowToast(String),
    ExecuteNativeSkip,
}

pub struct CutsceneVoteController {
    fsm: CutsceneVoteFsm,
    local_peer: PeerId,
    host_peer: PeerId,
    eligible_ordered: Vec<PeerId>,
    commit_passthrough: bool,
    pending_skip_seq: Option<String>,
    paused: bool,
    force_pill_preview: bool,
    native_overlays_updated: u64,
    suppressed_skips: u64,
    commits_count: u64,
    pill_root: FWeakObjectPtr,
    pill_title: FWeakObjectPtr,
    pill_subtitle: FWeakObjectPtr,
    pill_pips: Vec<FWeakObjectPtr>,
    cached_overlays: Vec<FWeakObjectPtr>,
    spawned_native_overlay: FWeakObjectPtr,
    overlay_scan_cooldown_secs: f32,
    last_overlay_render_key: Option<(String, String, bool, bool)>,
}

impl Default for CutsceneVoteController {
    fn default() -> Self {
        Self {
            fsm: CutsceneVoteFsm::default(),
            local_peer: HOST_PEER_ID,
            host_peer: HOST_PEER_ID,
            eligible_ordered: Vec::new(),
            commit_passthrough: false,
            pending_skip_seq: None,
            paused: false,
            force_pill_preview: false,
            native_overlays_updated: 0,
            suppressed_skips: 0,
            commits_count: 0,
            pill_root: FWeakObjectPtr::INVALID,
            pill_title: FWeakObjectPtr::INVALID,
            pill_subtitle: FWeakObjectPtr::INVALID,
            pill_pips: Vec::new(),
            cached_overlays: Vec::new(),
            spawned_native_overlay: FWeakObjectPtr::INVALID,
            overlay_scan_cooldown_secs: 0.0,
            last_overlay_render_key: None,
        }
    }
}

impl CutsceneVoteController {
    pub fn is_active(&self) -> bool {
        self.fsm.is_active()
    }

    pub fn mode(&self) -> CutsceneSkipMode {
        self.fsm.mode()
    }

    pub fn local_peer(&self) -> PeerId {
        self.local_peer
    }

    pub fn host_peer(&self) -> PeerId {
        self.host_peer
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.last_overlay_render_key = None;
    }

    pub fn set_local_peer(&mut self, peer_id: PeerId) {
        self.local_peer = peer_id;
    }

    pub fn set_host_peer(&mut self, host_peer: PeerId) {
        self.host_peer = host_peer;
        let _ = self.fsm.set_host_peer(host_peer);
        self.last_overlay_render_key = None;
    }

    /// Reconciles active cutscene vote ownership & consensus across Steam Lobby Host Migration
    /// (including chained `Host A -> Host B -> Host C` migrations).
    ///
    /// - `new_host_peer`: authoritative host PeerId after migration.
    /// - `is_local_host`: whether this client is now the authoritative host.
    /// - `departed_host`: optional crashed previous host PeerId to evict from eligibility.
    /// - `remap_local_to_new_host`: when transport reassigns the promoted host's `PeerId` to
    ///   `HOST_PEER_ID` (`0`), preserves the local player's prior vote under `new_host_peer`.
    pub fn migrate_host(
        &mut self,
        new_host_peer: PeerId,
        is_local_host: bool,
        departed_host: Option<PeerId>,
        remap_local_to_new_host: bool,
    ) -> (VoteDecision, Vec<CutsceneVoteSideEffect>) {
        let old_local = self.local_peer;
        if is_local_host {
            self.local_peer = new_host_peer;
        }
        self.host_peer = new_host_peer;
        let _ = self.fsm.set_host_peer(new_host_peer);
        self.last_overlay_render_key = None;

        if !self.fsm.is_active() {
            return (VoteDecision::Ignored, Vec::new());
        }

        let seq_name = self.fsm.active_seq().unwrap_or_default().to_string();
        let mode = self.fsm.mode();
        let old_voters = self.fsm.voter_peers();
        let mut next_eligible = self.eligible_ordered.clone();
        if let Some(dead) = departed_host {
            if dead != new_host_peer || remap_local_to_new_host {
                next_eligible.retain(|&p| p != dead);
            }
        }
        let mut next_voters: Vec<PeerId> = old_voters
            .into_iter()
            .filter(|&p| departed_host != Some(p) || (p == old_local && !remap_local_to_new_host))
            .collect();

        if remap_local_to_new_host && is_local_host && old_local != new_host_peer {
            next_eligible.retain(|&p| p != old_local);
            let local_voted = next_voters.contains(&old_local);
            next_voters.retain(|&p| p != old_local && p != new_host_peer);
            if local_voted {
                next_voters.push(new_host_peer);
            }
        }

        if !next_eligible.contains(&new_host_peer) {
            next_eligible.push(new_host_peer);
        }
        if !next_eligible.contains(&self.local_peer) {
            next_eligible.push(self.local_peer);
        }
        next_eligible.sort_unstable();
        next_eligible.dedup();
        next_voters.retain(|p| next_eligible.contains(p));
        next_voters.sort_unstable();
        next_voters.dedup();

        // Rebuild FSM with updated host & surviving eligible peers, then replay preserved votes.
        let mut new_fsm = CutsceneVoteFsm::new(mode, new_host_peer);
        if !new_fsm.start(seq_name.clone(), true, next_eligible.iter().copied()) {
            self.end();
            return (VoteDecision::Ignored, Vec::new());
        }
        let mut decision = VoteDecision::Pending {
            votes_cast: 0,
            votes_required: new_fsm.required_votes(),
        };
        for v in next_voters {
            if mode == CutsceneSkipMode::HostOnly && v != new_host_peer {
                continue;
            }
            decision = new_fsm.cast_vote(v, true);
            if matches!(decision, VoteDecision::Commit { .. }) {
                break;
            }
        }
        self.fsm = new_fsm;
        self.eligible_ordered = next_eligible;

        let mut effects = Vec::new();
        if !is_local_host {
            return (decision, effects);
        }
        match &decision {
            VoteDecision::Pending {
                votes_cast,
                votes_required,
            } => {
                effects.push(CutsceneVoteSideEffect::SendNet(
                    NetMessage::CutsceneSkipVoteUpdate {
                        seq_name,
                        votes_cast: *votes_cast,
                        votes_required: *votes_required,
                        voter_peers: self.fsm.voter_peers(),
                    },
                ));
                effects.push(CutsceneVoteSideEffect::ShowToast(format!(
                    "Skip Vote: {votes_cast} / {votes_required}"
                )));
            }
            VoteDecision::Commit { seq_name } => {
                self.commits_count = self.commits_count.saturating_add(1);
                self.commit_passthrough = true;
                self.pending_skip_seq = Some(seq_name.clone());
                effects.push(CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipCommit {
                    seq_name: seq_name.clone(),
                }));
                effects.push(CutsceneVoteSideEffect::ShowToast(
                    "Cutscene skip approved!".to_string(),
                ));
                effects.push(CutsceneVoteSideEffect::ExecuteNativeSkip);
            }
            VoteDecision::Ignored | VoteDecision::HostOnlyDenied => {}
        }
        (decision, effects)
    }

    #[inline]
    fn is_authoritative_host(&self) -> bool {
        self.local_peer == self.host_peer
    }

    pub fn start(
        &mut self,
        seq_name: impl Into<String>,
        skippable: bool,
        eligible_peers: Vec<PeerId>,
        show_pill: bool,
    ) -> bool {
        let raw_name = seq_name.into();
        let leaf = crate::sync::cinematics::extract_sequence_leaf(&raw_name);
        let canonical = if leaf.is_empty() {
            raw_name.clone()
        } else {
            leaf.to_string()
        };
        let mut ordered = eligible_peers;
        ordered.sort_unstable();
        ordered.dedup();
        if ordered.is_empty() {
            ordered.push(self.local_peer);
        }

        // Idempotent for an already-active vote on the same cutscene: NEVER wipe arrived votes!
        if self.fsm.is_active() {
            let active_leaf = self
                .fsm
                .active_seq()
                .map(crate::sync::cinematics::extract_sequence_leaf)
                .unwrap_or("");
            if active_leaf.eq_ignore_ascii_case(&canonical) {
                self.fsm.merge_eligible_peers(ordered.iter().copied());
                for p in ordered {
                    if !self.eligible_ordered.contains(&p) {
                        self.eligible_ordered.push(p);
                    }
                }
                self.eligible_ordered.sort_unstable();
                self.eligible_ordered.dedup();
                if show_pill {
                    self.force_pill_preview = true;
                }
                self.last_overlay_render_key = None;
                return true;
            }
        }

        let started = self.fsm.start(canonical, skippable, ordered.iter().copied());
        if started {
            self.eligible_ordered = ordered;
            self.commit_passthrough = false;
            self.pending_skip_seq = None;
            self.force_pill_preview = show_pill;
            self.cached_overlays.clear();
            self.overlay_scan_cooldown_secs = 0.0;
            self.last_overlay_render_key = None;
        }
        started
    }

    pub fn end(&mut self) {
        self.fsm.end();
        self.eligible_ordered.clear();
        self.commit_passthrough = false;
        self.pending_skip_seq = None;
        self.force_pill_preview = false;
        self.cached_overlays.clear();
        self.overlay_scan_cooldown_secs = 0.0;
        self.last_overlay_render_key = None;
    }

    pub fn cast_vote(&mut self, peer: PeerId, voted: bool) -> (VoteDecision, Vec<CutsceneVoteSideEffect>) {
        let is_host = self.is_authoritative_host();
        let active_seq_before = self.fsm.active_seq().map(str::to_string);
        let decision = self.fsm.cast_vote(peer, voted);
        let mut effects = Vec::new();
        match &decision {
            VoteDecision::Ignored => {}
            VoteDecision::HostOnlyDenied => {
                self.suppressed_skips = self.suppressed_skips.saturating_add(1);
                effects.push(CutsceneVoteSideEffect::ShowToast(
                    "Only the host can skip cutscenes".to_string(),
                ));
            }
            VoteDecision::Pending {
                votes_cast,
                votes_required,
            } => {
                self.last_overlay_render_key = None;
                if let Some(seq) = self.fsm.active_seq() {
                    if peer == self.local_peer {
                        effects.push(CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipVote {
                            peer_id: peer,
                            seq_name: seq.to_string(),
                            voted,
                        }));
                    }
                    if is_host {
                        effects.push(CutsceneVoteSideEffect::SendNet(
                            NetMessage::CutsceneSkipVoteUpdate {
                                seq_name: seq.to_string(),
                                votes_cast: *votes_cast,
                                votes_required: *votes_required,
                                voter_peers: self.fsm.voter_peers(),
                            },
                        ));
                    }
                    effects.push(CutsceneVoteSideEffect::ShowToast(format!(
                        "Skip Vote: {votes_cast} / {votes_required}"
                    )));
                }
            }
            VoteDecision::Commit { seq_name } => {
                self.last_overlay_render_key = None;
                if is_host {
                    self.commits_count = self.commits_count.saturating_add(1);
                    self.commit_passthrough = true;
                    self.pending_skip_seq = Some(seq_name.clone());
                    effects.push(CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipCommit {
                        seq_name: seq_name.clone(),
                    }));
                    effects.push(CutsceneVoteSideEffect::ShowToast(
                        "Cutscene skip approved!".to_string(),
                    ));
                    effects.push(CutsceneVoteSideEffect::ExecuteNativeSkip);
                } else if peer == self.local_peer {
                    // Non-host peers NEVER broadcast `CutsceneSkipCommit` (Host-authoritative wire
                    // protocol); forward `CutsceneSkipVote` to Host and predict local skip cleanly.
                    let seq = active_seq_before.unwrap_or_else(|| seq_name.clone());
                    self.commits_count = self.commits_count.saturating_add(1);
                    self.commit_passthrough = true;
                    self.pending_skip_seq = Some(seq.clone());
                    effects.push(CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipVote {
                        peer_id: peer,
                        seq_name: seq,
                        voted,
                    }));
                    effects.push(CutsceneVoteSideEffect::ShowToast(
                        "Cutscene skip approved!".to_string(),
                    ));
                    effects.push(CutsceneVoteSideEffect::ExecuteNativeSkip);
                }
            }
        }
        (decision, effects)
    }

    pub fn on_peer_left(&mut self, peer: PeerId) -> (VoteDecision, Vec<CutsceneVoteSideEffect>) {
        let is_host = self.is_authoritative_host();
        self.eligible_ordered.retain(|&p| p != peer);
        let decision = self.fsm.on_peer_left(peer);
        self.last_overlay_render_key = None;
        let mut effects = Vec::new();
        if !is_host {
            return (decision, effects);
        }
        match &decision {
            VoteDecision::Pending {
                votes_cast,
                votes_required,
            } => {
                if let Some(seq) = self.fsm.active_seq() {
                    effects.push(CutsceneVoteSideEffect::SendNet(
                        NetMessage::CutsceneSkipVoteUpdate {
                            seq_name: seq.to_string(),
                            votes_cast: *votes_cast,
                            votes_required: *votes_required,
                            voter_peers: self.fsm.voter_peers(),
                        },
                    ));
                    effects.push(CutsceneVoteSideEffect::ShowToast(format!(
                        "Skip Vote: {votes_cast} / {votes_required}"
                    )));
                }
            }
            VoteDecision::Commit { seq_name } => {
                self.commits_count = self.commits_count.saturating_add(1);
                self.commit_passthrough = true;
                self.pending_skip_seq = Some(seq_name.clone());
                effects.push(CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipCommit {
                    seq_name: seq_name.clone(),
                }));
                effects.push(CutsceneVoteSideEffect::ShowToast(
                    "Cutscene skip approved!".to_string(),
                ));
                effects.push(CutsceneVoteSideEffect::ExecuteNativeSkip);
            }
            VoteDecision::Ignored | VoteDecision::HostOnlyDenied => {}
        }
        (decision, effects)
    }

    pub fn set_mode(&mut self, mode: CutsceneSkipMode) -> (VoteDecision, Vec<CutsceneVoteSideEffect>) {
        let is_host = self.is_authoritative_host();
        let decision = self.fsm.set_mode(mode);
        self.last_overlay_render_key = None;
        let mut effects = Vec::new();
        if !is_host {
            return (decision, effects);
        }
        match &decision {
            VoteDecision::Pending {
                votes_cast,
                votes_required,
            } => {
                if let Some(seq) = self.fsm.active_seq() {
                    effects.push(CutsceneVoteSideEffect::SendNet(
                        NetMessage::CutsceneSkipVoteUpdate {
                            seq_name: seq.to_string(),
                            votes_cast: *votes_cast,
                            votes_required: *votes_required,
                            voter_peers: self.fsm.voter_peers(),
                        },
                    ));
                }
            }
            VoteDecision::Commit { seq_name } => {
                self.commits_count = self.commits_count.saturating_add(1);
                self.commit_passthrough = true;
                self.pending_skip_seq = Some(seq_name.clone());
                effects.push(CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipCommit {
                    seq_name: seq_name.clone(),
                }));
                effects.push(CutsceneVoteSideEffect::ExecuteNativeSkip);
            }
            VoteDecision::Ignored | VoteDecision::HostOnlyDenied => {}
        }
        (decision, effects)
    }

    pub fn apply_remote_commit(&mut self, seq_name: &str) -> Vec<CutsceneVoteSideEffect> {
        let leaf = crate::sync::cinematics::extract_sequence_leaf(seq_name);
        let canonical = if leaf.is_empty() { seq_name } else { leaf };
        let same_seq = self
            .fsm
            .active_seq()
            .map(crate::sync::cinematics::extract_sequence_leaf)
            .is_some_and(|a| a.eq_ignore_ascii_case(canonical));
        if same_seq && self.commit_passthrough {
            return Vec::new();
        }
        if same_seq || !self.fsm.is_active() {
            self.commits_count = self.commits_count.saturating_add(1);
            self.commit_passthrough = true;
            self.pending_skip_seq = Some(canonical.to_string());
            self.last_overlay_render_key = None;
            return vec![CutsceneVoteSideEffect::ExecuteNativeSkip];
        }
        Vec::new()
    }

    /// Mirrors a Host-authoritative `CutsceneSkipVoteUpdate` onto a Guest's local FSM & overlay
    /// without emitting echo network messages. Always reconciles `eligible_peers` (including
    /// shrinking eligible counts after a peer leaves) so the overlay never shows stale totals.
    pub fn apply_remote_vote_update(
        &mut self,
        seq_name: &str,
        voter_peers: &[PeerId],
        eligible_peers: Vec<PeerId>,
    ) {
        let leaf = crate::sync::cinematics::extract_sequence_leaf(seq_name);
        let canonical = if leaf.is_empty() { seq_name } else { leaf };

        let mut ordered = eligible_peers;
        for &v in voter_peers {
            if !ordered.contains(&v) {
                ordered.push(v);
            }
        }
        ordered.sort_unstable();
        ordered.dedup();
        if ordered.is_empty() {
            ordered = self.eligible_ordered.clone();
        }
        if ordered.is_empty() {
            ordered.push(self.local_peer);
        }

        let active_matches = self.fsm.is_active()
            && self
                .fsm
                .active_seq()
                .map(crate::sync::cinematics::extract_sequence_leaf)
                .is_some_and(|a| a.eq_ignore_ascii_case(canonical));

        if !active_matches {
            if !self.start(canonical.to_string(), true, ordered.clone(), true) {
                return;
            }
        } else if self.eligible_ordered != ordered {
            // Re-seed local mirror FSM with the exact updated eligible roster before replaying
            // the Host-authoritative `voter_peers` set (preserves `mode` & `host_peer`).
            if !self
                .fsm
                .start(canonical.to_string(), true, ordered.iter().copied())
            {
                return;
            }
            self.eligible_ordered = ordered;
        }

        let current_eligible = self.eligible_ordered.clone();
        for p in current_eligible {
            let want = voter_peers.contains(&p);
            if self.fsm.has_voted(p) != want {
                let _ = self.fsm.cast_vote(p, want);
            }
        }
        self.last_overlay_render_key = None;
    }

    /// Formats the compact cozy Night-Sky vote pill headline (`"Skip Vote: 2 / 3"` etc.).
    pub fn format_pill_headline(&self) -> String {
        if !self.fsm.is_active() {
            return String::new();
        }
        if self.fsm.mode() == CutsceneSkipMode::HostOnly && !self.is_authoritative_host() {
            return "Only the host can skip cutscenes".to_string();
        }
        let cast = self.fsm.voter_peers().len();
        let req = self.fsm.required_votes() as usize;
        if self.fsm.has_voted(self.local_peer) {
            format!("Voted to skip {cast} / {req} — waiting for others")
        } else {
            format!("Skip Vote: {cast} / {req}")
        }
    }

    pub fn pips(&self) -> Vec<VotePipView> {
        self.eligible_ordered
            .iter()
            .take(MAX_VOTE_PIPS)
            .map(|&peer_id| VotePipView {
                peer_id,
                voted: self.fsm.has_voted(peer_id),
            })
            .collect()
    }

    /// `ProcessEvent` pre-hook for `BP_CinematicManager_C::{SkipCutscene,Skip}` and
    /// `UI_MovieCutscenePlayer_C::OnCutsceneFinished`. Returns `(suppress_original, side_effects)`.
    pub fn handle_process_event(
        &mut self,
        g: &EngineGlobals,
        obj: *mut UObject,
        func: *mut UObject,
        _parms: *mut c_void,
        in_coop_session: bool,
        active_peers: &[PeerId],
    ) -> (bool, Vec<CutsceneVoteSideEffect>) {
        let fn_id = unsafe { (*func).name_private.comparison_index };
        if fn_id == 0 {
            return (false, Vec::new());
        }

        let skip_id = COOP_FNAME_IDS.skip_cutscene.load(std::sync::atomic::Ordering::Relaxed);
        let skip_short_id = COOP_FNAME_IDS.skip.load(std::sync::atomic::Ordering::Relaxed);
        let play_id = COOP_FNAME_IDS.play_cinematic_sequence.load(std::sync::atomic::Ordering::Relaxed);
        let fin_id = COOP_FNAME_IDS.on_cutscene_finished.load(std::sync::atomic::Ordering::Relaxed);

        let is_skip = (skip_id != 0 && fn_id == skip_id) || (skip_short_id != 0 && fn_id == skip_short_id);
        let is_play = play_id != 0 && fn_id == play_id;
        let is_fin = fin_id != 0 && fn_id == fin_id;
        if !(is_skip || is_play || is_fin) {
            return (false, Vec::new());
        }

        let class_name = unsafe {
            let cls = (*obj).class_private;
            if cls.is_null() {
                None
            } else {
                global_name_pool(g).and_then(|p| p.resolve_name((*cls).base.base.base.name_private))
            }
        };
        let is_cinematic = matches!(
            class_name.as_deref(),
            Some("BP_CinematicManager_C" | "UI_MovieCutscenePlayer_C")
        );
        if !is_cinematic {
            return (false, Vec::new());
        }

        if is_fin {
            self.end();
            return (false, Vec::new());
        }

        if !in_coop_session {
            return (false, Vec::new());
        }

        if is_play {
            let peers = if active_peers.is_empty() {
                vec![self.local_peer]
            } else {
                active_peers.to_vec()
            };
            let seq_name = if class_name.as_deref() == Some("UI_MovieCutscenePlayer_C") {
                "Lutt_OpeningDrive_v04".to_string()
            } else {
                unsafe { extract_cutscene_seq_name(g, obj, _parms) }
                    .unwrap_or_else(|| "LS_StoryCutscene".to_string())
            };
            if lutt_protocol::is_story_cutscene_allowed(&seq_name) {
                self.start(seq_name, true, peers, true);
            }
            return (false, Vec::new());
        }

        // Skip / SkipCutscene intercepted in Co-op!
        if self.paused {
            // Suppress stray local skip triggers while Pause menu is open during a cutscene
            // without clearing active vote state.
            self.suppressed_skips = self.suppressed_skips.saturating_add(1);
            return (true, Vec::new());
        }
        if is_executing_consensus_skip() || self.commit_passthrough {
            self.commit_passthrough = false;
            self.end();
            return (false, Vec::new());
        }

        if !self.fsm.is_active() {
            let seq_name = if class_name.as_deref() == Some("UI_MovieCutscenePlayer_C") {
                "Lutt_OpeningDrive_v04".to_string()
            } else {
                unsafe { extract_cutscene_seq_name(g, obj, _parms) }
                    .unwrap_or_else(|| "LS_StoryCutscene".to_string())
            };
            if !lutt_protocol::is_story_cutscene_allowed(&seq_name) {
                return (false, Vec::new());
            }
            let peers = if active_peers.is_empty() {
                vec![self.local_peer]
            } else {
                active_peers.to_vec()
            };
            let _ = self.start(seq_name, true, peers, true);
        }

        let toggle_to = !self.fsm.has_voted(self.local_peer);
        let (decision, mut effects) = self.cast_vote(self.local_peer, toggle_to);
        match decision {
            VoteDecision::Commit { .. } => {
                // Allow native skip through immediately on commit; strip `ExecuteNativeSkip` so
                // the queued tick handler NEVER invokes `SkipCutscene` a second time (`UE-223753`)!
                effects.retain(|e| !matches!(e, CutsceneVoteSideEffect::ExecuteNativeSkip));
                self.commit_passthrough = false;
                self.end();
                (false, effects)
            }
            VoteDecision::Pending { .. } | VoteDecision::HostOnlyDenied => {
                self.suppressed_skips = self.suppressed_skips.saturating_add(1);
                (true, effects)
            }
            VoteDecision::Ignored => (false, effects),
        }
    }

    pub unsafe fn execute_native_skip(&mut self, g: &EngineGlobals) {
        let target_seq = self
            .pending_skip_seq
            .take()
            .or_else(|| self.fsm.active_seq().map(str::to_string));
        let active_seq_is_bink = target_seq.as_deref().map(is_bink_movie_sequence);
        let loading_screen = crate::sync::is_local_loading_screen();

        self.commit_passthrough = true;
        set_executing_consensus_skip(true);

        let mut skipped_cinematics = 0u32;
        if matches!(active_seq_is_bink, Some(false)) && !loading_screen {
            for cm in ue_ui::find_live_objects_by_class(g, "BP_CinematicManager_C") {
                let cm_playing = is_cinematic_manager_playing(g, cm);
                let player_playing = if cm_playing {
                    is_sequence_player_still_playing(g, cm)
                } else {
                    false
                };
                let decision = decide_native_skip_targets(NativeSkipGuardInput {
                    active_seq_is_bink,
                    cinematic_manager_playing: cm_playing,
                    sequence_player_playing: player_playing,
                    has_visible_movie_player: false,
                    loading_screen,
                });
                if !decision.invoke_cinematic_skip {
                    continue;
                }
                if let Some(f) = ue_ui::find_fn_on_obj(g, cm, "SkipCutscene")
                    .or_else(|| ue_ui::find_fn_on_obj(g, cm, "Skip"))
                {
                    let mut p = ue_ui::DynParams::new();
                    if p.call(g, cm, f).is_ok() {
                        skipped_cinematics += 1;
                    }
                }
            }
        }

        let mut had_visible_movie = false;
        if matches!(active_seq_is_bink, Some(true)) && !loading_screen {
            for movie in ue_ui::find_live_objects_by_class(g, "UI_MovieCutscenePlayer_C") {
                if !is_movie_player_visible(g, movie) {
                    // Ignore un-GC'd former Bink widgets.
                    continue;
                }
                let decision = decide_native_skip_targets(NativeSkipGuardInput {
                    active_seq_is_bink,
                    cinematic_manager_playing: false,
                    sequence_player_playing: false,
                    has_visible_movie_player: true,
                    loading_screen,
                });
                if !decision.close_visible_movie_players {
                    continue;
                }
                had_visible_movie = true;
                // 1. Stop Bink MediaPlayer cleanly so video/playback ends immediately.
                if let Some(mp) = ue_ui::read_obj_prop(g, movie, "MediaPlayer") {
                    if let Some(close_fn) = ue_ui::find_fn_on_obj(g, mp, "Close")
                        .or_else(|| ue_ui::find_fn_on_obj(g, mp, "Pause"))
                    {
                        let mut p = ue_ui::DynParams::new();
                        let _ = p.call(g, mp, close_fn);
                    }
                }
                // 2. Stop Wwise audio component (`GetAkComponent() -> Stop()`) so zero audio bleeds.
                if let Some(get_ak) = ue_ui::find_fn_on_obj(g, movie, "GetAkComponent") {
                    let mut p = ue_ui::DynParams::new();
                    if p.call(g, movie, get_ak).is_ok() {
                        if let Some(ak) = p.read_prop::<*mut UObject>(g, get_ak, "ReturnValue") {
                            if !ak.is_null() {
                                if let Some(stop_fn) = ue_ui::find_fn_on_obj(g, ak, "Stop") {
                                    let mut sp = ue_ui::DynParams::new();
                                    let _ = sp.call(g, ak, stop_fn);
                                }
                            }
                        }
                    }
                }
                // 3. Remove `UI_MovieCutscenePlayer_C` from stack/viewport.
                if let Some(f) = ue_ui::find_fn_on_obj(g, movie, "RemoveSelfWidgetFromStack") {
                    let mut p = ue_ui::DynParams::new();
                    let _ = p.call(g, movie, f);
                } else {
                    let _ = ue_ui::remove_from_parent(g, movie);
                }
            }
        }
        // 4. `UI_MovieCutscenePlayer_C.OnCutsceneFinished` is a `MulticastInlineDelegateProperty`
        //    bound to `W_MainMenu_C::OpeningCutsceneFinished()`; only invoke it when an active
        //    visible Bink movie was actually torn down.
        let mut menu_finished_called = false;
        let finish_decision = decide_native_skip_targets(NativeSkipGuardInput {
            active_seq_is_bink,
            cinematic_manager_playing: false,
            sequence_player_playing: false,
            has_visible_movie_player: had_visible_movie,
            loading_screen,
        });
        if finish_decision.invoke_opening_cutscene_finished {
            for menu in ue_ui::find_live_objects_by_class(g, "W_MainMenu_C") {
                if let Some(f) = ue_ui::find_fn_on_obj(g, menu, "OpeningCutsceneFinished") {
                    let mut p = ue_ui::DynParams::new();
                    if p.call(g, menu, f).is_ok() {
                        menu_finished_called = true;
                    }
                }
            }
        }
        crate::logger::info(
            "CUTSCENE_VOTE",
            &format!(
                "execute_native_skip seq={:?} skipped_cinematics={skipped_cinematics} had_visible_movie={had_visible_movie} menu_finished_called={menu_finished_called}",
                target_seq
            ),
        );
        set_executing_consensus_skip(false);

        // Remove any mod-spawned `UI_SkipCutsceneOverlay_C` and restore text on cached game-owned ones.
        if let Some(spawned_ov) = ue_ui::resolve_weak(g, self.spawned_native_overlay) {
            let _ = ue_ui::remove_from_parent(g, spawned_ov);
        }
        self.spawned_native_overlay = FWeakObjectPtr::INVALID;

        let mut restored_overlays: Vec<*mut UObject> = self
            .cached_overlays
            .iter()
            .filter_map(|&w| ue_ui::resolve_weak(g, w))
            .collect();
        if restored_overlays.is_empty() && self.overlay_scan_cooldown_secs <= 0.0 {
            self.overlay_scan_cooldown_secs = OVERLAY_SCAN_INTERVAL_SECS;
            restored_overlays = ue_ui::find_live_objects_by_class(g, "UI_SkipCutsceneOverlay_C");
        }
        for ov in restored_overlays {
            let _ = update_skip_overlay_text_blocks(g, ov, "Hold ", " to skip");
        }
        self.end();
    }

    pub fn tick(&mut self, g: Option<&EngineGlobals>, dt: f32, loading_active: bool) {
        let dt = crate::sync::sanitize_dt(dt, 0.25);
        if loading_active && (self.fsm.is_active() || self.force_pill_preview) {
            self.end();
        }
        self.overlay_scan_cooldown_secs = (self.overlay_scan_cooldown_secs - dt).max(0.0);
        let Some(g) = g else { return };
        unsafe {
            self.sync_live_overlay(g, loading_active);
        }
    }

    unsafe fn sync_live_overlay(&mut self, g: &EngineGlobals, loading_active: bool) {
        if loading_active || (!self.fsm.is_active() && !self.force_pill_preview) {
            if let Some(root) = ue_ui::resolve_weak(g, self.pill_root) {
                let _ = ue_ui::remove_from_parent(g, root);
            }
            if let Some(spawned_ov) = ue_ui::resolve_weak(g, self.spawned_native_overlay) {
                let _ = ue_ui::remove_from_parent(g, spawned_ov);
            }
            if loading_active {
                let mut live_cached: Vec<*mut UObject> = self
                    .cached_overlays
                    .iter()
                    .filter_map(|&w| ue_ui::resolve_weak(g, w))
                    .collect();
                if live_cached.is_empty() && self.overlay_scan_cooldown_secs <= 0.0 {
                    self.overlay_scan_cooldown_secs = OVERLAY_SCAN_INTERVAL_SECS;
                    live_cached = ue_ui::find_live_objects_by_class(g, "UI_SkipCutsceneOverlay_C");
                    self.cached_overlays = live_cached
                        .iter()
                        .map(|&ov| ue_ui::make_weak(g, ov))
                        .collect();
                }
                for ov in live_cached {
                    ue_ui::set_widget_visibility(g, ov, slate_visibility::COLLAPSED);
                    ue_ui::set_widget_render_opacity(g, ov, 0.0);
                }
            } else {
                self.cached_overlays.clear();
            }
            self.pill_root = FWeakObjectPtr::INVALID;
            self.pill_title = FWeakObjectPtr::INVALID;
            self.pill_subtitle = FWeakObjectPtr::INVALID;
            self.pill_pips.clear();
            self.spawned_native_overlay = FWeakObjectPtr::INVALID;
            self.last_overlay_render_key = None;
            return;
        }

        let (hold_txt, to_skip_txt) = self.fsm.format_overlay_text(self.local_peer);
        let headline = self.format_pill_headline();
        let mode_sub = if self.fsm.mode() == CutsceneSkipMode::HostOnly
            && self.local_peer != HOST_PEER_ID
        {
            "Mode: Host Only  •  Host controls skipping".to_string()
        } else {
            format!(
                "Mode: {}  •  Hold skip to toggle vote",
                crate::ui::registry::format_cutscene_skip_mode(self.fsm.mode())
            )
        };

        // 1. Augment any live `UI_SkipCutsceneOverlay_C` in-place (walking `WidgetTree -> RootWidget`
        //    because `Hold` & `ToSkip` are non-variable `UTextBlock`s + `ProgressBar_64`),
        //    using cached `FWeakObjectPtr`s with >=0.5s scan throttling.
        let any_votes = !self.fsm.voter_peers().is_empty();
        let local_voted = self.fsm.has_voted(self.local_peer);
        let render_key = (hold_txt.clone(), to_skip_txt.clone(), any_votes, local_voted);

        let mut live_overlays: Vec<*mut UObject> = self
            .cached_overlays
            .iter()
            .filter_map(|&w| ue_ui::resolve_weak(g, w))
            .filter(|&ov| is_widget_mounted_in_viewport_or_parent(g, ov))
            .collect();
        if live_overlays.is_empty() {
            self.cached_overlays.clear();
        }
        let mut discovered_new = false;
        if live_overlays.is_empty() && self.overlay_scan_cooldown_secs <= 0.0 {
            self.overlay_scan_cooldown_secs = OVERLAY_SCAN_INTERVAL_SECS;
            live_overlays = ue_ui::find_live_objects_by_class(g, "UI_SkipCutsceneOverlay_C")
                .into_iter()
                .filter(|&ov| is_widget_mounted_in_viewport_or_parent(g, ov))
                .collect();
            if live_overlays.is_empty() && self.fsm.is_active() {
                // During Bink movies (`UI_MovieCutscenePlayer_C`) or before local hold-skip starts,
                // spawn LUTT's real native `UI_SkipCutsceneOverlay_C` so vote status appears natively.
                if let Some(world) = ue_ui::get_live_gworld(g) {
                    if let Some(pc) = ue_ui::get_primary_player_controller(g, world) {
                        let ov_cls = ue_ui::find_or_load_class(g, PATH_SKIP_CUTSCENE_OVERLAY);
                        if let Some(ov) = ue_ui::create_user_widget(g, world, ov_cls, pc) {
                            let _ = ue_ui::add_to_viewport(g, ov, 125);
                            ue_ui::set_widget_visibility(
                                g,
                                ov,
                                slate_visibility::HIT_TEST_INVISIBLE,
                            );
                            ue_ui::set_widget_render_opacity(g, ov, 1.0);
                            self.spawned_native_overlay = ue_ui::make_weak(g, ov);
                            live_overlays.push(ov);
                        }
                    }
                }
            }
            if !live_overlays.is_empty() {
                self.cached_overlays = live_overlays
                    .iter()
                    .map(|&ov| ue_ui::make_weak(g, ov))
                    .collect();
                discovered_new = true;
            }
        }

        if !live_overlays.is_empty()
            && (discovered_new || self.last_overlay_render_key.as_ref() != Some(&render_key))
        {
            for ov in live_overlays {
                ue_ui::set_widget_visibility(g, ov, slate_visibility::HIT_TEST_INVISIBLE);
                let touched = update_skip_overlay_text_blocks(g, ov, &hold_txt, &to_skip_txt);
                if any_votes {
                    ue_ui::set_widget_render_opacity(g, ov, 1.0);
                    if local_voted {
                        if let Some(f) = ue_ui::find_fn_on_obj(g, ov, "SetNewProgressAmount") {
                            let mut p = ue_ui::DynParams::new();
                            let _ = p.write_prop::<f64>(g, f, "Amount", 1.0);
                            let _ = p.call(g, ov, f);
                        }
                        if let Some(pb) = ue_ui::read_obj_prop(g, ov, "ProgressBar_64") {
                            if let Some(f) = ue_ui::find_fn_on_obj(g, pb, "SetPercent") {
                                let mut p = ue_ui::DynParams::new();
                                let _ = p.write_prop::<f32>(g, f, "InPercent", 1.0);
                                let _ = p.call(g, pb, f);
                            }
                        }
                    }
                }
                if touched {
                    self.native_overlays_updated = self.native_overlays_updated.saturating_add(1);
                }
            }
            self.last_overlay_render_key = Some(render_key);
        }

        // 2. Mount/update the compact Night-Sky Vote Pill with up to 8 circular status pips (Z=130).
        if ue_ui::resolve_weak(g, self.pill_root).is_none() {
            if let Some(world) = ue_ui::get_live_gworld(g) {
                if let Some(pc) = ue_ui::get_primary_player_controller(g, world) {
                    let cls = ue_ui::find_or_load_class(g, "/Script/UMG.UserWidget");
                    if let Some(root) = ue_ui::create_user_widget(g, world, cls, pc) {
                        if let Some(wt) = ue_ui::ensure_widget_tree(g, root) {
                            if let Some(canvas) =
                                ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.CanvasPanel")
                            {
                                let _ = ue_ui::write_obj_prop(g, wt, "RootWidget", canvas);
                                ue_ui::set_widget_visibility(
                                    g,
                                    canvas,
                                    slate_visibility::HIT_TEST_INVISIBLE,
                                );

                                // Cozy Night-Sky pill anchored Bottom-Right (`(1.0, 1.0)-(1.0, 1.0)`,
                                // alignment `(1.0, 1.0)`, pos `(-44, -146)`, size `500x82`),
                                // pixel-identical on 16:9 (`1376, 852`) and zero-clipping on
                                // 16:10 / 21:9 / 32:9 above native `UI_SkipCutsceneOverlay_C`.
                                const PILL_W: f64 = 500.0;
                                const PILL_H: f64 = 82.0;
                                const PILL_RIGHT_MARGIN: f64 = 44.0;
                                const PILL_BOTTOM_MARGIN: f64 = 146.0;
                                let pill_parent = ue_ui::construct_widget_in_tree(
                                    g,
                                    wt,
                                    "/Script/UMG.CanvasPanel",
                                )
                                .and_then(|panel| {
                                    ue_ui::set_widget_visibility(
                                        g,
                                        panel,
                                        slate_visibility::HIT_TEST_INVISIBLE,
                                    );
                                    let pslot = ue_ui::add_child_to_canvas(
                                        g,
                                        canvas,
                                        panel,
                                        -PILL_RIGHT_MARGIN,
                                        -PILL_BOTTOM_MARGIN,
                                        PILL_W,
                                        PILL_H,
                                    )?;
                                    let _ = ue_ui::set_canvas_slot_anchors_offsets(
                                        g,
                                        pslot,
                                        1.0,
                                        1.0,
                                        1.0,
                                        1.0,
                                        -PILL_RIGHT_MARGIN as f32,
                                        -PILL_BOTTOM_MARGIN as f32,
                                        PILL_W as f32,
                                        PILL_H as f32,
                                    );
                                    let _ = ue_ui::set_canvas_slot_alignment(g, pslot, 1.0, 1.0);
                                    Some(panel)
                                })
                                .unwrap_or(canvas);
                                let (ox, oy) = if pill_parent != canvas {
                                    (0.0, 0.0)
                                } else {
                                    (1376.0, 852.0)
                                };

                                if let Some(bg) =
                                    ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border")
                                {
                                    ue_ui::set_border_material(g, bg, PATH_MAT_BORDER_TEXTBG);
                                    ue_ui::set_border_color(g, bg, COLOR_TWILIGHT_CARD);
                                    ue_ui::set_widget_visibility(
                                        g,
                                        bg,
                                        slate_visibility::HIT_TEST_INVISIBLE,
                                    );
                                    let _ = ue_ui::add_child_to_canvas(
                                        g,
                                        pill_parent,
                                        bg,
                                        ox,
                                        oy,
                                        PILL_W,
                                        PILL_H,
                                    );
                                }

                                if let Some(t) = ue_ui::add_label(
                                    g,
                                    wt,
                                    pill_parent,
                                    &headline,
                                    ox + 18.0,
                                    oy + 8.0,
                                    464.0,
                                    26.0,
                                    COLOR_TEXT_WARM_GOLD,
                                    16.0,
                                    true,
                                    text_justify::LEFT,
                                ) {
                                    self.pill_title = ue_ui::make_weak(g, t);
                                }
                                if let Some(s) = ue_ui::add_label(
                                    g,
                                    wt,
                                    pill_parent,
                                    &mode_sub,
                                    ox + 18.0,
                                    oy + 36.0,
                                    300.0,
                                    22.0,
                                    COLOR_TEXT_STARLIGHT,
                                    11.5,
                                    false,
                                    text_justify::LEFT,
                                ) {
                                    self.pill_subtitle = ue_ui::make_weak(g, s);
                                }

                                self.pill_pips.clear();
                                for i in 0..MAX_VOTE_PIPS {
                                    if let Some(pip) =
                                        ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border")
                                    {
                                        ue_ui::set_border_material(g, pip, PATH_MAT_BORDER_TEXTBG);
                                        ue_ui::set_border_color(g, pip, COLOR_PILL_INACTIVE);
                                        ue_ui::set_widget_visibility(
                                            g,
                                            pip,
                                            slate_visibility::COLLAPSED,
                                        );
                                        let px = ox + 326.0 + (i as f64) * 20.0;
                                        let _ = ue_ui::add_child_to_canvas(
                                            g,
                                            pill_parent,
                                            pip,
                                            px,
                                            oy + 38.0,
                                            14.0,
                                            14.0,
                                        );
                                        self.pill_pips.push(ue_ui::make_weak(g, pip));
                                    }
                                }

                                let _ = ue_ui::add_to_viewport(g, root, 130);
                                self.pill_root = ue_ui::make_weak(g, root);
                                ue_ui::play_wwise_sfx(g, world, SFX_POP);
                            }
                        }
                    }
                }
            }
        }

        if let Some(t) = ue_ui::resolve_weak(g, self.pill_title) {
            let _ = ue_ui::set_text_block(g, t, &headline);
            let col = if self.fsm.mode() == CutsceneSkipMode::HostOnly
                && self.local_peer != HOST_PEER_ID
            {
                color_coral(1.0)
            } else if self.fsm.has_voted(self.local_peer) {
                color_mint(1.0)
            } else {
                color_amber(1.0)
            };
            ue_ui::set_text_color(g, t, col);
        }
        if let Some(s) = ue_ui::resolve_weak(g, self.pill_subtitle) {
            let _ = ue_ui::set_text_block(g, s, &mode_sub);
        }

        let pips = self.pips();
        for (i, pip_weak) in self.pill_pips.iter().enumerate() {
            let Some(pip_obj) = ue_ui::resolve_weak(g, *pip_weak) else { continue };
            if let Some(pv) = pips.get(i) {
                let col = if pv.voted {
                    color_mint(0.95)
                } else {
                    COLOR_PILL_INACTIVE
                };
                ue_ui::set_border_color(g, pip_obj, col);
                ue_ui::set_widget_visibility(g, pip_obj, slate_visibility::HIT_TEST_INVISIBLE);
            } else {
                ue_ui::set_widget_visibility(g, pip_obj, slate_visibility::COLLAPSED);
            }
        }
    }

    pub fn shutdown(&mut self, g: Option<&EngineGlobals>) {
        if let Some(g) = g {
            unsafe {
                if let Some(root) = ue_ui::resolve_weak(g, self.pill_root) {
                    let _ = ue_ui::remove_from_parent(g, root);
                }
                if let Some(spawned_ov) = ue_ui::resolve_weak(g, self.spawned_native_overlay) {
                    let _ = ue_ui::remove_from_parent(g, spawned_ov);
                }
            }
        }
        self.end();
        self.pill_root = FWeakObjectPtr::INVALID;
        self.pill_title = FWeakObjectPtr::INVALID;
        self.pill_subtitle = FWeakObjectPtr::INVALID;
        self.pill_pips.clear();
        self.spawned_native_overlay = FWeakObjectPtr::INVALID;
    }

    pub fn snapshot(&self, g: Option<&EngineGlobals>) -> CutsceneVoteSnapshot {
        let (hold_text, to_skip_text) = if self.fsm.is_active() {
            self.fsm.format_overlay_text(self.local_peer)
        } else {
            (String::new(), String::new())
        };
        let mounted = g
            .and_then(|gg| unsafe { ue_ui::resolve_weak(gg, self.pill_root) })
            .is_some();
        CutsceneVoteSnapshot {
            active: self.fsm.is_active(),
            seq_name: self.fsm.active_seq().map(str::to_string),
            mode: self.fsm.mode(),
            local_peer: self.local_peer,
            votes_cast: self.fsm.voter_peers().len(),
            votes_required: if self.fsm.is_active() {
                self.fsm.required_votes()
            } else {
                0
            },
            local_voted: self.fsm.has_voted(self.local_peer),
            hold_text,
            to_skip_text,
            pill_text: self.format_pill_headline(),
            pips: self.pips(),
            overlay_mounted: mounted,
            native_overlays_updated: self.native_overlays_updated,
            suppressed_skips: self.suppressed_skips,
            commits_count: self.commits_count,
        }
    }
}

/// Updates `Hold` & `ToSkip` `UTextBlock`s on a live `UI_SkipCutsceneOverlay_C` widget.
/// Checks both Blueprint properties (if marked `Is Variable`) AND recursive `WidgetTree -> RootWidget`
/// descendants (because shipping `UI_SkipCutsceneOverlay_C` keeps `Hold`/`ToSkip` as non-variable
/// `UTextBlock` children inside its `WidgetTree`).
unsafe fn update_skip_overlay_text_blocks(
    g: &EngineGlobals,
    ov: *mut UObject,
    hold_txt: &str,
    to_skip_txt: &str,
) -> bool {
    let mut touched = false;
    let mut hold_done = false;
    let mut skip_done = false;

    if let Some(hold_tb) = ue_ui::read_obj_prop(g, ov, "Hold") {
        if ue_ui::set_text_block(g, hold_tb, hold_txt) {
            touched = true;
            hold_done = true;
        }
    }
    if let Some(skip_tb) = ue_ui::read_obj_prop(g, ov, "ToSkip") {
        if ue_ui::set_text_block(g, skip_tb, to_skip_txt) {
            touched = true;
            skip_done = true;
        }
    }
    if hold_done && skip_done {
        return true;
    }

    let tbs = ue_ui::collect_widget_tree_text_blocks(g, ov);
    let mut hold_ptr: Option<*mut UObject> = None;
    let mut skip_ptr: Option<*mut UObject> = None;
    for (name, ptr) in &tbs {
        let lower = name.to_ascii_lowercase();
        if hold_ptr.is_none() && (lower == "hold" || lower.contains("hold")) {
            hold_ptr = Some(*ptr);
        } else if skip_ptr.is_none() && (lower == "toskip" || lower.contains("skip")) {
            skip_ptr = Some(*ptr);
        }
    }
    if hold_ptr.is_none() && !tbs.is_empty() {
        hold_ptr = Some(tbs[0].1);
    }
    if skip_ptr.is_none() && tbs.len() >= 2 {
        skip_ptr = Some(tbs[1].1);
    }

    if !hold_done {
        if let Some(tb) = hold_ptr {
            if ue_ui::set_text_block(g, tb, hold_txt) {
                touched = true;
            }
        }
    }
    if !skip_done {
        if let Some(tb) = skip_ptr {
            if ue_ui::set_text_block(g, tb, to_skip_txt) {
                touched = true;
            }
        }
    }
    touched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t4_ui_ue_223753_final_frame_post_onfinished_and_stale_bink_isolation() {
        assert!(is_bink_movie_sequence("Lutt_OpeningDrive_v04"));
        assert!(is_bink_movie_sequence("/Game/Movies/Lutt_OpeningDrive_v03.Lutt_OpeningDrive_v03"));
        assert!(is_bink_movie_sequence("FMS_OpeningDrive_Bnk"));
        assert!(!is_bink_movie_sequence("LS_01a_ArrivingHome"));
        assert!(!is_bink_movie_sequence("/Game/Sequences/LS_HomeTutEnd.LS_HomeTutEnd"));

        // 1. Active playing LevelSequence with playing player -> allowed to call SkipCutscene; NEVER touches Bink.
        let active_ls = decide_native_skip_targets(NativeSkipGuardInput {
            active_seq_is_bink: Some(false),
            cinematic_manager_playing: true,
            sequence_player_playing: true,
            has_visible_movie_player: true, // even if an un-GC'd Bink widget exists!
            loading_screen: false,
        });
        assert!(active_ls.invoke_cinematic_skip);
        assert!(!active_ls.close_visible_movie_players);
        assert!(!active_ls.invoke_opening_cutscene_finished);

        // 2. Final-frame teardown (`CurrentSequencePlayer::IsPlaying() == false`) -> blocked (`UE-223753`)!
        let final_frame = decide_native_skip_targets(NativeSkipGuardInput {
            active_seq_is_bink: Some(false),
            cinematic_manager_playing: true,
            sequence_player_playing: false,
            has_visible_movie_player: false,
            loading_screen: false,
        });
        assert!(!final_frame.invoke_cinematic_skip);

        // 3. Post-`OnFinished` (`GetIsCinematicPlaying() == false` or cleared `active_seq_is_bink == None`) -> blocked!
        let post_finished = decide_native_skip_targets(NativeSkipGuardInput {
            active_seq_is_bink: Some(false),
            cinematic_manager_playing: false,
            sequence_player_playing: false,
            has_visible_movie_player: false,
            loading_screen: false,
        });
        assert!(!post_finished.invoke_cinematic_skip);

        let stale_queued = decide_native_skip_targets(NativeSkipGuardInput {
            active_seq_is_bink: None,
            cinematic_manager_playing: true,
            sequence_player_playing: true,
            has_visible_movie_player: true,
            loading_screen: false,
        });
        assert!(!stale_queued.invoke_cinematic_skip);
        assert!(!stale_queued.close_visible_movie_players);
        assert!(!stale_queued.invoke_opening_cutscene_finished);

        // 4. Active Bink movie with stale invisible widget (`has_visible_movie_player == false`) -> NEVER fires OpeningCutsceneFinished!
        let invisible_bink = decide_native_skip_targets(NativeSkipGuardInput {
            active_seq_is_bink: Some(true),
            cinematic_manager_playing: true,
            sequence_player_playing: true,
            has_visible_movie_player: false,
            loading_screen: false,
        });
        assert!(!invisible_bink.invoke_cinematic_skip);
        assert!(!invisible_bink.close_visible_movie_players);
        assert!(!invisible_bink.invoke_opening_cutscene_finished);

        // 5. Active visible Bink movie -> closes Bink & invokes OpeningCutsceneFinished, does NOT call SkipCutscene.
        let visible_bink = decide_native_skip_targets(NativeSkipGuardInput {
            active_seq_is_bink: Some(true),
            cinematic_manager_playing: true,
            sequence_player_playing: true,
            has_visible_movie_player: true,
            loading_screen: false,
        });
        assert!(!visible_bink.invoke_cinematic_skip);
        assert!(visible_bink.close_visible_movie_players);
        assert!(visible_bink.invoke_opening_cutscene_finished);

        // 6. Loading screen suppresses everything.
        let loading = decide_native_skip_targets(NativeSkipGuardInput {
            active_seq_is_bink: Some(false),
            cinematic_manager_playing: true,
            sequence_player_playing: true,
            has_visible_movie_player: true,
            loading_screen: true,
        });
        assert!(!loading.invoke_cinematic_skip);
        assert!(!loading.close_visible_movie_players);
        assert!(!loading.invoke_opening_cutscene_finished);
    }

    #[test]
    fn t4_ui_nan_inf_dt_never_poisons_overlay_scan_cooldown() {
        let mut cv = CutsceneVoteController::default();
        assert!(cv.start("LS_01a_ArrivingHome", true, vec![0, 1, 2, 3], true));
        cv.overlay_scan_cooldown_secs = OVERLAY_SCAN_INTERVAL_SECS;
        for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0, 0.0] {
            cv.tick(None, bad_dt, false);
            assert!(
                cv.overlay_scan_cooldown_secs.is_finite(),
                "overlay_scan_cooldown_secs poisoned by dt={bad_dt}"
            );
            assert!(cv.overlay_scan_cooldown_secs >= 0.0);
        }
        cv.tick(None, 0.25, false);
        cv.tick(None, 0.25, false);
        assert_eq!(cv.overlay_scan_cooldown_secs, 0.0);
    }

    #[test]
    fn t12_ui_full_8p_all_four_modes_toggles_disconnects_late_join_pause_and_chained_migration() {
        let peers_8: Vec<PeerId> = (0..8).collect();

        // --- Mode 1: Unanimous (8/8) with rapid toggles, late-join, Pause-during-cutscene, & disconnect ---
        let mut host = CutsceneVoteController::default();
        host.set_local_peer(HOST_PEER_ID);
        host.set_host_peer(HOST_PEER_ID);
        let _ = host.set_mode(CutsceneSkipMode::Unanimous);
        // Start with 6 peers, then late-join peers 6 & 7 mid-cutscene!
        assert!(host.start("LS_01a_ArrivingHome", true, vec![0, 1, 2, 3, 4, 5], true));
        // Rapid vote toggles on peer 1 & peer 2
        for _ in 0..4 {
            let (d1, _) = host.cast_vote(1, true);
            assert_eq!(d1, VoteDecision::Pending { votes_cast: 1, votes_required: 6 });
            let (d0, _) = host.cast_vote(1, false);
            assert_eq!(d0, VoteDecision::Pending { votes_cast: 0, votes_required: 6 });
        }
        for p in 0..5 {
            let (d, _) = host.cast_vote(p, true);
            assert_eq!(d, VoteDecision::Pending { votes_cast: (p + 1) as u8, votes_required: 6 });
        }
        // Late-join peers 6 & 7 arrive mid-cutscene -> existing 5 votes MUST be preserved!
        assert!(host.start("LS_01a_ArrivingHome", true, peers_8.clone(), true));
        assert_eq!(host.snapshot(None).votes_cast, 5);
        assert_eq!(host.snapshot(None).votes_required, 8);
        assert_eq!(host.pips().len(), 8);

        // Pause during cutscene preserves vote state cleanly without clearing votes.
        host.set_paused(true);
        assert!(host.is_paused());
        assert_eq!(host.snapshot(None).votes_cast, 5);
        host.set_paused(false);

        // Non-voters 5, 6, 7 disconnect -> 5/5 unanimous consensus commits immediately!
        let (d5, _) = host.on_peer_left(5);
        assert_eq!(d5, VoteDecision::Pending { votes_cast: 5, votes_required: 7 });
        let (d6, _) = host.on_peer_left(6);
        assert_eq!(d6, VoteDecision::Pending { votes_cast: 5, votes_required: 6 });
        let (d7, effs7) = host.on_peer_left(7);
        assert_eq!(
            d7,
            VoteDecision::Commit {
                seq_name: "LS_01a_ArrivingHome".to_string()
            }
        );
        assert!(effs7
            .iter()
            .any(|e| matches!(e, CutsceneVoteSideEffect::ExecuteNativeSkip)));
        assert!(effs7.iter().any(|e| matches!(
            e,
            CutsceneVoteSideEffect::SendNet(NetMessage::CutsceneSkipCommit { .. })
        )));

        // --- Mode 2: Majority (8P -> requires 5/8) with voter & non-voter disconnects ---
        let mut maj = CutsceneVoteController::default();
        let _ = maj.set_mode(CutsceneSkipMode::Majority);
        assert!(maj.start("LS_HomeTutEnd", true, peers_8.clone(), true));
        assert_eq!(maj.snapshot(None).votes_required, 5);
        for p in 1..=4 {
            let (d, _) = maj.cast_vote(p, true);
            assert_eq!(d, VoteDecision::Pending { votes_cast: p as u8, votes_required: 5 });
        }
        // Voter 4 leaves -> 7 peers remaining, req = 7/2 + 1 = 4, votes = 3 (Pending 3/4)
        let (dv, _) = maj.on_peer_left(4);
        assert_eq!(dv, VoteDecision::Pending { votes_cast: 3, votes_required: 4 });
        // Non-voter 5 leaves -> 6 peers remaining, req = 6/2 + 1 = 4, votes = 3 (Pending 3/4)
        let (d5, _) = maj.on_peer_left(5);
        assert_eq!(d5, VoteDecision::Pending { votes_cast: 3, votes_required: 4 });
        // Non-voter 6 leaves -> 5 peers remaining, req = 5/2 + 1 = 3, votes = 3 -> Commit!
        let (d_commit, effs_maj) = maj.on_peer_left(6);
        assert_eq!(
            d_commit,
            VoteDecision::Commit {
                seq_name: "LS_HomeTutEnd".to_string()
            }
        );
        assert!(effs_maj
            .iter()
            .any(|e| matches!(e, CutsceneVoteSideEffect::ExecuteNativeSkip)));

        // --- Mode 3: HostOnly (8P) + Chained Host Migration (0 -> 1 -> 2) ---
        let mut ho = CutsceneVoteController::default();
        ho.set_local_peer(1);
        ho.set_host_peer(0);
        let _ = ho.set_mode(CutsceneSkipMode::HostOnly);
        assert!(ho.start("LS_01a_ArrivingHome", true, peers_8.clone(), true));
        assert_eq!(ho.format_pill_headline(), "Only the host can skip cutscenes");
        let (denied, _) = ho.cast_vote(1, true);
        assert_eq!(denied, VoteDecision::HostOnlyDenied);

        // Chained Migration 1: Host 0 crashes -> Peer 1 becomes Host!
        let (m1, _) = ho.migrate_host(1, true, Some(0), false);
        assert_eq!(m1, VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
        assert_eq!(ho.host_peer(), 1);
        assert_ne!(
            ho.format_pill_headline(),
            "Only the host can skip cutscenes",
            "newly promoted host must not see Guest-only HostOnly message"
        );
        // Peer 2 is still Guest -> denied while Peer 1 is Host
        assert_eq!(ho.cast_vote(2, true).0, VoteDecision::HostOnlyDenied);

        // Chained Migration 2: Host 1 crashes -> Peer 2 becomes Host!
        let (m2, _) = ho.migrate_host(2, true, Some(1), false);
        assert_eq!(m2, VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
        assert_eq!(ho.host_peer(), 2);
        let (c2, effs2) = ho.cast_vote(2, true);
        assert_eq!(
            c2,
            VoteDecision::Commit {
                seq_name: "LS_01a_ArrivingHome".to_string()
            }
        );
        assert!(effs2
            .iter()
            .any(|e| matches!(e, CutsceneVoteSideEffect::ExecuteNativeSkip)));

        // --- Mode 4: Anyone (8P) -> single guest vote commits ---
        let mut any = CutsceneVoteController::default();
        any.set_local_peer(0);
        any.set_host_peer(0);
        let _ = any.set_mode(CutsceneSkipMode::Anyone);
        assert!(any.start("Lutt_OpeningDrive_v04", true, peers_8, true));
        let (da, ea) = any.cast_vote(7, true);
        assert_eq!(
            da,
            VoteDecision::Commit {
                seq_name: "Lutt_OpeningDrive_v04".to_string()
            }
        );
        assert!(ea
            .iter()
            .any(|e| matches!(e, CutsceneVoteSideEffect::ExecuteNativeSkip)));
    }

    #[test]
    fn vote_pill_bottom_right_anchor_fits_16_9_16_10_21_9_and_32_9() {
        let compute_rect = |logical_w: f64, logical_h: f64| {
            let w = 500.0_f64;
            let h = 82.0_f64;
            let x = logical_w - 44.0 - w;
            let y = logical_h - 146.0 - h;
            (x, y, w, h)
        };
        // 16:9 baseline matches legacy pixel-exact coordinates (1376, 852, 500, 82)
        assert_eq!(compute_rect(1920.0, 1080.0), (1376.0, 852.0, 500.0, 82.0));
        // 16:10 (1728x1080 logical): 0px right clipping (previously clipped 148px!)
        let (x1610, y1610, w, h) = compute_rect(1728.0, 1080.0);
        assert_eq!((x1610, y1610), (1184.0, 852.0));
        assert!(x1610 > 0.0 && x1610 + w == 1684.0 && 1728.0 - (x1610 + w) == 44.0);
        assert!(y1610 + h == 934.0);
        // 21:9 (2580x1080) & 32:9 (3840x1080): stays locked 44px from right edge
        for lw in [2580.0_f64, 3840.0] {
            let (x, y, pw, ph) = compute_rect(lw, 1080.0);
            assert!((lw - (x + pw) - 44.0).abs() < 1e-6);
            assert!((1080.0 - (y + ph) - 146.0).abs() < 1e-6);
        }
    }
}
