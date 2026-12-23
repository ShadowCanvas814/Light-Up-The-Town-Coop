//! Native 2..N Cutscene Vote-to-Skip state machine (`CutsceneVoteFsm`).
//!
//! Enforces the verified sequence whitelist/blacklist (`is_story_cutscene_allowed`),
//! supports live mode changes (`Unanimous | Majority | HostOnly | Anyone`),
//! prevents mid-cutscene disconnect deadlocks, and formats native `UI_SkipCutsceneOverlay` copy.

use crate::messages::CutsceneSkipMode;
use crate::{is_story_cutscene_allowed, PeerId, HOST_PEER_ID};
use std::collections::BTreeSet;

/// Result of a vote cast, peer disconnect, or live mode change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoteDecision {
    /// Cutscene is inactive, non-skippable, or already committed.
    Ignored,
    /// Guest attempted to skip while mode is `HostOnly`.
    HostOnlyDenied,
    /// Vote tallied; waiting for more players.
    Pending { votes_cast: u8, votes_required: u8 },
    /// Consensus threshold reached; broadcast `CutsceneSkipCommit` now.
    Commit { seq_name: String },
}

/// Host-authoritative (and client-mirrored) Vote-to-Skip FSM for story cutscenes & Bink movies.
#[derive(Debug, Clone)]
pub struct CutsceneVoteFsm {
    mode: CutsceneSkipMode,
    host_peer: PeerId,
    active_seq: Option<String>,
    skippable: bool,
    eligible_peers: BTreeSet<PeerId>,
    votes: BTreeSet<PeerId>,
    committed: bool,
}

impl Default for CutsceneVoteFsm {
    fn default() -> Self {
        Self::new(CutsceneSkipMode::Unanimous, HOST_PEER_ID)
    }
}

impl CutsceneVoteFsm {
    pub fn new(mode: CutsceneSkipMode, host_peer: PeerId) -> Self {
        Self {
            mode,
            host_peer,
            active_seq: None,
            skippable: false,
            eligible_peers: BTreeSet::new(),
            votes: BTreeSet::new(),
            committed: false,
        }
    }

    pub fn mode(&self) -> CutsceneSkipMode {
        self.mode
    }

    pub fn host_peer(&self) -> PeerId {
        self.host_peer
    }

    pub fn eligible_peers(&self) -> &BTreeSet<PeerId> {
        &self.eligible_peers
    }

    pub fn active_seq(&self) -> Option<&str> {
        self.active_seq.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.active_seq.is_some()
    }

    pub fn has_voted(&self, peer: PeerId) -> bool {
        self.votes.contains(&peer)
    }

    pub fn voter_peers(&self) -> Vec<PeerId> {
        self.votes.iter().copied().collect()
    }

    /// Starts tracking a story cutscene or Bink video for `eligible_peers` in the same zone.
    /// Returns `false` and stays idle if the sequence is blacklisted (e.g. `LS_Inactive_*`,
    /// `CinemaLoop_*`, `Seq_Snoring`, or ambient `BPSequences`).
    pub fn start(
        &mut self,
        seq_name: impl Into<String>,
        skippable: bool,
        eligible_peers: impl IntoIterator<Item = PeerId>,
    ) -> bool {
        let name = seq_name.into();
        if !is_story_cutscene_allowed(&name) {
            return false;
        }
        let eligible: BTreeSet<PeerId> = eligible_peers.into_iter().collect();
        if eligible.is_empty() {
            return false;
        }
        self.active_seq = Some(name);
        self.skippable = skippable;
        self.eligible_peers = eligible;
        self.votes.clear();
        self.committed = false;
        true
    }

    /// Resets state when a cutscene completes naturally or finishes consensus skip.
    pub fn end(&mut self) {
        self.active_seq = None;
        self.skippable = false;
        self.eligible_peers.clear();
        self.votes.clear();
        self.committed = false;
    }

    /// Computes required vote count for the active `eligible_peers` set.
    pub fn required_votes(&self) -> u8 {
        let n = self.eligible_peers.len().max(1);
        let req = match self.mode {
            CutsceneSkipMode::Unanimous => n,
            CutsceneSkipMode::Majority => (n / 2) + 1,
            CutsceneSkipMode::HostOnly | CutsceneSkipMode::Anyone => 1,
        };
        req.min(u8::MAX as usize) as u8
    }

    /// Records or withdraws a peer's skip vote and evaluates consensus.
    pub fn cast_vote(&mut self, peer: PeerId, voted: bool) -> VoteDecision {
        if !self.is_active() || !self.skippable || self.committed {
            return VoteDecision::Ignored;
        }
        if !self.eligible_peers.contains(&peer) {
            return VoteDecision::Ignored;
        }
        if self.mode == CutsceneSkipMode::HostOnly && peer != self.host_peer {
            return VoteDecision::HostOnlyDenied;
        }
        if voted {
            self.votes.insert(peer);
        } else {
            self.votes.remove(&peer);
        }
        self.evaluate()
    }

    /// Removes a disconnected or zone-departed peer and immediately re-evaluates consensus
    /// so disconnects can NEVER deadlock a unanimous/majority vote.
    pub fn on_peer_left(&mut self, peer: PeerId) -> VoteDecision {
        self.eligible_peers.remove(&peer);
        self.votes.remove(&peer);
        if !self.is_active() || !self.skippable || self.committed {
            return VoteDecision::Ignored;
        }
        if self.eligible_peers.is_empty() {
            self.end();
            return VoteDecision::Ignored;
        }
        self.evaluate()
    }

    /// Updates `CutsceneSkipMode` live (e.g. from Pause Menu) and immediately re-evaluates.
    pub fn set_mode(&mut self, mode: CutsceneSkipMode) -> VoteDecision {
        self.mode = mode;
        if !self.is_active() || !self.skippable || self.committed {
            return VoteDecision::Ignored;
        }
        if mode == CutsceneSkipMode::HostOnly {
            let host = self.host_peer;
            self.votes.retain(|&p| p == host);
        }
        self.evaluate()
    }

    /// Updates host peer ID after Steam Lobby Host Migration, verifying `new_host` membership
    /// in the active vote and re-evaluating consensus immediately.
    pub fn set_host_peer(&mut self, new_host: PeerId) -> VoteDecision {
        self.host_peer = new_host;
        if !self.is_active() || !self.skippable || self.committed {
            return VoteDecision::Ignored;
        }
        if !self.eligible_peers.contains(&new_host) {
            self.eligible_peers.insert(new_host);
        }
        self.votes.retain(|p| self.eligible_peers.contains(p));
        if self.mode == CutsceneSkipMode::HostOnly {
            self.votes.retain(|&p| p == new_host);
        }
        self.evaluate()
    }

    /// Adds eligible peers to an active vote without clearing already-cast votes.
    pub fn merge_eligible_peers(&mut self, peers: impl IntoIterator<Item = PeerId>) {
        if self.is_active() && !self.committed {
            self.eligible_peers.extend(peers);
        }
    }

    fn evaluate(&mut self) -> VoteDecision {
        let required = self.required_votes();
        let cast = self.votes.len().min(u8::MAX as usize) as u8;
        let met = match self.mode {
            CutsceneSkipMode::HostOnly => self.votes.contains(&self.host_peer),
            CutsceneSkipMode::Anyone => cast >= 1,
            CutsceneSkipMode::Unanimous | CutsceneSkipMode::Majority => cast >= required,
        };
        if met {
            self.committed = true;
            VoteDecision::Commit {
                seq_name: self.active_seq.clone().unwrap_or_default(),
            }
        } else {
            VoteDecision::Pending {
                votes_cast: cast,
                votes_required: required,
            }
        }
    }

    /// Formats LUTT's native `UI_SkipCutsceneOverlay_C` `(Hold, ToSkip)` `UTextBlock` strings.
    pub fn format_overlay_text(&self, local_peer: PeerId) -> (String, String) {
        if self.mode == CutsceneSkipMode::HostOnly && local_peer != self.host_peer {
            return (String::new(), "Only Host can skip".to_string());
        }
        let cast = self.votes.len();
        let req = self.required_votes() as usize;
        if self.votes.contains(&local_peer) {
            (
                "Ready ".to_string(),
                format!(" - Voted! Waiting ({cast}/{req})"),
            )
        } else if cast > 0 {
            (
                "Hold ".to_string(),
                format!(" to skip ({cast}/{req} voted)"),
            )
        } else {
            ("Hold ".to_string(), " to skip".to_string())
        }
    }
}
