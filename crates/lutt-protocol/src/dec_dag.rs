//! Host-authoritative per-zone decoration dependency graph (`ZoneDecDag`), topological ordering,
//! reconciliation planner, and cross-player `CommandPattern` Undo conflict guard.

use crate::messages::{AdjustmentRawData, DecEditOp, DecorationRecord, UserAdjustmentType};
use crate::{
    is_valid_decoration_class_path, is_valid_decoration_style_path, Guid, PeerId,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

/// Bounded per-zone deleted-GUID tombstone history capacity (FIFO eviction when exceeded).
pub const MAX_TOMBSTONES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecDagError {
    ZeroGuid,
    HeldByAnotherPeer { guid: Guid, holder: PeerId },
    InvalidClassPath(String),
    InvalidStylePath(String),
    InvalidFloat,
    NotFound(Guid),
    Tombstoned(Guid),
    CycleDetected { guid: Guid, parent: Guid },
}

impl fmt::Display for DecDagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroGuid => write!(f, "decoration GUID cannot be zero"),
            Self::HeldByAnotherPeer { guid, holder } => {
                write!(f, "decoration {guid} is actively held by peer {holder}")
            }
            Self::InvalidClassPath(p) => write!(f, "unwhitelisted decoration class path: {p}"),
            Self::InvalidStylePath(p) => write!(f, "unwhitelisted decoration style path: {p}"),
            Self::InvalidFloat => write!(f, "decoration contains non-finite floating-point value"),
            Self::NotFound(g) => write!(f, "decoration {g} not found in zone"),
            Self::Tombstoned(g) => write!(f, "decoration {g} was deleted and tombstoned"),
            Self::CycleDetected { guid, parent } => {
                write!(f, "setting parent of {guid} to {parent} would create a cycle")
            }
        }
    }
}

impl std::error::Error for DecDagError {}

/// Ordered reconciliation diff for syncing local `MasterDecorationList` to an incoming snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcilePlan {
    /// GUIDs to destroy in strict child-before-parent order.
    pub destroy_order: Vec<Guid>,
    /// GUIDs to create/recreate in strict parent-before-child order.
    pub create_order: Vec<Guid>,
}

/// Authoritative decoration state for a single streaming zone (`LocationId`).
#[derive(Debug, Clone, Default)]
pub struct ZoneDecDag {
    location_id: String,
    zone_rev: u64,
    records: BTreeMap<Guid, DecorationRecord>,
    held_by_peer: BTreeMap<PeerId, Guid>,
    tombstones: BTreeSet<Guid>,
    tombstone_order: VecDeque<Guid>,
}

impl ZoneDecDag {
    pub fn new(location_id: impl Into<String>) -> Self {
        Self {
            location_id: location_id.into(),
            zone_rev: 0,
            records: BTreeMap::new(),
            held_by_peer: BTreeMap::new(),
            tombstones: BTreeSet::new(),
            tombstone_order: VecDeque::new(),
        }
    }

    pub fn location_id(&self) -> &str {
        &self.location_id
    }

    pub fn zone_rev(&self) -> u64 {
        self.zone_rev
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn get(&self, guid: &Guid) -> Option<&DecorationRecord> {
        self.records.get(guid)
    }

    pub fn records(&self) -> &BTreeMap<Guid, DecorationRecord> {
        &self.records
    }

    /// Returns `true` if `guid` is currently recorded in this zone's deleted-GUID tombstone set.
    pub fn is_tombstoned(&self, guid: &Guid) -> bool {
        self.tombstones.contains(guid)
    }

    /// Number of deleted-GUID tombstones currently retained (bounded by `MAX_TOMBSTONES`).
    pub fn tombstone_count(&self) -> usize {
        self.tombstones.len()
    }

    /// Explicitly removes a GUID from the tombstone set (e.g., authoritative undo/reload override).
    pub fn clear_tombstone(&mut self, guid: &Guid) -> bool {
        if self.tombstones.remove(guid) {
            if let Some(pos) = self.tombstone_order.iter().position(|g| g == guid) {
                self.tombstone_order.remove(pos);
            }
            true
        } else {
            false
        }
    }

    fn record_tombstone(&mut self, guid: Guid) {
        if guid.is_zero() {
            return;
        }
        if self.tombstones.insert(guid) {
            self.tombstone_order.push_back(guid);
            while self.tombstone_order.len() > MAX_TOMBSTONES {
                if let Some(oldest) = self.tombstone_order.pop_front() {
                    self.tombstones.remove(&oldest);
                }
            }
        }
    }

    /// Returns `true` if setting `guid`'s parent to `proposed_parent` would form a cycle
    /// (1-node self-loop, 2-node `A <-> B`, or N-node `A -> B -> ... -> A`).
    pub fn would_create_cycle(&self, guid: Guid, proposed_parent: Guid) -> bool {
        if proposed_parent.is_zero() {
            return false;
        }
        if proposed_parent == guid {
            return true;
        }
        let mut cur = proposed_parent;
        let mut visited = BTreeSet::new();
        visited.insert(guid);
        while visited.insert(cur) {
            let Some(rec) = self.records.get(&cur) else {
                return false;
            };
            if rec.parent_guid.is_zero() {
                return false;
            }
            if rec.parent_guid == guid {
                return true;
            }
            cur = rec.parent_guid;
        }
        false
    }

    /// Returns any surviving GUIDs whose non-zero `parent_guid` is absent from `self.records`.
    pub fn orphan_guids(&self) -> Vec<Guid> {
        self.records
            .iter()
            .filter(|(_, rec)| !rec.parent_guid.is_zero() && !self.records.contains_key(&rec.parent_guid))
            .map(|(&g, _)| g)
            .collect()
    }

    /// Updates the peer's actively held in-hand decoration GUID (`None` on release/disconnect).
    pub fn set_held_guid(&mut self, peer: PeerId, guid: Option<Guid>) {
        match guid {
            Some(g) if !g.is_zero() => {
                self.held_by_peer.insert(peer, g);
            }
            _ => {
                self.held_by_peer.remove(&peer);
            }
        }
    }

    /// Returns the peer holding `guid`, if any peer other than `actor_peer` holds it.
    pub fn foreign_holder(&self, actor_peer: PeerId, guid: Guid) -> Option<PeerId> {
        self.held_by_peer
            .iter()
            .find(|(&p, &g)| p != actor_peer && g == guid)
            .map(|(&p, _)| p)
    }

    /// Seeds initial zone records from disk (e.g., `Save_Level` GVAS) without bumping peers' locks.
    pub fn seed_from_records(&mut self, records: impl IntoIterator<Item = DecorationRecord>) {
        for rec in records {
            if !rec.guid.is_zero() {
                self.clear_tombstone(&rec.guid);
                self.records.insert(rec.guid, rec);
            }
        }
        self.zone_rev = self.zone_rev.saturating_add(1);
    }

    /// Applies an edit request on the Host, returning the incremented `zone_rev`.
    pub fn apply_edit(
        &mut self,
        actor_peer: PeerId,
        guid: Guid,
        op: &DecEditOp,
    ) -> Result<u64, DecDagError> {
        if guid.is_zero() {
            return Err(DecDagError::ZeroGuid);
        }
        if let Some(holder) = self.foreign_holder(actor_peer, guid) {
            return Err(DecDagError::HeldByAnotherPeer { guid, holder });
        }

        match op {
            DecEditOp::Upsert { record, .. } => {
                if record.guid != guid || record.guid.is_zero() {
                    return Err(DecDagError::ZeroGuid);
                }
                if self.tombstones.contains(&guid) {
                    return Err(DecDagError::Tombstoned(guid));
                }
                if !is_valid_decoration_class_path(&record.class_path) {
                    return Err(DecDagError::InvalidClassPath(record.class_path.clone()));
                }
                if !is_valid_decoration_style_path(&record.style_path) {
                    return Err(DecDagError::InvalidStylePath(record.style_path.clone()));
                }
                if !record_floats_finite(record) {
                    return Err(DecDagError::InvalidFloat);
                }
                let mut clean = record.clone();
                if !clean.parent_guid.is_zero() && self.tombstones.contains(&clean.parent_guid) {
                    clean.parent_guid = Guid::ZERO;
                }
                if self.would_create_cycle(guid, clean.parent_guid) {
                    return Err(DecDagError::CycleDetected {
                        guid,
                        parent: clean.parent_guid,
                    });
                }
                self.records.insert(guid, clean);
            }
            DecEditOp::Delete { cascade_children } => {
                if *cascade_children {
                    let victims = self.cascade_victims_for_delete(guid);
                    for &g in &victims {
                        if let Some(holder) = self.foreign_holder(actor_peer, g) {
                            return Err(DecDagError::HeldByAnotherPeer { guid: g, holder });
                        }
                    }
                    let mut deleted: BTreeSet<Guid> = BTreeSet::new();
                    deleted.insert(guid);
                    for g in victims {
                        self.records.remove(&g);
                        deleted.insert(g);
                    }
                    for &g in &deleted {
                        self.record_tombstone(g);
                    }
                    self.held_by_peer.retain(|_, held| !deleted.contains(held));
                    for rec in self.records.values_mut() {
                        if deleted.contains(&rec.parent_guid) {
                            rec.parent_guid = Guid::ZERO;
                        }
                    }
                } else {
                    self.records.remove(&guid);
                    self.record_tombstone(guid);
                    self.held_by_peer.retain(|_, held| *held != guid);
                    for rec in self.records.values_mut() {
                        if rec.parent_guid == guid {
                            rec.parent_guid = Guid::ZERO;
                        }
                    }
                }
            }
            DecEditOp::RefineCurve { particle_positions } => {
                if !particle_positions
                    .iter()
                    .all(|p| p.iter().all(|v| v.is_finite()))
                {
                    return Err(DecDagError::InvalidFloat);
                }
                let entry = self.records.get_mut(&guid).ok_or(DecDagError::NotFound(guid))?;
                entry.particle_positions = particle_positions.clone();
            }
            DecEditOp::ApplyAdjustment { kind, data } => {
                if !adjustment_floats_finite(data) {
                    return Err(DecDagError::InvalidFloat);
                }
                self.apply_adjustment_inner(guid, *kind, data.clone())?;
            }
        }

        self.zone_rev = self.zone_rev.saturating_add(1);
        Ok(self.zone_rev)
    }

    fn apply_adjustment_inner(
        &mut self,
        guid: Guid,
        kind: UserAdjustmentType,
        data: AdjustmentRawData,
    ) -> Result<(), DecDagError> {
        let entry = self.records.get_mut(&guid).ok_or(DecDagError::NotFound(guid))?;
        entry.adjustments.insert(kind, data);
        Ok(())
    }

    /// Computes cycle-safe parent-chain depth for `guid` (`0` = root or broken parent).
    pub fn depth_of(&self, guid: Guid) -> usize {
        let mut depth = 0usize;
        let mut cur = guid;
        let mut visited = BTreeSet::new();
        visited.insert(cur);
        while let Some(rec) = self.records.get(&cur) {
            let parent = rec.parent_guid;
            if parent.is_zero() || !self.records.contains_key(&parent) || !visited.insert(parent) {
                break;
            }
            depth += 1;
            cur = parent;
        }
        depth
    }

    /// Returns ALL GUIDs sorted **parents before children** (ascending depth, deterministic GUID tiebreak).
    /// Cycles are broken safely without infinite loops.
    pub fn topological_create_order(&self) -> Vec<Guid> {
        let mut items: Vec<(usize, Guid)> = self
            .records
            .keys()
            .map(|&g| (self.depth_of(g), g))
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        items.into_iter().map(|(_, g)| g).collect()
    }

    /// Returns `root` plus all its transitive descendants in strict **children before parents** order.
    /// Safe even if parent pointers form a cycle.
    pub fn descendants_destroy_order(&self, root: Guid) -> Vec<Guid> {
        if !self.records.contains_key(&root) {
            return Vec::new();
        }
        let mut children_map: BTreeMap<Guid, Vec<Guid>> = BTreeMap::new();
        for (&g, rec) in &self.records {
            if !rec.parent_guid.is_zero() {
                children_map.entry(rec.parent_guid).or_default().push(g);
            }
        }
        let mut visited = BTreeSet::new();
        let mut stack = vec![(root, 0usize)];
        let mut collected = Vec::new();
        while let Some((cur, d)) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            collected.push((d, cur));
            if let Some(kids) = children_map.get(&cur) {
                for &k in kids {
                    if !visited.contains(&k) {
                        stack.push((k, d + 1));
                    }
                }
            }
        }
        // Deepest descendants first, root last.
        collected.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        collected.into_iter().map(|(_, g)| g).collect()
    }

    /// Like `descendants_destroy_order`, but also collects transitive children referencing `root`
    /// even when `root` itself is not currently in `self.records` (out-of-order delete safety).
    fn cascade_victims_for_delete(&self, root: Guid) -> Vec<Guid> {
        if self.records.contains_key(&root) {
            return self.descendants_destroy_order(root);
        }
        let mut children_map: BTreeMap<Guid, Vec<Guid>> = BTreeMap::new();
        for (&g, rec) in &self.records {
            if !rec.parent_guid.is_zero() {
                children_map.entry(rec.parent_guid).or_default().push(g);
            }
        }
        let Some(direct) = children_map.get(&root) else {
            return Vec::new();
        };
        let mut visited = BTreeSet::new();
        visited.insert(root);
        let mut stack: Vec<(Guid, usize)> = direct.iter().map(|&k| (k, 1usize)).collect();
        let mut collected = Vec::new();
        while let Some((cur, d)) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            collected.push((d, cur));
            if let Some(kids) = children_map.get(&cur) {
                for &k in kids {
                    if !visited.contains(&k) {
                        stack.push((k, d + 1));
                    }
                }
            }
        }
        collected.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        collected.into_iter().map(|(_, g)| g).collect()
    }

    /// Computes minimal destroy (child-first) and create (parent-first) plan to reconcile
    /// `local_records` into `self`'s authoritative state (tolerating small float drift).
    pub fn reconcile_against_local(
        &self,
        local_records: &BTreeMap<Guid, DecorationRecord>,
    ) -> ReconcilePlan {
        let mut to_destroy = BTreeSet::new();
        let mut to_create = BTreeSet::new();

        // Obsolete or modified local entries must be destroyed (along with their local descendants).
        let local_dag = Self {
            location_id: self.location_id.clone(),
            zone_rev: 0,
            records: local_records.clone(),
            held_by_peer: BTreeMap::new(),
            tombstones: BTreeSet::new(),
            tombstone_order: VecDeque::new(),
        };

        for (&g, local_rec) in local_records {
            match self.records.get(&g) {
                None => {
                    for d in local_dag.descendants_destroy_order(g) {
                        to_destroy.insert(d);
                        if self.records.contains_key(&d) {
                            to_create.insert(d);
                        }
                    }
                }
                Some(auth_rec) if !records_equivalent(local_rec, auth_rec) => {
                    for d in local_dag.descendants_destroy_order(g) {
                        to_destroy.insert(d);
                        if self.records.contains_key(&d) {
                            to_create.insert(d);
                        }
                    }
                    to_create.insert(g);
                }
                Some(_) => {}
            }
        }

        // Missing authoritative entries must be created.
        for &g in self.records.keys() {
            if !local_records.contains_key(&g) {
                to_create.insert(g);
            }
        }

        let mut destroy_vec: Vec<(usize, Guid)> = to_destroy
            .into_iter()
            .map(|g| (local_dag.depth_of(g), g))
            .collect();
        destroy_vec.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let mut create_vec: Vec<(usize, Guid)> = to_create
            .into_iter()
            .map(|g| (self.depth_of(g), g))
            .collect();
        create_vec.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        ReconcilePlan {
            destroy_order: destroy_vec.into_iter().map(|(_, g)| g).collect(),
            create_order: create_vec.into_iter().map(|(_, g)| g).collect(),
        }
    }
}

fn adjustment_floats_finite(a: &AdjustmentRawData) -> bool {
    a.float_val.is_finite() && a.vector_val.iter().all(|v| v.is_finite())
}

fn record_floats_finite(r: &DecorationRecord) -> bool {
    r.start_rotation_quat.iter().all(|v| v.is_finite())
        && r.start_translation.iter().all(|v| v.is_finite())
        && r.start_scale.iter().all(|v| v.is_finite())
        && r.end_location.iter().all(|v| v.is_finite())
        && r.length.is_finite()
        && r.rendered_mesh_scale.iter().all(|v| v.is_finite())
        && r.particle_positions
            .iter()
            .all(|p| p.iter().all(|v| v.is_finite()))
        && r.adjustments.values().all(adjustment_floats_finite)
}

/// Echo-safe tolerance comparison (position/length/particles `1.0 cm`, quaternion/scale `0.01`)
/// avoiding recreate loops while detecting `RefineCurve` and scale/length changes.
pub fn records_equivalent(a: &DecorationRecord, b: &DecorationRecord) -> bool {
    if a.guid != b.guid
        || a.class_path != b.class_path
        || a.style_path != b.style_path
        || a.parent_guid != b.parent_guid
        || a.icicle_variant != b.icicle_variant
        || a.adjustments != b.adjustments
        || a.particle_positions.len() != b.particle_positions.len()
    {
        return false;
    }
    let pos_ok = (0..3).all(|i| (a.start_translation[i] - b.start_translation[i]).abs() <= 1.0)
        && (0..3).all(|i| (a.end_location[i] - b.end_location[i]).abs() <= 1.0)
        && (a.length - b.length).abs() <= 1.0;
    let rot_ok = (0..4).all(|i| (a.start_rotation_quat[i] - b.start_rotation_quat[i]).abs() <= 0.01);
    let scale_ok = (0..3).all(|i| (a.start_scale[i] - b.start_scale[i]).abs() <= 0.01)
        && (0..3).all(|i| (a.rendered_mesh_scale[i] - b.rendered_mesh_scale[i]).abs() <= 0.01);
    let curve_ok = a
        .particle_positions
        .iter()
        .zip(&b.particle_positions)
        .all(|(pa, pb)| (0..3).all(|i| (pa[i] - pb[i]).abs() <= 1.0));
    pos_ok && rot_ok && scale_ok && curve_ok
}

/// Cross-player `CommandPattern` Undo guard: prunes any local command-stack entries referencing
/// a GUID modified or deleted remotely so local Undo cannot crash on stale `ActorRef`s.
/// Returns `true` if the local stack was modified (signaling `CommandStack->ClearCache()` if top invalidated).
pub fn prune_undo_conflict(local_undo_guids: &mut Vec<Guid>, affected_guid: Guid) -> bool {
    let before = local_undo_guids.len();
    local_undo_guids.retain(|&g| g != affected_guid);
    local_undo_guids.len() != before
}
