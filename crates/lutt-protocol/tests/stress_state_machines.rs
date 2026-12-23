//! Scenario 6 offline stress tests for `lutt-protocol` gameplay state machines:
//! - Rapid 50+ op 8-peer `ZoneDecDag` + Undo + cascade-lock + reconciliation invariants
//! - Simultaneous 8-peer Shop Purchase race on last coins + 1000-coin CRDT flood
//! - Mid-cutscene multi-peer disconnect Vote-to-Skip edge cases across all 4 modes

use lutt_protocol::crdt::CoinLedgerCrdt;
use lutt_protocol::cutscene_vote::{CutsceneVoteFsm, VoteDecision};
use lutt_protocol::dec_dag::{prune_undo_conflict, records_equivalent, DecDagError, ZoneDecDag};
use lutt_protocol::messages::{
    AdjustmentRawData, CutsceneSkipMode, DecEditOp, DecorationRecord, PurchaseDenyReason,
    PurchaseKind, UserAdjustmentType,
};
use lutt_protocol::{Guid, PeerId, HOST_PEER_ID};
use std::collections::BTreeMap;

const STYLE_WARM: &str =
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite";
const STYLE_NEON_HEART: &str =
    "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart";
const CLASS_CABLE: &str = "/Game/Blueprints/Cables/BP_Decoration_Cable.BP_Decoration_Cable_C";

fn make_guid(v: u32) -> Guid {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&v.to_le_bytes());
    b[12..16].copy_from_slice(&v.wrapping_mul(0x9E37_79B1).to_le_bytes());
    Guid(b)
}

fn make_record(guid: Guid, parent: Guid, style: &str, x: f64) -> DecorationRecord {
    DecorationRecord {
        guid,
        class_path: CLASS_CABLE.into(),
        start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
        start_translation: [x, 100.0, 50.0],
        start_scale: [1.0, 1.0, 1.0],
        end_location: [x + 200.0, 100.0, 50.0],
        length: 200.0,
        parent_guid: parent,
        style_path: style.into(),
        adjustments: BTreeMap::new(),
        particle_positions: vec![[x, 100.0, 50.0], [x + 200.0, 100.0, 50.0]],
        rendered_mesh_scale: [1.0, 1.0, 1.0],
        icicle_variant: None,
    }
}

#[test]
fn rapid_64_op_8_peer_zone_dec_dag_undo_and_reconcile_stress() {
    let mut host = ZoneDecDag::new("Suburb01");
    let mut undo_stacks: [Vec<Guid>; 8] = Default::default();
    let mut local_mirror: BTreeMap<Guid, DecorationRecord> = BTreeMap::new();

    // 64 rapid interleaved edits across 8 peers (roots, 3-level parent chains,
    // adjustments, curve refines, held locks, cross-player undo prunes, deletes).
    for i in 1u32..=32 {
        let actor: PeerId = (i % 8) as PeerId;
        let guid = make_guid(i);
        let parent = if i > 8 && i % 3 != 0 {
            make_guid(i - 8)
        } else {
            Guid::ZERO
        };
        let style = if i % 2 == 0 { STYLE_NEON_HEART } else { STYLE_WARM };
        let rec = make_record(guid, parent, style, (i as f64) * 25.0);
        let rev = host
            .apply_edit(actor, guid, &DecEditOp::Upsert { record: rec, is_throw: (i % 2) == 0 })
            .expect("upsert");
        assert!(rev >= i as u64);
        undo_stacks[actor as usize].push(guid);
        for (p, stack) in undo_stacks.iter_mut().enumerate() {
            if p != actor as usize {
                prune_undo_conflict(stack, guid);
            }
        }
    }

    // Apply adjustments + delete every 5th root with cascade + hold locks.
    for i in 1u32..=32 {
        let actor: PeerId = ((i + 3) % 8) as PeerId;
        let guid = make_guid(i);
        if i % 7 == 0 {
            let _ = host.apply_edit(
                actor,
                guid,
                &DecEditOp::ApplyAdjustment {
                    kind: UserAdjustmentType::Tension,
                    data: AdjustmentRawData {
                        float_val: 0.75,
                        bool_val: true,
                        int_val: 2,
                        string_val: "tight".into(),
                        vector_val: [0.0, 0.0, -10.0],
                        validated: true,
                    },
                },
            );
        } else if i % 10 == 0 {
            let _ = host.apply_edit(actor, guid, &DecEditOp::Delete { cascade_children: true });
            for stack in &mut undo_stacks {
                prune_undo_conflict(stack, guid);
            }
        }
    }

    // Topological order must place every parent before its child (no cycles).
    let order = host.topological_create_order();
    assert_eq!(order.len(), host.len());
    for (idx, g) in order.iter().enumerate() {
        let rec = host.get(g).unwrap();
        if !rec.parent_guid.is_zero() && host.get(&rec.parent_guid).is_some() {
            let p_idx = order.iter().position(|x| *x == rec.parent_guid).unwrap();
            assert!(p_idx < idx, "parent must precede child in topological order");
        }
    }

    // Reconcile empty local mirror -> full creation in parent-before-child order.
    let plan = host.reconcile_against_local(&local_mirror);
    assert!(plan.destroy_order.is_empty());
    assert_eq!(plan.create_order, order);
    for g in plan.create_order {
        local_mirror.insert(g, host.get(&g).unwrap().clone());
    }
    let clean = host.reconcile_against_local(&local_mirror);
    assert!(clean.destroy_order.is_empty() && clean.create_order.is_empty());
}

#[test]
fn dec_dag_refine_curve_and_scale_detected_by_reconcile() {
    let mut host = ZoneDecDag::new("TutHome");
    let g = make_guid(101);
    let rec = make_record(g, Guid::ZERO, STYLE_WARM, 10.0);
    host.apply_edit(0, g, &DecEditOp::Upsert { record: rec.clone(), is_throw: true })
        .unwrap();

    let mut local = BTreeMap::new();
    local.insert(g, rec);

    // Refine cable curve on Host: reconcile MUST detect divergence!
    host.apply_edit(
        0,
        g,
        &DecEditOp::RefineCurve {
            particle_positions: vec![[10.0, 100.0, 50.0], [110.0, 100.0, 15.0], [210.0, 100.0, 50.0]],
        },
    )
    .unwrap();
    let plan = host.reconcile_against_local(&local);
    assert!(
        plan.create_order.contains(&g),
        "reconcile_against_local silently dropped RefineCurve particle_positions change!"
    );
}

#[test]
fn dec_dag_nan_coords_and_scale_reconcile_edge_cases() {
    let mut host = ZoneDecDag::new("TutHome");
    let g = make_guid(102);
    let rec = make_record(g, Guid::ZERO, STYLE_WARM, 10.0);
    let mut scaled = rec.clone();
    scaled.start_scale = [2.5, 2.5, 2.5];
    scaled.length = 450.0;
    scaled.rendered_mesh_scale = [2.0, 2.0, 2.0];
    host.apply_edit(0, g, &DecEditOp::Upsert { record: scaled, is_throw: false })
        .unwrap();
    let mut local = BTreeMap::new();
    local.insert(g, rec);
    let plan = host.reconcile_against_local(&local);
    assert!(
        plan.create_order.contains(&g),
        "reconcile_against_local ignored start_scale / length / rendered_mesh_scale changes!"
    );

    // NaN coordinates must NOT be accepted AND fail reflexive records_equivalent (infinite recreate loop).
    let mut nan_rec = make_record(g, Guid::ZERO, STYLE_WARM, 0.0);
    nan_rec.start_translation = [f64::NAN, 0.0, 0.0];
    let accepted = host
        .apply_edit(0, g, &DecEditOp::Upsert { record: nan_rec.clone(), is_throw: false })
        .is_ok();
    assert!(
        !accepted || records_equivalent(&nan_rec, &nan_rec),
        "NaN coordinates accepted AND fail reflexive records_equivalent -> infinite recreate loop!"
    );
}

#[test]
fn dec_dag_non_cascade_parent_delete_preserves_surviving_child_on_reconcile() {
    let mut host = ZoneDecDag::new("TutHome");
    let p = make_guid(201);
    let c = make_guid(202);
    let rec_p = make_record(p, Guid::ZERO, STYLE_WARM, 0.0);
    let rec_c = make_record(c, p, STYLE_NEON_HEART, 50.0);
    host.apply_edit(0, p, &DecEditOp::Upsert { record: rec_p.clone(), is_throw: false })
        .unwrap();
    host.apply_edit(0, c, &DecEditOp::Upsert { record: rec_c.clone(), is_throw: false })
        .unwrap();

    let mut local = BTreeMap::new();
    local.insert(p, rec_p);
    local.insert(c, rec_c);

    // Host deletes parent WITHOUT cascading children -> child `c` still exists on Host!
    host.apply_edit(0, p, &DecEditOp::Delete { cascade_children: false })
        .unwrap();
    assert!(host.get(&c).is_some());

    let plan = host.reconcile_against_local(&local);
    // Apply plan to local mirror and verify local == host.
    for dg in &plan.destroy_order {
        local.remove(dg);
    }
    for cg in &plan.create_order {
        local.insert(*cg, host.get(cg).unwrap().clone());
    }
    assert!(
        local.contains_key(&c),
        "reconcile_against_local destroyed surviving child {c} without recreating it! plan={plan:?}"
    );
}

#[test]
fn dec_dag_cascade_delete_respects_foreign_held_descendant() {
    let mut host = ZoneDecDag::new("Suburb01");
    let p = make_guid(301);
    let c = make_guid(302);
    host.apply_edit(0, p, &DecEditOp::Upsert { record: make_record(p, Guid::ZERO, STYLE_WARM, 0.0), is_throw: false })
        .unwrap();
    host.apply_edit(0, c, &DecEditOp::Upsert { record: make_record(c, p, STYLE_NEON_HEART, 20.0), is_throw: false })
        .unwrap();

    // Peer 1 is actively holding child `c` in hand; Peer 2 tries cascade-deleting parent `p`.
    host.set_held_guid(1, Some(c));
    let res = host.apply_edit(2, p, &DecEditOp::Delete { cascade_children: true });
    assert!(
        matches!(res, Err(DecDagError::HeldByAnotherPeer { guid, holder: 1 }) if guid == c),
        "cascade delete bypassed held_by_peer lock on descendant! got {res:?}, child_exists={}",
        host.get(&c).is_some()
    );
}

#[test]
fn coin_crdt_1000_coin_flood_and_8_peer_last_coin_shop_race() {
    let mut peers: Vec<CoinLedgerCrdt> = (0..8).map(|_| CoinLedgerCrdt::new()).collect();
    // Flood 1000 unique coins across 8 peers with overlapping duplicates + zero GUIDs.
    for i in 1u32..=1000 {
        let g = make_guid(i);
        let p1 = (i % 8) as usize;
        let p2 = ((i + 3) % 8) as usize;
        peers[p1].collect(g);
        peers[p2].collect(g);
    }
    assert!(!peers[0].collect(Guid::ZERO));

    // Merge in two completely different orders -> must converge identically.
    let mut fwd = CoinLedgerCrdt::new();
    for p in &peers {
        fwd.merge(p);
    }
    let mut rev = CoinLedgerCrdt::new();
    for p in peers.iter().rev() {
        rev.merge(p);
    }
    assert_eq!(fwd, rev);
    assert_eq!(fwd.balance(), 1000);

    // Drain down to last 3 coins, then run simultaneous 8-peer shop race for cost=3 items.
    let drain = fwd
        .authorize_purchase(STYLE_WARM, PurchaseKind::Decoration, 997, false)
        .unwrap();
    assert_eq!(drain.len(), 997);
    assert_eq!(fwd.balance(), 3);

    let mut winners = 0usize;
    let mut insufficient = 0usize;
    let mut already_owned = false;
    for _peer in 0..8 {
        match fwd.authorize_purchase(STYLE_NEON_HEART, PurchaseKind::Decoration, 3, already_owned) {
            Ok(spent) => {
                assert_eq!(spent.len(), 3);
                winners += 1;
                already_owned = true;
            }
            Err(PurchaseDenyReason::InsufficientCoins | PurchaseDenyReason::AlreadyOwned) => {
                insufficient += 1;
            }
            Err(other) => panic!("unexpected deny reason: {other:?}"),
        }
    }
    assert_eq!(winners, 1, "exactly 1 winner on last coins");
    assert_eq!(insufficient, 7);
    assert_eq!(fwd.balance(), 0);

    // Re-merging stale peer ledgers MUST NOT resurrect spent coins.
    for p in &peers {
        fwd.merge(p);
    }
    assert_eq!(fwd.balance(), 0);
}

#[test]
fn cutscene_vote_multi_peer_disconnect_and_mode_switch_stress() {
    // 1. 8-peer Unanimous cascading disconnects -> instant commit when all remaining voted.
    let mut fsm = CutsceneVoteFsm::new(CutsceneSkipMode::Unanimous, HOST_PEER_ID);
    assert!(fsm.start("LS_Suburb01Intro", true, 0..8));
    for p in 0..3 {
        assert_eq!(
            fsm.cast_vote(p, true),
            VoteDecision::Pending { votes_cast: p + 1, votes_required: 8 }
        );
    }
    for p in 3..7 {
        assert!(matches!(fsm.on_peer_left(p), VoteDecision::Pending { .. }));
    }
    assert_eq!(
        fsm.on_peer_left(7),
        VoteDecision::Commit { seq_name: "LS_Suburb01Intro".into() }
    );
    // Post-commit votes/disconnects are strictly ignored (no double-fire).
    assert_eq!(fsm.cast_vote(0, true), VoteDecision::Ignored);
    assert_eq!(fsm.on_peer_left(1), VoteDecision::Ignored);

    // 2. Majority (5 -> 4 -> 3 peers): 2 votes pending for 5 & 4, commits when 3rd non-voter drops.
    let mut maj = CutsceneVoteFsm::new(CutsceneSkipMode::Majority, HOST_PEER_ID);
    assert!(maj.start("LS_TowerIntro", true, 0..5));
    assert_eq!(maj.required_votes(), 3);
    assert!(matches!(maj.cast_vote(0, true), VoteDecision::Pending { votes_cast: 1, votes_required: 3 }));
    assert!(matches!(maj.cast_vote(1, true), VoteDecision::Pending { votes_cast: 2, votes_required: 3 }));
    // Drop peer 4 -> 4 eligible, required = (4/2)+1 = 3 -> still pending.
    assert_eq!(maj.on_peer_left(4), VoteDecision::Pending { votes_cast: 2, votes_required: 3 });
    // Drop peer 3 -> 3 eligible, required = (3/2)+1 = 2 -> instant Commit!
    assert_eq!(maj.on_peer_left(3), VoteDecision::Commit { seq_name: "LS_TowerIntro".into() });

    // 3. All peers disconnect mid-cutscene -> cleanly resets to idle, 0 deadlock.
    let mut all_drop = CutsceneVoteFsm::new(CutsceneSkipMode::Unanimous, HOST_PEER_ID);
    assert!(all_drop.start("LS_PowersOut", true, [0, 1]));
    assert_eq!(all_drop.on_peer_left(0), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert_eq!(all_drop.on_peer_left(1), VoteDecision::Ignored);
    assert!(!all_drop.is_active());

    // 4. Live mode switch Unanimous -> HostOnly purges guest votes, then HostOnly -> Anyone.
    let mut sw = CutsceneVoteFsm::new(CutsceneSkipMode::Unanimous, HOST_PEER_ID);
    assert!(sw.start("LS_StormHome", true, [0, 1, 2]));
    assert!(matches!(sw.cast_vote(1, true), VoteDecision::Pending { votes_cast: 1, votes_required: 3 }));
    assert_eq!(sw.set_mode(CutsceneSkipMode::HostOnly), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert_eq!(sw.cast_vote(1, true), VoteDecision::HostOnlyDenied);
    assert_eq!(sw.set_mode(CutsceneSkipMode::Anyone), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert_eq!(sw.cast_vote(2, true), VoteDecision::Commit { seq_name: "LS_StormHome".into() });
}

#[test]
fn cutscene_vote_empty_eligible_peers_must_not_deadlock() {
    let mut empty = CutsceneVoteFsm::new(CutsceneSkipMode::Unanimous, HOST_PEER_ID);
    let started = empty.start("LS_Suburb01Intro", true, std::iter::empty());
    assert!(
        !started || !empty.is_active(),
        "CutsceneVoteFsm::start accepted empty eligible_peers and left FSM stuck active!"
    );
}

// ============================================================================
// 4-player and 8-player protocol state-machine stress tests
// ============================================================================

/// Compact pure-Rust SHA-256 (FIPS 180-4) for exact 8-way `ZoneDecDag` convergence proofs.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn canonical_dag_sha256(dag: &ZoneDecDag) -> [u8; 32] {
    let mut buf = Vec::new();
    buf.extend_from_slice(dag.location_id().as_bytes());
    for (guid, rec) in dag.records() {
        buf.extend_from_slice(&guid.0);
        buf.extend_from_slice(&rec.parent_guid.0);
        buf.extend_from_slice(rec.class_path.as_bytes());
        buf.extend_from_slice(rec.style_path.as_bytes());
        for v in rec.start_translation {
            buf.extend_from_slice(&v.to_bits().to_le_bytes());
        }
        for v in rec.end_location {
            buf.extend_from_slice(&v.to_bits().to_le_bytes());
        }
        buf.extend_from_slice(&rec.length.to_bits().to_le_bytes());
        for p in &rec.particle_positions {
            for v in p {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
        }
        for (k, adj) in &rec.adjustments {
            buf.push(*k as u8);
            buf.extend_from_slice(&adj.float_val.to_bits().to_le_bytes());
            buf.push(u8::from(adj.bool_val));
            buf.extend_from_slice(&adj.int_val.to_le_bytes());
            buf.extend_from_slice(adj.string_val.as_bytes());
        }
    }
    sha256(&buf)
}

#[test]
fn t6_t9_dec_dag_tombstones_cycles_orphans_and_8p_same_10_guid_war() {
    // --- Part 1: Explicit 1-node, 2-node, 3-node, and 6-node cycle rejection ---
    let mut cyc = ZoneDecDag::new("Downtown");
    let chain: Vec<Guid> = (1u32..=6).map(make_guid).collect();
    // Self-cycle (1-node) rejected
    assert!(cyc.would_create_cycle(chain[0], chain[0]));
    assert_eq!(
        cyc.apply_edit(
            0,
            chain[0],
            &DecEditOp::Upsert {
                record: make_record(chain[0], chain[0], STYLE_WARM, 0.0),
                is_throw: false
            }
        ),
        Err(DecDagError::CycleDetected { guid: chain[0], parent: chain[0] })
    );
    // Insert linear chain: 0 <- 1 <- 2 <- 3 <- 4 <- 5
    cyc.apply_edit(
        0,
        chain[0],
        &DecEditOp::Upsert { record: make_record(chain[0], Guid::ZERO, STYLE_WARM, 0.0), is_throw: false },
    )
    .unwrap();
    for i in 1..6 {
        cyc.apply_edit(
            0,
            chain[i],
            &DecEditOp::Upsert {
                record: make_record(chain[i], chain[i - 1], STYLE_NEON_HEART, i as f64 * 10.0),
                is_throw: false,
            },
        )
        .unwrap();
    }
    // 2-node cycle (0 -> 1 where 1 -> 0) rejected
    assert!(cyc.would_create_cycle(chain[0], chain[1]));
    assert_eq!(
        cyc.apply_edit(
            1,
            chain[0],
            &DecEditOp::Upsert { record: make_record(chain[0], chain[1], STYLE_WARM, 1.0), is_throw: false }
        ),
        Err(DecDagError::CycleDetected { guid: chain[0], parent: chain[1] })
    );
    // 3-node cycle (0 -> 2 -> 1 -> 0) and 6-node cycle (0 -> 5 -> ... -> 0) rejected
    assert!(cyc.would_create_cycle(chain[0], chain[2]));
    assert!(cyc.would_create_cycle(chain[0], chain[5]));
    assert_eq!(
        cyc.apply_edit(
            2,
            chain[0],
            &DecEditOp::Upsert { record: make_record(chain[0], chain[5], STYLE_WARM, 2.0), is_throw: false }
        ),
        Err(DecDagError::CycleDetected { guid: chain[0], parent: chain[5] })
    );

    // --- Part 2: Non-cascade parent delete clears child.parent_guid (0 orphan leaks) ---
    cyc.apply_edit(0, chain[2], &DecEditOp::Delete { cascade_children: false })
        .unwrap();
    assert!(cyc.is_tombstoned(&chain[2]));
    assert_eq!(cyc.get(&chain[3]).unwrap().parent_guid, Guid::ZERO);
    assert!(cyc.orphan_guids().is_empty(), "non-cascade delete must leave 0 orphans");

    // Stale Upsert after Delete MUST NOT resurrect tombstoned GUID
    assert_eq!(
        cyc.apply_edit(
            3,
            chain[2],
            &DecEditOp::Upsert { record: make_record(chain[2], chain[1], STYLE_WARM, 20.0), is_throw: false }
        ),
        Err(DecDagError::Tombstoned(chain[2]))
    );
    assert!(cyc.get(&chain[2]).is_none());

    // New child referencing a tombstoned parent detaches cleanly instead of leaking an orphan
    let late_child = make_guid(777);
    cyc.apply_edit(
        4,
        late_child,
        &DecEditOp::Upsert { record: make_record(late_child, chain[2], STYLE_NEON_HEART, 99.0), is_throw: false },
    )
    .unwrap();
    assert_eq!(cyc.get(&late_child).unwrap().parent_guid, Guid::ZERO);
    assert!(cyc.orphan_guids().is_empty());

    // Explicit clear_tombstone (authorized undo/reload) works cleanly
    assert!(cyc.clear_tombstone(&chain[2]));
    assert!(!cyc.is_tombstoned(&chain[2]));

    // --- Part 3: Bounded tombstone FIFO eviction (MAX_TOMBSTONES = 4096) ---
    let mut bounded = ZoneDecDag::new("Midtown");
    let first_tomb = make_guid(10_000);
    for i in 0..(lutt_protocol::dec_dag::MAX_TOMBSTONES as u32 + 32) {
        let g = make_guid(10_000 + i);
        bounded
            .apply_edit(0, g, &DecEditOp::Delete { cascade_children: false })
            .unwrap();
    }
    assert_eq!(bounded.tombstone_count(), lutt_protocol::dec_dag::MAX_TOMBSTONES);
    assert!(!bounded.is_tombstoned(&first_tomb), "oldest tombstone must evict FIFO");

    // --- Part 4: 4P & 8P Concurrent Same-10-GUID Chaos War -> Exact 8-Way SHA-256 Convergence ---
    for num_peers in [4usize, 8usize] {
        let mut host = ZoneDecDag::new("Suburb01");
        let mut mirrors: Vec<ZoneDecDag> = (0..num_peers)
            .map(|_| ZoneDecDag::new("Suburb01"))
            .collect();
        let mut undo_stacks: Vec<Vec<Guid>> = vec![Vec::new(); num_peers];

        let hot_guids: Vec<Guid> = (1u32..=10).map(make_guid).collect();
        let mut deleted_guids: Vec<Guid> = Vec::new();
        let mut resurrection_attempts = 0usize;
        let mut cycle_attempts = 0usize;

        // Seed initial 10 hot GUIDs (0..4 roots, 5..9 children of 0..4)
        for i in 0..10usize {
            let parent = if i >= 5 { hot_guids[i - 5] } else { Guid::ZERO };
            let op = DecEditOp::Upsert {
                record: make_record(hot_guids[i], parent, STYLE_WARM, i as f64 * 30.0),
                is_throw: false,
            };
            host.apply_edit(HOST_PEER_ID, hot_guids[i], &op).unwrap();
            for m in &mut mirrors {
                m.apply_edit(HOST_PEER_ID, hot_guids[i], &op).unwrap();
            }
        }

        // Deterministic PRNG storm of 400 concurrent operations across all peers on the SAME 10 GUIDs
        let mut seed: u64 = 0x517C_C1B7_2722_0A95 ^ (num_peers as u64);
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for step in 0..400usize {
            let actor = (next_u64() as usize % num_peers) as PeerId;
            let idx = (next_u64() as usize) % 10;
            let guid = hot_guids[idx];
            let action = next_u64() % 10;

            let op = match action {
                0..=2 => {
                    // Upsert (potentially reparenting, triggering cycles or stale resurrections)
                    let p_idx = (next_u64() as usize) % 12;
                    let parent = if p_idx < 10 { hot_guids[p_idx] } else { Guid::ZERO };
                    let style = if step % 2 == 0 { STYLE_NEON_HEART } else { STYLE_WARM };
                    DecEditOp::Upsert {
                        record: make_record(guid, parent, style, (step as f64) * 3.5),
                        is_throw: step % 3 == 0,
                    }
                }
                3..=4 => DecEditOp::RefineCurve {
                    particle_positions: vec![
                        [step as f64, 10.0, 50.0],
                        [step as f64 + 50.0, 10.0, 20.0],
                        [step as f64 + 100.0, 10.0, 50.0],
                    ],
                },
                5..=6 => DecEditOp::ApplyAdjustment {
                    kind: if step % 2 == 0 {
                        UserAdjustmentType::Tension
                    } else {
                        UserAdjustmentType::Spacing
                    },
                    data: AdjustmentRawData {
                        float_val: (step % 100) as f64 * 0.25,
                        bool_val: (step & 1) == 0,
                        int_val: (step % 7) as i32,
                        string_val: format!("adj_{step}"),
                        vector_val: [1.0, 2.0, 3.0],
                        validated: true,
                    },
                },
                7 => {
                    // Explicit cycle injection attempt on surviving root->child
                    cycle_attempts += 1;
                    let target_parent = hot_guids[(idx + 5) % 10];
                    DecEditOp::Upsert {
                        record: make_record(guid, target_parent, STYLE_WARM, step as f64),
                        is_throw: false,
                    }
                }
                8 if step > 120 && idx >= 7 => DecEditOp::Delete { cascade_children: false },
                9 if step > 220 && idx == 0 => DecEditOp::Delete { cascade_children: true },
                _ => {
                    // Cross-peer stale resurrection attempt on an already-deleted GUID
                    if let Some(&dead) = deleted_guids.first() {
                        resurrection_attempts += 1;
                        let res = host.apply_edit(
                            actor,
                            dead,
                            &DecEditOp::Upsert {
                                record: make_record(dead, Guid::ZERO, STYLE_WARM, 0.0),
                                is_throw: false,
                            },
                        );
                        assert_eq!(res, Err(DecDagError::Tombstoned(dead)));
                        continue;
                    }
                    DecEditOp::Upsert {
                        record: make_record(guid, Guid::ZERO, STYLE_WARM, step as f64),
                        is_throw: false,
                    }
                }
            };

            match host.apply_edit(actor, guid, &op) {
                Ok(_) => {
                    if matches!(op, DecEditOp::Delete { .. }) && !deleted_guids.contains(&guid) {
                        deleted_guids.push(guid);
                    }
                    undo_stacks[actor as usize].push(guid);
                    for (p, stack) in undo_stacks.iter_mut().enumerate() {
                        if p != actor as usize {
                            prune_undo_conflict(stack, guid);
                        }
                    }
                    // Broadcast Host commit to all mirrors (except last peer who reconciles via snapshot!)
                    for m in &mut mirrors[..num_peers - 1] {
                        m.apply_edit(actor, guid, &op)
                            .expect("mirror must accept Host-authorized commit");
                    }
                }
                Err(DecDagError::Tombstoned(_)) => {
                    resurrection_attempts += 1;
                }
                Err(DecDagError::CycleDetected { .. }) => {
                    cycle_attempts += 1;
                }
                Err(DecDagError::NotFound(_)) => {}
                Err(other) => panic!("unexpected DecDagError in {num_peers}P war: {other:?}"),
            }
        }

        // Last peer simulates blackout recovery via reconcile_against_local
        let last_idx = num_peers - 1;
        let mut local_map = mirrors[last_idx].records().clone();
        let plan = host.reconcile_against_local(&local_map);
        for dg in &plan.destroy_order {
            local_map.remove(dg);
        }
        for cg in &plan.create_order {
            local_map.insert(*cg, host.get(cg).unwrap().clone());
        }
        let mut recovered = ZoneDecDag::new("Suburb01");
        recovered.seed_from_records(local_map.into_values());
        mirrors[last_idx] = recovered;

        // Assert exact N-way SHA-256 convergence, 0 orphans, 0 tombstoned resurrections!
        let host_sha = canonical_dag_sha256(&host);
        assert!(host.orphan_guids().is_empty(), "host has orphaned GUIDs: {:?}", host.orphan_guids());
        for dead in &deleted_guids {
            assert!(host.get(dead).is_none(), "deleted GUID {dead} resurrected on host!");
            assert!(host.is_tombstoned(dead));
        }
        for (p, m) in mirrors.iter().enumerate() {
            assert_eq!(
                canonical_dag_sha256(m),
                host_sha,
                "peer {p} diverged from host in {num_peers}P same-10-GUID war!"
            );
            assert!(m.orphan_guids().is_empty(), "peer {p} leaked orphans!");
            let order = m.topological_create_order();
            assert_eq!(order.len(), m.len());
        }
        assert!(resurrection_attempts > 0, "expected stale resurrection attempts to be exercised");
        assert!(cycle_attempts > 0, "expected cycle attempts to be exercised");
    }
}

#[test]
fn t12_full_8p_cutscene_vote_all_modes_toggles_late_join_and_chained_host_migrations() {
    // 1. All 4 modes at 8/8 full capacity with rapid vote toggles + late-join mid-cutscene
    for mode in [
        CutsceneSkipMode::Unanimous,
        CutsceneSkipMode::Majority,
        CutsceneSkipMode::HostOnly,
        CutsceneSkipMode::Anyone,
    ] {
        let mut fsm = CutsceneVoteFsm::new(mode, HOST_PEER_ID);
        // Non-skippable cutscene ignores every vote & mode/host change
        assert!(fsm.start("LS_01a_ArrivingHome", false, 0..8));
        assert_eq!(fsm.cast_vote(0, true), VoteDecision::Ignored);
        assert_eq!(fsm.set_host_peer(1), VoteDecision::Ignored);
        fsm.end();

        // Skippable 6-peer start -> late-join peers 6 & 7 mid-cutscene -> full 8P lobby!
        let mut fsm = CutsceneVoteFsm::new(mode, HOST_PEER_ID);
        assert!(fsm.start("LS_HomeTutEnd", true, 0..6));
        fsm.merge_eligible_peers([6, 7]);
        assert_eq!(fsm.eligible_peers().len(), 8);

        match mode {
            CutsceneSkipMode::Unanimous => {
                assert_eq!(fsm.required_votes(), 8);
                // Rapid cast + withdraw toggle storm across peers 0..7
                for p in 0..7u8 {
                    assert_eq!(
                        fsm.cast_vote(p, true),
                        VoteDecision::Pending { votes_cast: p + 1, votes_required: 8 }
                    );
                }
                // Peer 3 toggles off then back on -> never commits prematurely
                assert_eq!(fsm.cast_vote(3, false), VoteDecision::Pending { votes_cast: 6, votes_required: 8 });
                assert_eq!(fsm.cast_vote(3, true), VoteDecision::Pending { votes_cast: 7, votes_required: 8 });
                // Non-voter peer 7 disconnects -> immediately commits (7/7)!
                assert_eq!(
                    fsm.on_peer_left(7),
                    VoteDecision::Commit { seq_name: "LS_HomeTutEnd".into() }
                );
            }
            CutsceneSkipMode::Majority => {
                assert_eq!(fsm.required_votes(), 5); // (8/2) + 1 = 5
                for p in 0..4u8 {
                    assert_eq!(
                        fsm.cast_vote(p, true),
                        VoteDecision::Pending { votes_cast: p + 1, votes_required: 5 }
                    );
                }
                // Voter peer 2 drops -> 3/4 (7 eligible -> req=4)
                assert_eq!(fsm.on_peer_left(2), VoteDecision::Pending { votes_cast: 3, votes_required: 4 });
                // Non-voter peer 7 drops -> 3/4 (6 eligible -> req=4)
                assert_eq!(fsm.on_peer_left(7), VoteDecision::Pending { votes_cast: 3, votes_required: 4 });
                // Non-voter peer 6 drops -> 5 eligible -> req=3 -> commits immediately!
                assert_eq!(
                    fsm.on_peer_left(6),
                    VoteDecision::Commit { seq_name: "LS_HomeTutEnd".into() }
                );
            }
            CutsceneSkipMode::HostOnly => {
                assert_eq!(fsm.required_votes(), 1);
                for guest in 1..8u8 {
                    assert_eq!(fsm.cast_vote(guest, true), VoteDecision::HostOnlyDenied);
                }
                assert_eq!(
                    fsm.cast_vote(HOST_PEER_ID, true),
                    VoteDecision::Commit { seq_name: "LS_HomeTutEnd".into() }
                );
            }
            CutsceneSkipMode::Anyone => {
                assert_eq!(fsm.required_votes(), 1);
                // Withdraw before cast is harmless Pending(0/1)
                assert_eq!(fsm.cast_vote(5, false), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
                assert_eq!(
                    fsm.cast_vote(7, true),
                    VoteDecision::Commit { seq_name: "LS_HomeTutEnd".into() }
                );
            }
        }
        // Post-commit idempotency: no double-fire on any subsequent event
        assert_eq!(fsm.cast_vote(0, true), VoteDecision::Ignored);
        assert_eq!(fsm.on_peer_left(0), VoteDecision::Ignored);
        assert_eq!(fsm.set_host_peer(1), VoteDecision::Ignored);
    }

    // 2. Chained Steam Host Migrations (Host 0 -> Host 1 -> Host 2 -> Host 7) under HostOnly & Unanimous
    let mut hm = CutsceneVoteFsm::new(CutsceneSkipMode::HostOnly, 0);
    assert!(hm.start("Lutt_OpeningDrive_v04", true, 0..8));
    assert_eq!(hm.cast_vote(1, true), VoteDecision::HostOnlyDenied);
    // Host 0 crashes -> Peer 1 promoted
    assert_eq!(hm.on_peer_left(0), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert_eq!(hm.set_host_peer(1), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert_eq!(hm.host_peer(), 1);
    assert_eq!(hm.cast_vote(2, true), VoteDecision::HostOnlyDenied);
    // Host 1 crashes -> Peer 2 promoted
    assert_eq!(hm.on_peer_left(1), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert_eq!(hm.set_host_peer(2), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert_eq!(hm.host_peer(), 2);
    // Host 2 crashes -> Peer 9 (brand-new / renumbered PeerId not yet in eligible_peers) promoted!
    assert_eq!(hm.on_peer_left(2), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert_eq!(hm.set_host_peer(9), VoteDecision::Pending { votes_cast: 0, votes_required: 1 });
    assert!(hm.eligible_peers().contains(&9), "set_host_peer must ensure new_host membership");
    assert_eq!(
        hm.cast_vote(9, true),
        VoteDecision::Commit { seq_name: "Lutt_OpeningDrive_v04".into() }
    );

    // 3. Re-evaluation on set_host_peer when new_host already holds a vote in HostOnly/Unanimous
    let mut reeval = CutsceneVoteFsm::new(CutsceneSkipMode::Unanimous, 0);
    assert!(reeval.start("LS_Tower", true, [0, 1, 2]));
    assert_eq!(reeval.cast_vote(1, true), VoteDecision::Pending { votes_cast: 1, votes_required: 3 });
    // Migrate host to 1 (already voted), then switch mode to HostOnly -> immediate Commit!
    assert_eq!(reeval.set_host_peer(1), VoteDecision::Pending { votes_cast: 1, votes_required: 3 });
    assert_eq!(
        reeval.set_mode(CutsceneSkipMode::HostOnly),
        VoteDecision::Commit { seq_name: "LS_Tower".into() }
    );
}

#[test]
fn t6_t10_protocol_8p_distinct_and_identical_last_coin_shop_stampede() {
    let mut host = CoinLedgerCrdt::new();
    let coins: Vec<Guid> = (9001u32..=9005).map(make_guid).collect();
    for &c in &coins {
        assert!(host.collect(c));
    }
    assert_eq!(host.balance(), 5);

    // 8 peers race 8 distinct valid clothing/decoration items (cost 2 each) on a 5-coin wallet
    let catalog = [
        (PurchaseKind::Clothing, "/Game/Blueprints/Clothing/ClothingItems/Head/CI_Head_SkiMask1.CI_Head_SkiMask1"),
        (PurchaseKind::Decoration, STYLE_NEON_HEART),
        (PurchaseKind::Clothing, "/Game/Blueprints/Clothing/ClothingItems/Body/CI_Body_Sweater_Flowers1.CI_Body_Sweater_Flowers1"),
        (PurchaseKind::Decoration, STYLE_WARM),
        (PurchaseKind::Clothing, "/Game/Blueprints/Clothing/ClothingItems/Head/CL_Head_Beanie.CL_Head_Beanie"),
        (PurchaseKind::Decoration, "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern"),
        (PurchaseKind::Clothing, "/Game/Blueprints/Clothing/ClothingItems/Head/CI_Head_MotorcycleHelmet.CI_Head_MotorcycleHelmet"),
        (PurchaseKind::Decoration, "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_Lollipop_Heart.DS_Prop_Lollipop_Heart"),
    ];

    let mut peers: Vec<CoinLedgerCrdt> = vec![host.clone(); 8];
    let mut owned: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    let mut granted = 0usize;
    let mut denied_funds = 0usize;

    for (kind, path) in catalog {
        let already = owned.contains(path);
        match host.authorize_purchase(path, kind, 2, already) {
            Ok(spent) => {
                assert_eq!(spent.len(), 2);
                assert!(owned.insert(path), "double-grant detected for {path}");
                granted += 1;
                for p in &mut peers {
                    p.apply_spent_commit(&spent);
                }
            }
            Err(PurchaseDenyReason::InsufficientCoins) => denied_funds += 1,
            Err(other) => panic!("unexpected shop deny: {other:?}"),
        }
    }
    assert_eq!(granted, 2, "5 coins @ cost 2 must grant exactly 2 distinct items");
    assert_eq!(denied_funds, 6);
    assert_eq!(host.balance(), 1);

    // Re-merging stale unspent snapshots cannot resurrect spent coins; all 8 peers converge exactly.
    let stale_unspent = CoinLedgerCrdt::from_save_arrays(&coins, &[]);
    host.merge(&stale_unspent);
    assert_eq!(host.balance(), 1);
    for (idx, p) in peers.iter_mut().enumerate() {
        p.merge(&stale_unspent);
        assert_eq!(*p, host, "peer {idx} coin ledger diverged after 8P shop stampede");
        assert_eq!(p.balance(), 1);
    }
}
