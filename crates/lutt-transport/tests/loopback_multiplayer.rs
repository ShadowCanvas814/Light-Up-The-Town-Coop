//! Integration tests verifying 2, 4, and 8-peer loopback multiplayer over `LanTransport`
//! and `TransportManager`: X25519+ChaCha20-Poly1305 handshake, Ch0/Ch1/Ch2 delivery,
//! >128 KiB LZ4 chunking via `ChunkAssembler`, UDP LAN beacon discovery, kick/ban,
//! ping telemetry, and clean shutdown.

use lutt_protocol::messages::{
    CutsceneSkipMode, DecEditOp, DecorationRecord, LobbyPrivacy, NetMessage, PlayerPose,
    SessionConfig, TravelMode,
};
use lutt_protocol::wire::Channel;
use lutt_protocol::{Guid, PeerId, HOST_PEER_ID};
use lutt_transport::{
    generate_join_code, normalize_join_code, CoopTransport, LanClientConfig, LanDiscoverer,
    LanHostConfig, LanTransport, TransportEvent, TransportManager, TransportMode,
};
use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

fn loopback_any() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
}

fn free_loopback_port() -> u16 {
    let sock = UdpSocket::bind(loopback_any()).expect("bind ephemeral loopback port");
    sock.local_addr().unwrap().port()
}

fn pseudo_random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut s = seed;
    for _ in 0..len {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        out.push((s & 0xFF) as u8);
    }
    out
}

fn host_config(max_players: u8, name: &str) -> LanHostConfig {
    LanHostConfig {
        bind_addr: loopback_any(),
        beacon_port: 0,
        beacon_target: None,
        beacon_interval: Duration::from_secs(60),
        host_name: name.to_string(),
        host_steam_id: 76561198000000000,
        zone_name: "TutHome".to_string(),
        max_players,
        enable_beacon: false,
    }
}

fn client_config(host_addr: SocketAddr, idx: u64, name: &str) -> LanClientConfig {
    LanClientConfig {
        host_addr,
        local_bind: loopback_any(),
        display_name: name.to_string(),
        steam_id: 76561198000000000 + idx,
    }
}

fn pump_until(
    host: &mut LanTransport,
    clients: &mut [LanTransport],
    timeout: Duration,
    mut on_tick: impl FnMut(&LanTransport, Vec<TransportEvent>, Vec<(usize, TransportEvent)>) -> bool,
) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        let host_ev = host.poll();
        let mut client_ev = Vec::new();
        for (i, c) in clients.iter_mut().enumerate() {
            for ev in c.poll() {
                client_ev.push((i, ev));
            }
        }
        if on_tick(host, host_ev, client_ev) {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn loopback_2_peers_handshake_channels_chunked_blob_ping_shutdown() {
    let mut host = LanTransport::bind_host(host_config(2, "HostBean")).unwrap();
    assert_eq!(host.mode(), TransportMode::LanUdp);
    assert!(host.is_host());
    let addr = host.local_addr();

    let guest = LanTransport::connect(client_config(addr, 1, "GuestOne")).unwrap();
    assert!(!guest.is_host());

    let mut host_connected: Option<PeerId> = None;
    let mut guest_connected = false;
    let mut clients = vec![guest];

    pump_until(&mut host, &mut clients, Duration::from_secs(3), |h, hev, cev| {
        for ev in hev {
            if let TransportEvent::PeerConnected { peer_id, .. } = ev {
                host_connected = Some(peer_id);
            }
        }
        for (_, ev) in cev {
            if matches!(ev, TransportEvent::PeerConnected { peer_id: HOST_PEER_ID, .. }) {
                guest_connected = true;
            }
        }
        host_connected.is_some() && guest_connected && h.peer_ping_ms(1).is_some()
    });

    let guest_peer_id = host_connected.expect("host saw PeerConnected");
    assert!(guest_connected, "guest saw PeerConnected");
    assert!(
        host.peer_ping_ms(guest_peer_id).is_some(),
        "host measured guest ping telemetry"
    );
    assert_eq!(host.peers().len(), 2);

    let ch0_msg = NetMessage::SessionConfigSync(SessionConfig {
        max_players: 4,
        privacy: LobbyPrivacy::FriendsOnly,
        travel_mode: TravelMode::FollowHost,
        cutscene_skip_mode: CutsceneSkipMode::Majority,
        allow_drop_in: true,
        head_bounce_enabled: true,
        ..SessionConfig::default()
    });
    let ch1_msg = NetMessage::DecEditCommit {
        location_id: "Suburb01".into(),
        zone_rev: 7,
        author_peer: guest_peer_id,
        guid: Guid([0xAB; 16]),
        op: DecEditOp::Upsert {
            record: DecorationRecord {
                guid: Guid([0xAB; 16]),
                class_path: "/Game/Blueprints/Cables/BP_Decoration_StringLights.BP_Decoration_StringLights_C".into(),
                start_rotation_quat: [0.0, 0.0, 0.0, 1.0],
                start_translation: [100.0, 200.0, 300.0],
                start_scale: [1.0, 1.0, 1.0],
                end_location: [400.0, 200.0, 300.0],
                length: 300.0,
                parent_guid: Guid::ZERO,
                style_path: "/Game/Blueprints/DecorationData/DS_WarmWhite.DS_WarmWhite".into(),
                adjustments: BTreeMap::new(),
                particle_positions: vec![[100.0, 200.0, 300.0], [400.0, 200.0, 300.0]],
                rendered_mesh_scale: [1.0, 1.0, 1.0],
                icicle_variant: None,
            },
            is_throw: true,
        },
    };
    let ch2_msg = NetMessage::PlayerPose(PlayerPose {
        peer_id: guest_peer_id,
        location_id_hash: 0x1234_5678,
        pos: [12.5, -44.0, 99.25],
        yaw_i16: 1234,
        vel: [10, -20, 5],
        flags: 0b0000_0010,
        aim_pitch_i8: -12,
        flight_sparkle: 0,
    });
    let big_blob = pseudo_random_bytes(192 * 1024, 0xCAFE_BABE_1234_5678);
    let big_msg = NetMessage::SaveBundleChunk {
        transfer_id: 99,
        campaign_id: "coop_winter_01".into(),
        file_name: "bundle.zst".into(),
        chunk_index: 0,
        total_chunks: 1,
        compressed_bytes: big_blob,
    };

    host.send_message(guest_peer_id, &ch0_msg).unwrap();
    host.send_message(guest_peer_id, &big_msg).unwrap();
    clients[0].send_message(HOST_PEER_ID, &ch1_msg).unwrap();
    clients[0].send_message(HOST_PEER_ID, &ch2_msg).unwrap();

    let mut guest_got_ch0 = false;
    let mut guest_got_big = false;
    let mut host_got_ch1 = false;
    let mut host_got_ch2 = false;

    pump_until(&mut host, &mut clients, Duration::from_secs(5), |_, hev, cev| {
        for ev in hev {
            if let TransportEvent::Packet { from, channel, msg } = ev {
                assert_eq!(from, guest_peer_id);
                if channel == Channel::Reliable && msg == ch1_msg {
                    host_got_ch1 = true;
                } else if channel == Channel::UnreliableNoDelay && msg == ch2_msg {
                    host_got_ch2 = true;
                }
            }
        }
        for (_, ev) in cev {
            if let TransportEvent::Packet { from, channel, msg } = ev {
                assert_eq!(from, HOST_PEER_ID);
                if channel == Channel::ReliableNoNagle && msg == ch0_msg {
                    guest_got_ch0 = true;
                } else if channel == Channel::Reliable && msg == big_msg {
                    guest_got_big = true;
                }
            }
        }
        guest_got_ch0 && guest_got_big && host_got_ch1 && host_got_ch2
    });

    assert!(guest_got_ch0, "guest received Ch0 SessionConfigSync");
    assert!(guest_got_big, "guest received 192 KiB chunked blob intact");
    assert!(host_got_ch1, "host received Ch1 DecEditCommit");
    assert!(host_got_ch2, "host received Ch2 PlayerPose");

    clients[0].shutdown();
    host.shutdown();
    assert!(host.send_message(guest_peer_id, &ch0_msg).is_err());
}

#[test]
fn loopback_4_peers_broadcast_kick_and_ban() {
    let mut host = LanTransport::bind_host(host_config(4, "FourPlayerHost")).unwrap();
    let addr = host.local_addr();

    let mut clients: Vec<LanTransport> = (1..=3)
        .map(|i| LanTransport::connect(client_config(addr, i, &format!("Bean{i}"))).unwrap())
        .collect();

    let mut host_peers: HashMap<u64, PeerId> = HashMap::new();
    let mut client_connected = [false; 3];

    pump_until(&mut host, &mut clients, Duration::from_secs(3), |_, hev, cev| {
        for ev in hev {
            if let TransportEvent::PeerConnected {
                peer_id, steam_id, ..
            } = ev
            {
                host_peers.insert(steam_id, peer_id);
            }
        }
        for (idx, ev) in cev {
            if matches!(ev, TransportEvent::PeerConnected { .. }) {
                client_connected[idx] = true;
            }
        }
        host_peers.len() == 3 && client_connected.iter().all(|&b| b)
    });

    assert_eq!(host_peers.len(), 3);
    assert_eq!(host.peers().len(), 4);

    let vote_msg = NetMessage::CutsceneSkipVoteUpdate {
        seq_name: "LS_Suburb01Intro".into(),
        votes_cast: 2,
        votes_required: 4,
        voter_peers: vec![0, 1],
    };
    host.broadcast_message(&vote_msg).unwrap();

    let mut got_broadcast = [false; 3];
    pump_until(&mut host, &mut clients, Duration::from_secs(3), |_, _, cev| {
        for (idx, ev) in cev {
            if let TransportEvent::Packet { msg, .. } = ev {
                if msg == vote_msg {
                    got_broadcast[idx] = true;
                }
            }
        }
        got_broadcast.iter().all(|&b| b)
    });
    assert!(got_broadcast.iter().all(|&b| b), "all 3 guests received broadcast");

    // 1. Soft kick client[1] (ban=false) -> receives Kicked{banned:false}, can reconnect.
    let peer2_id = host_peers[&(76561198000000000 + 2)];
    host.kick(peer2_id, "AFK timeout", false);

    let mut kicked_soft = false;
    pump_until(&mut host, &mut clients, Duration::from_secs(2), |_, _, cev| {
        for (idx, ev) in cev {
            if idx == 1 {
                if let TransportEvent::Kicked { banned, reason } = ev {
                    assert!(!banned);
                    assert_eq!(reason, "AFK timeout");
                    kicked_soft = true;
                }
            }
        }
        kicked_soft
    });
    assert!(kicked_soft, "guest 2 observed soft kick");

    // Soft-kicked guest 2 reconnects successfully.
    clients[1] = LanTransport::connect(client_config(addr, 2, "Bean2")).unwrap();
    let mut rejoined = false;
    pump_until(&mut host, &mut clients, Duration::from_secs(2), |_, _, cev| {
        for (idx, ev) in cev {
            if idx == 1 && matches!(ev, TransportEvent::PeerConnected { .. }) {
                rejoined = true;
            }
        }
        rejoined
    });
    assert!(rejoined, "soft-kicked guest 2 reconnected cleanly");

    // 2. Ban client[2] (ban=true) -> receives Kicked{banned:true}, reconnect rejected!
    let peer3_id = host_peers[&(76561198000000000 + 3)];
    host.kick(peer3_id, "Griefing lights", true);

    let mut kicked_ban = false;
    pump_until(&mut host, &mut clients, Duration::from_secs(2), |_, _, cev| {
        for (idx, ev) in cev {
            if idx == 2 {
                if let TransportEvent::Kicked { banned, reason } = ev {
                    assert!(banned);
                    assert_eq!(reason, "Griefing lights");
                    kicked_ban = true;
                }
            }
        }
        kicked_ban
    });
    assert!(kicked_ban, "guest 3 observed ban");

    // Reconnect attempt from banned SteamID -> MUST be rejected with Kicked{banned:true}.
    clients[2] = LanTransport::connect(client_config(addr, 3, "Bean3")).unwrap();
    let mut banned_rejected = false;
    pump_until(&mut host, &mut clients, Duration::from_secs(2), |_, _, cev| {
        for (idx, ev) in cev {
            if idx == 2 {
                if let TransportEvent::Kicked { banned, .. } = ev {
                    assert!(banned);
                    banned_rejected = true;
                }
            }
        }
        banned_rejected
    });
    assert!(banned_rejected, "banned guest 3 reconnect was rejected");

    for c in &mut clients {
        c.shutdown();
    }
    host.shutdown();
}

#[test]
fn loopback_8_peers_max_capacity_chunked_broadcast_and_reject_9th() {
    let mut host = LanTransport::bind_host(host_config(8, "EightPlayerHost")).unwrap();
    let addr = host.local_addr();

    let mut clients: Vec<LanTransport> = (1..=7)
        .map(|i| LanTransport::connect(client_config(addr, i, &format!("P{i}"))).unwrap())
        .collect();

    let mut connected_on_host = 0usize;
    let mut client_connected = [false; 7];

    pump_until(&mut host, &mut clients, Duration::from_secs(4), |h, hev, cev| {
        for ev in hev {
            if matches!(ev, TransportEvent::PeerConnected { .. }) {
                connected_on_host += 1;
            }
        }
        for (idx, ev) in cev {
            if matches!(ev, TransportEvent::PeerConnected { .. }) {
                client_connected[idx] = true;
            }
        }
        connected_on_host == 7
            && client_connected.iter().all(|&b| b)
            && (1..=7u8).all(|pid| h.peer_ping_ms(pid).is_some())
    });

    assert_eq!(connected_on_host, 7, "all 7 guests connected to 8p host");
    assert_eq!(host.peers().len(), 8, "roster reports 8 total players");
    for pid in 1..=7u8 {
        assert!(host.peer_ping_ms(pid).is_some(), "peer {pid} has ping ms");
    }

    // 9th peer must be rejected with Session is full.
    let mut extra = LanTransport::connect(client_config(addr, 99, "NinthBean")).unwrap();
    let mut extra_rejected = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) && !extra_rejected {
        let _ = host.poll();
        for ev in extra.poll() {
            if let TransportEvent::Error(msg) = ev {
                if msg.to_lowercase().contains("full") {
                    extra_rejected = true;
                }
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(extra_rejected, "9th player was cleanly rejected by 8p session");
    extra.shutdown();

    // Broadcast a >128 KiB (140 KiB) chunked blob to all 7 guests AND receive Ch0 + Ch2 from all 7!
    let big_payload = pseudo_random_bytes(140 * 1024, 0x0102_0304_0506_0708);
    let big_msg = NetMessage::ZoneSnapshotChunk {
        transfer_id: 777,
        chunk_index: 0,
        data: big_payload,
    };
    host.broadcast_message(&big_msg).unwrap();

    for (idx, c) in clients.iter_mut().enumerate() {
        let vote = NetMessage::CutsceneSkipVote {
            seq_name: "LS_Tower".into(),
            peer_id: (idx + 1) as PeerId,
            voted: true,
        };
        let pose = NetMessage::PlayerPose(PlayerPose {
            peer_id: (idx + 1) as PeerId,
            location_id_hash: 42,
            pos: [idx as f32, 2.0, 3.0],
            yaw_i16: 0,
            vel: [0, 0, 0],
            flags: 0,
            aim_pitch_i8: 0,
            flight_sparkle: 0,
        });
        c.send_message(HOST_PEER_ID, &vote).unwrap();
        c.send_message(HOST_PEER_ID, &pose).unwrap();
    }

    let mut guest_got_big = [false; 7];
    let mut host_got_votes = 0usize;
    let mut host_got_poses = 0usize;

    pump_until(&mut host, &mut clients, Duration::from_secs(8), |_, hev, cev| {
        for ev in hev {
            if let TransportEvent::Packet { channel, msg, .. } = ev {
                match (channel, msg) {
                    (Channel::ReliableNoNagle, NetMessage::CutsceneSkipVote { .. }) => {
                        host_got_votes += 1;
                    }
                    (Channel::UnreliableNoDelay, NetMessage::PlayerPose(_)) => {
                        host_got_poses += 1;
                    }
                    _ => {}
                }
            }
        }
        for (idx, ev) in cev {
            if let TransportEvent::Packet { msg, .. } = ev {
                if msg == big_msg {
                    guest_got_big[idx] = true;
                }
            }
        }
        guest_got_big.iter().all(|&b| b) && host_got_votes == 7 && host_got_poses == 7
    });

    assert!(guest_got_big.iter().all(|&b| b), "all 7 guests received 140 KiB blob");
    assert_eq!(host_got_votes, 7, "host received all 7 Ch0 skip votes");
    assert_eq!(host_got_poses, 7, "host received all 7 Ch2 poses");

    for c in &mut clients {
        c.shutdown();
    }
    host.shutdown();
}

#[test]
fn lan_beacon_discovery_reusable_port_loopback() {
    let beacon_port = free_loopback_port();

    // Two concurrent discoverers bound to 0.0.0.0:<port> via SO_REUSEADDR!
    let mut disc_a = LanDiscoverer::bind(beacon_port).unwrap();
    let mut disc_b = LanDiscoverer::bind(beacon_port).unwrap();

    let mut cfg = host_config(6, "CozyHost");
    cfg.beacon_port = beacon_port;
    cfg.beacon_target = None; // Real UDP broadcast 255.255.255.255:<beacon_port>
    cfg.beacon_interval = Duration::from_millis(30);
    cfg.zone_name = "Suburb01".into();
    cfg.enable_beacon = true;

    let mut host = LanTransport::bind_host(cfg).unwrap();
    let game_port = host.local_addr().port();

    let mut saw_a = None;
    let mut saw_b = None;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) && (saw_a.is_none() || saw_b.is_none()) {
        let _ = host.poll();
        for ev in disc_a.poll() {
            if let TransportEvent::LanHostDiscovered(b) = ev {
                saw_a = Some(b);
            }
        }
        for ev in disc_b.poll() {
            if let TransportEvent::LanHostDiscovered(b) = ev {
                saw_b = Some(b);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }

    let ba = saw_a.expect("discoverer A received broadcast LAN beacon");
    let bb = saw_b.expect("discoverer B received broadcast LAN beacon (SO_REUSEADDR)");
    assert_eq!(ba, bb);
    assert_eq!(ba.host_name, "CozyHost");
    assert_eq!(ba.zone_name, "Suburb01");
    assert_eq!(ba.game_port, game_port);
    assert_eq!(ba.current_players, 1);
    assert_eq!(ba.max_players, 6);
    assert!(!ba.in_progress);
    assert_eq!(disc_a.hosts().len(), 1);
    assert_eq!(disc_a.hosts()[0].addr.port(), game_port);

    // Update live beacon metadata and verify updated discovery event fires on both listeners.
    host.update_beacon_info("Downtown", 8, true);
    let mut saw_updated_a = false;
    let mut saw_updated_b = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) && !(saw_updated_a && saw_updated_b) {
        let _ = host.poll();
        for ev in disc_a.poll() {
            if let TransportEvent::LanHostDiscovered(b) = ev {
                if b.zone_name == "Downtown" && b.max_players == 8 && b.in_progress {
                    saw_updated_a = true;
                }
            }
        }
        for ev in disc_b.poll() {
            if let TransportEvent::LanHostDiscovered(b) = ev {
                if b.zone_name == "Downtown" && b.max_players == 8 && b.in_progress {
                    saw_updated_b = true;
                }
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_updated_a && saw_updated_b, "updated LAN beacon propagated to both listeners");
    host.shutdown();
}

#[test]
fn steam_bridge_offline_graceful_degradation() {
    let mut bridge = lutt_transport::SteamBridge::new();
    // Test runner has no loaded steam_api64.dll; must degrade cleanly with zero crashes.
    assert!(!bridge.try_bind());
    assert!(!bridge.is_bound());
    assert_eq!(bridge.steam_id64(), 0);
    assert_eq!(bridge.app_id(), 0);
    assert!(!bridge.open_invite_overlay());
    assert!(bridge.get_small_avatar_rgba(76561198000000001).is_none());
    assert!(bridge
        .create_lobby(LobbyPrivacy::FriendsOnly, 4, "w1", "TutHome", "unanimous")
        .is_err());
    let snap = bridge.status_snapshot();
    assert!(!snap.bound);
    assert_eq!(snap.active_lobby_id, None);
}

#[test]
fn transport_manager_end_to_end_lan_and_force_lan() {
    let code = generate_join_code();
    assert_eq!(normalize_join_code(&code.to_lowercase()), Some(code));

    let beacon_port = free_loopback_port();
    let listen_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, beacon_port));

    let mut host_mgr = TransportManager::new();
    host_mgr.set_force_lan(true);
    assert!(!host_mgr.try_bind_steam());
    assert!(!host_mgr.is_steam_bound());

    let mut cfg = host_config(4, "ManagerHost");
    cfg.beacon_port = beacon_port;
    cfg.beacon_target = Some(listen_addr);
    cfg.beacon_interval = Duration::from_millis(30);
    cfg.enable_beacon = true;
    let host_addr = host_mgr.host_lan(cfg).unwrap();

    let mut client_mgr = TransportManager::new();
    client_mgr.set_force_lan(true);
    client_mgr.start_lan_discovery_addr(listen_addr).unwrap();
    client_mgr
        .join_lan(client_config(host_addr, 7, "ManagerGuest"))
        .unwrap();

    let mut connected = false;
    let mut discovered = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3)
        && !(connected && discovered && host_mgr.status_snapshot().peer_count == 2)
    {
        let _ = host_mgr.poll();
        for ev in client_mgr.poll() {
            match ev {
                TransportEvent::PeerConnected { .. } => connected = true,
                TransportEvent::LanHostDiscovered(_) => discovered = true,
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(3));
    }
    assert!(connected, "TransportManager LAN client connected");
    assert!(discovered, "TransportManager LAN discoverer saw host");
    assert_eq!(client_mgr.discovered_lan_hosts().len(), 1);

    let snap = host_mgr.status_snapshot();
    assert_eq!(snap.active_mode, Some(TransportMode::LanUdp));
    assert!(snap.is_host);
    assert_eq!(snap.peer_count, 2);
    let json = serde_json::to_string(&snap).unwrap();
    assert!(json.contains("\"LanUdp\""));

    client_mgr.shutdown();
    host_mgr.shutdown();
}
