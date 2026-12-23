//! Scenario 6 offline 8-peer UDP LAN chaos stress suite:
//! - 8-peer (1 Host + 7 Guests) deterministic fault-injecting UDP relay (25% drop,
//!   30% reorder, 20% duplicate, injected malformed/truncated UDP garbage)
//! - Abrupt guest socket close (Windows ICMP/WSAECONNRESET) + oversized 5000B UDP datagram
//! - Spoofed plaintext REJECT against connected client & corrupt SERVER_HELLO handshake DoS

use lutt_protocol::messages::{
    CutsceneSkipMode, LobbyPrivacy, NetMessage, PlayerPose, SessionConfig, TravelMode,
};
use lutt_protocol::{PeerId, HOST_PEER_ID};
use lutt_transport::{
    CoopTransport, LanClientConfig, LanHostConfig, LanTransport, TransportEvent,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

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
}

fn lo_any() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
}

fn bind_nb_udp() -> UdpSocket {
    let s = UdpSocket::bind(lo_any()).expect("bind loopback udp");
    s.set_nonblocking(true).expect("set nonblocking");
    s
}

struct PeerPipe {
    client_facing: UdpSocket,
    host_facing: UdpSocket,
    client_addr: Option<SocketAddr>,
    delayed_to_host: VecDeque<Vec<u8>>,
    delayed_to_client: VecDeque<Vec<u8>>,
}

struct ChaosRelay {
    host_addr: SocketAddr,
    pipes: Vec<PeerPipe>,
    rng: XorShift64,
    drop_pct: u64,
    reorder_pct: u64,
    dup_pct: u64,
    tick: u64,
}

impl ChaosRelay {
    fn new(host_addr: SocketAddr, count: usize, drop_pct: u64, reorder_pct: u64, dup_pct: u64) -> Self {
        let pipes = (0..count)
            .map(|_| PeerPipe {
                client_facing: bind_nb_udp(),
                host_facing: bind_nb_udp(),
                client_addr: None,
                delayed_to_host: VecDeque::new(),
                delayed_to_client: VecDeque::new(),
            })
            .collect();
        Self {
            host_addr,
            pipes,
            rng: XorShift64(0x5A17_C0DE_BEEF_4242),
            drop_pct,
            reorder_pct,
            dup_pct,
            tick: 0,
        }
    }

    fn client_target(&self, idx: usize) -> SocketAddr {
        self.pipes[idx].client_facing.local_addr().unwrap()
    }

    fn pump(&mut self) {
        self.tick += 1;
        let mut buf = [0u8; 4096];
        for pipe in &mut self.pipes {
            // Client -> Host direction
            loop {
                match pipe.client_facing.recv_from(&mut buf) {
                    Ok((len, src)) => {
                        pipe.client_addr = Some(src);
                        let pkt = buf[..len].to_vec();
                        if (self.rng.next_u64() % 100) < self.drop_pct {
                            continue;
                        }
                        if (self.rng.next_u64() % 100) < self.reorder_pct {
                            pipe.delayed_to_host.push_front(pkt.clone());
                        } else {
                            let _ = pipe.host_facing.send_to(&pkt, self.host_addr);
                        }
                        if (self.rng.next_u64() % 100) < self.dup_pct {
                            let _ = pipe.host_facing.send_to(&pkt, self.host_addr);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            // Host -> Client direction
            loop {
                match pipe.host_facing.recv_from(&mut buf) {
                    Ok((len, _)) => {
                        let Some(caddr) = pipe.client_addr else { continue };
                        let pkt = buf[..len].to_vec();
                        if (self.rng.next_u64() % 100) < self.drop_pct {
                            continue;
                        }
                        if (self.rng.next_u64() % 100) < self.reorder_pct {
                            pipe.delayed_to_client.push_front(pkt.clone());
                        } else {
                            let _ = pipe.client_facing.send_to(&pkt, caddr);
                        }
                        if (self.rng.next_u64() % 100) < self.dup_pct {
                            let _ = pipe.client_facing.send_to(&pkt, caddr);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            // Flush reordered queues & inject occasional malformed/truncated noise.
            if (self.tick % 2) == 0 {
                while let Some(pkt) = pipe.delayed_to_host.pop_front() {
                    let _ = pipe.host_facing.send_to(&pkt, self.host_addr);
                }
                if let Some(caddr) = pipe.client_addr {
                    while let Some(pkt) = pipe.delayed_to_client.pop_front() {
                        let _ = pipe.client_facing.send_to(&pkt, caddr);
                    }
                }
            }
            if (self.tick % 19) == 0 {
                let garbage = [b'L', b'E', 0xFF, 0x01, 0xDE, 0xAD, 0xBE, 0xEF];
                let _ = pipe.host_facing.send_to(&garbage, self.host_addr);
                if let Some(caddr) = pipe.client_addr {
                    let _ = pipe.client_facing.send_to(&[b'L', b'T'], caddr);
                }
            }
        }
    }
}

fn host_cfg(max_players: u8) -> LanHostConfig {
    LanHostConfig {
        bind_addr: lo_any(),
        beacon_port: 0,
        beacon_target: None,
        beacon_interval: Duration::from_secs(60),
        host_name: "ChaosHost".into(),
        host_steam_id: 76561198000000000,
        zone_name: "Suburb01".into(),
        max_players,
        enable_beacon: false,
    }
}

fn client_cfg(target: SocketAddr, idx: u64) -> LanClientConfig {
    LanClientConfig {
        host_addr: target,
        local_bind: lo_any(),
        display_name: format!("ChaosGuest{idx}"),
        steam_id: 76561198000000000 + idx,
    }
}

#[test]
fn eight_peer_heavy_loss_reorder_dup_and_chunked_broadcast_chaos() {
    let mut host = LanTransport::bind_host(host_cfg(8)).unwrap();
    let mut relay = ChaosRelay::new(host.local_addr(), 7, 25, 30, 20);
    let mut clients: Vec<LanTransport> = (0..7)
        .map(|i| LanTransport::connect(client_cfg(relay.client_target(i), (i + 1) as u64)).unwrap())
        .collect();

    let mut host_seen: HashSet<PeerId> = HashSet::new();
    let mut guest_conn = [false; 7];
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(12) {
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
        if host_seen.len() == 7 && guest_conn.iter().all(|&x| x) {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(host_seen.len(), 7, "all 7 guests must handshake under 25% loss/reorder");
    assert!(guest_conn.iter().all(|&x| x));

    // Host broadcasts Ch0 config + 96 KiB LZ4 chunked Ch1 SaveBundleChunk; each guest sends 4 Ch0 + 6 Ch2.
    let cfg_msg = NetMessage::SessionConfigSync(SessionConfig {
        max_players: 8,
        privacy: LobbyPrivacy::FriendsOnly,
        travel_mode: TravelMode::FreeRoam,
        cutscene_skip_mode: CutsceneSkipMode::Majority,
        allow_drop_in: true,
        head_bounce_enabled: true,
        ..SessionConfig::default()
    });
    let mut big_payload = vec![0u8; 96 * 1024];
    let mut rng = XorShift64(0xAAAA_BBBB_CCCC_DDDD);
    for b in &mut big_payload {
        *b = (rng.next_u64() & 0xFF) as u8;
    }
    let big_msg = NetMessage::SaveBundleChunk {
        transfer_id: 505,
        campaign_id: "chaos_slot".into(),
        file_name: "bundle.zst".into(),
        chunk_index: 0,
        total_chunks: 1,
        compressed_bytes: big_payload,
    };
    host.broadcast_message(&cfg_msg).unwrap();
    host.broadcast_message(&big_msg).unwrap();

    for (i, c) in clients.iter_mut().enumerate() {
        for seq in 0..4u32 {
            c.send_message(
                HOST_PEER_ID,
                &NetMessage::CutsceneSkipVote {
                    peer_id: (i + 1) as PeerId,
                    seq_name: format!("LS_Suburb01Intro_{seq}"),
                    voted: (seq & 1) == 0,
                },
            )
            .unwrap();
        }
        for k in 0..6i16 {
            let _ = c.send_message(
                HOST_PEER_ID,
                &NetMessage::PlayerPose(PlayerPose {
                    peer_id: (i + 1) as PeerId,
                    location_id_hash: 1,
                    pos: [k as f32, 0.0, 0.0],
                    yaw_i16: k,
                    vel: [0; 3],
                    flags: 0,
                    aim_pitch_i8: 0,
                    flight_sparkle: 0,
                }),
            );
        }
    }

    let mut guest_got_cfg = [false; 7];
    let mut guest_got_big = [false; 7];
    let mut host_got_votes: HashMap<PeerId, Vec<String>> = HashMap::new();
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_secs(15) {
        relay.pump();
        for ev in host.poll() {
            if let TransportEvent::Packet { from, msg: NetMessage::CutsceneSkipVote { seq_name, .. }, .. } = ev {
                host_got_votes.entry(from).or_default().push(seq_name);
            }
        }
        for (i, c) in clients.iter_mut().enumerate() {
            for ev in c.poll() {
                if let TransportEvent::Packet { msg, .. } = ev {
                    if msg == cfg_msg {
                        guest_got_cfg[i] = true;
                    } else if msg == big_msg {
                        guest_got_big[i] = true;
                    }
                }
            }
        }
        let all_votes = host_got_votes.len() == 7 && host_got_votes.values().all(|v| v.len() == 4);
        if guest_got_cfg.iter().all(|&b| b) && guest_got_big.iter().all(|&b| b) && all_votes {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }

    assert!(guest_got_cfg.iter().all(|&b| b), "cfg delivery: {guest_got_cfg:?}");
    assert!(guest_got_big.iter().all(|&b| b), "96KiB chunked delivery: {guest_got_big:?}");
    assert_eq!(host_got_votes.len(), 7);
    for (pid, seqs) in &host_got_votes {
        assert_eq!(
            seqs,
            &vec![
                "LS_Suburb01Intro_0".to_string(),
                "LS_Suburb01Intro_1".to_string(),
                "LS_Suburb01Intro_2".to_string(),
                "LS_Suburb01Intro_3".to_string(),
            ],
            "peer {pid} reliable ordering corrupted under chaos"
        );
    }
    host.shutdown();
}

#[test]
fn spoofed_plaintext_reject_must_not_disconnect_connected_client() {
    let mut host = LanTransport::bind_host(host_cfg(4)).unwrap();
    let mut client = LanTransport::connect(client_cfg(host.local_addr(), 1)).unwrap();

    let t0 = Instant::now();
    let mut connected = false;
    while t0.elapsed() < Duration::from_secs(3) {
        let _ = host.poll();
        for ev in client.poll() {
            if matches!(ev, TransportEvent::PeerConnected { peer_id: HOST_PEER_ID, .. }) {
                connected = true;
            }
        }
        if connected && host.peers().len() == 2 {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(connected);

    // Rogue third-party UDP socket sends a 5-byte plaintext REJECT packet to the connected client!
    let rogue = bind_nb_udp();
    rogue
        .send_to(b"LT\x04\x02\x00", client.local_addr())
        .unwrap();
    thread::sleep(Duration::from_millis(10));
    let events = client.poll();

    let ping_msg = NetMessage::SessionConfigSync(SessionConfig::default());
    host.broadcast_message(&ping_msg).unwrap();
    let mut received = false;
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_millis(500) {
        let _ = host.poll();
        for ev in client.poll() {
            if matches!(ev, TransportEvent::Packet { ref msg, .. } if msg == &ping_msg) {
                received = true;
            }
        }
        if received {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        received,
        "spoofed 5-byte plaintext REJECT from rogue socket killed an active encrypted session! events={events:?}"
    );
    host.shutdown();
}

#[test]
fn abrupt_peer_drop_and_oversized_udp_must_not_stall_healthy_peers() {
    let mut host = LanTransport::bind_host(host_cfg(8)).unwrap();
    let mut clients: Vec<Option<LanTransport>> = (1..=4)
        .map(|i| Some(LanTransport::connect(client_cfg(host.local_addr(), i)).unwrap()))
        .collect();

    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        let _ = host.poll();
        for c in clients.iter_mut().flatten() {
            let _ = c.poll();
        }
        if host.peers().len() == 5 {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(host.peers().len(), 5);

    // Abruptly drop client 0's socket WITHOUT shutdown() -> triggers Windows ICMP Port Unreachable (WSAECONNRESET).
    clients[0] = None;
    // Also send a 5000-byte oversized UDP datagram (> 4096B recv buf -> Windows WSAEMSGSIZE).
    let rogue = bind_nb_udp();
    let _ = rogue.send_to(&vec![0x42u8; 5000], host.local_addr());

    // Host broadcasts to all peers (including dead peer 1) while healthy peers 2..4 send 10 messages each.
    let _ = host.broadcast_message(&NetMessage::SessionConfigSync(SessionConfig::default()));
    for (idx, opt_c) in clients.iter_mut().enumerate().skip(1) {
        let c = opt_c.as_mut().unwrap();
        for n in 0..10u32 {
            c.send_message(
                HOST_PEER_ID,
                &NetMessage::CutsceneSkipVote {
                    peer_id: (idx + 1) as PeerId,
                    seq_name: format!("LS_DropTest_{n}"),
                    voted: true,
                },
            )
            .unwrap();
        }
    }

    let mut got = 0usize;
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_secs(3) {
        // Inject oversized datagram every tick to test WSAEMSGSIZE poll loop abort.
        let _ = rogue.send_to(&vec![0x42u8; 5000], host.local_addr());
        for ev in host.poll() {
            if matches!(ev, TransportEvent::Packet { msg: NetMessage::CutsceneSkipVote { .. }, .. }) {
                got += 1;
            }
        }
        for c in clients.iter_mut().flatten() {
            let _ = c.poll();
        }
        if got == 30 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        got, 30,
        "WSAECONNRESET / WSAEMSGSIZE disrupted healthy peers' packets on Windows UDP recv loop (got {got}/30)!"
    );
    host.shutdown();
}

#[test]
fn spoofed_corrupt_server_hello_must_not_brick_client_handshake() {
    let mut host = LanTransport::bind_host(host_cfg(4)).unwrap();
    let mut client = LanTransport::connect(client_cfg(host.local_addr(), 1)).unwrap();

    // Before host polls/replies, a rogue UDP socket sends a corrupt SERVER_HELLO (all-zero X25519 pubkey).
    let rogue = bind_nb_udp();
    let mut fake_sh = vec![b'L', b'T', 0x02, 1];
    fake_sh.extend_from_slice(&[0u8; 32]); // degenerate X25519 pubkey -> derive_session Err
    fake_sh.extend_from_slice(&0u64.to_le_bytes());
    fake_sh.push(4); // max_players
    fake_sh.push(4); // name_len
    fake_sh.extend_from_slice(b"Evil");
    rogue.send_to(&fake_sh, client.local_addr()).unwrap();
    thread::sleep(Duration::from_millis(10));
    let early_events = client.poll();

    // Now let the legitimate host respond and verify the client still completes the handshake!
    let mut connected = false;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(2) {
        let _ = host.poll();
        for ev in client.poll() {
            if matches!(ev, TransportEvent::PeerConnected { peer_id: HOST_PEER_ID, .. }) {
                connected = true;
            }
        }
        if connected {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        connected,
        "single spoofed corrupt SERVER_HELLO permanently bricked client handshake! early_events={early_events:?}"
    );
    host.shutdown();
}
