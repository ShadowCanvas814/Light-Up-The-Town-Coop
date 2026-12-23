//! Host-authoritative CheerMeter / LightCatcher sync (`UI_CheerMeter_v2_C`),
//! G-Set + Tombstone CRDT shared coin wallet (`CoinLedgerCrdt`, `BP_Coin_C`, `Save_User_C`),
//! Host-serialized 5-shop purchase arbitration (`Shop_*`, all 66 `DS_*` & 36 `CL_*`/`CI_*`/`PDA_CL_*`),
//! peer unlock `UI_QuickMessage` toasts, and deduplicated `CompletedFlags` / `UnlockedLocations`
//! across all 5 town shops and progression flags.

use core::ffi::c_void;
use core::mem::size_of;
use std::collections::{BTreeMap, BTreeSet};

use lutt_gvas::{decode as decode_gvas, PropertyValue};
use lutt_protocol::crdt::CoinLedgerCrdt;
use lutt_protocol::messages::{NetMessage, PurchaseDenyReason, PurchaseKind};
use lutt_protocol::{
    clamp_cheat_coins, is_valid_clothing_asset_path, is_valid_decoration_style_path, Guid, PeerId,
    ALL_CLOTHING_ITEM_PATHS, ALL_DECORATION_STYLES, CAMPAIGN_LOCATIONS, HOST_PEER_ID,
};
use lutt_ue5::{
    global_name_pool, invoke_process_event, is_in_mod_call, is_readable_range,
    read_bool_property, resolve_property_offset, slate_visibility, static_find_object,
    static_load_object, with_mod_call_guard, EngineGlobals, FGuid, FMemory, FName, FProperty,
    FString, FWeakObjectPtr, TArray, UObject, UeFString,
};
use serde::Serialize;

use crate::logger;
use crate::sync::save_isolation;
use crate::ui::registry::ue_ui;

/// All 5 shops in *Light Up The Town*.
pub const VERIFIED_SHOPS: [&str; 5] = [
    "Shop_Antiques",
    "Shop_Bakery",
    "Shop_BellflowerHardware",
    "Shop_Clothing",
    "Shop_Flowers",
];

const CHEER_BROADCAST_INTERVAL_SECS: f32 = 0.60; // ~1.67 Hz (within 1-2 Hz policy)
const CHEER_EPSILON: f32 = 0.005;
const GUEST_BUY_COST_TTL_SECS: f32 = 2.0;
const HOST_SPENT_FLUSH_SECS: f32 = 0.50;
const PROGRESSION_RECONCILE_INTERVAL_SECS: f32 = 10.0;
const RECONCILE_MAX_UNLOCKS_PER_PULSE: usize = 8;
const MAX_CHEER_ANCESTOR_DEPTH: usize = 6;
const MAX_CHEER_ANCESTOR_CACHE_WIDGETS: usize = 8;
const CPF_PARM: u64 = 0x0000_0000_0000_0080;
const CPF_RETURN_PARM: u64 = 0x0000_0000_0000_0400;

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProgressionSyncSnapshot {
    pub in_session: bool,
    pub is_host: bool,
    pub local_peer_id: PeerId,
    pub local_zone: String,
    pub zone_settled: bool,
    pub coin_balance: usize,
    pub coins_collected_total: usize,
    pub coins_spent_total: usize,
    pub world_coins_hidden: u64,
    pub cheer_fraction: f32,
    pub cheer_visible: bool,
    pub cheer_completed_zones: Vec<String>,
    pub guest_cheer_suppressions: u64,
    pub owned_decorations: Vec<String>,
    pub owned_clothing: Vec<String>,
    pub completed_flags: Vec<String>,
    pub unlocked_locations: Vec<String>,
    pub purchases_committed: u64,
    pub purchases_denied: u64,
    pub pending_purchase_reqs: usize,
    pub shop_names_verified: usize,
    pub flag_duplicates_stripped: u64,
    pub free_shopping: bool,
}

// ---------------------------------------------------------------------------
// Pure Helpers: GUID conversion, asset display formatting, flag deduplication
// ---------------------------------------------------------------------------

#[inline]
fn fguid_to_guid(f: FGuid) -> Guid {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&f.a.to_le_bytes());
    b[4..8].copy_from_slice(&f.b.to_le_bytes());
    b[8..12].copy_from_slice(&f.c.to_le_bytes());
    b[12..16].copy_from_slice(&f.d.to_le_bytes());
    Guid::new(b)
}

#[inline]
fn guid_to_fguid(g: Guid) -> FGuid {
    let b = g.0;
    FGuid {
        a: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        b: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        c: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        d: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
    }
}

/// Deduplicates a slice of strings preserving first-seen order, returning `(unique, duplicates_removed)`.
pub fn deduplicate_strings(items: &[String]) -> (Vec<String>, usize) {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    let mut dupes = 0usize;
    for raw in items {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        if seen.insert(s.to_string()) {
            out.push(s.to_string());
        } else {
            dupes += 1;
        }
    }
    (out, dupes)
}

/// Human-friendly display name for a `LocationId` (falls back to raw ID if non-map).
pub fn display_location_name(location_id: &str) -> &str {
    CAMPAIGN_LOCATIONS
        .iter()
        .find(|(id, _, _)| *id == location_id)
        .map(|(_, disp, _)| *disp)
        .unwrap_or(location_id)
}

/// Formats a verified `DS_*` / `CL_*` / `CI_*` asset path into a cozy HUD toast item label.
pub fn pretty_asset_name(asset_path: &str) -> String {
    let leaf = asset_path.rsplit('/').next().unwrap_or(asset_path);
    let stem = leaf.split('.').next().unwrap_or(leaf);

    let (suffix, stripped) = if let Some(rest) = stem.strip_prefix("DS_StringLights_") {
        (" String Lights", rest)
    } else if let Some(rest) = stem.strip_prefix("DS_StringLight_") {
        (" String Lights", rest)
    } else if let Some(rest) = stem.strip_prefix("DS_Cable_") {
        ("", rest)
    } else if let Some(rest) = stem.strip_prefix("DS_Ornament_") {
        (" Ornament", rest)
    } else if let Some(rest) = stem.strip_prefix("DS_Prop_") {
        ("", rest)
    } else if let Some(rest) = stem.strip_prefix("CI_Body_") {
        ("", rest)
    } else if let Some(rest) = stem.strip_prefix("CI_Head_") {
        ("", rest)
    } else if let Some(rest) = stem.strip_prefix("CI_Neck_") {
        ("", rest)
    } else if let Some(rest) = stem.strip_prefix("CI_Hat_") {
        (" Hat", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Body_") {
        ("", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Head_") {
        ("", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Neck_") {
        ("", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Hat_") {
        (" Hat", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Scarf_") {
        (" Scarf", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Suit_") {
        (" Suit", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Shirt_") {
        (" Shirt", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Coat_") {
        (" Coat", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Sweater_") {
        (" Sweater", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Jacket_") {
        (" Jacket", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Glasses_") {
        (" Glasses", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Mask_") {
        (" Mask", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Beanie_") {
        (" Beanie", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Cap_") {
        (" Cap", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_Bow_") {
        (" Bow", rest)
    } else if let Some(rest) = stem.strip_prefix("CL_") {
        ("", rest)
    } else {
        ("", stem)
    };

    let mut pretty = String::with_capacity(stripped.len() + suffix.len() + 8);
    let mut prev_lower = false;
    for ch in stripped.chars() {
        if ch == '_' {
            if !pretty.ends_with(' ') && !pretty.is_empty() {
                pretty.push(' ');
            }
            prev_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower && !pretty.ends_with(' ') {
            pretty.push(' ');
        }
        pretty.push(ch);
        prev_lower = ch.is_ascii_lowercase();
    }
    let base = pretty.trim();
    if base.is_empty() {
        stem.to_string()
    } else if suffix.is_empty() || base.to_ascii_lowercase().contains(&suffix.trim().to_ascii_lowercase()) {
        base.to_string()
    } else {
        format!("{base}{suffix}")
    }
}

fn validate_purchase_asset(path: &str, kind: PurchaseKind) -> bool {
    match kind {
        PurchaseKind::Decoration => is_valid_decoration_style_path(path),
        PurchaseKind::Clothing => is_valid_clothing_asset_path(path),
    }
}

fn deny_reason_label(reason: PurchaseDenyReason) -> &'static str {
    match reason {
        PurchaseDenyReason::InsufficientCoins => "not enough coins",
        PurchaseDenyReason::AlreadyOwned => "already owned",
        PurchaseDenyReason::InvalidAssetPath => "invalid shop item",
    }
}

#[derive(Debug, Clone)]
struct PendingPurchase {
    item_asset_path: String,
    kind: PurchaseKind,
    cost: u32,
}

#[derive(Debug, Clone)]
struct CheerAncestorCacheEntry {
    widget_weak: FWeakObjectPtr,
    ancestors: Vec<FWeakObjectPtr>,
}

/// Bounded per-widget ancestor weak-pointer cache for `UI_CheerMeter_v2_C` panels,
/// eliminating redundant per-frame `GetParent` UObject/Slate traversals.
#[derive(Debug, Clone, Default)]
struct CheerAncestorCache {
    entries: Vec<CheerAncestorCacheEntry>,
    walk_count: u64,
    cache_hits: u64,
}

impl CheerAncestorCache {
    fn clear(&mut self) {
        self.entries.clear();
    }

    fn resolve_or_walk<FResolve, FWalk>(
        &mut self,
        widget_weak: FWeakObjectPtr,
        mut is_live: FResolve,
        mut walk_ancestors: FWalk,
    ) -> Vec<FWeakObjectPtr>
    where
        FResolve: FnMut(FWeakObjectPtr) -> bool,
        FWalk: FnMut() -> Vec<FWeakObjectPtr>,
    {
        if widget_weak.is_explicitly_null() {
            return Vec::new();
        }
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.widget_weak == widget_weak)
        {
            let all_live = self.entries[pos]
                .ancestors
                .iter()
                .all(|&w| !w.is_explicitly_null() && is_live(w));
            if all_live {
                self.cache_hits = self.cache_hits.saturating_add(1);
                return self.entries[pos].ancestors.clone();
            }
            self.entries.remove(pos);
        }

        let mut walked = walk_ancestors();
        walked.retain(|w| !w.is_explicitly_null());
        walked.truncate(MAX_CHEER_ANCESTOR_DEPTH);
        self.walk_count = self.walk_count.saturating_add(1);

        // Prune dead widget entries and enforce bounded cache size.
        self.entries
            .retain(|e| e.widget_weak == widget_weak || is_live(e.widget_weak));
        if self.entries.len() >= MAX_CHEER_ANCESTOR_CACHE_WIDGETS {
            self.entries.remove(0);
        }
        self.entries.push(CheerAncestorCacheEntry {
            widget_weak,
            ancestors: walked.clone(),
        });
        walked
    }
}

// ---------------------------------------------------------------------------
// ProgressionSyncManager
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ProgressionSyncManager {
    in_session: bool,
    is_host: bool,
    local_peer_id: PeerId,
    local_zone: String,
    zone_settled: bool,
    connected_peers: BTreeSet<PeerId>,

    /// Shared 2..N G-Set + Tombstone coin wallet (`Save_User_C.Coins` / `SpentCoins`).
    ledger: CoinLedgerCrdt,
    needs_coin_actor_scan: bool,
    hydrated_from_save: bool,
    hydrate_retry_cooldown_secs: f32,

    /// Host-authoritative CheerMeter state.
    cheer_fraction: f32,
    cheer_visible: bool,
    cheer_override_active: bool,
    cheer_cutscene_hidden: bool,
    cheer_reassert_accum: f32,
    last_sent_cheer_fraction: f32,
    last_sent_cheer_visible: bool,
    cheer_broadcast_accum: f32,
    cheer_completed_zones: BTreeSet<String>,

    /// Owned shop unlocks & deduplicated campaign flags/locations.
    owned_decorations: BTreeSet<String>,
    owned_clothing: BTreeSet<String>,
    completed_flags: BTreeSet<String>,
    unlocked_locations: BTreeSet<String>,

    /// Pending guest purchase requests awaiting Host arbitration.
    next_req_id: u32,
    pending_local_reqs: BTreeMap<u32, PendingPurchase>,
    /// Guest: coin cost captured from suppressed `Save_User_C::RemoveCoins` with short TTL.
    pending_guest_buy_cost: Option<(u32, f32)>,
    /// Guest: last decoded `RemoveCoins` amount used as fallback if a param read fails.
    last_guest_buy_cost: Option<u32>,

    /// Host: native `Save_User_C::RemoveCoins` -> `SpentCoins` diff & flush tracking.
    needs_spent_coins_diff: bool,
    host_spent_diff_age_secs: f32,
    pending_host_spent_guids: Vec<Guid>,

    /// Host: lightweight 10.0s periodic ownership/ledger reconcile heartbeat state.
    reconcile_accum_secs: f32,
    reconcile_unlock_cursor: usize,
    reconcile_dirty_unlocks: Vec<(PurchaseKind, String)>,
    reconcile_flags_dirty: bool,

    /// Outbound queues populated inside ProcessEvent hooks & drained on tick.
    pending_out_msgs: Vec<(Option<PeerId>, NetMessage)>,
    pending_toasts: Vec<(String, &'static str)>,

    /// GC-safe weak refs only; never hold raw `UObject*` across frames.
    save_user_weak: FWeakObjectPtr,
    cheer_widget_weak: FWeakObjectPtr,
    cheer_widget_weaks: Vec<FWeakObjectPtr>,
    cheer_widget_scan_cooldown_secs: f32,
    cheer_ancestor_cache: CheerAncestorCache,

    /// Re-entrancy guard for mod-initiated Save_User / UI_CheerMeter mutations.
    is_replaying: bool,

    /// Host-synced sandbox Free Shopping mode (0-coin purchases, balance preserved).
    free_shopping: bool,
    /// Monotonic sequence counter for deterministic sandbox-minted CRDT coin GUIDs.
    sandbox_coin_seq: u64,
    /// Deferred coin balance reconciliation back to `Save_User_C` when UE spent coins under Free Shopping.
    needs_free_shopping_coin_reconcile: bool,
    /// Batched widget refresh flag for bulk `PurchaseCommit { req_id: 0, spent_guids: [] }` bursts.
    needs_shop_widget_refresh: bool,

    // Telemetry counters
    world_coins_hidden: u64,
    guest_cheer_suppressions: u64,
    purchases_committed: u64,
    purchases_denied: u64,
    flag_duplicates_stripped: u64,
}

impl ProgressionSyncManager {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn set_session(&mut self, in_session: bool, is_host: bool, local_peer_id: PeerId) {
        let role_or_peer_changed = self.in_session
            && in_session
            && (self.is_host != is_host || self.local_peer_id != local_peer_id);
        self.in_session = in_session;
        self.is_host = is_host;
        self.local_peer_id = local_peer_id;
        if !in_session {
            // Clear all campaign-scoped progression state on session exit so Campaign A never
            // bleeds into the next campaign.
            self.connected_peers.clear();
            self.ledger = CoinLedgerCrdt::default();
            self.owned_decorations.clear();
            self.owned_clothing.clear();
            self.unlocked_locations.clear();
            self.completed_flags.clear();
            self.cheer_completed_zones.clear();
            self.cheer_fraction = 0.0;
            self.cheer_visible = false;
            self.cheer_override_active = false;
            self.cheer_cutscene_hidden = false;
            self.cheer_reassert_accum = 0.0;
            self.last_sent_cheer_fraction = -1.0;
            self.last_sent_cheer_visible = false;
            self.cheer_broadcast_accum = 0.0;
            self.needs_coin_actor_scan = false;
            self.hydrate_retry_cooldown_secs = 0.0;
            self.pending_local_reqs.clear();
            self.pending_guest_buy_cost = None;
            self.last_guest_buy_cost = None;
            self.needs_spent_coins_diff = false;
            self.host_spent_diff_age_secs = 0.0;
            self.pending_host_spent_guids.clear();
            self.reconcile_accum_secs = 0.0;
            self.reconcile_unlock_cursor = 0;
            self.reconcile_dirty_unlocks.clear();
            self.reconcile_flags_dirty = false;
            self.pending_out_msgs.clear();
            self.pending_toasts.clear();
            self.save_user_weak = FWeakObjectPtr::INVALID;
            self.cheer_widget_weak = FWeakObjectPtr::INVALID;
            self.cheer_widget_weaks.clear();
            self.cheer_widget_scan_cooldown_secs = 0.0;
            self.cheer_ancestor_cache.clear();
            self.hydrated_from_save = false;
            self.free_shopping = false;
            self.needs_free_shopping_coin_reconcile = false;
            self.needs_shop_widget_refresh = false;
        } else if role_or_peer_changed {
            // Host migration: fail-clean any in-flight PurchaseReqs sent to the crashed Host
            // while keeping the shared campaign wallet, unlocks, and flags intact.
            self.connected_peers.remove(&local_peer_id);
            self.pending_local_reqs.clear();
            self.pending_guest_buy_cost = None;
            self.needs_spent_coins_diff = false;
            self.host_spent_diff_age_secs = 0.0;
            self.pending_host_spent_guids.clear();
            self.reconcile_accum_secs = 0.0;
            self.pending_out_msgs.clear();
            self.cheer_broadcast_accum = 0.0;
            self.last_sent_cheer_fraction = -1.0;
            if is_host && !self.hydrated_from_save {
                let _ = self.seed_from_active_user_save();
            }
        } else if is_host && !self.hydrated_from_save {
            let _ = self.seed_from_active_user_save();
        }
    }

    pub fn pending_local_reqs_len(&self) -> usize {
        self.pending_local_reqs.len()
    }

    pub fn set_zone_state(&mut self, location_id: &str, settled: bool) {
        let trimmed = location_id.trim();
        let zone_changed = !trimmed.is_empty() && self.local_zone != trimmed;
        if !trimmed.is_empty() {
            self.local_zone = trimmed.to_string();
        }
        self.zone_settled = settled;
        if zone_changed {
            self.cheer_widget_weak = FWeakObjectPtr::INVALID;
            self.cheer_widget_weaks.clear();
            self.cheer_widget_scan_cooldown_secs = 0.0;
            self.cheer_ancestor_cache.clear();
            self.cheer_broadcast_accum = 0.0;
            self.last_sent_cheer_fraction = -1.0;
            self.cheer_override_active = false;
        }
        if settled {
            // Re-hide any already-collected/spent BP_Coin_C actors newly streamed in.
            self.needs_coin_actor_scan = true;
        }
    }

    pub fn set_cutscene_hidden(&mut self, hidden: bool) {
        self.cheer_cutscene_hidden = hidden;
    }

    pub fn set_free_shopping(&mut self, enabled: bool) {
        self.free_shopping = enabled;
        if enabled {
            self.needs_spent_coins_diff = false;
            self.pending_host_spent_guids.clear();
        }
    }

    pub fn free_shopping(&self) -> bool {
        self.free_shopping
    }

    pub fn on_peer_connected(
        &mut self,
        peer_id: PeerId,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if !self.in_session {
            return;
        }
        if peer_id != self.local_peer_id {
            self.connected_peers.insert(peer_id);
        }
        if !self.is_host {
            return;
        }
        out_msgs.push((
            Some(peer_id),
            NetMessage::CoinLedgerSync {
                collected: self.ledger.all_collected(),
                spent: self.ledger.spent_coins(),
            },
        ));
        out_msgs.push((
            Some(peer_id),
            NetMessage::CampaignFlagsSync {
                completed_flags: self.completed_flags.iter().cloned().collect(),
                unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
            },
        ));
        if self.zone_settled && !self.local_zone.is_empty() {
            out_msgs.push((
                Some(peer_id),
                NetMessage::CheerSync {
                    location_id: self.local_zone.clone(),
                    fraction: self.cheer_fraction,
                    visible: self.cheer_visible,
                },
            ));
        }
    }

    /// Clears in-flight local shop requests sent to a dropped Host on disconnect,
    /// preventing orphaned `pending_local_reqs` on surviving Guests whose `PeerId` does not change.
    pub fn on_peer_disconnected(&mut self, peer_id: PeerId) {
        self.connected_peers.remove(&peer_id);
        if !self.is_host && peer_id == HOST_PEER_ID {
            self.pending_local_reqs.clear();
            self.pending_guest_buy_cost = None;
            self.pending_out_msgs.clear();
        }
    }

    /// Hydrates progression state from the active co-op campaign's `user_0.sav` on disk (read-only).
    pub fn seed_from_active_user_save(&mut self) -> Result<(), String> {
        let save_root = save_isolation::resolve_save_games_dir();
        let dir = match save_isolation::active_rel_prefix() {
            Some(prefix) => save_root.join(prefix),
            None => return Ok(()),
        };
        let path = dir.join("user_0.sav");
        if !path.exists() {
            return Ok(());
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        self.seed_from_user_save_bytes(&bytes)
    }

    /// Hydrates coins, owned shop unlocks, and deduplicated campaign flags from `Save_User_C` GVAS bytes.
    pub fn seed_from_user_save_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        let gvas = decode_gvas(bytes).map_err(|e| format!("GVAS decode user_0: {e}"))?;
        let mut coins = Vec::new();
        let mut spent = Vec::new();
        for prop in &gvas.properties {
            match (prop.name.as_str(), &prop.value) {
                ("Coins", PropertyValue::Array(arr)) => {
                    for v in arr {
                        if let PropertyValue::Guid(b) = v {
                            coins.push(Guid::new(*b));
                        }
                    }
                }
                ("SpentCoins", PropertyValue::Array(arr)) => {
                    for v in arr {
                        if let PropertyValue::Guid(b) = v {
                            spent.push(Guid::new(*b));
                        }
                    }
                }
                ("OwnedDecorations", PropertyValue::Array(arr)) => {
                    for v in arr {
                        if let PropertyValue::Object(s) = v {
                            if is_valid_decoration_style_path(s.as_str()) {
                                self.owned_decorations.insert(s.text.clone());
                            }
                        }
                    }
                }
                ("OwnedClothing", PropertyValue::Array(arr)) => {
                    for v in arr {
                        if let PropertyValue::Object(s) = v {
                            if is_valid_clothing_asset_path(s.as_str()) {
                                self.owned_clothing.insert(s.text.clone());
                            }
                        }
                    }
                }
                ("CompletedFlags", PropertyValue::Array(arr)) => {
                    let raw: Vec<String> = arr
                        .iter()
                        .filter_map(|v| match v {
                            PropertyValue::Str(s) | PropertyValue::Name(s) => Some(s.text.clone()),
                            _ => None,
                        })
                        .collect();
                    let (unique, dupes) = deduplicate_strings(&raw);
                    self.flag_duplicates_stripped =
                        self.flag_duplicates_stripped.saturating_add(dupes as u64);
                    self.completed_flags.extend(unique);
                }
                ("UnlockedLocations", PropertyValue::Array(arr)) => {
                    let raw: Vec<String> = arr
                        .iter()
                        .filter_map(|v| match v {
                            PropertyValue::Str(s) | PropertyValue::Name(s) => Some(s.text.clone()),
                            _ => None,
                        })
                        .collect();
                    let (unique, dupes) = deduplicate_strings(&raw);
                    self.flag_duplicates_stripped =
                        self.flag_duplicates_stripped.saturating_add(dupes as u64);
                    self.unlocked_locations.extend(unique);
                }
                _ => {}
            }
        }
        let disk_ledger = CoinLedgerCrdt::from_save_arrays(&coins, &spent);
        self.ledger.merge(&disk_ledger);
        self.needs_coin_actor_scan = true;
        self.hydrated_from_save = true;
        Ok(())
    }

    /// `UObject::ProcessEvent` interceptor for CheerMeter, Coins, Shop Purchases, and Campaign Flags.
    /// Returns `true` ONLY when suppressing unguarded guest `FullCheerReachedDispatcher` or
    /// guest direct `Save_User_C::RemoveCoins` / shop buy commit (routing through Host arbitration).
    pub fn on_process_event(
        &mut self,
        g: &EngineGlobals,
        obj: *mut c_void,
        func_name: &str,
        parms: *mut c_void,
    ) -> bool {
        if !self.in_session || self.is_replaying || is_in_mod_call() || obj.is_null() {
            return false;
        }
        let uobj = obj as *mut UObject;

        match func_name {
            "FullCheerReachedDispatcher" | "FullCheerReachedDispatcher__DelegateSignature" => {
                let unlock = if self.is_host {
                    unsafe { read_cheer_unlock_location(g, uobj) }
                } else {
                    None
                };
                self.handle_full_cheer_reached_event(unlock)
            }
            "CoinCollected" | "CoinPickupTimeline__FinishedFunc" | "OnCoinCollected" => {
                if let Some(guid) = unsafe { read_coin_guid_from_obj_or_parms(g, uobj, func_name, parms) } {
                    if self.ledger.collect(guid) {
                        self.needs_coin_actor_scan = true;
                        let target = if self.is_host { None } else { Some(HOST_PEER_ID) };
                        self.pending_out_msgs.push((
                            target,
                            NetMessage::CoinCollected {
                                peer_id: self.local_peer_id,
                                coin_guid: guid,
                            },
                        ));
                    }
                }
                false
            }
            "RemoveCoins" => {
                if unsafe { is_save_user_obj(g, uobj) } {
                    self.save_user_weak = unsafe { ue_ui::make_weak(g, uobj) };
                    if !self.is_host {
                        let extracted =
                            unsafe { extract_remove_coins_amount(g, uobj, func_name, parms) };
                        return self.handle_remove_coins_event(extracted, None);
                    }
                    let live_spent = unsafe { read_guid_tarray_prop(g, uobj, "SpentCoins") };
                    return self.handle_remove_coins_event(None, Some(&live_spent));
                }
                false
            }
            "AddCompletedFlag" | "MarkLocationComplete" | "MarkHasPlayedCinematic" => {
                if unsafe { is_save_user_obj(g, uobj) } {
                    self.save_user_weak = unsafe { ue_ui::make_weak(g, uobj) };
                    if let Some(flag) = unsafe { extract_first_string_param(g, uobj, func_name, parms) } {
                        let clean = flag.trim().to_string();
                        if !clean.is_empty() {
                            if self.completed_flags.insert(clean) {
                                self.reconcile_flags_dirty = true;
                                let target = if self.is_host { None } else { Some(HOST_PEER_ID) };
                                self.pending_out_msgs.push((
                                    target,
                                    NetMessage::CampaignFlagsSync {
                                        completed_flags: self.completed_flags.iter().cloned().collect(),
                                        unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
                                    },
                                ));
                            } else {
                                self.flag_duplicates_stripped =
                                    self.flag_duplicates_stripped.saturating_add(1);
                            }
                        }
                    }
                }
                false
            }
            "AddUnlockedLocation" => {
                if unsafe { is_save_user_obj(g, uobj) } {
                    self.save_user_weak = unsafe { ue_ui::make_weak(g, uobj) };
                    if let Some(loc) = unsafe { extract_first_string_param(g, uobj, func_name, parms) } {
                        let clean = loc.trim().to_string();
                        if !clean.is_empty() {
                            if self.unlocked_locations.insert(clean) {
                                self.reconcile_flags_dirty = true;
                                let target = if self.is_host { None } else { Some(HOST_PEER_ID) };
                                self.pending_out_msgs.push((
                                    target,
                                    NetMessage::CampaignFlagsSync {
                                        completed_flags: self.completed_flags.iter().cloned().collect(),
                                        unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
                                    },
                                ));
                            } else {
                                self.flag_duplicates_stripped =
                                    self.flag_duplicates_stripped.saturating_add(1);
                            }
                        }
                    }
                }
                false
            }
            "AddOwnedDecoration" | "AddOwnedClothingItem" => {
                if unsafe { is_save_user_obj(g, uobj) } {
                    self.save_user_weak = unsafe { ue_ui::make_weak(g, uobj) };
                    let kind = if func_name == "AddOwnedDecoration" {
                        PurchaseKind::Decoration
                    } else {
                        PurchaseKind::Clothing
                    };
                    let asset_path =
                        unsafe { extract_first_object_path_param(g, uobj, func_name, parms) };
                    let live_spent = if self.is_host {
                        Some(unsafe { read_guid_tarray_prop(g, uobj, "SpentCoins") })
                    } else {
                        None
                    };
                    return self.handle_add_owned_item_event(
                        kind,
                        asset_path,
                        live_spent.as_deref(),
                    );
                }
                false
            }
            _ => false,
        }
    }

    fn handle_full_cheer_reached_event(&mut self, unlock: Option<String>) -> bool {
        if !self.in_session || self.is_replaying {
            return false;
        }
        if !self.is_host {
            // Guest suppresses local FullCheerReachedDispatcher so Host stays
            // sole authority for physics reward coin bursts and authoritative zone completion.
            self.guest_cheer_suppressions = self.guest_cheer_suppressions.saturating_add(1);
            logger::info(
                "PROG_CHEER_SUPPRESS",
                &format!("guest suppressed local FullCheerReached in zone={}", self.local_zone),
            );
            return true;
        }
        let zone = self.active_zone();
        if self.cheer_completed_zones.insert(zone.clone()) {
            if let Some(ref uloc) = unlock {
                self.unlocked_locations.insert(uloc.clone());
            }
            self.completed_flags.insert(format!("cheer_complete_{zone}"));
            self.reconcile_flags_dirty = true;
            self.cheer_fraction = 1.0;
            self.pending_out_msgs.push((
                None,
                NetMessage::ZoneCheerCompleted {
                    location_id: zone.clone(),
                    unlocked_location_id: unlock,
                },
            ));
            self.pending_out_msgs.push((
                None,
                NetMessage::CampaignFlagsSync {
                    completed_flags: self.completed_flags.iter().cloned().collect(),
                    unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
                },
            ));
        }
        false
    }

    /// Processes a native `Save_User_C::RemoveCoins` pre-hook event.
    /// - Guest: records cost with short TTL and returns `true` (suppresses local coin removal).
    /// - Host: flags `SpentCoins` diff (and diffs any already-present spent GUIDs) and returns `false`.
    fn handle_remove_coins_event(
        &mut self,
        extracted_cost: Option<u32>,
        host_live_spent: Option<&[Guid]>,
    ) -> bool {
        if !self.in_session || self.is_replaying {
            return false;
        }
        if !self.is_host {
            let cost = if self.free_shopping {
                0
            } else {
                match extracted_cost {
                    Some(amt) => {
                        self.last_guest_buy_cost = Some(amt);
                        amt
                    }
                    None => self.last_guest_buy_cost.unwrap_or(0),
                }
            };
            self.pending_guest_buy_cost = Some((cost, GUEST_BUY_COST_TTL_SECS));
            logger::info(
                "PROG_GUEST_REMOVE_COINS_SUPPRESS",
                &format!(
                    "captured pending guest shop buy cost={cost} (raw={extracted_cost:?}, free_shopping={})",
                    self.free_shopping
                ),
            );
            return true;
        }

        if self.free_shopping {
            // Host Free Shopping: suppress native coin removal and schedule balance reconcile
            // in case UE mutated `Save_User_C.Coins`/`SpentCoins` directly.
            self.needs_spent_coins_diff = false;
            self.pending_host_spent_guids.clear();
            self.needs_free_shopping_coin_reconcile = true;
            return true;
        }

        self.needs_spent_coins_diff = true;
        self.host_spent_diff_age_secs = 0.0;
        if let Some(spent_slice) = host_live_spent {
            let _ = self.diff_host_spent_coins_slice(spent_slice);
        }
        false
    }

    /// Processes a native `Save_User_C::AddOwnedDecoration` / `AddOwnedClothingItem` pre-hook event.
    /// - Guest: suppresses free local unlock (`returns true`), pops `pending_guest_buy_cost`, and
    ///   queues `NetMessage::PurchaseReq` to Host for arbitration.
    /// - Host: diffs `Save_User_C.SpentCoins` into `self.ledger` and emits `NetMessage::PurchaseCommit`
    ///   carrying the drained `spent_guids`.
    fn handle_add_owned_item_event(
        &mut self,
        kind: PurchaseKind,
        asset_path: Option<String>,
        host_live_spent: Option<&[Guid]>,
    ) -> bool {
        if !self.in_session || self.is_replaying {
            return false;
        }
        if !self.is_host {
            let pending_cost = self.pending_guest_buy_cost.take();
            let Some(path) = asset_path else {
                if pending_cost.is_some() {
                    logger::warn(
                        "PROG_GUEST_BUY_NO_PATH",
                        "suppressed guest AddOwned* after RemoveCoins with unreadable asset path",
                    );
                    return true;
                }
                return false;
            };
            if !validate_purchase_asset(&path, kind) {
                if pending_cost.is_some() {
                    logger::warn(
                        "PROG_GUEST_BUY_INVALID_PATH",
                        &format!("suppressed guest AddOwned* for unwhitelisted asset={path}"),
                    );
                    return true;
                }
                return false;
            }
            let already_owned = match kind {
                PurchaseKind::Decoration => self.owned_decorations.contains(&path),
                PurchaseKind::Clothing => self.owned_clothing.contains(&path),
            };
            if pending_cost.is_none() && already_owned {
                return false;
            }
            let cost = if self.free_shopping {
                0
            } else {
                pending_cost.map(|(c, _)| c).unwrap_or(0)
            };
            let already_inflight = self
                .pending_local_reqs
                .values()
                .any(|p| p.kind == kind && p.item_asset_path == path);
            if !already_inflight {
                self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
                let req_id = self.next_req_id;
                self.pending_local_reqs.insert(
                    req_id,
                    PendingPurchase {
                        item_asset_path: path.clone(),
                        kind,
                        cost,
                    },
                );
                self.pending_out_msgs.push((
                    Some(HOST_PEER_ID),
                    NetMessage::PurchaseReq {
                        req_id,
                        item_asset_path: path.clone(),
                        kind,
                        cost,
                    },
                ));
                logger::info(
                    "PROG_GUEST_PURCHASE_REQ",
                    &format!("req_id={req_id} kind={kind:?} cost={cost} item={path}"),
                );
            }
            return true;
        }

        // Host native unlock: under Free Shopping, NEVER deduct coins from CRDT ledger;
        // reconcile back via CoinLedgerSync if UE locally touched SpentCoins.
        let spent_guids = if self.free_shopping {
            self.needs_spent_coins_diff = false;
            self.host_spent_diff_age_secs = 0.0;
            self.pending_host_spent_guids.clear();
            if let Some(spent_slice) = host_live_spent {
                let known_spent: BTreeSet<Guid> = self.ledger.spent_coins().into_iter().collect();
                let ue_spent_extra = spent_slice
                    .iter()
                    .any(|g| !g.is_zero() && !known_spent.contains(g));
                if ue_spent_extra {
                    self.needs_free_shopping_coin_reconcile = true;
                    self.pending_out_msgs.push((
                        None,
                        NetMessage::CoinLedgerSync {
                            collected: self.ledger.all_collected(),
                            spent: self.ledger.spent_coins(),
                        },
                    ));
                }
            }
            Vec::new()
        } else {
            if let Some(spent_slice) = host_live_spent {
                let _ = self.diff_host_spent_coins_slice(spent_slice);
            }
            let drained = core::mem::take(&mut self.pending_host_spent_guids);
            self.needs_spent_coins_diff = false;
            self.host_spent_diff_age_secs = 0.0;
            drained
        };

        let Some(path) = asset_path else {
            if !spent_guids.is_empty() {
                self.pending_out_msgs.push((
                    None,
                    NetMessage::CoinLedgerSync {
                        collected: self.ledger.all_collected(),
                        spent: self.ledger.spent_coins(),
                    },
                ));
            }
            return false;
        };
        if !validate_purchase_asset(&path, kind) {
            if !spent_guids.is_empty() {
                self.pending_out_msgs.push((
                    None,
                    NetMessage::CoinLedgerSync {
                        collected: self.ledger.all_collected(),
                        spent: self.ledger.spent_coins(),
                    },
                ));
            }
            return false;
        }

        let newly_added = match kind {
            PurchaseKind::Decoration => self.owned_decorations.insert(path.clone()),
            PurchaseKind::Clothing => self.owned_clothing.insert(path.clone()),
        };
        if newly_added {
            self.record_reconcile_dirty_unlock(kind, &path);
            self.purchases_committed = self.purchases_committed.saturating_add(1);
            self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
            self.pending_out_msgs.push((
                None,
                NetMessage::PurchaseCommit {
                    req_id: self.next_req_id,
                    buyer_peer: self.local_peer_id,
                    item_asset_path: path,
                    kind,
                    spent_guids,
                },
            ));
        } else if !spent_guids.is_empty() {
            self.pending_out_msgs.push((
                None,
                NetMessage::CoinLedgerSync {
                    collected: self.ledger.all_collected(),
                    spent: self.ledger.spent_coins(),
                },
            ));
        }
        false
    }

    /// Diffs live `Save_User_C.SpentCoins` against `self.ledger`, tombstoning any newly spent
    /// GUIDs and queueing them in `pending_host_spent_guids`.
    fn diff_host_spent_coins_slice(&mut self, live_spent: &[Guid]) -> Vec<Guid> {
        let known_spent: BTreeSet<Guid> = self.ledger.spent_coins().into_iter().collect();
        let mut newly_spent = Vec::new();
        let mut seen = BTreeSet::new();
        for &guid in live_spent {
            if !guid.is_zero() && !known_spent.contains(&guid) && seen.insert(guid) {
                newly_spent.push(guid);
            }
        }
        if !newly_spent.is_empty() {
            self.ledger.apply_spent_commit(&newly_spent);
            self.needs_coin_actor_scan = true;
            for &g in &newly_spent {
                if !self.pending_host_spent_guids.contains(&g) {
                    self.pending_host_spent_guids.push(g);
                }
            }
        }
        newly_spent
    }

    fn record_reconcile_dirty_unlock(&mut self, kind: PurchaseKind, path: &str) {
        let key = (kind, path.to_string());
        if !self.reconcile_dirty_unlocks.contains(&key) {
            self.reconcile_dirty_unlocks.push(key);
        }
    }

    /// Whether `ue_apply_cheer_completion` invokes `FullCheerReachedDispatcher` / `OnFullCheerReached`.
    /// Always `false` so Host remains the sole authority for physics reward coin bursts and Midtown
    /// Blueprint re-entrancy crashes cannot occur.
    #[inline]
    fn should_invoke_cheer_dispatcher_on_completion(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Network Dispatch, Tick, RPCs & Snapshot
// ---------------------------------------------------------------------------

impl ProgressionSyncManager {
    pub fn on_net_message(
        &mut self,
        g: Option<&EngineGlobals>,
        from: PeerId,
        from_name: &str,
        msg: &NetMessage,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> bool {
        if !self.in_session {
            return false;
        }
        match msg {
            NetMessage::CheerSync {
                location_id,
                fraction,
                visible,
            } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                if !fraction.is_finite() {
                    return true;
                }
                if !self.zone_settled || location_id != &self.local_zone {
                    return true;
                }
                self.cheer_fraction = fraction.clamp(0.0, 1.0);
                self.cheer_visible = *visible;
                self.cheer_override_active = *visible || self.cheer_fraction > 0.0;
                if let Some(g_ref) = g {
                    self.ue_apply_cheer_visual(g_ref, self.cheer_fraction, self.cheer_visible);
                }
                true
            }
            NetMessage::ZoneCheerCompleted {
                location_id,
                unlocked_location_id,
            } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                let first_time = self.cheer_completed_zones.insert(location_id.clone());
                if !first_time {
                    return true;
                }
                self.completed_flags
                    .insert(format!("cheer_complete_{location_id}"));
                let mut new_unlock = None;
                if let Some(ref uloc) = unlocked_location_id {
                    if !uloc.trim().is_empty() && self.unlocked_locations.insert(uloc.clone()) {
                        new_unlock = Some(uloc.clone());
                    }
                }
                if location_id == &self.local_zone {
                    self.cheer_fraction = 1.0;
                    self.cheer_visible = true;
                    self.cheer_override_active = true;
                }
                let loc_disp = display_location_name(location_id);
                let toast = match unlocked_location_id {
                    Some(u) if !u.trim().is_empty() => format!(
                        "Full Cheer reached in {loc_disp}! Unlocked {}!",
                        display_location_name(u)
                    ),
                    _ => format!("Full Cheer reached in {loc_disp}!"),
                };
                out_toasts.push((toast, "success"));

                if let Some(g_ref) = g {
                    self.ue_apply_cheer_completion(
                        g_ref,
                        location_id,
                        new_unlock.as_deref(),
                        location_id == &self.local_zone,
                    );
                }
                true
            }
            NetMessage::CoinCollected { peer_id, coin_guid } => {
                if self.ledger.collect(*coin_guid) {
                    self.needs_coin_actor_scan = true;
                    if let Some(g_ref) = g {
                        self.ue_sync_save_user_coins(g_ref);
                    }
                    if self.is_host {
                        let collector = if from != HOST_PEER_ID { from } else { *peer_id };
                        out_msgs.push((
                            None,
                            NetMessage::CoinCollected {
                                peer_id: collector,
                                coin_guid: *coin_guid,
                            },
                        ));
                    }
                }
                true
            }
            NetMessage::CoinLedgerSync { collected, spent } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                let before = (self.ledger.all_collected().len(), self.ledger.spent_coins().len());
                self.ledger.merge_slices(collected, spent);
                let after = (self.ledger.all_collected().len(), self.ledger.spent_coins().len());
                if after != before {
                    self.needs_coin_actor_scan = true;
                    if let Some(g_ref) = g {
                        self.ue_sync_save_user_coins(g_ref);
                    }
                }
                true
            }
            NetMessage::PurchaseReq {
                req_id,
                item_asset_path,
                kind,
                cost,
            } => {
                if !self.is_host {
                    return true;
                }
                let _ = self.host_arbitrate_purchase(
                    g,
                    from,
                    from_name,
                    *req_id,
                    item_asset_path.clone(),
                    *kind,
                    *cost,
                    out_msgs,
                    out_toasts,
                );
                true
            }
            NetMessage::PurchaseCommit {
                req_id,
                buyer_peer,
                item_asset_path,
                kind,
                spent_guids,
            } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                let pending = self.pending_local_reqs.remove(req_id);
                if let Some(p) = pending {
                    logger::info(
                        "PROG_PURCHASE_ACK",
                        &format!(
                            "req_id={req_id} item={} kind={:?} cost={}",
                            p.item_asset_path, p.kind, p.cost
                        ),
                    );
                }
                if !validate_purchase_asset(item_asset_path, *kind) {
                    return true;
                }
                let before_spent = self.ledger.spent_coins().len();
                self.ledger.apply_spent_commit(spent_guids);
                let spent_changed = self.ledger.spent_coins().len() != before_spent;
                let newly_owned = match kind {
                    PurchaseKind::Decoration => self.owned_decorations.insert(item_asset_path.clone()),
                    PurchaseKind::Clothing => self.owned_clothing.insert(item_asset_path.clone()),
                };
                let is_reconcile = *req_id == 0;
                let is_bulk_free_unlock = is_reconcile && spent_guids.is_empty();
                if !is_reconcile || newly_owned || spent_changed {
                    if !is_reconcile || newly_owned {
                        self.purchases_committed = self.purchases_committed.saturating_add(1);
                    }
                    if spent_changed {
                        self.needs_coin_actor_scan = true;
                    }
                    if let Some(g_ref) = g {
                        if is_bulk_free_unlock {
                            self.ue_apply_single_unlock_only(g_ref, item_asset_path, *kind);
                            self.needs_shop_widget_refresh = true;
                        } else {
                            self.ue_apply_purchase_commit(g_ref, item_asset_path, *kind);
                        }
                    }
                }
                if !is_reconcile && *buyer_peer != self.local_peer_id && newly_owned {
                    let who = if *buyer_peer == from && !from_name.trim().is_empty() {
                        from_name.trim().to_string()
                    } else if *buyer_peer == HOST_PEER_ID {
                        if !from_name.trim().is_empty() {
                            from_name.trim().to_string()
                        } else {
                            "Host".to_string()
                        }
                    } else {
                        format!("Player {}", buyer_peer.saturating_add(1))
                    };
                    out_toasts.push((
                        format!("{who} unlocked {}!", pretty_asset_name(item_asset_path)),
                        "success",
                    ));
                }
                true
            }
            NetMessage::PurchaseDenied { req_id, reason } => {
                if self.is_host || from != HOST_PEER_ID {
                    return true;
                }
                self.purchases_denied = self.purchases_denied.saturating_add(1);
                let item_name = self
                    .pending_local_reqs
                    .remove(req_id)
                    .map(|p| pretty_asset_name(&p.item_asset_path))
                    .unwrap_or_else(|| "Item".to_string());
                let msg = match *reason {
                    PurchaseDenyReason::InsufficientCoins => {
                        format!("Not enough coins for {item_name}")
                    }
                    PurchaseDenyReason::AlreadyOwned => format!("Already own {item_name}"),
                    PurchaseDenyReason::InvalidAssetPath => {
                        format!("Unavailable shop item: {item_name}")
                    }
                };
                out_toasts.push((msg, "warning"));
                true
            }
            NetMessage::CampaignFlagsSync {
                completed_flags,
                unlocked_locations,
            } => {
                let (u_flags, d_flags) = deduplicate_strings(completed_flags);
                let (u_locs, d_locs) = deduplicate_strings(unlocked_locations);
                self.flag_duplicates_stripped = self
                    .flag_duplicates_stripped
                    .saturating_add((d_flags + d_locs) as u64);

                let mut added_flags = Vec::new();
                for f in u_flags {
                    if self.completed_flags.insert(f.clone()) {
                        added_flags.push(f);
                    }
                }
                let mut added_locs = Vec::new();
                for l in u_locs {
                    if self.unlocked_locations.insert(l.clone()) {
                        added_locs.push(l);
                    }
                }
                if let Some(g_ref) = g {
                    if !added_flags.is_empty() || !added_locs.is_empty() {
                        self.ue_apply_new_flags_and_unlocks(g_ref, &added_flags, &added_locs);
                    }
                }
                if self.is_host && (!added_flags.is_empty() || !added_locs.is_empty()) {
                    self.reconcile_flags_dirty = true;
                    out_msgs.push((
                        None,
                        NetMessage::CampaignFlagsSync {
                            completed_flags: self.completed_flags.iter().cloned().collect(),
                            unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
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
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) {
        let dt = crate::sync::sanitize_dt(dt, 0.25);
        self.cheer_widget_scan_cooldown_secs =
            (self.cheer_widget_scan_cooldown_secs - dt).max(0.0);

        if let Some((_, ref mut ttl)) = self.pending_guest_buy_cost {
            *ttl -= dt;
            if *ttl <= 0.0 {
                self.pending_guest_buy_cost = None;
            }
        }

        if !self.pending_out_msgs.is_empty() {
            out_msgs.append(&mut self.pending_out_msgs);
        }
        if !self.pending_toasts.is_empty() {
            out_toasts.append(&mut self.pending_toasts);
        }

        if !self.in_session {
            return;
        }

        // Reconcile local `Save_User_C` coin wallet if UE touched coins while Free Shopping is ON.
        if self.needs_free_shopping_coin_reconcile {
            self.needs_free_shopping_coin_reconcile = false;
            if let Some(g_ref) = g {
                self.ue_sync_save_user_coins(g_ref);
            }
            if self.is_host {
                out_msgs.push((
                    None,
                    NetMessage::CoinLedgerSync {
                        collected: self.ledger.all_collected(),
                        spent: self.ledger.spent_coins(),
                    },
                ));
            }
        }

        if self.needs_shop_widget_refresh {
            self.needs_shop_widget_refresh = false;
            if let Some(g_ref) = g {
                self.ue_refresh_visible_widgets(
                    g_ref,
                    &[
                        "UI_PlayerHUD_C",
                        "UI_DecorationEditor_V3_C",
                        "UI_ClothingSelect_C",
                        "UI_ShopBASE_C",
                        "UI_UserCoins_C",
                    ],
                );
            }
        }

        // Host: diff newly spent coins after native `RemoveCoins` and flush `CoinLedgerSync`
        // if no `AddOwned*` purchase commit drained them within 0.5s.
        if self.is_host
            && !self.free_shopping
            && (self.needs_spent_coins_diff || !self.pending_host_spent_guids.is_empty())
        {
            if self.needs_spent_coins_diff {
                if let Some(g_ref) = g {
                    let newly = self.ue_diff_host_spent_coins(g_ref);
                    if !newly.is_empty() {
                        self.needs_spent_coins_diff = false;
                    }
                }
            }
            self.host_spent_diff_age_secs += dt;
            if self.host_spent_diff_age_secs >= HOST_SPENT_FLUSH_SECS {
                self.needs_spent_coins_diff = false;
                self.host_spent_diff_age_secs = 0.0;
                if !self.pending_host_spent_guids.is_empty() {
                    self.pending_host_spent_guids.clear();
                    out_msgs.push((
                        None,
                        NetMessage::CoinLedgerSync {
                            collected: self.ledger.all_collected(),
                            spent: self.ledger.spent_coins(),
                        },
                    ));
                }
            }
        }

        if let Some(g_ref) = g {
            if !self.hydrated_from_save {
                self.hydrate_retry_cooldown_secs = (self.hydrate_retry_cooldown_secs - dt).max(0.0);
                if self.hydrate_retry_cooldown_secs <= 0.0 {
                    self.hydrate_retry_cooldown_secs = 0.50;
                    self.ue_hydrate_from_live_save_user(g_ref);
                }
            }
            if self.needs_coin_actor_scan && self.zone_settled {
                self.ue_hide_collected_world_coins(g_ref);
                self.needs_coin_actor_scan = false;
            }
            // Keep authoritative/synced CheerMeter HUD gauge pinned & visible EVERY tick when
            // not in a cutscene (preventing `UI_CheerMeter_v2_C::Tick` from fading opacity back to 0.0),
            // and hide cleanly during cutscenes so it never overlaps `UI_SkipCutsceneOverlay_C`.
            if self.cheer_override_active && self.zone_settled {
                let want_vis = self.cheer_visible && !self.cheer_cutscene_hidden;
                self.cheer_reassert_accum += dt;
                let do_material = self.cheer_reassert_accum >= 0.20;
                if do_material {
                    self.cheer_reassert_accum = 0.0;
                }
                self.ue_apply_cheer_visual_inner(g_ref, self.cheer_fraction, want_vis, do_material);
            }
        }

        // Host broadcasts CheerSync at 1-2 Hz ONLY when settled and changed by > 0.005 or visibility flip.
        if self.is_host && self.zone_settled && !self.local_zone.is_empty() {
            self.cheer_broadcast_accum += dt;
            if self.cheer_broadcast_accum >= CHEER_BROADCAST_INTERVAL_SECS {
                self.cheer_broadcast_accum = 0.0;
                if !self.cheer_override_active {
                    if let Some(g_ref) = g {
                        if let Some((frac, vis)) = self.ue_read_live_cheer_state(g_ref) {
                            if frac.is_finite() {
                                self.cheer_fraction = frac.clamp(0.0, 1.0);
                            }
                            self.cheer_visible = vis;
                        }
                    }
                }
                let changed = (self.cheer_fraction - self.last_sent_cheer_fraction).abs()
                    > CHEER_EPSILON
                    || self.cheer_visible != self.last_sent_cheer_visible;
                if changed {
                    self.last_sent_cheer_fraction = self.cheer_fraction;
                    self.last_sent_cheer_visible = self.cheer_visible;
                    out_msgs.push((
                        None,
                        NetMessage::CheerSync {
                            location_id: self.local_zone.clone(),
                            fraction: self.cheer_fraction,
                            visible: self.cheer_visible,
                        },
                    ));
                }
            }
        }

        // Host: lightweight 10.0s periodic ownership/ledger reconcile heartbeat when settled with peers.
        if self.is_host && self.zone_settled && !self.connected_peers.is_empty() {
            self.reconcile_accum_secs += dt;
            if self.reconcile_accum_secs >= PROGRESSION_RECONCILE_INTERVAL_SECS {
                self.reconcile_accum_secs = 0.0;
                self.emit_host_reconcile_heartbeat(g, out_msgs);
            }
        }
    }

    fn emit_host_reconcile_heartbeat(
        &mut self,
        g: Option<&EngineGlobals>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if let Some(g_ref) = g {
            if self.needs_spent_coins_diff {
                let _ = self.ue_diff_host_spent_coins(g_ref);
            }
        }

        let collected = self.ledger.all_collected();
        let spent = self.ledger.spent_coins();
        if !collected.is_empty() || !spent.is_empty() {
            out_msgs.push((None, NetMessage::CoinLedgerSync { collected, spent }));
        }

        let mut selected: Vec<(PurchaseKind, String)> =
            Vec::with_capacity(RECONCILE_MAX_UNLOCKS_PER_PULSE);
        let drain_n = self
            .reconcile_dirty_unlocks
            .len()
            .min(RECONCILE_MAX_UNLOCKS_PER_PULSE);
        for item in self.reconcile_dirty_unlocks.drain(..drain_n) {
            if !selected.contains(&item) {
                selected.push(item);
            }
        }

        if selected.len() < RECONCILE_MAX_UNLOCKS_PER_PULSE {
            let mut all_owned: Vec<(PurchaseKind, String)> =
                Vec::with_capacity(self.owned_decorations.len() + self.owned_clothing.len());
            for path in &self.owned_decorations {
                all_owned.push((PurchaseKind::Decoration, path.clone()));
            }
            for path in &self.owned_clothing {
                all_owned.push((PurchaseKind::Clothing, path.clone()));
            }
            if !all_owned.is_empty() {
                let total = all_owned.len();
                let start = self.reconcile_unlock_cursor % total;
                let mut visited = 0usize;
                let mut idx = start;
                while selected.len() < RECONCILE_MAX_UNLOCKS_PER_PULSE && visited < total {
                    let candidate = &all_owned[idx];
                    if !selected.contains(candidate) {
                        selected.push(candidate.clone());
                    }
                    idx = (idx + 1) % total;
                    visited += 1;
                }
                self.reconcile_unlock_cursor = idx;
            }
        }

        for (kind, item_asset_path) in selected {
            out_msgs.push((
                None,
                NetMessage::PurchaseCommit {
                    req_id: 0,
                    buyer_peer: self.local_peer_id,
                    item_asset_path,
                    kind,
                    spent_guids: Vec::new(),
                },
            ));
        }

        if self.reconcile_flags_dirty
            && (!self.completed_flags.is_empty() || !self.unlocked_locations.is_empty())
        {
            self.reconcile_flags_dirty = false;
            out_msgs.push((
                None,
                NetMessage::CampaignFlagsSync {
                    completed_flags: self.completed_flags.iter().cloned().collect(),
                    unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
                },
            ));
        }
    }

    pub fn rpc_collect_coin(
        &mut self,
        g: Option<&EngineGlobals>,
        coin_guid: Guid,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        if coin_guid.is_zero() {
            return Err("coin_guid cannot be zero".to_string());
        }
        let newly_collected = self.ledger.collect(coin_guid);
        if newly_collected {
            self.needs_coin_actor_scan = true;
            if let Some(g_ref) = g {
                self.ue_sync_save_user_coins(g_ref);
                if self.zone_settled {
                    self.ue_hide_collected_world_coins(g_ref);
                    self.needs_coin_actor_scan = false;
                }
            }
            if self.in_session {
                let target = if self.is_host { None } else { Some(HOST_PEER_ID) };
                out_msgs.push((
                    target,
                    NetMessage::CoinCollected {
                        peer_id: self.local_peer_id,
                        coin_guid,
                    },
                ));
            }
        }
        Ok(serde_json::json!({
            "ok": true,
            "coin_guid": coin_guid.to_hex(),
            "newly_collected": newly_collected,
            "coin_balance": self.ledger.balance(),
            "coins_collected_total": self.ledger.all_collected().len(),
            "coins_spent_total": self.ledger.spent_coins().len(),
        }))
    }

    pub fn rpc_request_purchase(
        &mut self,
        g: Option<&EngineGlobals>,
        item_asset_path: String,
        kind: PurchaseKind,
        cost: u32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> Result<serde_json::Value, String> {
        if !validate_purchase_asset(&item_asset_path, kind) {
            return Err(format!("unwhitelisted shop item path: {item_asset_path}"));
        }
        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
        let req_id = self.next_req_id;

        if self.is_host || !self.in_session {
            let outcome = self.host_arbitrate_purchase(
                g,
                self.local_peer_id,
                "Host",
                req_id,
                item_asset_path.clone(),
                kind,
                cost,
                out_msgs,
                out_toasts,
            );
            match outcome {
                Ok(spent) => Ok(serde_json::json!({
                    "ok": true,
                    "status": "committed",
                    "req_id": req_id,
                    "item_asset_path": item_asset_path,
                    "spent_count": spent.len(),
                    "coin_balance": self.ledger.balance(),
                })),
                Err(reason) => Ok(serde_json::json!({
                    "ok": false,
                    "status": "denied",
                    "req_id": req_id,
                    "reason": deny_reason_label(reason),
                    "coin_balance": self.ledger.balance(),
                })),
            }
        } else {
            let req_cost = if self.free_shopping { 0 } else { cost };
            self.pending_local_reqs.insert(
                req_id,
                PendingPurchase {
                    item_asset_path: item_asset_path.clone(),
                    kind,
                    cost: req_cost,
                },
            );
            out_msgs.push((
                Some(HOST_PEER_ID),
                NetMessage::PurchaseReq {
                    req_id,
                    item_asset_path: item_asset_path.clone(),
                    kind,
                    cost: req_cost,
                },
            ));
            Ok(serde_json::json!({
                "ok": true,
                "status": "requested",
                "req_id": req_id,
                "item_asset_path": item_asset_path,
                "cost": req_cost,
                "coin_balance": self.ledger.balance(),
            }))
        }
    }

    pub fn rpc_set_cheer(
        &mut self,
        g: Option<&EngineGlobals>,
        fraction: f32,
        visible: bool,
        complete_unlock: Option<String>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> Result<serde_json::Value, String> {
        let clamped = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            return Err("cheer fraction must be finite".to_string());
        };
        let zone = self.active_zone();
        let wants_complete = clamped >= 1.0 || complete_unlock.is_some();

        if self.in_session && !self.is_host {
            // Guest may update local preview fraction, but FullCheer completion MUST be Host-authoritative.
            self.cheer_fraction = clamped.min(0.999);
            self.cheer_visible = visible;
            self.cheer_override_active = visible || self.cheer_fraction > 0.0;
            let suppressed = wants_complete;
            if suppressed {
                self.guest_cheer_suppressions = self.guest_cheer_suppressions.saturating_add(1);
            }
            if let Some(g_ref) = g {
                self.ue_apply_cheer_visual(g_ref, self.cheer_fraction, self.cheer_visible);
            }
            return Ok(serde_json::json!({
                "ok": true,
                "location_id": zone,
                "cheer_fraction": self.cheer_fraction,
                "visible": self.cheer_visible,
                "guest_completion_suppressed": suppressed,
                "guest_cheer_suppressions": self.guest_cheer_suppressions,
            }));
        }

        self.cheer_fraction = clamped;
        self.cheer_visible = visible;
        self.cheer_override_active = visible || clamped > 0.0;
        self.last_sent_cheer_fraction = clamped;
        self.last_sent_cheer_visible = visible;

        if let Some(g_ref) = g {
            self.ue_apply_cheer_visual(g_ref, clamped, visible);
        }
        if self.in_session {
            out_msgs.push((
                None,
                NetMessage::CheerSync {
                    location_id: zone.clone(),
                    fraction: clamped,
                    visible,
                },
            ));
        }

        let mut completed_now = false;
        if wants_complete && self.cheer_completed_zones.insert(zone.clone()) {
            completed_now = true;
            self.completed_flags.insert(format!("cheer_complete_{zone}"));
            self.reconcile_flags_dirty = true;
            let clean_unlock = complete_unlock
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(ref uloc) = clean_unlock {
                self.unlocked_locations.insert(uloc.clone());
            }
            let loc_disp = display_location_name(&zone);
            let toast = match &clean_unlock {
                Some(u) => format!(
                    "Full Cheer reached in {loc_disp}! Unlocked {}!",
                    display_location_name(u)
                ),
                None => format!("Full Cheer reached in {loc_disp}!"),
            };
            out_toasts.push((toast, "success"));
            if let Some(g_ref) = g {
                self.ue_apply_cheer_completion(g_ref, &zone, clean_unlock.as_deref(), true);
            }
            if self.in_session {
                out_msgs.push((
                    None,
                    NetMessage::ZoneCheerCompleted {
                        location_id: zone.clone(),
                        unlocked_location_id: clean_unlock,
                    },
                ));
                out_msgs.push((
                    None,
                    NetMessage::CampaignFlagsSync {
                        completed_flags: self.completed_flags.iter().cloned().collect(),
                        unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
                    },
                ));
            }
        }

        Ok(serde_json::json!({
            "ok": true,
            "location_id": zone,
            "cheer_fraction": self.cheer_fraction,
            "visible": self.cheer_visible,
            "completed_now": completed_now,
            "cheer_completed_zones": self.cheer_completed_zones.iter().cloned().collect::<Vec<_>>(),
        }))
    }

    pub fn rpc_sync_flag(
        &mut self,
        g: Option<&EngineGlobals>,
        flag: Option<String>,
        unlock_loc: Option<String>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<serde_json::Value, String> {
        let clean_flag = flag.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let clean_loc = unlock_loc
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if clean_flag.is_none() && clean_loc.is_none() {
            return Err("must provide at least one of flag or unlock_loc".to_string());
        }

        let mut added_flags = Vec::new();
        let mut added_locs = Vec::new();
        if let Some(f) = clean_flag {
            if self.completed_flags.insert(f.clone()) {
                self.reconcile_flags_dirty = true;
                added_flags.push(f);
            } else {
                self.flag_duplicates_stripped = self.flag_duplicates_stripped.saturating_add(1);
            }
        }
        if let Some(l) = clean_loc {
            if self.unlocked_locations.insert(l.clone()) {
                self.reconcile_flags_dirty = true;
                added_locs.push(l);
            } else {
                self.flag_duplicates_stripped = self.flag_duplicates_stripped.saturating_add(1);
            }
        }

        if let Some(g_ref) = g {
            if !added_flags.is_empty() || !added_locs.is_empty() {
                self.ue_apply_new_flags_and_unlocks(g_ref, &added_flags, &added_locs);
            }
        }
        if self.in_session {
            let target = if self.is_host { None } else { Some(HOST_PEER_ID) };
            out_msgs.push((
                target,
                NetMessage::CampaignFlagsSync {
                    completed_flags: self.completed_flags.iter().cloned().collect(),
                    unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
                },
            ));
        }

        Ok(serde_json::json!({
            "ok": true,
            "added_flags": added_flags,
            "added_locations": added_locs,
            "completed_flags_count": self.completed_flags.len(),
            "unlocked_locations_count": self.unlocked_locations.len(),
            "flag_duplicates_stripped": self.flag_duplicates_stripped,
        }))
    }

    /// Mints `clamp_cheat_coins(amount)` unique deterministic CRDT coin GUIDs (`[0x53, 0x42, ...]`)
    /// into the shared wallet, updates live `Save_User_C`, and broadcasts `CoinLedgerSync`.
    pub fn grant_sandbox_coins(
        &mut self,
        g: Option<&EngineGlobals>,
        amount: u32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> u32 {
        let clamped = clamp_cheat_coins(amount);
        if clamped == 0 {
            return 0;
        }
        let mut granted = 0u32;
        while granted < clamped {
            let guid = self.next_sandbox_coin_guid();
            if self.ledger.collect(guid) {
                granted += 1;
            }
        }
        if let Some(g_ref) = g {
            self.ue_sync_save_user_coins(g_ref);
        }
        if self.in_session {
            out_msgs.push((
                None,
                NetMessage::CoinLedgerSync {
                    collected: self.ledger.all_collected(),
                    spent: self.ledger.spent_coins(),
                },
            ));
        }
        granted
    }

    fn next_sandbox_coin_guid(&mut self) -> Guid {
        loop {
            self.sandbox_coin_seq = self.sandbox_coin_seq.wrapping_add(1).max(1);
            let mut bytes = [0u8; 16];
            bytes[0] = 0x53; // 'S'
            bytes[1] = 0x42; // 'B'
            bytes[2] = 0x43; // 'C'
            bytes[3] = 0x4E; // 'N'
            bytes[4..8].copy_from_slice(&0x5A4E_DB01u32.to_le_bytes());
            bytes[8..16].copy_from_slice(&self.sandbox_coin_seq.to_le_bytes());
            let guid = Guid::new(bytes);
            if !self.ledger.is_world_coin_hidden(&guid) {
                return guid;
            }
        }
    }

    /// Unlocks all 66 verified `DS_*` decoration styles (skipping already-owned), applies locally
    /// via `AddOwnedDecoration`, and emits `PurchaseCommit { req_id: 0, spent_guids: [] }` per new style.
    pub fn unlock_all_decorations(
        &mut self,
        g: Option<&EngineGlobals>,
        buyer_peer: PeerId,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> usize {
        let mut newly_unlocked = Vec::new();
        for &path in ALL_DECORATION_STYLES {
            if self.owned_decorations.insert(path.to_string()) {
                self.record_reconcile_dirty_unlock(PurchaseKind::Decoration, path);
                self.purchases_committed = self.purchases_committed.saturating_add(1);
                newly_unlocked.push(path.to_string());
            }
        }
        if newly_unlocked.is_empty() {
            if let Some(g_ref) = g {
                self.ue_refresh_decoration_editor_icons(g_ref);
            }
            return 0;
        }
        if let Some(g_ref) = g {
            self.ue_apply_bulk_unlocks(g_ref, &newly_unlocked, PurchaseKind::Decoration);
        }
        if self.in_session {
            for item_asset_path in &newly_unlocked {
                out_msgs.push((
                    None,
                    NetMessage::PurchaseCommit {
                        req_id: 0,
                        buyer_peer,
                        item_asset_path: item_asset_path.clone(),
                        kind: PurchaseKind::Decoration,
                        spent_guids: Vec::new(),
                    },
                ));
            }
        }
        newly_unlocked.len()
    }

    /// Unlocks all 36 verified clothing items (`CL_*`, `CI_*`, `PDA_CL_*`), skipping already-owned,
    /// applies locally via `AddOwnedClothingItem`, and emits `PurchaseCommit { req_id: 0, spent_guids: [] }`.
    pub fn unlock_all_outfits(
        &mut self,
        g: Option<&EngineGlobals>,
        buyer_peer: PeerId,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> usize {
        let mut newly_unlocked = Vec::new();
        for &(path, _) in ALL_CLOTHING_ITEM_PATHS {
            if self.owned_clothing.insert(path.to_string()) {
                self.record_reconcile_dirty_unlock(PurchaseKind::Clothing, path);
                self.purchases_committed = self.purchases_committed.saturating_add(1);
                newly_unlocked.push(path.to_string());
            }
        }
        if newly_unlocked.is_empty() {
            if let Some(g_ref) = g {
                self.ue_refresh_decoration_editor_icons(g_ref);
            }
            return 0;
        }
        if let Some(g_ref) = g {
            self.ue_apply_bulk_unlocks(g_ref, &newly_unlocked, PurchaseKind::Clothing);
        }
        if self.in_session {
            for item_asset_path in &newly_unlocked {
                out_msgs.push((
                    None,
                    NetMessage::PurchaseCommit {
                        req_id: 0,
                        buyer_peer,
                        item_asset_path: item_asset_path.clone(),
                        kind: PurchaseKind::Clothing,
                        spent_guids: Vec::new(),
                    },
                ));
            }
        }
        newly_unlocked.len()
    }

    /// Unlocks all 21 campaign neighborhoods, strictly deduplicating against both CRDT state and
    /// live `Save_User_C.UnlockedLocations` (since `AddUnlockedLocation` uses `Array_Add`),
    /// and broadcasts `CampaignFlagsSync`.
    pub fn unlock_all_locations(
        &mut self,
        g: Option<&EngineGlobals>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> usize {
        if let Some(g_ref) = g {
            if let Some(su) = self.resolve_save_user(g_ref) {
                let existing = unsafe { read_fstring_tarray_prop(g_ref, su, "UnlockedLocations") };
                let (u, d) = deduplicate_strings(&existing);
                self.flag_duplicates_stripped =
                    self.flag_duplicates_stripped.saturating_add(d as u64);
                self.unlocked_locations.extend(u);
            }
        }
        let mut newly_unlocked = Vec::new();
        for &(loc_id, _, _) in CAMPAIGN_LOCATIONS {
            if self.unlocked_locations.insert(loc_id.to_string()) {
                newly_unlocked.push(loc_id.to_string());
            }
        }
        if newly_unlocked.is_empty() {
            if let Some(g_ref) = g {
                self.ue_refresh_decoration_editor_icons(g_ref);
            }
            return 0;
        }
        self.reconcile_flags_dirty = true;
        if let Some(g_ref) = g {
            self.ue_apply_new_flags_and_unlocks(g_ref, &[], &newly_unlocked);
        }
        if self.in_session {
            out_msgs.push((
                None,
                NetMessage::CampaignFlagsSync {
                    completed_flags: self.completed_flags.iter().cloned().collect(),
                    unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
                },
            ));
        }
        newly_unlocked.len()
    }

    /// Fills the active zone's CheerMeter to 100% through the Host-authoritative progression path,
    /// broadcasting `CheerSync(1.0, visible=true)` and `ZoneCheerCompleted` (+ `CampaignFlagsSync`).
    pub fn fill_current_zone_cheer(
        &mut self,
        g: Option<&EngineGlobals>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> String {
        let zone = self.active_zone();
        self.cheer_fraction = 1.0;
        self.cheer_visible = true;
        self.cheer_override_active = true;
        self.last_sent_cheer_fraction = 1.0;
        self.last_sent_cheer_visible = true;

        if let Some(g_ref) = g {
            self.ue_apply_cheer_visual(g_ref, 1.0, true);
        }
        if self.in_session {
            out_msgs.push((
                None,
                NetMessage::CheerSync {
                    location_id: zone.clone(),
                    fraction: 1.0,
                    visible: true,
                },
            ));
        }
        if self.cheer_completed_zones.insert(zone.clone()) {
            self.completed_flags.insert(format!("cheer_complete_{zone}"));
            self.reconcile_flags_dirty = true;
            if let Some(g_ref) = g {
                self.ue_apply_cheer_completion(g_ref, &zone, None, true);
            }
            if self.in_session {
                out_msgs.push((
                    None,
                    NetMessage::ZoneCheerCompleted {
                        location_id: zone.clone(),
                        unlocked_location_id: None,
                    },
                ));
                out_msgs.push((
                    None,
                    NetMessage::CampaignFlagsSync {
                        completed_flags: self.completed_flags.iter().cloned().collect(),
                        unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
                    },
                ));
            }
        }
        zone
    }

    pub fn snapshot(&self) -> ProgressionSyncSnapshot {
        ProgressionSyncSnapshot {
            in_session: self.in_session,
            is_host: self.is_host,
            local_peer_id: self.local_peer_id,
            local_zone: self.local_zone.clone(),
            zone_settled: self.zone_settled,
            coin_balance: self.ledger.balance(),
            coins_collected_total: self.ledger.all_collected().len(),
            coins_spent_total: self.ledger.spent_coins().len(),
            world_coins_hidden: self.world_coins_hidden,
            cheer_fraction: self.cheer_fraction,
            cheer_visible: self.cheer_visible,
            cheer_completed_zones: self.cheer_completed_zones.iter().cloned().collect(),
            guest_cheer_suppressions: self.guest_cheer_suppressions,
            owned_decorations: self.owned_decorations.iter().cloned().collect(),
            owned_clothing: self.owned_clothing.iter().cloned().collect(),
            completed_flags: self.completed_flags.iter().cloned().collect(),
            unlocked_locations: self.unlocked_locations.iter().cloned().collect(),
            purchases_committed: self.purchases_committed,
            purchases_denied: self.purchases_denied,
            pending_purchase_reqs: self.pending_local_reqs.len(),
            shop_names_verified: VERIFIED_SHOPS.len(),
            flag_duplicates_stripped: self.flag_duplicates_stripped,
            free_shopping: self.free_shopping,
        }
    }

    fn active_zone(&self) -> String {
        if self.local_zone.is_empty() {
            "TutHome".to_string()
        } else {
            self.local_zone.clone()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn host_arbitrate_purchase(
        &mut self,
        g: Option<&EngineGlobals>,
        buyer_peer: PeerId,
        buyer_name: &str,
        req_id: u32,
        item_asset_path: String,
        kind: PurchaseKind,
        cost: u32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
        out_toasts: &mut Vec<(String, &'static str)>,
    ) -> Result<Vec<Guid>, PurchaseDenyReason> {
        if self.needs_spent_coins_diff && !self.free_shopping {
            if let Some(g_ref) = g {
                let _ = self.ue_diff_host_spent_coins(g_ref);
            }
        }
        let already_owned = match kind {
            PurchaseKind::Decoration => self.owned_decorations.contains(&item_asset_path),
            PurchaseKind::Clothing => self.owned_clothing.contains(&item_asset_path),
        };
        let effective_cost = if self.free_shopping { 0 } else { cost as usize };
        match self
            .ledger
            .authorize_purchase(&item_asset_path, kind, effective_cost, already_owned)
        {
            Ok(spent_guids) => {
                match kind {
                    PurchaseKind::Decoration => {
                        self.owned_decorations.insert(item_asset_path.clone());
                    }
                    PurchaseKind::Clothing => {
                        self.owned_clothing.insert(item_asset_path.clone());
                    }
                }
                self.record_reconcile_dirty_unlock(kind, &item_asset_path);
                self.purchases_committed = self.purchases_committed.saturating_add(1);
                self.needs_coin_actor_scan = true;
                if let Some(g_ref) = g {
                    self.ue_apply_purchase_commit(g_ref, &item_asset_path, kind);
                }
                if buyer_peer != self.local_peer_id {
                    let who = if !buyer_name.trim().is_empty() {
                        buyer_name.trim().to_string()
                    } else {
                        format!("Player {}", buyer_peer.saturating_add(1))
                    };
                    out_toasts.push((
                        format!("{who} unlocked {}!", pretty_asset_name(&item_asset_path)),
                        "success",
                    ));
                }
                if self.in_session {
                    out_msgs.push((
                        None,
                        NetMessage::PurchaseCommit {
                            req_id,
                            buyer_peer,
                            item_asset_path,
                            kind,
                            spent_guids: spent_guids.clone(),
                        },
                    ));
                }
                Ok(spent_guids)
            }
            Err(reason) => {
                self.purchases_denied = self.purchases_denied.saturating_add(1);
                if buyer_peer != self.local_peer_id && self.in_session {
                    out_msgs.push((Some(buyer_peer), NetMessage::PurchaseDenied { req_id, reason }));
                } else {
                    let item_name = pretty_asset_name(&item_asset_path);
                    let msg = match reason {
                        PurchaseDenyReason::InsufficientCoins => {
                            format!("Not enough coins for {item_name}")
                        }
                        PurchaseDenyReason::AlreadyOwned => format!("Already own {item_name}"),
                        PurchaseDenyReason::InvalidAssetPath => {
                            format!("Unavailable shop item: {item_name}")
                        }
                    };
                    out_toasts.push((msg, "warning"));
                }
                Err(reason)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// UE5 Runtime Bridge (Game-Thread, FWeakObjectPtr + with_mod_call_guard)
// ---------------------------------------------------------------------------

impl ProgressionSyncManager {
    pub fn invalidate_save_user_cache(&mut self) {
        self.save_user_weak = FWeakObjectPtr::INVALID;
    }

    fn resolve_save_user(&mut self, g: &EngineGlobals) -> Option<*mut UObject> {
        unsafe {
            if let Some(ptr) = ue_ui::resolve_weak(g, self.save_user_weak) {
                return Some(ptr);
            }
            if let Some(gi) = ue_ui::find_live_objects_by_class(g, "GameInstance_LUTT_C")
                .into_iter()
                .next()
            {
                if let Some(su) = ue_ui::read_obj_prop(g, gi, "CurrentUserSave") {
                    self.save_user_weak = ue_ui::make_weak(g, su);
                    return Some(su);
                }
            }
            let su = ue_ui::find_live_objects_by_class(g, "Save_User_C")
                .into_iter()
                .next()?;
            self.save_user_weak = ue_ui::make_weak(g, su);
            Some(su)
        }
    }

    /// Collect ALL live HUD `UI_CheerMeter_v2_C` widget instances using cached `FWeakObjectPtr`s
    /// with a `>= 0.50s` throttled `GUObjectArray` rescan on cache miss.
    unsafe fn collect_live_hud_cheer_widgets(&mut self, g: &EngineGlobals) -> Vec<*mut UObject> {
        let mut live_cached: Vec<*mut UObject> = Vec::new();
        let mut retained_weaks: Vec<FWeakObjectPtr> = Vec::new();
        for &w in &self.cheer_widget_weaks {
            if let Some(ptr) = ue_ui::resolve_weak(g, w) {
                if !live_cached.contains(&ptr) {
                    live_cached.push(ptr);
                    retained_weaks.push(w);
                }
            }
        }
        if !live_cached.is_empty() {
            self.cheer_widget_weaks = retained_weaks;
            if let Some(&first_w) = self.cheer_widget_weaks.first() {
                self.cheer_widget_weak = first_w;
            }
            return live_cached;
        }
        if let Some(ptr) = ue_ui::resolve_weak(g, self.cheer_widget_weak) {
            self.cheer_widget_weaks = vec![self.cheer_widget_weak];
            return vec![ptr];
        }

        // Cache empty or expired: throttle full `GUObjectArray` scan to at most once every 0.50s.
        if self.cheer_widget_scan_cooldown_secs > 0.0 {
            return Vec::new();
        }
        self.cheer_widget_scan_cooldown_secs = 0.50;

        let mut out: Vec<*mut UObject> = Vec::new();
        for hud in ue_ui::find_live_objects_by_class(g, "UI_PlayerHUD_C") {
            let in_vp = ue_ui::find_fn_on_obj(g, hud, "IsInViewport")
                .and_then(|f| {
                    let mut p = ue_ui::DynParams::new();
                    p.call(g, hud, f).ok()?;
                    p.read_prop::<u8>(g, f, "ReturnValue").map(|v| v != 0)
                })
                .unwrap_or(false);
            if let Some(cm) = ue_ui::read_obj_prop(g, hud, "UI_CheerMeter_v2") {
                if !out.contains(&cm) {
                    if in_vp {
                        out.insert(0, cm);
                    } else {
                        out.push(cm);
                    }
                }
            }
        }
        for w in ue_ui::find_live_objects_by_class(g, "UI_CheerMeter_v2_C") {
            if !out.contains(&w) {
                out.push(w);
            }
        }
        self.cheer_widget_weaks = out.iter().map(|&ptr| ue_ui::make_weak(g, ptr)).collect();
        self.cheer_widget_weak = self
            .cheer_widget_weaks
            .first()
            .copied()
            .unwrap_or(FWeakObjectPtr::INVALID);
        out
    }

    fn resolve_cheer_widget(&mut self, g: &EngineGlobals) -> Option<*mut UObject> {
        unsafe { self.collect_live_hud_cheer_widgets(g).into_iter().next() }
    }

    fn ue_diff_host_spent_coins(&mut self, g: &EngineGlobals) -> Vec<Guid> {
        let Some(su) = self.resolve_save_user(g) else {
            return Vec::new();
        };
        let live_spent = unsafe { read_guid_tarray_prop(g, su, "SpentCoins") };
        self.diff_host_spent_coins_slice(&live_spent)
    }

    fn ue_hydrate_from_live_save_user(&mut self, g: &EngineGlobals) {
        let Some(su) = self.resolve_save_user(g) else {
            return;
        };
        unsafe {
            let coins = read_guid_tarray_prop(g, su, "Coins");
            let spent = read_guid_tarray_prop(g, su, "SpentCoins");
            if !coins.is_empty() || !spent.is_empty() {
                self.ledger.merge(&CoinLedgerCrdt::from_save_arrays(&coins, &spent));
                self.needs_coin_actor_scan = true;
            }
            let flags = read_fstring_tarray_prop(g, su, "CompletedFlags");
            if !flags.is_empty() {
                let (u, d) = deduplicate_strings(&flags);
                self.flag_duplicates_stripped = self.flag_duplicates_stripped.saturating_add(d as u64);
                self.completed_flags.extend(u);
            }
            let locs = read_fstring_tarray_prop(g, su, "UnlockedLocations");
            if !locs.is_empty() {
                let (u, d) = deduplicate_strings(&locs);
                self.flag_duplicates_stripped = self.flag_duplicates_stripped.saturating_add(d as u64);
                self.unlocked_locations.extend(u);
            }
        }
        self.hydrated_from_save = true;
    }

    fn ue_read_live_cheer_state(&mut self, g: &EngineGlobals) -> Option<(f32, bool)> {
        let widget = self.resolve_cheer_widget(g)?;
        unsafe {
            let pool = global_name_pool(g)?;
            let cls = (*widget).class_private;
            if cls.is_null() {
                return None;
            }
            let info = resolve_property_offset(&(*cls).base, pool, "CurrentCheerFraction")?;
            let addr = (widget as usize).saturating_add(info.offset);
            let frac = if info.element_size == 8 && is_readable_range(addr, 8) {
                *(addr as *const f64) as f32
            } else if info.element_size == 4 && is_readable_range(addr, 4) {
                *(addr as *const f32)
            } else {
                return None;
            };
            let vis = ue_ui::get_widget_visibility(g, widget)
                .map(|v| {
                    v == slate_visibility::VISIBLE
                        || v == slate_visibility::HIT_TEST_INVISIBLE
                        || v == slate_visibility::SELF_HIT_TEST_INVISIBLE
                })
                .unwrap_or(true);
            Some((frac, vis))
        }
    }

    fn ue_apply_cheer_visual(&mut self, g: &EngineGlobals, fraction: f32, visible: bool) {
        self.ue_apply_cheer_visual_inner(g, fraction, visible && !self.cheer_cutscene_hidden, true);
    }

    fn ue_apply_cheer_visual_inner(
        &mut self,
        g: &EngineGlobals,
        fraction: f32,
        visible: bool,
        update_material: bool,
    ) {
        let safe_fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let widgets = unsafe { self.collect_live_hud_cheer_widgets(g) };
        if widgets.is_empty() {
            return;
        }
        self.is_replaying = true;
        unsafe {
            let pool = global_name_pool(g);
            with_mod_call_guard(|| {
                for widget in widgets {
                    if widget.is_null() || (*widget).class_private.is_null() {
                        continue;
                    }
                    // Write `CurrentCheerFraction`, `TotalCheer`, and `CurrentNeedleAngle`.
                    if let Some(pool) = pool {
                        let cls = &(*(*widget).class_private).base;
                        if let Some(info) =
                            resolve_property_offset(cls, pool, "CurrentCheerFraction")
                        {
                            let addr = (widget as usize).saturating_add(info.offset);
                            if info.element_size == 8 && is_readable_range(addr, 8) {
                                *(addr as *mut f64) = safe_fraction as f64;
                            } else if info.element_size == 4 && is_readable_range(addr, 4) {
                                *(addr as *mut f32) = safe_fraction;
                            }
                        }
                        if let Some(info) = resolve_property_offset(cls, pool, "CurrentNeedleAngle")
                        {
                            let addr = (widget as usize).saturating_add(info.offset);
                            let angle = -90.0 + (safe_fraction as f64) * 180.0;
                            if info.element_size == 8 && is_readable_range(addr, 8) {
                                *(addr as *mut f64) = angle;
                            } else if info.element_size == 4 && is_readable_range(addr, 4) {
                                *(addr as *mut f32) = angle as f32;
                            }
                        }
                        if update_material {
                            if let Some(info) = resolve_property_offset(cls, pool, "TotalCheer") {
                                let req_total = ue_ui::find_fn_on_obj(g, widget, "GetRequiredTotalCheer")
                                    .and_then(|f| {
                                        let mut p = ue_ui::DynParams::new();
                                        p.call(g, widget, f).ok()?;
                                        p.read_prop::<f64>(g, f, "Cheer")
                                    })
                                    .filter(|v| v.is_finite() && *v > 0.0)
                                    .unwrap_or(100.0);
                                let addr = (widget as usize).saturating_add(info.offset);
                                if info.element_size == 8 && is_readable_range(addr, 8) {
                                    *(addr as *mut f64) = req_total * (safe_fraction as f64);
                                }
                            }
                        }
                    }

                    if visible {
                        // Unhide widget + cached ancestor wrapper panels inside `UI_PlayerHUD_C`
                        // without repeating 6-level `GetParent` UObject walks every frame.
                        ue_ui::set_widget_visibility(g, widget, slate_visibility::HIT_TEST_INVISIBLE);
                        ue_ui::set_widget_render_opacity(g, widget, 1.0);
                        let widget_weak = ue_ui::make_weak(g, widget);
                        let ancestor_weaks = self.cheer_ancestor_cache.resolve_or_walk(
                            widget_weak,
                            |w| ue_ui::resolve_weak(g, w).is_some(),
                            || {
                                let mut found = Vec::with_capacity(MAX_CHEER_ANCESTOR_DEPTH);
                                let mut cur = widget;
                                for _ in 0..MAX_CHEER_ANCESTOR_DEPTH {
                                    let Some(gf) = ue_ui::find_fn_on_obj(g, cur, "GetParent") else {
                                        break;
                                    };
                                    let mut gp = ue_ui::DynParams::new();
                                    if gp.call(g, cur, gf).is_err() {
                                        break;
                                    }
                                    let Some(par) =
                                        gp.read_prop::<*mut UObject>(g, gf, "ReturnValue")
                                    else {
                                        break;
                                    };
                                    if par.is_null()
                                        || !is_readable_range(par as usize, size_of::<UObject>())
                                    {
                                        break;
                                    }
                                    let par_weak = ue_ui::make_weak(g, par);
                                    if par_weak.is_explicitly_null() || found.contains(&par_weak) {
                                        break;
                                    }
                                    found.push(par_weak);
                                    cur = par;
                                }
                                found
                            },
                        );
                        for par_weak in ancestor_weaks {
                            let Some(par) = ue_ui::resolve_weak(g, par_weak) else {
                                continue;
                            };
                            if let Some(pv) = ue_ui::get_widget_visibility(g, par) {
                                if pv == slate_visibility::COLLAPSED
                                    || pv == slate_visibility::HIDDEN
                                {
                                    ue_ui::set_widget_visibility(
                                        g,
                                        par,
                                        slate_visibility::SELF_HIT_TEST_INVISIBLE,
                                    );
                                }
                            }
                            ue_ui::set_widget_render_opacity(g, par, 1.0);
                        }
                        // Ensure key visual sub-widgets inside `UI_CheerMeter_v2_C` are visible
                        // (intentionally excluding `TextBlock_77`, which is LUTT's hidden dev debug readout).
                        for child_prop in ["BG", "Cover", "Glow", "Needle"] {
                            if let Some(ch) = ue_ui::read_obj_prop(g, widget, child_prop) {
                                if let Some(cv) = ue_ui::get_widget_visibility(g, ch) {
                                    if cv == slate_visibility::COLLAPSED
                                        || cv == slate_visibility::HIDDEN
                                    {
                                        ue_ui::set_widget_visibility(
                                            g,
                                            ch,
                                            slate_visibility::HIT_TEST_INVISIBLE,
                                        );
                                    }
                                }
                                ue_ui::set_widget_render_opacity(g, ch, 1.0);
                            }
                        }
                    } else {
                        ue_ui::set_widget_visibility(g, widget, slate_visibility::HIDDEN);
                    }

                    // Invoke `UI_CheerMeter_v2_C::Update_UI_Material()` so gauge material & needle refresh immediately!
                    if update_material {
                        if let Some(upd_fn) = ue_ui::find_fn_on_obj(g, widget, "Update_UI_Material") {
                            let mut p = ue_ui::DynParams::new();
                            let _ = p.call(g, widget, upd_fn);
                        }
                    }
                }
            });
        }
        self.is_replaying = false;
    }

    fn ue_apply_cheer_completion(
        &mut self,
        g: &EngineGlobals,
        location_id: &str,
        unlocked_loc: Option<&str>,
        celebrate_local_widget: bool,
    ) {
        self.is_replaying = true;
        if let Some(su) = self.resolve_save_user(g) {
            unsafe {
                call_string_fn(g, su, "MarkLocationComplete", location_id);
                if let Some(uloc) = unlocked_loc {
                    call_string_fn(g, su, "AddUnlockedLocation", uloc);
                }
            }
        }
        self.is_replaying = false;
        if celebrate_local_widget {
            // Update visual cheer meter to full (1.0, visible) cleanly without invoking
            // `FullCheerReachedDispatcher` / `OnFullCheerReached`: native full-cheer spawns a
            // physics burst of `BP_Coin_C` reward coins with non-matching GUIDs and triggers
            // Midtown Blueprint re-entrancy crashes; Host remains sole coin-spawn authority.
            debug_assert!(!self.should_invoke_cheer_dispatcher_on_completion());
            self.ue_apply_cheer_visual(g, 1.0, true);
        }
    }

    fn ue_hide_collected_world_coins(&mut self, g: &EngineGlobals) {
        let coins = unsafe { ue_ui::find_live_objects_by_class(g, "BP_Coin_C") };
        for actor in coins {
            unsafe {
                let Some(guid) = read_actor_coin_guid(g, actor) else {
                    continue;
                };
                if !self.ledger.is_world_coin_hidden(&guid) {
                    continue;
                }
                if is_actor_hidden(g, actor) {
                    continue;
                }
                with_mod_call_guard(|| {
                    if let Some(col_fn) = ue_ui::find_fn_on_obj(g, actor, "SetActorEnableCollision") {
                        let mut p = ue_ui::DynParams::new();
                        let _ = p.write_bool(g, col_fn, "bNewActorEnableCollision", false);
                        let _ = p.call(g, actor, col_fn);
                    }
                    if let Some(hide_fn) = ue_ui::find_fn_on_obj(g, actor, "SetActorHiddenInGame") {
                        let mut p = ue_ui::DynParams::new();
                        let _ = p.write_bool(g, hide_fn, "bNewHidden", true);
                        let _ = p.call(g, actor, hide_fn);
                    }
                });
                self.world_coins_hidden = self.world_coins_hidden.saturating_add(1);
            }
        }
    }

    fn ue_sync_save_user_coins(&mut self, g: &EngineGlobals) {
        let Some(su) = self.resolve_save_user(g) else {
            return;
        };
        let avail = self.ledger.available_coins();
        let spent = self.ledger.spent_coins();
        let balance = avail.len() as i32;
        self.is_replaying = true;
        unsafe {
            write_guid_tarray_prop(g, su, "Coins", &avail);
            write_guid_tarray_prop(g, su, "SpentCoins", &spent);
            if let Some(fn_ptr) = ue_ui::find_fn_on_obj(g, su, "CoinValueUpdated") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_prop::<i32>(g, fn_ptr, "NewCoinValue", balance)
                    || p.write_prop::<i32>(g, fn_ptr, "Coins", balance)
                    || p.write_prop::<i32>(g, fn_ptr, "TotalCoins", balance);
                with_mod_call_guard(|| {
                    let _ = p.call(g, su, fn_ptr);
                });
            }
        }
        self.ue_refresh_visible_widgets(g, &["UI_UserCoins_C"]);
        self.is_replaying = false;
    }

    fn ue_apply_purchase_commit(
        &mut self,
        g: &EngineGlobals,
        item_asset_path: &str,
        kind: PurchaseKind,
    ) {
        self.ue_sync_save_user_coins(g);
        let Some(su) = self.resolve_save_user(g) else {
            return;
        };
        self.is_replaying = true;
        unsafe {
            let asset_obj = load_asset_object(g, item_asset_path);
            if !asset_obj.is_null() {
                let fn_name = match kind {
                    PurchaseKind::Decoration => "AddOwnedDecoration",
                    PurchaseKind::Clothing => "AddOwnedClothingItem",
                };
                if let Some(func) = ue_ui::find_fn_on_obj(g, su, fn_name) {
                    let mut p = ue_ui::DynParams::new();
                    let _ = write_first_obj_param(g, func, &mut p, asset_obj);
                    with_mod_call_guard(|| {
                        let _ = p.call(g, su, func);
                    });
                }
            }
        }
        self.ue_refresh_visible_widgets(
            g,
            &[
                "UI_PlayerHUD_C",
                "UI_DecorationEditor_V3_C",
                "UI_ClothingSelect_C",
                "UI_ShopBASE_C",
                "UI_UserCoins_C",
            ],
        );
        self.is_replaying = false;
    }

    fn ue_apply_single_unlock_only(
        &mut self,
        g: &EngineGlobals,
        item_asset_path: &str,
        kind: PurchaseKind,
    ) {
        let Some(su) = self.resolve_save_user(g) else {
            return;
        };
        self.is_replaying = true;
        unsafe {
            let asset_obj = load_asset_object(g, item_asset_path);
            if !asset_obj.is_null() {
                let fn_name = match kind {
                    PurchaseKind::Decoration => "AddOwnedDecoration",
                    PurchaseKind::Clothing => "AddOwnedClothingItem",
                };
                if let Some(func) = ue_ui::find_fn_on_obj(g, su, fn_name) {
                    let mut p = ue_ui::DynParams::new();
                    let _ = write_first_obj_param(g, func, &mut p, asset_obj);
                    with_mod_call_guard(|| {
                        let _ = p.call(g, su, func);
                    });
                }
            }
        }
        self.is_replaying = false;
    }

    fn ue_apply_bulk_unlocks(
        &mut self,
        g: &EngineGlobals,
        item_asset_paths: &[String],
        kind: PurchaseKind,
    ) {
        let Some(su) = self.resolve_save_user(g) else {
            return;
        };
        let fn_name = match kind {
            PurchaseKind::Decoration => "AddOwnedDecoration",
            PurchaseKind::Clothing => "AddOwnedClothingItem",
        };
        self.is_replaying = true;
        unsafe {
            if let Some(func) = ue_ui::find_fn_on_obj(g, su, fn_name) {
                for item_asset_path in item_asset_paths {
                    let asset_obj = load_asset_object(g, item_asset_path);
                    if !asset_obj.is_null() {
                        let mut p = ue_ui::DynParams::new();
                        let _ = write_first_obj_param(g, func, &mut p, asset_obj);
                        with_mod_call_guard(|| {
                            let _ = p.call(g, su, func);
                        });
                    }
                }
            }
        }
        self.ue_refresh_visible_widgets(
            g,
            &[
                "UI_PlayerHUD_C",
                "UI_DecorationEditor_V3_C",
                "UI_ClothingSelect_C",
                "UI_ShopBASE_C",
                "UI_UserCoins_C",
            ],
        );
        self.is_replaying = false;
    }

    fn ue_apply_new_flags_and_unlocks(
        &mut self,
        g: &EngineGlobals,
        new_flags: &[String],
        new_locs: &[String],
    ) {
        let Some(su) = self.resolve_save_user(g) else {
            return;
        };
        self.is_replaying = true;
        unsafe {
            let live_locs: BTreeSet<String> = if new_locs.is_empty() {
                BTreeSet::new()
            } else {
                read_fstring_tarray_prop(g, su, "UnlockedLocations")
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            };
            for f in new_flags {
                call_string_fn(g, su, "AddCompletedFlag", f);
            }
            let mut added_live = BTreeSet::new();
            for l in new_locs {
                let clean = l.trim();
                if !clean.is_empty()
                    && !live_locs.contains(clean)
                    && added_live.insert(clean.to_string())
                {
                    call_string_fn(g, su, "AddUnlockedLocation", clean);
                }
            }
        }
        self.is_replaying = false;
    }

    fn ue_refresh_decoration_editor_icons(&self, g: &EngineGlobals) {
        unsafe {
            for w in ue_ui::find_live_objects_by_class(g, "UI_DecorationEditor_V3_C") {
                if w.is_null() || (*w).is_being_destroyed() {
                    continue;
                }
                if let Some(func) = ue_ui::find_fn_on_obj(g, w, "UpdateIcons") {
                    if (*func).num_parms == 0 && (*func).parms_size == 0 {
                        let mut p = ue_ui::DynParams::new();
                        with_mod_call_guard(|| {
                            let _ = p.call(g, w, func);
                        });
                    }
                }
            }
        }
    }

    fn ue_refresh_visible_widgets(&self, g: &EngineGlobals, class_names: &[&str]) {
        const REFRESH_FNS: &[&str] = &[
            "UpdateIcons",
            "Refresh",
            "UpdateUI",
            "UpdateCoins",
            "RefreshItems",
            "RefreshShop",
            "UpdateOwnedItems",
        ];
        if class_names.contains(&"UI_DecorationEditor_V3_C") {
            self.ue_refresh_decoration_editor_icons(g);
        }
        unsafe {
            for &cls_name in class_names {
                if cls_name == "UI_DecorationEditor_V3_C" {
                    continue;
                }
                for w in ue_ui::find_live_objects_by_class(g, cls_name) {
                    let vis = ue_ui::get_widget_visibility(g, w).unwrap_or(slate_visibility::COLLAPSED);
                    if vis == slate_visibility::COLLAPSED || vis == slate_visibility::HIDDEN {
                        continue;
                    }
                    for &rfn in REFRESH_FNS {
                        if let Some(func) = ue_ui::find_fn_on_obj(g, w, rfn) {
                            if (*func).num_parms == 0 {
                                let mut p = ue_ui::DynParams::new();
                                with_mod_call_guard(|| {
                                    let _ = p.call(g, w, func);
                                });
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Low-Level UE5 Reflection Helpers
// ---------------------------------------------------------------------------

unsafe fn is_save_user_obj(g: &EngineGlobals, obj: *mut UObject) -> bool {
    if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
        return false;
    }
    let cls = (*obj).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    pool.resolve_name((*cls).base.base.base.name_private)
        .is_some_and(|n| n.contains("Save_User"))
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
        parts.push(pool.resolve_name((*cur).name_private)?);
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

unsafe fn load_asset_object(g: &EngineGlobals, path: &str) -> *mut UObject {
    let found = static_find_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path, false);
    if !found.is_null() {
        return found;
    }
    static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path)
}

unsafe fn read_actor_coin_guid(g: &EngineGlobals, actor: *mut UObject) -> Option<Guid> {
    if actor.is_null() || (*actor).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let cls = &(*(*actor).class_private).base;
    for prop_name in ["CoinGUID", "CoinGuid", "GUID"] {
        if let Some(info) = resolve_property_offset(cls, pool, prop_name) {
            let addr = (actor as usize).saturating_add(info.offset);
            if is_readable_range(addr, size_of::<FGuid>()) {
                let gval = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
                if !gval.is_zero() {
                    return Some(gval);
                }
            }
        }
    }
    None
}

unsafe fn read_coin_guid_from_obj_or_parms(
    g: &EngineGlobals,
    obj: *mut UObject,
    func_name: &str,
    parms: *mut c_void,
) -> Option<Guid> {
    if let Some(guid) = read_actor_coin_guid(g, obj) {
        return Some(guid);
    }
    if parms.is_null() {
        return None;
    }
    let func = ue_ui::find_fn_on_obj(g, obj, func_name)?;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        if (*prop).element_size == 16 {
            let addr = (parms as usize).saturating_add((*prop).offset_internal.max(0) as usize);
            if is_readable_range(addr, size_of::<FGuid>()) {
                let gval = fguid_to_guid(core::ptr::read_unaligned(addr as *const FGuid));
                if !gval.is_zero() {
                    return Some(gval);
                }
            }
        }
        field = (*field).next;
    }
    None
}

unsafe fn is_actor_hidden(g: &EngineGlobals, actor: *mut UObject) -> bool {
    if actor.is_null() || (*actor).class_private.is_null() {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let Some(info) = resolve_property_offset(&(*(*actor).class_private).base, pool, "bHidden") else {
        return false;
    };
    read_bool_property(actor as *const u8, &info).unwrap_or(false)
}

unsafe fn read_cheer_unlock_location(g: &EngineGlobals, widget: *mut UObject) -> Option<String> {
    if widget.is_null() || (*widget).class_private.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let cls = &(*(*widget).class_private).base;
    for prop in ["FullCheerUnlockLocation", "UnlockLocation"] {
        if let Some(info) = resolve_property_offset(cls, pool, prop) {
            let addr = (widget as usize).saturating_add(info.offset);
            if info.element_size == size_of::<FString>() as i32
                && is_readable_range(addr, size_of::<FString>())
            {
                let s = (*(addr as *const FString)).to_rust_string();
                if !s.trim().is_empty() {
                    return Some(s);
                }
            } else if info.element_size == size_of::<FName>() as i32
                && is_readable_range(addr, size_of::<FName>())
            {
                if let Some(s) = pool.resolve_name(*(addr as *const FName)) {
                    if !s.trim().is_empty() && s != "None" {
                        return Some(s);
                    }
                }
            }
        }
    }
    None
}

unsafe fn read_guid_tarray_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Vec<Guid> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return Vec::new();
    }
    let Some(pool) = global_name_pool(g) else {
        return Vec::new();
    };
    let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop) else {
        return Vec::new();
    };
    let addr = (obj as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<TArray<FGuid>>()) {
        return Vec::new();
    }
    let arr = core::ptr::read_unaligned(addr as *const TArray<FGuid>);
    if arr.data.is_null() || arr.num <= 0 || arr.num > 65536 {
        return Vec::new();
    }
    if !is_readable_range(arr.data as usize, (arr.num as usize) * size_of::<FGuid>()) {
        return Vec::new();
    }
    arr.as_slice().iter().map(|&fg| fguid_to_guid(fg)).collect()
}

unsafe fn write_guid_tarray_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str, guids: &[Guid]) {
    if obj.is_null() || (*obj).class_private.is_null() {
        return;
    }
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop) else {
        return;
    };
    let addr = (obj as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<TArray<FGuid>>()) {
        return;
    }
    let mem = FMemory::from_globals(g);
    if !mem.is_valid() {
        return;
    }
    let arr = &mut *(addr as *mut TArray<FGuid>);
    arr.num = 0;
    if !guids.is_empty() {
        if mem.tarray_reserve(arr, guids.len() as i32).is_ok() {
            for &guid in guids {
                let _ = mem.tarray_push(arr, guid_to_fguid(guid));
            }
        }
    }
}

unsafe fn read_fstring_tarray_prop(g: &EngineGlobals, obj: *mut UObject, prop: &str) -> Vec<String> {
    if obj.is_null() || (*obj).class_private.is_null() {
        return Vec::new();
    }
    let Some(pool) = global_name_pool(g) else {
        return Vec::new();
    };
    let Some(info) = resolve_property_offset(&(*(*obj).class_private).base, pool, prop) else {
        return Vec::new();
    };
    let addr = (obj as usize).saturating_add(info.offset);
    if !is_readable_range(addr, size_of::<TArray<FString>>()) {
        return Vec::new();
    }
    let arr = core::ptr::read_unaligned(addr as *const TArray<FString>);
    if arr.data.is_null() || arr.num <= 0 || arr.num > 16384 {
        return Vec::new();
    }
    if !is_readable_range(arr.data as usize, (arr.num as usize) * size_of::<FString>()) {
        return Vec::new();
    }
    arr.as_slice().iter().map(|fs| fs.to_rust_string()).collect()
}

unsafe fn call_string_fn(g: &EngineGlobals, obj: *mut UObject, fn_name: &str, value: &str) {
    let Some(func) = ue_ui::find_fn_on_obj(g, obj, fn_name) else {
        return;
    };
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    let psize = (*func).parms_size as usize;
    if psize == 0 || psize > 256 {
        return;
    }
    let mem = FMemory::from_globals(g);
    if !mem.is_valid() {
        return;
    }
    let Ok(ue_str) = UeFString::from_str(mem, value) else {
        return;
    };
    let mut buf = vec![0u8; psize];
    let mut wrote = false;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        if cls.as_deref() == Some("StrProperty") && off + size_of::<FString>() <= buf.len() {
            core::ptr::write_unaligned(buf.as_mut_ptr().add(off) as *mut FString, *ue_str.as_raw());
            wrote = true;
            break;
        }
        field = (*field).next;
    }
    if wrote {
        with_mod_call_guard(|| {
            let _ = invoke_process_event(
                g,
                obj as *mut c_void,
                func as *mut c_void,
                buf.as_mut_ptr() as *mut c_void,
            );
        });
    }
    drop(ue_str);
}

unsafe fn write_first_obj_param(
    g: &EngineGlobals,
    func: *mut lutt_ue5::UFunction,
    params: &mut ue_ui::DynParams,
    val: *mut UObject,
) -> bool {
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        if matches!(cls.as_deref(), Some("ObjectProperty") | Some("ClassProperty")) {
            if let Some(name) = pool.resolve_name((*field).name_private) {
                if params.write_prop(g, func, &name, val) {
                    return true;
                }
            }
        }
        field = (*field).next;
    }
    false
}

unsafe fn extract_first_string_param(
    g: &EngineGlobals,
    obj: *mut UObject,
    func_name: &str,
    parms: *mut c_void,
) -> Option<String> {
    if parms.is_null() {
        return None;
    }
    let func = ue_ui::find_fn_on_obj(g, obj, func_name)?;
    let pool = global_name_pool(g)?;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let off = (*prop).offset_internal.max(0) as usize;
        let addr = (parms as usize).saturating_add(off);
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        match cls.as_deref() {
            Some("StrProperty") if is_readable_range(addr, size_of::<FString>()) => {
                return Some((*(addr as *const FString)).to_rust_string());
            }
            Some("NameProperty") if is_readable_range(addr, size_of::<FName>()) => {
                return pool.resolve_name(*(addr as *const FName));
            }
            _ => {}
        }
        field = (*field).next;
    }
    None
}

unsafe fn extract_remove_coins_amount(
    g: &EngineGlobals,
    obj: *mut UObject,
    func_name: &str,
    parms: *mut c_void,
) -> Option<u32> {
    if parms.is_null() {
        return None;
    }
    let func = ue_ui::find_fn_on_obj(g, obj, func_name)?;
    let pool = global_name_pool(g)?;
    let parms_size = (*func).parms_size as usize;

    let mut fallback: Option<u32> = None;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        let flags = (*prop).property_flags;
        if (flags & CPF_PARM) == 0 || (flags & CPF_RETURN_PARM) != 0 {
            field = (*field).next;
            continue;
        }
        let off = (*prop).offset_internal.max(0) as usize;
        let addr = (parms as usize).saturating_add(off);
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        let prop_name = pool.resolve_name((*field).name_private).unwrap_or_default();
        let val = match cls.as_deref() {
            Some("IntProperty")
                if off + size_of::<i32>() <= parms_size
                    && is_readable_range(addr, size_of::<i32>()) =>
            {
                Some(core::ptr::read_unaligned(addr as *const i32).max(0) as u32)
            }
            Some("UInt32Property")
                if off + size_of::<u32>() <= parms_size
                    && is_readable_range(addr, size_of::<u32>()) =>
            {
                Some(core::ptr::read_unaligned(addr as *const u32))
            }
            Some("Int64Property")
                if off + size_of::<i64>() <= parms_size
                    && is_readable_range(addr, size_of::<i64>()) =>
            {
                let v = core::ptr::read_unaligned(addr as *const i64);
                Some(v.clamp(0, u32::MAX as i64) as u32)
            }
            Some("UInt64Property")
                if off + size_of::<u64>() <= parms_size
                    && is_readable_range(addr, size_of::<u64>()) =>
            {
                Some(core::ptr::read_unaligned(addr as *const u64).min(u32::MAX as u64) as u32)
            }
            Some("Int16Property")
                if off + size_of::<i16>() <= parms_size
                    && is_readable_range(addr, size_of::<i16>()) =>
            {
                Some(core::ptr::read_unaligned(addr as *const i16).max(0) as u32)
            }
            Some("UInt16Property")
                if off + size_of::<u16>() <= parms_size
                    && is_readable_range(addr, size_of::<u16>()) =>
            {
                Some(core::ptr::read_unaligned(addr as *const u16) as u32)
            }
            Some("ByteProperty")
                if off + size_of::<u8>() <= parms_size
                    && is_readable_range(addr, size_of::<u8>()) =>
            {
                Some(core::ptr::read_unaligned(addr as *const u8) as u32)
            }
            Some("DoubleProperty")
                if off + size_of::<f64>() <= parms_size
                    && is_readable_range(addr, size_of::<f64>()) =>
            {
                let v = core::ptr::read_unaligned(addr as *const f64);
                if v.is_finite() && v >= 0.0 {
                    Some((v.round() as u64).min(u32::MAX as u64) as u32)
                } else {
                    None
                }
            }
            Some("FloatProperty")
                if off + size_of::<f32>() <= parms_size
                    && is_readable_range(addr, size_of::<f32>()) =>
            {
                let v = core::ptr::read_unaligned(addr as *const f32);
                if v.is_finite() && v >= 0.0 {
                    Some((v.round() as u64).min(u32::MAX as u64) as u32)
                } else {
                    None
                }
            }
            Some("ArrayProperty")
                if off + size_of::<TArray<u8>>() <= parms_size
                    && is_readable_range(addr, size_of::<TArray<u8>>()) =>
            {
                let arr = core::ptr::read_unaligned(addr as *const TArray<u8>);
                if arr.num >= 0 && arr.num <= 65536 {
                    Some(arr.num as u32)
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(amount) = val {
            let lower = prop_name.to_ascii_lowercase();
            if lower.contains("amount")
                || lower.contains("coin")
                || lower.contains("count")
                || lower.contains("cost")
                || lower.contains("price")
                || lower.contains("num")
            {
                return Some(amount);
            }
            if fallback.is_none() {
                fallback = Some(amount);
            }
        }
        field = (*field).next;
    }
    fallback
}

unsafe fn extract_first_object_path_param(
    g: &EngineGlobals,
    obj: *mut UObject,
    func_name: &str,
    parms: *mut c_void,
) -> Option<String> {
    if parms.is_null() {
        return None;
    }
    let func = ue_ui::find_fn_on_obj(g, obj, func_name)?;
    let pool = global_name_pool(g)?;
    let parms_size = (*func).parms_size as usize;
    let mut field = (*func).base.child_properties;
    while !field.is_null() {
        let prop = field as *const FProperty;
        if ((*prop).property_flags & CPF_RETURN_PARM) != 0 {
            field = (*field).next;
            continue;
        }
        let off = (*prop).offset_internal.max(0) as usize;
        let addr = (parms as usize).saturating_add(off);
        let cls = if !(*field).class_private.is_null() {
            pool.resolve_name((*(*field).class_private).name)
        } else {
            None
        };
        if matches!(cls.as_deref(), Some("ObjectProperty") | Some("ClassProperty"))
            && off + size_of::<*mut UObject>() <= parms_size
            && is_readable_range(addr, size_of::<*mut UObject>())
        {
            let ptr = core::ptr::read_unaligned(addr as *const *mut UObject);
            if !ptr.is_null() {
                return get_object_path_name(g, ptr);
            }
        }
        field = (*field).next;
    }
    None
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn coin_guid(n: u8) -> Guid {
        let mut b = [0u8; 16];
        b[0] = n;
        b[14] = 0xC0;
        b[15] = n.wrapping_add(1).max(1);
        Guid::new(b)
    }

    #[test]
    fn pretty_names_and_five_shops_verified() {
        assert_eq!(VERIFIED_SHOPS.len(), 5);
        assert_eq!(
            pretty_asset_name(
                "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon"
            ),
            "Neon String Lights"
        );
        assert_eq!(
            pretty_asset_name(
                "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern"
            ),
            "Lunar Lantern Ornament"
        );
        assert_eq!(
            pretty_asset_name(
                "/Game/Blueprints/Clothing/ClothingItems/Head/MotorcycleHelmet/CI_Head_MotorcycleHelmet.CI_Head_MotorcycleHelmet"
            ),
            "Motorcycle Helmet"
        );
    }

    #[test]
    fn host_authoritative_cheer_suppresses_guest_completion_until_commit() {
        let mut host = ProgressionSyncManager::default();
        let mut guest = ProgressionSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_zone_state("Suburb01", true);
        guest.set_session(true, false, 1);
        guest.set_zone_state("Suburb01", true);

        let mut h_msgs = Vec::new();
        let mut h_toasts = Vec::new();
        let mut g_msgs = Vec::new();
        let mut g_toasts = Vec::new();

        // Host syncs 50% cheer -> Guest receives
        host.rpc_set_cheer(None, 0.50, true, None, &mut h_msgs, &mut h_toasts)
            .unwrap();
        for (_, m) in h_msgs.drain(..) {
            assert!(guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g_msgs, &mut g_toasts));
        }
        assert!((guest.snapshot().cheer_fraction - 0.50).abs() < 1e-4);
        assert!(guest.snapshot().cheer_visible);

        // Guest attempts local 100% completion -> MUST be suppressed!
        let g_res = guest
            .rpc_set_cheer(None, 1.0, true, Some("Suburb02".into()), &mut g_msgs, &mut g_toasts)
            .unwrap();
        assert_eq!(g_res["guest_completion_suppressed"], true);
        assert!(guest.snapshot().cheer_completed_zones.is_empty());
        assert!(guest.snapshot().unlocked_locations.is_empty());
        assert_eq!(guest.snapshot().guest_cheer_suppressions, 1);

        // Host reaches 100% -> broadcasts ZoneCheerCompleted -> Guest celebrates once and unlocks Suburb02
        host.rpc_set_cheer(None, 1.0, true, Some("Suburb02".into()), &mut h_msgs, &mut h_toasts)
            .unwrap();
        let commit_msgs = h_msgs.clone();
        for (_, m) in h_msgs.drain(..) {
            assert!(guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g_msgs, &mut g_toasts));
        }
        assert_eq!(guest.snapshot().cheer_completed_zones, vec!["Suburb01"]);
        assert!(guest.snapshot().unlocked_locations.contains(&"Suburb02".to_string()));
        assert_eq!(g_toasts.len(), 1);

        // Replaying duplicate ZoneCheerCompleted must not double-toast or double-mutate
        for (_, m) in &commit_msgs {
            guest.on_net_message(None, HOST_PEER_ID, "Host", m, &mut g_msgs, &mut g_toasts);
        }
        assert_eq!(g_toasts.len(), 1);
    }

    #[test]
    fn simultaneous_shop_purchase_arbitration_prevents_overspend_and_supports_ci_and_valentines() {
        let mut host = ProgressionSyncManager::default();
        let mut guest1 = ProgressionSyncManager::default();
        let mut guest2 = ProgressionSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        guest1.set_session(true, false, 1);
        guest2.set_session(true, false, 2);

        let mut h_msgs = Vec::new();
        let mut h_toasts = Vec::new();
        let mut g1_msgs = Vec::new();
        let mut g1_toasts = Vec::new();
        let mut g2_msgs = Vec::new();
        let mut g2_toasts = Vec::new();

        // Collect exactly 10 coins across Host and Guest 1
        for i in 1..=6u8 {
            host.rpc_collect_coin(None, coin_guid(i), &mut h_msgs).unwrap();
        }
        for i in 7..=10u8 {
            guest1.rpc_collect_coin(None, coin_guid(i), &mut g1_msgs).unwrap();
        }
        for (_, m) in g1_msgs.drain(..) {
            host.on_net_message(None, 1, "Alex", &m, &mut h_msgs, &mut h_toasts);
        }
        assert_eq!(host.snapshot().coin_balance, 10);

        // Sync full coin ledger to Guest 1 and Guest 2 on join
        host.on_peer_connected(1, &mut h_msgs);
        host.on_peer_connected(2, &mut h_msgs);
        for (target, m) in h_msgs.drain(..) {
            if target.is_none() || target == Some(1) {
                guest1.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g1_msgs, &mut g1_toasts);
            }
            if target.is_none() || target == Some(2) {
                guest2.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g2_msgs, &mut g2_toasts);
            }
        }
        assert_eq!(guest1.snapshot().coin_balance, 10);
        assert_eq!(guest2.snapshot().coin_balance, 10);

        // Race: Guest 1 buys ValentinesLunar NeonHeart (10c) AND Guest 2 buys CI_Head_MotorcycleHelmet (10c)!
        let heart = "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart".to_string();
        let helmet = "/Game/Blueprints/Clothing/ClothingItems/Head/MotorcycleHelmet/CI_Head_MotorcycleHelmet.CI_Head_MotorcycleHelmet".to_string();
        guest1
            .rpc_request_purchase(None, heart.clone(), PurchaseKind::Decoration, 10, &mut g1_msgs, &mut g1_toasts)
            .unwrap();
        guest2
            .rpc_request_purchase(None, helmet.clone(), PurchaseKind::Clothing, 10, &mut g2_msgs, &mut g2_toasts)
            .unwrap();

        // Deliver Guest 1's request first, then Guest 2's request to Host
        for (_, m) in g1_msgs.drain(..) {
            host.on_net_message(None, 1, "Alex", &m, &mut h_msgs, &mut h_toasts);
        }
        for (_, m) in g2_msgs.drain(..) {
            host.on_net_message(None, 2, "Sam", &m, &mut h_msgs, &mut h_toasts);
        }

        // Host committed #1, denied #2, balance == 0, Host received peer unlock toast for Alex!
        assert_eq!(host.snapshot().coin_balance, 0);
        assert_eq!(host.snapshot().coins_spent_total, 10);
        assert_eq!(host.snapshot().purchases_committed, 1);
        assert_eq!(host.snapshot().purchases_denied, 1);
        assert!(host.snapshot().owned_decorations.contains(&heart));
        assert!(!host.snapshot().owned_clothing.contains(&helmet));
        assert!(h_toasts.iter().any(|(t, k)| t.contains("Alex unlocked Neon Heart") && *k == "success"));

        // Deliver Host broadcasts/denials to Guests
        for (target, m) in h_msgs.drain(..) {
            if target.is_none() || target == Some(1) {
                guest1.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g1_msgs, &mut g1_toasts);
            }
            if target.is_none() || target == Some(2) {
                guest2.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g2_msgs, &mut g2_toasts);
            }
        }
        assert_eq!(guest1.snapshot().coin_balance, 0);
        assert_eq!(guest2.snapshot().coin_balance, 0);
        assert!(guest1.snapshot().owned_decorations.contains(&heart));
        assert!(guest2.snapshot().owned_decorations.contains(&heart));
        assert_eq!(guest2.snapshot().purchases_denied, 1);
        assert!(guest2.snapshot().owned_clothing.is_empty());

        // Tombstone dominance: re-collecting spent coin #1 MUST NOT resurrect balance!
        host.rpc_collect_coin(None, coin_guid(1), &mut h_msgs).unwrap();
        assert_eq!(host.snapshot().coin_balance, 0);

        // Now collect 5 more coins and verify CI_* clothing purchase succeeds cleanly
        for i in 20..=24u8 {
            host.rpc_collect_coin(None, coin_guid(i), &mut h_msgs).unwrap();
        }
        let buy_ci = host
            .rpc_request_purchase(None, helmet.clone(), PurchaseKind::Clothing, 5, &mut h_msgs, &mut h_toasts)
            .unwrap();
        assert_eq!(buy_ci["status"], "committed");
        assert!(host.snapshot().owned_clothing.contains(&helmet));
        assert_eq!(host.snapshot().coin_balance, 0);
    }

    #[test]
    fn campaign_flags_deduplicated_and_real_user_save_hydration() {
        let mut host = ProgressionSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        let mut msgs = Vec::new();
        let mut toasts = Vec::new();

        host.on_net_message(
            None,
            1,
            "Guest",
            &NetMessage::CampaignFlagsSync {
                completed_flags: vec![
                    "hasmet_chuck".into(),
                    "hasmet_chuck".into(),
                    "Has_Map".into(),
                ],
                unlocked_locations: vec!["Suburb01".into(), "Suburb01".into()],
            },
            &mut msgs,
            &mut toasts,
        );
        let snap = host.snapshot();
        assert_eq!(snap.completed_flags, vec!["Has_Map", "hasmet_chuck"]);
        assert_eq!(snap.unlocked_locations, vec!["Suburb01"]);
        assert_eq!(snap.flag_duplicates_stripped, 2);

        // Also test rpc_sync_flag idempotency
        host.rpc_sync_flag(None, Some("hasmet_chuck".into()), Some("Suburb02".into()), &mut msgs)
            .unwrap();
        assert_eq!(host.snapshot().unlocked_locations, vec!["Suburb01", "Suburb02"]);
        assert_eq!(host.snapshot().flag_duplicates_stripped, 3);

        // Read-only hydration test against local solo user_0.sav if present
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
            let p = PathBuf::from(local_app)
                .join("LightUpTheTown")
                .join("Saved")
                .join("SaveGames")
                .join("user_0.sav");
            if p.exists() {
                let bytes = std::fs::read(&p).unwrap();
                let mut seeded = ProgressionSyncManager::default();
                seeded.seed_from_user_save_bytes(&bytes).unwrap();
                assert!(seeded.hydrated_from_save);
            }
        }
    }

    #[test]
    fn pretty_asset_name_formats_clothing_and_decorations_naturally() {
        assert_eq!(
            pretty_asset_name(
                "/Game/Blueprints/Clothing/ClothingItems/Head/SantaHat/CL_Hat_Santa.CL_Hat_Santa"
            ),
            "Santa Hat"
        );
        assert_eq!(
            pretty_asset_name(
                "/Game/Blueprints/Clothing/ClothingItems/Body/ChristmasTree/CL_Body_ChristmasTreeSuit.CL_Body_ChristmasTreeSuit"
            ),
            "Christmas Tree Suit"
        );
        assert_eq!(
            pretty_asset_name(
                "/Game/Blueprints/Clothing/ClothingItems/Head/WizardHat/CL_WizardHat.CL_WizardHat"
            ),
            "Wizard Hat"
        );
        assert_eq!(
            pretty_asset_name(
                "/Game/Meshes/Decorations/ValentinesLunar/DS_StringLights_Hearts.DS_StringLights_Hearts"
            ),
            "Hearts String Lights"
        );
        assert_eq!(
            pretty_asset_name("/Game/Decorations/DS_Prop_NeonHeart.DS_Prop_NeonHeart"),
            "Neon Heart"
        );
        assert_eq!(
            pretty_asset_name("/Game/Decorations/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern"),
            "Lunar Lantern Ornament"
        );
    }

    #[test]
    fn guest_live_shop_buy_suppresses_local_unlock_and_emits_purchase_req() {
        let mut host = ProgressionSyncManager::default();
        let mut guest = ProgressionSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_zone_state("Midtown", true);
        guest.set_session(true, false, 1);
        guest.set_zone_state("Midtown", true);

        let mut h_msgs = Vec::new();
        let mut h_toasts = Vec::new();
        let mut g_msgs = Vec::new();
        let mut g_toasts = Vec::new();

        // Seed 60 shared coins and sync to Guest.
        for i in 1..=60u8 {
            host.rpc_collect_coin(None, coin_guid(i), &mut h_msgs).unwrap();
        }
        host.on_peer_connected(1, &mut h_msgs);
        for (_, m) in h_msgs.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g_msgs, &mut g_toasts);
        }
        assert_eq!(guest.snapshot().coin_balance, 60);

        // 1. Native shop buy on Guest: RemoveCoins(50) + AddOwnedDecoration(...)
        let neon = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon".to_string();
        assert!(
            guest.handle_remove_coins_event(Some(50), None),
            "Guest RemoveCoins must be suppressed"
        );
        assert!(
            guest.handle_add_owned_item_event(PurchaseKind::Decoration, Some(neon.clone()), None),
            "Guest AddOwnedDecoration must suppress free local unlock"
        );
        assert!(
            !guest.snapshot().owned_decorations.contains(&neon),
            "Guest must not own item locally before Host PurchaseCommit"
        );

        guest.tick(None, 0.016, &mut g_msgs, &mut g_toasts);
        assert_eq!(g_msgs.len(), 1);
        assert_eq!(g_msgs[0].0, Some(HOST_PEER_ID));
        match &g_msgs[0].1 {
            NetMessage::PurchaseReq {
                item_asset_path,
                kind,
                cost,
                ..
            } => {
                assert_eq!(item_asset_path, &neon);
                assert_eq!(*kind, PurchaseKind::Decoration);
                assert_eq!(*cost, 50);
            }
            other => panic!("expected PurchaseReq, got {other:?}"),
        }

        // 2. Host arbitrates PurchaseReq -> commits 50 spent GUIDs -> Guest applies PurchaseCommit.
        for (_, m) in g_msgs.drain(..) {
            host.on_net_message(None, 1, "Guest", &m, &mut h_msgs, &mut h_toasts);
        }
        assert_eq!(host.snapshot().coin_balance, 10);
        assert_eq!(host.snapshot().coins_spent_total, 50);
        assert!(host.snapshot().owned_decorations.contains(&neon));

        for (_, m) in h_msgs.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g_msgs, &mut g_toasts);
        }
        assert_eq!(guest.snapshot().coin_balance, 10);
        assert_eq!(guest.snapshot().coins_spent_total, 50);
        assert!(guest.snapshot().owned_decorations.contains(&neon));
        assert_eq!(guest.pending_local_reqs_len(), 0);

        // 3. While is_replaying=true (Host PurchaseCommit replay), AddOwnedDecoration is NOT suppressed.
        guest.is_replaying = true;
        assert!(
            !guest.handle_add_owned_item_event(PurchaseKind::Decoration, Some(neon.clone()), None),
            "is_replaying=true must allow Host PurchaseCommit replay to add item locally"
        );
        guest.is_replaying = false;
        guest.tick(None, 0.016, &mut g_msgs, &mut g_toasts);
        assert!(g_msgs.is_empty());

        // 4. Guest clothing buy with unreadable RemoveCoins falls back to last cost; TTL expires after 2.0s.
        let hat = "/Game/Blueprints/Clothing/ClothingItems/Head/SantaHat/CL_Hat_Santa.CL_Hat_Santa".to_string();
        assert!(guest.handle_remove_coins_event(Some(5), None));
        for _ in 0..8 {
            guest.tick(None, 0.25, &mut g_msgs, &mut g_toasts);
        }
        assert!(
            guest.pending_guest_buy_cost.is_none(),
            "pending_guest_buy_cost must expire cleanly after 2.0s TTL"
        );
        assert!(guest.handle_remove_coins_event(None, None));
        assert!(guest.handle_add_owned_item_event(PurchaseKind::Clothing, Some(hat.clone()), None));
        guest.tick(None, 0.016, &mut g_msgs, &mut g_toasts);
        assert_eq!(g_msgs.len(), 1);
        assert!(matches!(
            &g_msgs[0].1,
            NetMessage::PurchaseReq {
                item_asset_path,
                kind: PurchaseKind::Clothing,
                cost: 5,
                ..
            } if item_asset_path == &hat
        ));
    }

    #[test]
    fn host_native_shop_buy_diffs_spent_coins_into_purchase_commit_and_standalone_sync() {
        let mut host = ProgressionSyncManager::default();
        let mut guest = ProgressionSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_zone_state("Midtown", true);
        guest.set_session(true, false, 1);
        guest.set_zone_state("Midtown", true);

        let mut h_msgs = Vec::new();
        let mut h_toasts = Vec::new();
        let mut g_msgs = Vec::new();
        let mut g_toasts = Vec::new();

        for i in 1..=12u8 {
            host.rpc_collect_coin(None, coin_guid(i), &mut h_msgs).unwrap();
        }
        host.on_peer_connected(1, &mut h_msgs);
        for (_, m) in h_msgs.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g_msgs, &mut g_toasts);
        }
        assert_eq!(host.snapshot().coin_balance, 12);
        assert_eq!(guest.snapshot().coin_balance, 12);

        // 1. Native Host shop buy: RemoveCoins pre-hook fires BEFORE BP mutates SpentCoins,
        //    then AddOwnedDecoration fires AFTER BP appends 5 spent GUIDs into Save_User_C.SpentCoins.
        let heart = "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart".to_string();
        assert!(!host.handle_remove_coins_event(None, Some(&[])));
        assert!(host.needs_spent_coins_diff);

        let spent_5: Vec<Guid> = (1..=5u8).map(coin_guid).collect();
        assert!(!host.handle_add_owned_item_event(
            PurchaseKind::Decoration,
            Some(heart.clone()),
            Some(&spent_5)
        ));
        assert!(!host.needs_spent_coins_diff);
        assert_eq!(host.snapshot().coin_balance, 7);
        assert_eq!(host.snapshot().coins_spent_total, 5);

        host.tick(None, 0.016, &mut h_msgs, &mut h_toasts);
        let commit = h_msgs
            .iter()
            .find_map(|(_, m)| match m {
                NetMessage::PurchaseCommit {
                    item_asset_path,
                    kind,
                    spent_guids,
                    ..
                } => Some((item_asset_path.clone(), *kind, spent_guids.clone())),
                _ => None,
            })
            .expect("Host must emit PurchaseCommit on native shop buy");
        assert_eq!(commit.0, heart);
        assert_eq!(commit.1, PurchaseKind::Decoration);
        assert_eq!(commit.2.len(), 5, "PurchaseCommit must carry non-empty spent_guids");

        for (_, m) in h_msgs.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g_msgs, &mut g_toasts);
        }
        assert_eq!(guest.snapshot().coin_balance, 7);
        assert_eq!(guest.snapshot().coins_spent_total, 5);
        assert!(guest.snapshot().owned_decorations.contains(&heart));

        // 2. Host RemoveCoins WITHOUT AddOwned* flushes CoinLedgerSync after 0.5s.
        let spent_7: Vec<Guid> = (1..=7u8).map(coin_guid).collect();
        assert!(!host.handle_remove_coins_event(None, Some(&spent_7)));
        assert_eq!(host.snapshot().coin_balance, 5);
        host.tick(None, 0.25, &mut h_msgs, &mut h_toasts);
        assert!(
            !h_msgs.iter().any(|(_, m)| matches!(m, NetMessage::CoinLedgerSync { .. })),
            "must wait 0.5s window before standalone CoinLedgerSync flush"
        );
        host.tick(None, 0.25, &mut h_msgs, &mut h_toasts);
        assert!(
            h_msgs.iter().any(|(_, m)| matches!(m, NetMessage::CoinLedgerSync { spent, .. } if spent.len() == 7)),
            "must emit CoinLedgerSync after 0.5s when RemoveCoins has no AddOwned*"
        );
        for (_, m) in h_msgs.drain(..) {
            guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut g_msgs, &mut g_toasts);
        }
        assert_eq!(guest.snapshot().coin_balance, 5);
    }

    #[test]
    fn host_ten_second_reconcile_heartbeat_resends_missed_ledger_and_unlocks_bounded() {
        let mut host = ProgressionSyncManager::default();
        let mut lagging_guest = ProgressionSyncManager::default();
        let mut synced_guest = ProgressionSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        host.set_zone_state("Suburb01", true);
        lagging_guest.set_session(true, false, 1);
        lagging_guest.set_zone_state("Suburb01", true);
        synced_guest.set_session(true, false, 2);
        synced_guest.set_zone_state("Suburb01", true);

        let mut h_msgs = Vec::new();
        let mut h_toasts = Vec::new();
        let mut lg_msgs = Vec::new();
        let mut lg_toasts = Vec::new();
        let mut sg_msgs = Vec::new();
        let mut sg_toasts = Vec::new();

        for i in 1..=10u8 {
            host.rpc_collect_coin(None, coin_guid(i), &mut h_msgs).unwrap();
        }
        let neon = "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon".to_string();
        let hat = "/Game/Blueprints/Clothing/ClothingItems/Head/SantaHat/CL_Hat_Santa.CL_Hat_Santa".to_string();
        host.rpc_request_purchase(None, neon.clone(), PurchaseKind::Decoration, 3, &mut h_msgs, &mut h_toasts)
            .unwrap();
        host.rpc_request_purchase(None, hat.clone(), PurchaseKind::Clothing, 2, &mut h_msgs, &mut h_toasts)
            .unwrap();

        // Sync synced_guest cleanly, while lagging_guest misses the initial packets.
        host.on_peer_connected(1, &mut h_msgs);
        host.on_peer_connected(2, &mut h_msgs);
        for (target, m) in h_msgs.drain(..) {
            if target.is_none() || target == Some(2) {
                synced_guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut sg_msgs, &mut sg_toasts);
            }
        }
        let synced_commits_before = synced_guest.snapshot().purchases_committed;
        sg_toasts.clear();

        // Tick 9.75s (39 * 0.25s) -> reconcile heartbeat MUST NOT trigger early.
        for _ in 0..39 {
            host.tick(None, 0.25, &mut h_msgs, &mut h_toasts);
        }
        assert!(
            !h_msgs.iter().any(|(_, m)| matches!(
                m,
                NetMessage::CoinLedgerSync { .. } | NetMessage::PurchaseCommit { req_id: 0, .. }
            )),
            "reconcile heartbeat must not fire before 10.0s"
        );

        // 40th tick crosses 10.0s -> emits CoinLedgerSync + reconcile PurchaseCommits (req_id=0).
        host.tick(None, 0.25, &mut h_msgs, &mut h_toasts);
        assert!(h_msgs.iter().any(|(_, m)| matches!(
            m,
            NetMessage::CoinLedgerSync { collected, spent } if collected.len() == 10 && spent.len() == 5
        )));
        let reconcile_commits: Vec<String> = h_msgs
            .iter()
            .filter_map(|(_, m)| match m {
                NetMessage::PurchaseCommit {
                    req_id: 0,
                    item_asset_path,
                    ..
                } => Some(item_asset_path.clone()),
                _ => None,
            })
            .collect();
        assert!(reconcile_commits.contains(&neon));
        assert!(reconcile_commits.contains(&hat));

        // Deliver reconcile pulse to both Guests.
        for (_, m) in h_msgs.drain(..) {
            lagging_guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut lg_msgs, &mut lg_toasts);
            synced_guest.on_net_message(None, HOST_PEER_ID, "Host", &m, &mut sg_msgs, &mut sg_toasts);
        }
        assert_eq!(lagging_guest.snapshot().coin_balance, 5);
        assert!(lagging_guest.snapshot().owned_decorations.contains(&neon));
        assert!(lagging_guest.snapshot().owned_clothing.contains(&hat));
        assert_eq!(
            synced_guest.snapshot().purchases_committed,
            synced_commits_before,
            "idempotent reconcile must not inflate purchases_committed on synced Guest"
        );
        assert!(sg_toasts.is_empty(), "reconcile must not spam toasts on synced Guest");

        // Verify throttling & peer-presence gating: no peers -> zero reconcile after 10s.
        host.on_peer_disconnected(1);
        host.on_peer_disconnected(2);
        for _ in 0..45 {
            host.tick(None, 0.25, &mut h_msgs, &mut h_toasts);
        }
        assert!(
            !h_msgs.iter().any(|(_, m)| matches!(
                m,
                NetMessage::CoinLedgerSync { .. } | NetMessage::PurchaseCommit { req_id: 0, .. }
            )),
            "reconcile must not emit when no peers are connected"
        );

        // Verify per-pulse bound (<= RECONCILE_MAX_UNLOCKS_PER_PULSE) with >8 owned unlocks.
        host.on_peer_connected(1, &mut h_msgs);
        h_msgs.clear();
        for i in 0..12 {
            let path = format!("/Game/Decorations/DS_Prop_Test{i:02}.DS_Prop_Test{i:02}");
            host.owned_decorations.insert(path.clone());
            host.record_reconcile_dirty_unlock(PurchaseKind::Decoration, &path);
        }
        for _ in 0..40 {
            host.tick(None, 0.25, &mut h_msgs, &mut h_toasts);
        }
        let pulse_commits = h_msgs
            .iter()
            .filter(|(_, m)| matches!(m, NetMessage::PurchaseCommit { req_id: 0, .. }))
            .count();
        assert_eq!(
            pulse_commits, RECONCILE_MAX_UNLOCKS_PER_PULSE,
            "reconcile pulse must be strictly bounded to avoid flooding"
        );
    }

    #[test]
    fn guest_zone_cheer_completed_skips_dispatcher_and_ancestor_cache_avoids_redundant_walks() {
        let mut guest = ProgressionSyncManager::default();
        guest.set_session(true, false, 1);
        guest.set_zone_state("Midtown", true);

        let mut g_msgs = Vec::new();
        let mut g_toasts = Vec::new();

        assert!(
            !guest.should_invoke_cheer_dispatcher_on_completion(),
            "Guest must never invoke FullCheerReachedDispatcher directly on completion"
        );

        assert!(guest.on_net_message(
            None,
            HOST_PEER_ID,
            "Host",
            &NetMessage::ZoneCheerCompleted {
                location_id: "Midtown".into(),
                unlocked_location_id: Some("Downtown".into()),
            },
            &mut g_msgs,
            &mut g_toasts,
        ));
        let snap = guest.snapshot();
        assert_eq!(snap.cheer_completed_zones, vec!["Midtown"]);
        assert!(snap.completed_flags.contains(&"cheer_complete_Midtown".to_string()));
        assert!(snap.unlocked_locations.contains(&"Downtown".to_string()));
        assert!((snap.cheer_fraction - 1.0).abs() < 1e-6);
        assert!(snap.cheer_visible);
        assert!(guest.cheer_override_active);
        assert_eq!(g_toasts.len(), 1);
        assert!(g_toasts[0].0.contains("Full Cheer reached in Mainstreet"));
        assert!(g_toasts[0].0.contains("Unlocked Downtown"));
        assert!(!guest.should_invoke_cheer_dispatcher_on_completion());

        // Even after ZoneCheerCompleted, native Guest FullCheerReachedDispatcher remains suppressed.
        assert!(guest.handle_full_cheer_reached_event(None));
        assert_eq!(guest.snapshot().guest_cheer_suppressions, 1);

        // Verify CheerAncestorCache caches GetParent walks and revalidates only on expiry/widget switch.
        let mk = |idx: i32| FWeakObjectPtr {
            object_index: idx,
            object_serial_number: 100 + idx,
        };
        let widget_a = mk(10);
        let widget_b = mk(20);
        let anc_chain: Vec<FWeakObjectPtr> = (1..=8).map(mk).collect(); // >6 to verify depth cap
        let mut live: BTreeSet<i32> = [10, 20, 1, 2, 3, 4, 5, 6, 7, 8].into_iter().collect();

        let first = guest.cheer_ancestor_cache.resolve_or_walk(
            widget_a,
            |w| live.contains(&w.object_index),
            || anc_chain.clone(),
        );
        assert_eq!(first.len(), MAX_CHEER_ANCESTOR_DEPTH);
        assert_eq!(guest.cheer_ancestor_cache.walk_count, 1);
        assert_eq!(guest.cheer_ancestor_cache.cache_hits, 0);

        for _ in 0..10 {
            let cached = guest.cheer_ancestor_cache.resolve_or_walk(
                widget_a,
                |w| live.contains(&w.object_index),
                || panic!("cached live ancestors must not re-walk GetParent"),
            );
            assert_eq!(cached, first);
        }
        assert_eq!(guest.cheer_ancestor_cache.walk_count, 1);
        assert_eq!(guest.cheer_ancestor_cache.cache_hits, 10);

        // Invalidate one cached ancestor -> triggers exactly one re-walk.
        live.remove(&3);
        let rewalked = guest.cheer_ancestor_cache.resolve_or_walk(
            widget_a,
            |w| live.contains(&w.object_index),
            || vec![mk(1), mk(2)],
        );
        assert_eq!(rewalked, vec![mk(1), mk(2)]);
        assert_eq!(guest.cheer_ancestor_cache.walk_count, 2);

        // Switching to a second widget caches independently.
        let b_res = guest.cheer_ancestor_cache.resolve_or_walk(
            widget_b,
            |w| live.contains(&w.object_index),
            || vec![mk(4)],
        );
        assert_eq!(b_res, vec![mk(4)]);
        assert_eq!(guest.cheer_ancestor_cache.walk_count, 3);

        // Zone change clears cached HUD ancestor weak pointers cleanly.
        guest.set_zone_state("Downtown", false);
        assert!(guest.cheer_ancestor_cache.entries.is_empty());
    }

    #[test]
    fn free_shopping_native_shop_hooks_preserve_coins_and_reconcile_back() {
        let mut host = ProgressionSyncManager::default();
        host.set_session(true, true, HOST_PEER_ID);
        let mut msgs = Vec::new();
        let mut toasts = Vec::new();
        let c1 = coin_guid(1);
        let c2 = coin_guid(2);
        let _ = host.rpc_collect_coin(None, c1, &mut msgs);
        let _ = host.rpc_collect_coin(None, c2, &mut msgs);
        assert_eq!(host.snapshot().coin_balance, 2);

        host.set_free_shopping(true);
        // Host RemoveCoins is suppressed under Free Shopping and leaves CRDT ledger intact.
        assert!(host.handle_remove_coins_event(Some(2), Some(&[c1, c2])));
        assert_eq!(host.snapshot().coin_balance, 2);

        // Even if UE locally wrote [c1, c2] into Save_User_C.SpentCoins, AddOwnedDecoration
        // does NOT spend them and emits PurchaseCommit { spent_guids: [] } + CoinLedgerSync reconcile!
        let style = ALL_DECORATION_STYLES[0].to_string();
        assert!(!host.handle_add_owned_item_event(
            PurchaseKind::Decoration,
            Some(style.clone()),
            Some(&[c1, c2]),
        ));
        assert_eq!(host.snapshot().coin_balance, 2);
        assert!(host.snapshot().owned_decorations.contains(&style));

        msgs.clear();
        host.tick(None, 0.05, &mut msgs, &mut toasts);
        assert!(msgs.iter().any(|(_, m)| matches!(
            m,
            NetMessage::PurchaseCommit {
                item_asset_path,
                spent_guids,
                ..
            } if item_asset_path == &style && spent_guids.is_empty()
        )));
        assert!(msgs.iter().any(|(_, m)| matches!(
            m,
            NetMessage::CoinLedgerSync { collected, spent }
                if collected.len() == 2 && spent.is_empty()
        )));

        // Guest RemoveCoins + AddOwnedClothingItem under Free Shopping emits PurchaseReq { cost: 0 }.
        let mut guest = ProgressionSyncManager::default();
        guest.set_session(true, false, 1);
        guest.set_free_shopping(true);
        let elf_suit = ALL_CLOTHING_ITEM_PATHS
            .iter()
            .find(|(p, _)| p.contains("PDA_CL_ElfSuit"))
            .unwrap()
            .0
            .to_string();
        assert!(guest.handle_remove_coins_event(Some(75), None));
        assert!(guest.handle_add_owned_item_event(
            PurchaseKind::Clothing,
            Some(elf_suit.clone()),
            None,
        ));
        let mut g_msgs = Vec::new();
        let mut g_toasts = Vec::new();
        guest.tick(None, 0.05, &mut g_msgs, &mut g_toasts);
        assert!(matches!(
            g_msgs.as_slice(),
            [(
                Some(HOST_PEER_ID),
                NetMessage::PurchaseReq {
                    item_asset_path,
                    kind: PurchaseKind::Clothing,
                    cost: 0,
                    ..
                }
            )] if item_asset_path == &elf_suit
        ));
    }
}
