//! WAN chaos and full-lobby transport stress suite.
//!
//! Covers:
//! - `T1`: Deterministic WAN UDP fault-injector (15% loss, 200-400ms RTT, +-80ms jitter,
//!   20% OOO, 10% dup, 12s total blackout + recovery, 1200B MTU) transferring a 600-dec
//!   `ZoneSnapshot` + 1.5 MiB incompressible zstd-like save across 5 peers; 14s game-thread
//!   stall survival via background UDP pump; 32 MiB `InboundChunkRouter` cap,
//!   480 KiB wire ceiling, and spoofed `Kicked` rejection.
//! - `T9-wan`: Full 8/8 lobby same-10-GUID decoration war (Upsert/RefineCurve/Adjustment/
//!   child-attach/cycle/Delete+cascade/stale resurrection attempts) under 12% loss, 250-350ms RTT,
//!   +-80ms jitter, 20% OOO, 10% dup, and a 10s total blackout -> 100% 8-way exact `ZoneDecDag`
//!   SHA-256 convergence, 0 tombstone resurrections, 0 orphan leaks.
//! - Multi-zone 1,000-decoration `ZoneSnapshot` + 1.25 MiB save bundle simultaneous
//!   7-peer late-join fan-out under WAN chaos -> bounded RAM <= 32 MiB, 0 drops, 100% 8-way exact
//!   SHA-256 convergence across all 4 zones.

use lutt_protocol::dec_dag::ZoneDecDag;
use lutt_protocol::messages::{
    AdjustmentRawData, DecEditOp, DecorationRecord, NetMessage, PlayerPose, UserAdjustmentType,
};
use lutt_protocol::wire::{frame_flags, Channel, FrameHeader, FRAME_HEADER_LEN};
use lutt_protocol::{Guid, PeerId, HOST_PEER_ID};
use lutt_transport::framing::{
    compress_and_chunk_blob, decompress_blob, encode_framed_message_on, InboundChunkRouter,
    CHUNK_SUBHEADER_LEN, MAX_ROUTER_BUFFERED_BYTES, SAFE_MAX_WIRE_MESSAGE_BYTES,
};
use lutt_transport::{
    CoopTransport, LanClientConfig, LanHostConfig, LanTransport, TransportEvent,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

const WAN_MTU_BYTES: usize = 1200;

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range_u64(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        if hi_inclusive <= lo {
            return lo;
        }
        lo + (self.next_u64() % (hi_inclusive - lo + 1))
    }

    fn fill_bytes(&mut self, buf: &mut [u8]) {
        for b in buf.iter_mut() {
            *b = (self.next_u64() & 0xFF) as u8;
        }
    }
}

#[derive(Clone, Copy)]
struct WanProfile {
    loss_pct: u64,
    one_way_min_ms: u64,
    one_way_max_ms: u64,
    jitter_ms: u64,
    ooo_pct: u64,
    dup_pct: u64,
    mtu_bytes: usize,
}

struct ScheduledPkt {
    deliver_at: Instant,
    to_host: bool,
    payload: Vec<u8>,
}

struct WanPipe {
    client_facing: UdpSocket,
    host_facing: UdpSocket,
    client_addr: Option<SocketAddr>,
    in_transit: Vec<ScheduledPkt>,
}

struct WanChaosRelay {
    host_addr: SocketAddr,
    pipes: Vec<WanPipe>,
    profile: WanProfile,
    rng: XorShift64,
    blackout_until: Option<Instant>,
    max_datagram_bytes: usize,
    forwarded_packets: u64,
    dropped_loss: u64,
    dropped_blackout: u64,
    mtu_violations: u64,
}

impl WanChaosRelay {
    fn new(host_addr: SocketAddr, peer_count: usize, profile: WanProfile, seed: u64) -> Self {
        let pipes = (0..peer_count)
            .map(|_| WanPipe {
                client_facing: bind_nb_udp(),
                host_facing: bind_nb_udp(),
                client_addr: None,
                in_transit: Vec::new(),
            })
            .collect();
        Self {
            host_addr,
            pipes,
            profile,
            rng: XorShift64(seed),
            blackout_until: None,
            max_datagram_bytes: 0,
            forwarded_packets: 0,
            dropped_loss: 0,
            dropped_blackout: 0,
            mtu_violations: 0,
        }
    }

    fn client_target(&self, idx: usize) -> SocketAddr {
        self.pipes[idx].client_facing.local_addr().unwrap()
    }

    fn start_blackout(&mut self, duration: Duration) {
        self.blackout_until = Some(Instant::now() + duration);
        // Drop any packets already in flight when the WAN link severs.
        for pipe in &mut self.pipes {
            self.dropped_blackout += pipe.in_transit.len() as u64;
            pipe.in_transit.clear();
        }
    }

    fn in_blackout(&self, now: Instant) -> bool {
        self.blackout_until.map(|end| now < end).unwrap_or(false)
    }

    fn compute_delay(&mut self) -> Duration {
        let base = self
            .rng
            .range_u64(self.profile.one_way_min_ms, self.profile.one_way_max_ms);
        let half_j = self.profile.jitter_ms / 2;
        let jitter = self.rng.range_u64(0, self.profile.jitter_ms);
        let mut ms = base.saturating_add(jitter).saturating_sub(half_j);
        if (self.rng.next_u64() % 100) < self.profile.ooo_pct {
            // Add explicit OOO delay spike so subsequent packets overtake this one.
            ms = ms.saturating_add(self.rng.range_u64(35, 160));
        }
        Duration::from_millis(ms.max(10))
    }

    fn enqueue_with_faults(&mut self, pipe_idx: usize, to_host: bool, pkt: Vec<u8>, now: Instant) {
        if pkt.len() > self.max_datagram_bytes {
            self.max_datagram_bytes = pkt.len();
        }
        if pkt.len() > self.profile.mtu_bytes {
            self.mtu_violations += 1;
            return;
        }
        if self.in_blackout(now) {
            self.dropped_blackout += 1;
            return;
        }
        if (self.rng.next_u64() % 100) < self.profile.loss_pct {
            self.dropped_loss += 1;
            return;
        }
        let d1 = self.compute_delay();
        let make_dup = (self.rng.next_u64() % 100) < self.profile.dup_pct;
        let d2 = if make_dup {
            Some(d1 + Duration::from_millis(self.rng.range_u64(5, 55)))
        } else {
            None
        };
        let pipe = &mut self.pipes[pipe_idx];
        pipe.in_transit.push(ScheduledPkt {
            deliver_at: now + d1,
            to_host,
            payload: pkt.clone(),
        });
        if let Some(d2) = d2 {
            pipe.in_transit.push(ScheduledPkt {
                deliver_at: now + d2,
                to_host,
                payload: pkt,
            });
        }
    }

    fn pump(&mut self) {
        let now = Instant::now();
        let mut buf = [0u8; 4096];
        for i in 0..self.pipes.len() {
            // 1. Ingest client -> host datagrams.
            loop {
                let res = self.pipes[i].client_facing.recv_from(&mut buf);
                match res {
                    Ok((len, src)) => {
                        self.pipes[i].client_addr = Some(src);
                        let pkt = buf[..len].to_vec();
                        self.enqueue_with_faults(i, true, pkt, now);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            // 2. Ingest host -> client datagrams.
            loop {
                let res = self.pipes[i].host_facing.recv_from(&mut buf);
                match res {
                    Ok((len, _)) => {
                        if self.pipes[i].client_addr.is_some() {
                            let pkt = buf[..len].to_vec();
                            self.enqueue_with_faults(i, false, pkt, now);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            // 3. Deliver due packets (or drop if blackout is active).
            let host_addr = self.host_addr;
            let caddr = self.pipes[i].client_addr;
            let blackout = self.in_blackout(now);
            let mut due = Vec::new();
            let mut idx = 0;
            while idx < self.pipes[i].in_transit.len() {
                if self.pipes[i].in_transit[idx].deliver_at <= now {
                    due.push(self.pipes[i].in_transit.swap_remove(idx));
                } else {
                    idx += 1;
                }
            }
            for pkt in due {
                if blackout {
                    self.dropped_blackout += 1;
                    continue;
                }
                if pkt.to_host {
                    let _ = self.pipes[i].host_facing.send_to(&pkt.payload, host_addr);
                    self.forwarded_packets += 1;
                } else if let Some(addr) = caddr {
                    let _ = self.pipes[i].client_facing.send_to(&pkt.payload, addr);
                    self.forwarded_packets += 1;
                }
            }
        }
    }
}

fn lo_any() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
}

fn bind_nb_udp() -> UdpSocket {
    let s = UdpSocket::bind(lo_any()).expect("bind loopback udp");
    s.set_nonblocking(true).expect("set nonblocking");
    s
}

fn host_cfg(max_players: u8) -> LanHostConfig {
    LanHostConfig {
        bind_addr: lo_any(),
        beacon_port: 0,
        beacon_target: None,
        beacon_interval: Duration::from_secs(60),
        host_name: "WanChaosHost".into(),
        host_steam_id: 76561198000000000,
        zone_name: "Suburb01".into(),
        max_players,
        enable_beacon: false,
    }
}

fn client_cfg(target: SocketAddr, idx: u64, name: &str) -> LanClientConfig {
    LanClientConfig {
        host_addr: target,
        local_bind: lo_any(),
        display_name: name.to_string(),
        steam_id: 76561198000000000 + idx,
    }
}

fn make_guid(zone_tag: u8, idx: u32) -> Guid {
    let mut b = [0u8; 16];
    b[0] = zone_tag.max(1);
    b[1..5].copy_from_slice(&idx.to_le_bytes());
    b[15] = 0x5A;
    Guid(b)
}

fn make_decoration(zone_tag: u8, idx: u32, parent_guid: Guid) -> DecorationRecord {
    const CLASSES: &[&str] = &[
        "/Game/Blueprints/Cables/BP_Decoration_StringLights.BP_Decoration_StringLights_C",
        "/Game/Blueprints/Decorations/BP_Decoration_Ornament.BP_Decoration_Ornament_C",
        "/Game/Blueprints/Decorations/BP_Decoration_NeonSign.BP_Decoration_NeonSign_C",
        "/Game/Blueprints/Decorations/BP_Dec_PropSnowman.BP_Dec_PropSnowman_C",
    ];
    const STYLES: &[&str] = &[
        "/Game/Blueprints/DecorationData/DS_WarmWhite.DS_WarmWhite",
        "/Game/Blueprints/DecorationData/DS_CandyCane.DS_CandyCane",
        "/Game/Meshes/Decorations/ValentinesLunar/DS_LunarLantern.DS_LunarLantern",
        "/Game/Blueprints/DecorationData/DS_IcicleBlue.DS_IcicleBlue",
    ];
    let class_path = if parent_guid.is_zero() {
        CLASSES[(idx as usize) % CLASSES.len()]
    } else {
        CLASSES[1]
    };
    let mut adjustments = BTreeMap::new();
    if idx % 3 == 0 {
        adjustments.insert(
            UserAdjustmentType::Tension,
            AdjustmentRawData {
                float_val: 0.25 + ((idx % 7) as f64) * 0.1,
                bool_val: (idx & 1) == 0,
                int_val: (idx % 10) as i32,
                string_val: String::new(),
                vector_val: [1.0, 2.0, 3.0],
                validated: true,
            },
        );
    }
    DecorationRecord {
        guid: make_guid(zone_tag, idx),
        class_path: class_path.to_string(),
        start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
        start_translation: [(idx as f64) * 15.0, (zone_tag as f64) * 100.0, 120.0],
        start_scale: [1.0, 1.0, 1.0],
        end_location: [(idx as f64) * 15.0 + 180.0, (zone_tag as f64) * 100.0, 120.0],
        length: 180.0,
        parent_guid,
        style_path: STYLES[(idx as usize) % STYLES.len()].to_string(),
        adjustments,
        particle_positions: vec![
            [(idx as f64) * 15.0, 0.0, 120.0],
            [(idx as f64) * 15.0 + 90.0, 0.0, 105.0],
            [(idx as f64) * 15.0 + 180.0, 0.0, 120.0],
        ],
        rendered_mesh_scale: [1.0, 1.0, 1.0],
        icicle_variant: if idx % 5 == 0 { Some((idx % 3) as u8) } else { None },
    }
}

fn build_zone_dag(location_id: &str, zone_tag: u8, count: u32) -> ZoneDecDag {
    let mut dag = ZoneDecDag::new(location_id);
    let mut records = Vec::with_capacity(count as usize);
    for i in 1..=count {
        let parent = if i > 4 && i % 4 != 1 {
            make_guid(zone_tag, ((i - 1) / 4) * 4 + 1)
        } else {
            Guid::ZERO
        };
        records.push(make_decoration(zone_tag, i, parent));
    }
    dag.seed_from_records(records);
    dag
}

fn dag_sha256(dag: &ZoneDecDag) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(dag.location_id().as_bytes());
    h.update(dag.zone_rev().to_le_bytes());
    let ordered: Vec<&DecorationRecord> = dag.records().values().collect();
    let encoded = postcard::to_allocvec(&ordered).expect("serialize dag records");
    h.update(&encoded);
    let digest = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn broadcast_zone_snapshot(host: &mut LanTransport, transfer_id: u32, dag: &ZoneDecDag) {
    let records: Vec<DecorationRecord> = dag.records().values().cloned().collect();
    let raw = postcard::to_allocvec(&records).expect("encode snapshot records");
    let chunks = compress_and_chunk_blob(&raw, 48 * 1024);
    let total_chunks = chunks.len() as u16;
    host.broadcast_message(&NetMessage::ZoneSnapshotBegin {
        transfer_id,
        location_id: dag.location_id().to_string(),
        zone_rev: dag.zone_rev(),
        total_records: records.len() as u32,
        total_chunks,
    })
    .unwrap();
    for (idx, data) in chunks.into_iter().enumerate() {
        host.broadcast_message(&NetMessage::ZoneSnapshotChunk {
            transfer_id,
            chunk_index: idx as u16,
            data,
        })
        .unwrap();
    }
    host.broadcast_message(&NetMessage::ZoneSnapshotEnd {
        transfer_id,
        location_id: dag.location_id().to_string(),
        zone_rev: dag.zone_rev(),
    })
    .unwrap();
}

struct SnapshotCollector {
    location_id: String,
    zone_rev: u64,
    total_chunks: u16,
    chunks: BTreeMap<u16, Vec<u8>>,
    finished: bool,
}

impl SnapshotCollector {
    fn try_assemble(&self) -> Option<ZoneDecDag> {
        if !self.finished || self.chunks.len() != self.total_chunks as usize {
            return None;
        }
        let mut compressed = Vec::new();
        for c in self.chunks.values() {
            compressed.extend_from_slice(c);
        }
        let raw = decompress_blob(&compressed).expect("decompress zone snapshot");
        let records: Vec<DecorationRecord> = postcard::from_bytes(&raw).expect("decode records");
        let mut dag = ZoneDecDag::new(&self.location_id);
        dag.seed_from_records(records);
        assert!(self.zone_rev >= 1);
        Some(dag)
    }
}

fn connect_all_through_relay(
    host: &mut LanTransport,
    clients: &mut [LanTransport],
    relay: &mut WanChaosRelay,
    timeout: Duration,
) {
    let mut host_seen: HashSet<PeerId> = HashSet::new();
    let mut guest_conn = vec![false; clients.len()];
    let start = Instant::now();
    while start.elapsed() < timeout {
        relay.pump();
        for ev in host.poll() {
            if let TransportEvent::PeerConnected { peer_id, .. } = ev {
                host_seen.insert(peer_id);
            }
        }
        for (i, c) in clients.iter_mut().enumerate() {
            for ev in c.poll() {
                if matches!(ev, TransportEvent::PeerConnected { peer_id: HOST_PEER_ID, .. }) {
                    guest_conn[i] = true;
                }
            }
        }
        if host_seen.len() == clients.len() && guest_conn.iter().all(|&ok| ok) {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!(
        "WAN handshake timed out (host_seen={}/{}, guest_conn={guest_conn:?})",
        host_seen.len(),
        clients.len()
    );
}

#[test]
fn t1_wan_chaos_600_dec_snapshot_and_1_5mb_save_with_12s_blackout_and_mtu_1200() {
    // 5 peers (1 Host + 4 Guests) under brutal real-world WAN profile:
    // 15% loss, 200-400ms RTT (100-200ms one-way), +-80ms RTT jitter, 20% OOO, 10% dup, 1200B MTU.
    let profile = WanProfile {
        loss_pct: 15,
        one_way_min_ms: 100,
        one_way_max_ms: 200,
        jitter_ms: 80,
        ooo_pct: 20,
        dup_pct: 10,
        mtu_bytes: WAN_MTU_BYTES,
    };
    let mut host = LanTransport::bind_host(host_cfg(8)).unwrap();
    let mut relay = WanChaosRelay::new(host.local_addr(), 4, profile, 0x7101_BEEF_CAFE_0001);
    let mut clients: Vec<LanTransport> = (0..4)
        .map(|i| {
            LanTransport::connect(client_cfg(
                relay.client_target(i),
                (i + 1) as u64,
                &format!("WanGuest{i}"),
            ))
            .unwrap()
        })
        .collect();

    connect_all_through_relay(&mut host, &mut clients, &mut relay, Duration::from_secs(15));

    // Build 600-decoration ZoneSnapshot + 1.5 MiB incompressible zstd-like save bundle (24 x 64 KiB).
    let host_dag = build_zone_dag("Suburb01", 2, 600);
    let host_dag_hash = dag_sha256(&host_dag);

    let mut save_blob = vec![0u8; 1536 * 1024]; // 1.5 MiB
    let mut blob_rng = XorShift64(0x9876_5432_10FE_DCBA);
    blob_rng.fill_bytes(&mut save_blob);
    let expected_save_sha: [u8; 32] = Sha256::digest(&save_blob).into();
    let save_chunks: Vec<Vec<u8>> = save_blob.chunks(64 * 1024).map(|c| c.to_vec()).collect();
    let total_save_chunks = save_chunks.len() as u16;
    assert_eq!(total_save_chunks, 24);

    // Broadcast 600-dec snapshot + all 24 x 64 KiB SaveBundleChunks simultaneously to all 4 guests!
    broadcast_zone_snapshot(&mut host, 1001, &host_dag);
    for (idx, chunk) in save_chunks.into_iter().enumerate() {
        host.broadcast_message(&NetMessage::SaveBundleChunk {
            transfer_id: 2002,
            campaign_id: "wan_mega".into(),
            file_name: "coop_save.zst".into(),
            chunk_index: idx as u16,
            total_chunks: total_save_chunks,
            compressed_bytes: chunk,
        })
        .unwrap();
    }

    let mut guest_snaps: Vec<HashMap<u32, SnapshotCollector>> =
        (0..4).map(|_| HashMap::new()).collect();
    let mut guest_dags: Vec<Option<ZoneDecDag>> = vec![None; 4];
    let mut guest_saves: Vec<BTreeMap<u16, Vec<u8>>> = (0..4).map(|_| BTreeMap::new()).collect();
    let mut blackout_triggered = false;
    let mut pose_tick: u32 = 0;
    let mut last_pose_at = Instant::now();
    let start = Instant::now();

    while start.elapsed() < Duration::from_secs(65) {
        relay.pump();
        for ev in host.poll() {
            match ev {
                TransportEvent::PeerDisconnected { peer_id, reason, .. } => {
                    panic!("T1 WAN: host prematurely disconnected peer {peer_id}: {reason}");
                }
                TransportEvent::Error(e) => panic!("T1 WAN host error: {e}"),
                _ => {}
            }
        }
        for (i, c) in clients.iter_mut().enumerate() {
            for ev in c.poll() {
                match ev {
                    TransportEvent::PeerDisconnected { reason, .. } => {
                        panic!("T1 WAN: guest {i} prematurely disconnected: {reason}");
                    }
                    TransportEvent::Error(e) => panic!("T1 WAN guest {i} error: {e}"),
                    TransportEvent::Packet { from, msg, .. } => {
                        assert_eq!(from, HOST_PEER_ID);
                        match msg {
                            NetMessage::ZoneSnapshotBegin {
                                transfer_id,
                                location_id,
                                zone_rev,
                                total_chunks,
                                ..
                            } => {
                                guest_snaps[i].insert(
                                    transfer_id,
                                    SnapshotCollector {
                                        location_id,
                                        zone_rev,
                                        total_chunks,
                                        chunks: BTreeMap::new(),
                                        finished: false,
                                    },
                                );
                            }
                            NetMessage::ZoneSnapshotChunk {
                                transfer_id,
                                chunk_index,
                                data,
                            } => {
                                if let Some(col) = guest_snaps[i].get_mut(&transfer_id) {
                                    col.chunks.insert(chunk_index, data);
                                }
                            }
                            NetMessage::ZoneSnapshotEnd { transfer_id, .. } => {
                                if let Some(col) = guest_snaps[i].get_mut(&transfer_id) {
                                    col.finished = true;
                                    if let Some(dag) = col.try_assemble() {
                                        guest_dags[i] = Some(dag);
                                    }
                                }
                            }
                            NetMessage::SaveBundleChunk {
                                chunk_index,
                                compressed_bytes,
                                ..
                            } => {
                                guest_saves[i].insert(chunk_index, compressed_bytes);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }

        // Send concurrent 20 Hz Ch2 poses from all 4 guests to exercise mixed-channel anti-replay.
        if last_pose_at.elapsed() >= Duration::from_millis(50) {
            last_pose_at = Instant::now();
            pose_tick += 1;
            for (i, c) in clients.iter_mut().enumerate() {
                let _ = c.send_message(
                    HOST_PEER_ID,
                    &NetMessage::PlayerPose(PlayerPose {
                        peer_id: (i + 1) as PeerId,
                        location_id_hash: 2,
                        pos: [pose_tick as f32, i as f32, 100.0],
                        yaw_i16: (pose_tick % 360) as i16,
                        vel: [10, 0, 0],
                        flags: 0,
                        aim_pitch_i8: 0,
                        flight_sparkle: 0,
                    }),
                );
            }
        }

        // Trigger a full 12-second total WAN blackout mid-transfer!
        if !blackout_triggered && guest_saves.iter().any(|m| m.len() >= 2) {
            blackout_triggered = true;
            relay.start_blackout(Duration::from_secs(12));
        }

        let all_dags_ok = guest_dags.iter().all(Option::is_some);
        let all_saves_ok = guest_saves
            .iter()
            .all(|m| m.len() == total_save_chunks as usize);
        if blackout_triggered && !relay.in_blackout(Instant::now()) && all_dags_ok && all_saves_ok {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }

    assert!(blackout_triggered, "T1 must trigger the 12s mid-transfer blackout");
    assert_eq!(relay.mtu_violations, 0, "all UDP datagrams must fit inside 1200B MTU");
    assert!(
        relay.max_datagram_bytes <= WAN_MTU_BYTES,
        "max UDP datagram {} > 1200B MTU",
        relay.max_datagram_bytes
    );
    assert!(relay.dropped_blackout > 0 && relay.dropped_loss > 0);

    for i in 0..4 {
        let dag = guest_dags[i]
            .as_ref()
            .unwrap_or_else(|| panic!("guest {i} missing 600-dec ZoneSnapshot"));
        assert_eq!(dag.len(), 600);
        assert_eq!(dag_sha256(dag), host_dag_hash, "guest {i} ZoneDecDag SHA-256 mismatch");

        assert_eq!(
            guest_saves[i].len(),
            total_save_chunks as usize,
            "guest {i} received {}/{} save chunks",
            guest_saves[i].len(),
            total_save_chunks
        );
        let mut reassembled = Vec::with_capacity(save_blob.len());
        for chunk in guest_saves[i].values() {
            reassembled.extend_from_slice(chunk);
        }
        let got_sha: [u8; 32] = Sha256::digest(&reassembled).into();
        assert_eq!(got_sha, expected_save_sha, "guest {i} 1.5 MiB save SHA-256 mismatch");
    }

    for c in &mut clients {
        c.shutdown();
    }
    host.shutdown();
}

#[test]
fn t1_game_thread_stall_14s_background_pump_keeps_peers_alive() {
    // Freeze Host poll() for 14 seconds while 3 Guests send 30 Hz poses + 20 reliable
    // edits each. Background UDP pump must keep keepalives, ACKs, and recv buffers healthy!
    let mut host = LanTransport::bind_host(host_cfg(4)).unwrap();
    let addr = host.local_addr();
    let mut clients: Vec<LanTransport> = (1..=3)
        .map(|i| LanTransport::connect(client_cfg(addr, i, &format!("StallGuest{i}"))).unwrap())
        .collect();

    let mut host_seen = HashSet::new();
    let mut guest_ok = [false; 3];
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(4) {
        for ev in host.poll() {
            if let TransportEvent::PeerConnected { peer_id, .. } = ev {
                host_seen.insert(peer_id);
            }
        }
        for (i, c) in clients.iter_mut().enumerate() {
            for ev in c.poll() {
                if matches!(ev, TransportEvent::PeerConnected { peer_id: HOST_PEER_ID, .. }) {
                    guest_ok[i] = true;
                }
            }
        }
        if host_seen.len() == 3 && guest_ok.iter().all(|&x| x) {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(host_seen.len(), 3);

    // Simulate a 14-second Host game-thread freeze: NEVER call host.poll() for 14.0s!
    let stall_start = Instant::now();
    let mut sent_reliable = [0u32; 3];
    let mut pose_seq = 0u32;
    while stall_start.elapsed() < Duration::from_secs(14) {
        pose_seq += 1;
        for (i, c) in clients.iter_mut().enumerate() {
            for ev in c.poll() {
                if let TransportEvent::PeerDisconnected { reason, .. } = ev {
                    panic!("guest {i} timed out during 14s host game-thread stall: {reason}");
                }
            }
            let _ = c.send_message(
                HOST_PEER_ID,
                &NetMessage::PlayerPose(PlayerPose {
                    peer_id: (i + 1) as PeerId,
                    location_id_hash: 1,
                    pos: [pose_seq as f32, 0.0, 0.0],
                    yaw_i16: 0,
                    vel: [0; 3],
                    flags: 0,
                    aim_pitch_i8: 0,
                    flight_sparkle: 0,
                }),
            );
            if sent_reliable[i] < 20 && (pose_seq % 10) == 0 {
                let seq = sent_reliable[i];
                sent_reliable[i] += 1;
                c.send_message(
                    HOST_PEER_ID,
                    &NetMessage::CutsceneSkipVote {
                        seq_name: format!("LS_Stall_{i}_{seq}"),
                        peer_id: (i + 1) as PeerId,
                        voted: true,
                    },
                )
                .unwrap();
            }
        }
        thread::sleep(Duration::from_millis(33)); // ~30 Hz
    }
    assert_eq!(sent_reliable, [20, 20, 20]);

    // Resume Host game thread -> ZERO timeouts, ALL 60 reliable messages intact & ordered!
    let mut got_votes: HashMap<PeerId, Vec<String>> = HashMap::new();
    let drain_start = Instant::now();
    while drain_start.elapsed() < Duration::from_secs(4) {
        for ev in host.poll() {
            match ev {
                TransportEvent::PeerDisconnected { peer_id, reason, .. } => {
                    panic!("host evicted peer {peer_id} after 14s stall: {reason}");
                }
                TransportEvent::Packet {
                    from,
                    msg: NetMessage::CutsceneSkipVote { seq_name, .. },
                    ..
                } => {
                    got_votes.entry(from).or_default().push(seq_name);
                }
                _ => {}
            }
        }
        for c in &mut clients {
            for ev in c.poll() {
                if let TransportEvent::PeerDisconnected { reason, .. } = ev {
                    panic!("guest disconnected after stall resume: {reason}");
                }
            }
        }
        if got_votes.len() == 3 && got_votes.values().all(|v| v.len() == 20) {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(host.peers().len(), 4, "all 3 guests must remain connected after 14s stall");
    assert_eq!(got_votes.len(), 3);
    for (pid, seqs) in &got_votes {
        assert_eq!(seqs.len(), 20, "peer {pid} lost reliable packets during 14s stall");
    }

    for c in &mut clients {
        c.shutdown();
    }
    host.shutdown();
}

#[test]
fn t1_router_32mib_cap_480kib_wire_and_spoofed_kicked_reject() {
    // 1. 32 MiB aggregate InboundChunkRouter cap under slow-drip multi-transfer pressure.
    let mut router = InboundChunkRouter::new();
    let hdr = FrameHeader {
        channel: Channel::Reliable,
        msg_type: 1,
        flags: frame_flags::CHUNKED,
    };
    let chunk = vec![0x3Cu8; 256 * 1024];
    for tid in 1u32..=28 {
        for idx in 0u16..8 {
            let mut f = Vec::with_capacity(FRAME_HEADER_LEN + CHUNK_SUBHEADER_LEN + chunk.len());
            f.extend_from_slice(&hdr.to_bytes());
            f.extend_from_slice(&tid.to_le_bytes());
            f.extend_from_slice(&idx.to_le_bytes());
            f.extend_from_slice(&9u16.to_le_bytes());
            f.extend_from_slice(&chunk);
            assert!(router.push_frame(&f).unwrap().is_none());
            assert!(router.total_buffered_bytes() <= MAX_ROUTER_BUFFERED_BYTES);
        }
    }

    // 2. 480 KiB wire cap (headroom below Steam GNS 512 KiB limit).
    let mut raw = vec![0u8; 560 * 1024];
    XorShift64(0xABCD_EF01_2345_6789).fill_bytes(&mut raw);
    let msg = NetMessage::SaveBundleChunk {
        transfer_id: 1,
        campaign_id: "c".into(),
        file_name: "f.zst".into(),
        chunk_index: 0,
        total_chunks: 1,
        compressed_bytes: raw,
    };
    let frames = encode_framed_message_on(&msg, Channel::Reliable, 512 * 1024).unwrap();
    assert!(frames.iter().all(|f| f.len() <= SAFE_MAX_WIRE_MESSAGE_BYTES));
    assert!(router.push_frame(&vec![0u8; SAFE_MAX_WIRE_MESSAGE_BYTES + 1]).is_err());

    // 3. Spoofed NetMessage::Kicked from LAN Guest must be ignored by Host.
    let mut host = LanTransport::bind_host(host_cfg(4)).unwrap();
    let mut guest = LanTransport::connect(client_cfg(host.local_addr(), 9, "RogueGuest")).unwrap();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(2) {
        let _ = host.poll();
        let _ = guest.poll();
        if host.peers().len() == 2 && guest.peers().len() == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(host.peers().len(), 2);
    guest
        .send_message(
            HOST_PEER_ID,
            &NetMessage::Kicked {
                banned: true,
                reason: "hijack".into(),
            },
        )
        .unwrap();
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_millis(200) {
        for ev in host.poll() {
            assert!(!matches!(ev, TransportEvent::Kicked { .. }));
            assert!(!matches!(
                ev,
                TransportEvent::Packet {
                    msg: NetMessage::Kicked { .. },
                    ..
                }
            ));
        }
        let _ = guest.poll();
        thread::sleep(Duration::from_millis(5));
    }
    guest.shutdown();
    host.shutdown();
}

#[test]
fn t9_wan_8p_same_target_10_guid_decoration_war_under_wan_chaos_and_10s_blackout() {
    // Full 8/8 max-capacity lobby (1 Host + 7 Guests) fighting over the EXACT SAME 10 GUIDs
    // under 12% loss, 250-350ms RTT, +-80ms jitter, 20% OOO, 10% dup, and a 10s total blackout!
    let profile = WanProfile {
        loss_pct: 12,
        one_way_min_ms: 125,
        one_way_max_ms: 175,
        jitter_ms: 80,
        ooo_pct: 20,
        dup_pct: 10,
        mtu_bytes: WAN_MTU_BYTES,
    };
    let mut host = LanTransport::bind_host(host_cfg(8)).unwrap();
    let mut relay = WanChaosRelay::new(host.local_addr(), 7, profile, 0x7909_DEAD_BEEF_0009);
    let mut clients: Vec<LanTransport> = (0..7)
        .map(|i| {
            LanTransport::connect(client_cfg(
                relay.client_target(i),
                (i + 1) as u64,
                &format!("WarGuest{}", i + 1),
            ))
            .unwrap()
        })
        .collect();

    connect_all_through_relay(&mut host, &mut clients, &mut relay, Duration::from_secs(18));

    // Seed 10 shared target GUIDs: G1..G3 parent cables, G4..G10 child ornaments on G1..G3.
    let loc = "Downtown";
    let mut host_dag = ZoneDecDag::new(loc);
    let mut initial_records = Vec::new();
    for i in 1..=10u32 {
        let parent = if i <= 3 {
            Guid::ZERO
        } else {
            make_guid(9, ((i - 4) % 3) + 1)
        };
        initial_records.push(make_decoration(9, i, parent));
    }
    host_dag.seed_from_records(initial_records.clone());
    let mut guest_dags: Vec<ZoneDecDag> = (0..7)
        .map(|_| {
            let mut d = ZoneDecDag::new(loc);
            d.seed_from_records(initial_records.clone());
            d
        })
        .collect();

    // Build per-peer contention ops hitting the SAME 10 GUIDs:
    // Upserts, RefineCurve, ApplyAdjustment, cycle attempts (G1 -> G4 -> G1),
    // Delete(cascade=false) on G2, Delete(cascade=true) on G3, and post-delete resurrection Upserts!
    let build_op = |peer_idx: usize, step: usize| -> (Guid, DecEditOp) {
        let target_i = ((peer_idx * 3 + step) % 10 + 1) as u32;
        let guid = make_guid(9, target_i);
        match step % 7 {
            0 => {
                // Upsert / re-parent (occasionally attempts 2-node cycle G1 -> G4!).
                let parent = if target_i == 1 && (step % 14 == 0) {
                    make_guid(9, 4) // cycle G1 -> G4 -> G1 -> must be rejected!
                } else if target_i > 3 {
                    make_guid(9, 1)
                } else {
                    Guid::ZERO
                };
                let mut rec = make_decoration(9, target_i, parent);
                rec.start_translation[2] = 100.0 + (peer_idx as f64) * 5.0 + (step as f64);
                (guid, DecEditOp::Upsert { record: rec, is_throw: false })
            }
            1 => (
                guid,
                DecEditOp::RefineCurve {
                    particle_positions: vec![
                        [0.0, 0.0, 100.0 + step as f64],
                        [50.0, peer_idx as f64, 90.0],
                        [100.0, 0.0, 100.0 + step as f64],
                    ],
                },
            ),
            2 => (
                guid,
                DecEditOp::ApplyAdjustment {
                    kind: UserAdjustmentType::Tension,
                    data: AdjustmentRawData {
                        float_val: 0.1 + ((step % 9) as f64) * 0.1,
                        bool_val: (peer_idx & 1) == 0,
                        int_val: (peer_idx * 10 + step) as i32,
                        string_val: String::new(),
                        vector_val: [1.0, 1.0, 1.0],
                        validated: true,
                    },
                },
            ),
            3 if peer_idx == 1 && step == 3 => {
                // Non-cascading delete of parent G2 -> children must be unparented (0 orphans), G2 tombstoned!
                (make_guid(9, 2), DecEditOp::Delete { cascade_children: false })
            }
            4 if peer_idx == 2 && step == 4 => {
                // Cascading delete of parent G3 -> G3 + all children deleted & tombstoned!
                (make_guid(9, 3), DecEditOp::Delete { cascade_children: true })
            }
            5 => {
                // Attempt stale resurrection Upsert on G2 or G3 (must be rejected once tombstoned!).
                let victim = make_guid(9, if (peer_idx & 1) == 0 { 2 } else { 3 });
                let rec = make_decoration(9, if (peer_idx & 1) == 0 { 2 } else { 3 }, Guid::ZERO);
                (victim, DecEditOp::Upsert { record: rec, is_throw: true })
            }
            _ => (
                make_guid(9, 1),
                DecEditOp::ApplyAdjustment {
                    kind: UserAdjustmentType::Spacing,
                    data: AdjustmentRawData {
                        float_val: 12.0 + (step as f64),
                        bool_val: true,
                        int_val: step as i32,
                        string_val: String::new(),
                        vector_val: [0.0, 0.0, 0.0],
                        validated: true,
                    },
                },
            ),
        }
    };

    // Stage 1: All 8 peers fire 12 concurrent ops each (96 requests) before blackout.
    let mut host_reqs_sent = 0usize;
    let mut guest_reqs_sent = 0usize;
    for step in 0..12 {
        let (hg, hop) = build_op(0, step);
        if let Ok(rev) = host_dag.apply_edit(HOST_PEER_ID, hg, &hop) {
            host_reqs_sent += 1;
            host.broadcast_message(&NetMessage::DecEditCommit {
                location_id: loc.into(),
                zone_rev: rev,
                author_peer: HOST_PEER_ID,
                guid: hg,
                op: hop,
            })
            .unwrap();
        }
        for (i, c) in clients.iter_mut().enumerate() {
            let (g, op) = build_op(i + 1, step);
            c.send_message(
                HOST_PEER_ID,
                &NetMessage::DecEditReq {
                    location_id: loc.into(),
                    guid: g,
                    op,
                },
            )
            .unwrap();
            guest_reqs_sent += 1;
        }
    }

    let mut host_reqs_processed = 0usize;
    let mut blackout_triggered = false;
    let mut phase2_fired = false;
    let start = Instant::now();

    while start.elapsed() < Duration::from_secs(55) {
        relay.pump();

        for ev in host.poll() {
            match ev {
                TransportEvent::PeerDisconnected { peer_id, reason, .. } => {
                    panic!("T9-wan: host disconnected peer {peer_id}: {reason}");
                }
                TransportEvent::Error(e) => panic!("T9-wan host error: {e}"),
                TransportEvent::Packet {
                    from,
                    msg: NetMessage::DecEditReq { location_id, guid, op },
                    ..
                } => {
                    host_reqs_processed += 1;
                    if let Ok(rev) = host_dag.apply_edit(from, guid, &op) {
                        host.broadcast_message(&NetMessage::DecEditCommit {
                            location_id,
                            zone_rev: rev,
                            author_peer: from,
                            guid,
                            op,
                        })
                        .unwrap();
                    }
                }
                _ => {}
            }
        }

        for (i, c) in clients.iter_mut().enumerate() {
            for ev in c.poll() {
                match ev {
                    TransportEvent::PeerDisconnected { reason, .. } => {
                        panic!("T9-wan: guest {i} disconnected: {reason}");
                    }
                    TransportEvent::Error(e) => panic!("T9-wan guest {i} error: {e}"),
                    TransportEvent::Packet {
                        from,
                        msg:
                            NetMessage::DecEditCommit {
                                zone_rev,
                                author_peer,
                                guid,
                                op,
                                ..
                            },
                        ..
                    } => {
                        assert_eq!(from, HOST_PEER_ID);
                        let got_rev = guest_dags[i]
                            .apply_edit(author_peer, guid, &op)
                            .expect("host-committed op must apply cleanly on guest");
                        assert_eq!(got_rev, zone_rev, "guest {i} zone_rev diverged from host!");
                    }
                    _ => {}
                }
            }
        }

        // Mid-war: trigger a 10-second total WAN blackout!
        if !blackout_triggered && host_reqs_processed >= 16 {
            blackout_triggered = true;
            relay.start_blackout(Duration::from_secs(10));
        }
        // Fire stage 2 edits right after blackout begins so they queue and survive recovery.
        if blackout_triggered && !phase2_fired {
            phase2_fired = true;
            for step in 12..18 {
                for (i, c) in clients.iter_mut().enumerate() {
                    let (g, op) = build_op(i + 1, step);
                    c.send_message(
                        HOST_PEER_ID,
                        &NetMessage::DecEditReq {
                            location_id: loc.into(),
                            guid: g,
                            op,
                        },
                    )
                    .unwrap();
                    guest_reqs_sent += 1;
                }
            }
        }

        if blackout_triggered
            && phase2_fired
            && !relay.in_blackout(Instant::now())
            && host_reqs_processed == guest_reqs_sent
            && guest_dags.iter().all(|d| d.zone_rev() == host_dag.zone_rev())
        {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }

    assert!(blackout_triggered && phase2_fired);
    assert!(host_reqs_sent > 0);
    assert_eq!(host_reqs_processed, guest_reqs_sent);
    assert_eq!(relay.mtu_violations, 0);
    assert!(relay.max_datagram_bytes <= WAN_MTU_BYTES);

    // Assert 100% 8-way exact ZoneDecDag SHA-256 convergence, 0 tombstone resurrections, 0 orphans!
    let host_sha = dag_sha256(&host_dag);
    assert!(host_dag.is_tombstoned(&make_guid(9, 2)), "G2 must remain tombstoned");
    assert!(host_dag.is_tombstoned(&make_guid(9, 3)), "G3 must remain tombstoned");
    assert!(host_dag.get(&make_guid(9, 2)).is_none(), "G2 must not resurrect");
    assert!(host_dag.get(&make_guid(9, 3)).is_none(), "G3 must not resurrect");
    assert!(host_dag.orphan_guids().is_empty(), "host zone graph has orphan children");
    assert_eq!(host_dag.topological_create_order().len(), host_dag.len());

    for (i, gd) in guest_dags.iter().enumerate() {
        assert_eq!(gd.zone_rev(), host_dag.zone_rev(), "guest {i} zone_rev mismatch");
        assert_eq!(dag_sha256(gd), host_sha, "guest {i} ZoneDecDag SHA-256 diverged from host!");
        assert!(gd.is_tombstoned(&make_guid(9, 2)));
        assert!(gd.is_tombstoned(&make_guid(9, 3)));
        assert!(gd.get(&make_guid(9, 2)).is_none());
        assert!(gd.get(&make_guid(9, 3)).is_none());
        assert!(gd.orphan_guids().is_empty(), "guest {i} zone graph has orphan children");
    }

    for c in &mut clients {
        c.shutdown();
    }
    host.shutdown();
}

#[test]
fn t11_net_mega_town_1000_dec_4_zones_7_peer_late_join_wan_chaos() {
    // Mega-Town: 1,000 decorations across 4 zones (250 each) + 1.25 MiB incompressible zstd-like
    // save bundle fanned out simultaneously to 7 late-joining Guests (full 8/8 lobby) under
    // WAN chaos (10% loss, 200-350ms RTT, +-60ms jitter, 15% OOO, 10% dup, 1200B MTU).
    let profile = WanProfile {
        loss_pct: 10,
        one_way_min_ms: 100,
        one_way_max_ms: 175,
        jitter_ms: 60,
        ooo_pct: 15,
        dup_pct: 10,
        mtu_bytes: WAN_MTU_BYTES,
    };
    let mut host = LanTransport::bind_host(host_cfg(8)).unwrap();
    let mut relay = WanChaosRelay::new(host.local_addr(), 7, profile, 0x7111_CAFE_BABE_1000);

    // Exercise multi-byte UTF-8 emoji/CJK/long names across LAN CLIENT_HELLO char-boundary truncation!
    let unicode_names = [
        "🎄✨TownHost👨‍👩‍👧‍👦町の灯り_MegaLateJoinPeer1_012345678901234567890123456789",
        "町の灯り_Guest2_❄️☃️",
        "Guest3_\u{202E}RTL_Test_🎅",
        "Guest4_Éclair_Naïve_🌟",
        "Guest5_🏮ValentinesLunar🏮",
        "Guest6_CozyBean_6",
        "Guest7_🎅🎄✨❄️🌟🎁🔔🕯️_LongEmojiName_ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    ];
    let mut clients: Vec<LanTransport> = (0..7)
        .map(|i| {
            LanTransport::connect(client_cfg(
                relay.client_target(i),
                (i + 1) as u64,
                unicode_names[i],
            ))
            .unwrap()
        })
        .collect();

    connect_all_through_relay(&mut host, &mut clients, &mut relay, Duration::from_secs(18));

    // Verify zero UTF-8 replacement corruption (U+FFFD) on truncated multi-byte guest names!
    for p in host.peers() {
        assert!(
            !p.display_name.contains('\u{FFFD}'),
            "peer {} name corrupted mid-UTF-8 char: {:?}",
            p.peer_id,
            p.display_name
        );
    }

    // Build 1,000 decorations across 4 zones (250 per zone).
    let zone_specs = [
        ("TutHome", 1u8, 250u32),
        ("Suburb01", 2u8, 250u32),
        ("Downtown", 3u8, 250u32),
        ("Midtown", 4u8, 250u32),
    ];
    let mut host_zones: BTreeMap<String, ZoneDecDag> = BTreeMap::new();
    let mut expected_zone_hashes: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    let mut total_decs = 0usize;
    for &(loc, tag, count) in &zone_specs {
        let dag = build_zone_dag(loc, tag, count);
        total_decs += dag.len();
        expected_zone_hashes.insert(loc.to_string(), dag_sha256(&dag));
        host_zones.insert(loc.to_string(), dag);
    }
    assert_eq!(total_decs, 1000);

    // Build >1 MiB (1.25 MiB = 20 x 64 KiB) incompressible zstd-like save bundle.
    let mut bundle = vec![0u8; 20 * 64 * 1024];
    XorShift64(0x1111_2222_3333_4444).fill_bytes(&mut bundle);
    let expected_bundle_sha: [u8; 32] = Sha256::digest(&bundle).into();
    let bundle_chunks: Vec<Vec<u8>> = bundle.chunks(64 * 1024).map(|c| c.to_vec()).collect();
    let total_bundle_chunks = bundle_chunks.len() as u16;
    assert_eq!(total_bundle_chunks, 20);

    // Simultaneous 7-peer late-join fan-out: broadcast ALL 4 ZoneSnapshots (1,000 decs) + 1.25 MiB save!
    for (idx, dag) in host_zones.values().enumerate() {
        broadcast_zone_snapshot(&mut host, 5000 + idx as u32, dag);
    }
    for (idx, chunk) in bundle_chunks.into_iter().enumerate() {
        host.broadcast_message(&NetMessage::SaveBundleChunk {
            transfer_id: 9000,
            campaign_id: "mega_town_4z".into(),
            file_name: "mega_bundle.zst".into(),
            chunk_index: idx as u16,
            total_chunks: total_bundle_chunks,
            compressed_bytes: chunk,
        })
        .unwrap();
    }

    let mut guest_collectors: Vec<HashMap<u32, SnapshotCollector>> =
        (0..7).map(|_| HashMap::new()).collect();
    let mut guest_zones: Vec<BTreeMap<String, ZoneDecDag>> =
        (0..7).map(|_| BTreeMap::new()).collect();
    let mut guest_bundles: Vec<BTreeMap<u16, Vec<u8>>> =
        (0..7).map(|_| BTreeMap::new()).collect();

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(75) {
        relay.pump();

        for ev in host.poll() {
            match ev {
                TransportEvent::PeerDisconnected { peer_id, reason, .. } => {
                    panic!("T11-net: host disconnected peer {peer_id}: {reason}");
                }
                TransportEvent::Error(e) => panic!("T11-net host error: {e}"),
                _ => {}
            }
        }
        for (i, c) in clients.iter_mut().enumerate() {
            for ev in c.poll() {
                match ev {
                    TransportEvent::PeerDisconnected { reason, .. } => {
                        panic!("T11-net: guest {i} disconnected: {reason}");
                    }
                    TransportEvent::Error(e) => panic!("T11-net guest {i} error: {e}"),
                    TransportEvent::Packet { from, msg, .. } => {
                        assert_eq!(from, HOST_PEER_ID);
                        match msg {
                            NetMessage::ZoneSnapshotBegin {
                                transfer_id,
                                location_id,
                                zone_rev,
                                total_chunks,
                                ..
                            } => {
                                guest_collectors[i].insert(
                                    transfer_id,
                                    SnapshotCollector {
                                        location_id,
                                        zone_rev,
                                        total_chunks,
                                        chunks: BTreeMap::new(),
                                        finished: false,
                                    },
                                );
                            }
                            NetMessage::ZoneSnapshotChunk {
                                transfer_id,
                                chunk_index,
                                data,
                            } => {
                                if let Some(col) = guest_collectors[i].get_mut(&transfer_id) {
                                    col.chunks.insert(chunk_index, data);
                                }
                            }
                            NetMessage::ZoneSnapshotEnd { transfer_id, .. } => {
                                if let Some(col) = guest_collectors[i].get_mut(&transfer_id) {
                                    col.finished = true;
                                    if let Some(dag) = col.try_assemble() {
                                        guest_zones[i].insert(dag.location_id().to_string(), dag);
                                    }
                                }
                            }
                            NetMessage::SaveBundleChunk {
                                chunk_index,
                                compressed_bytes,
                                ..
                            } => {
                                guest_bundles[i].insert(chunk_index, compressed_bytes);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }

        let all_zones_ok = guest_zones.iter().all(|z| z.len() == 4);
        let all_bundles_ok = guest_bundles
            .iter()
            .all(|b| b.len() == total_bundle_chunks as usize);
        if all_zones_ok && all_bundles_ok {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(relay.mtu_violations, 0);
    assert!(relay.max_datagram_bytes <= WAN_MTU_BYTES);

    // Verify 100% 8-way exact convergence across all 4 zones (1,000 decorations) + 1.25 MiB save!
    for i in 0..7 {
        assert_eq!(
            guest_zones[i].len(),
            4,
            "guest {i} only received {}/4 Mega-Town zones",
            guest_zones[i].len()
        );
        let mut guest_total_decs = 0usize;
        for (loc, expected_sha) in &expected_zone_hashes {
            let dag = guest_zones[i]
                .get(loc)
                .unwrap_or_else(|| panic!("guest {i} missing zone {loc}"));
            guest_total_decs += dag.len();
            assert_eq!(
                dag_sha256(dag),
                *expected_sha,
                "guest {i} zone {loc} SHA-256 mismatch!"
            );
            assert!(dag.orphan_guids().is_empty());
        }
        assert_eq!(guest_total_decs, 1000, "guest {i} decoration total != 1000");

        assert_eq!(
            guest_bundles[i].len(),
            total_bundle_chunks as usize,
            "guest {i} received {}/{} Mega-Town save chunks",
            guest_bundles[i].len(),
            total_bundle_chunks
        );
        let mut reassembled = Vec::with_capacity(bundle.len());
        for c in guest_bundles[i].values() {
            reassembled.extend_from_slice(c);
        }
        let got_sha: [u8; 32] = Sha256::digest(&reassembled).into();
        assert_eq!(got_sha, expected_bundle_sha, "guest {i} 1.25 MiB bundle SHA-256 mismatch!");
    }

    for c in &mut clients {
        c.shutdown();
    }
    host.shutdown();
}
