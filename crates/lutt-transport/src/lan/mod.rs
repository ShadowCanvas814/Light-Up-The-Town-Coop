//! Pure-Rust UDP LAN/Direct-IP transport with X25519 + ChaCha20-Poly1305, ARQ Ch0/Ch1,
//! unreliable Ch2, 64 KiB LZ4 chunking, kick/ban enforcement, and UDP:27778 LAN beacons.

pub mod arq;
pub mod beacon;
pub mod crypto;

use crate::framing::{encode_framed_message, InboundChunkRouter};
use crate::lan::arq::{
    decode_ack_only, decode_reliable_slice, pkt_type, reject_code, ReliableChannel, RttTracker,
};
use crate::lan::beacon::{
    bind_reusable_udp, is_transient_udp_recv_error, LanBeaconBroadcaster, DEFAULT_BEACON_INTERVAL,
};
use crate::lan::crypto::{EphemeralKeypair, SessionCipher};
use crate::types::{CoopTransport, PeerInfo, TransportError, TransportEvent, TransportMode};
use lutt_protocol::config::{DEFAULT_LAN_BEACON_PORT, DEFAULT_LAN_PORT};
use lutt_protocol::messages::NetMessage;
use lutt_protocol::wire::{Channel, LanBeacon};
use lutt_protocol::{PeerId, HOST_PEER_ID, PROTOCOL_VERSION};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const HANDSHAKE_MAGIC: [u8; 2] = *b"LT";
const ENCRYPTED_MAGIC: [u8; 2] = *b"LE";
const ENCRYPTED_HDR_LEN: usize = 12;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(1);
const PEER_TIMEOUT: Duration = Duration::from_secs(30);
const HANDSHAKE_RETRY_INTERVAL: Duration = Duration::from_millis(250);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PUMP_INTERVAL: Duration = Duration::from_millis(15);
const MAX_RECV_BATCH: usize = 2048;
const MAX_PENDING_UNRELIABLE_EVENTS: usize = 4096;

/// Configuration for hosting a pure-Rust UDP LAN/Direct-IP session.
#[derive(Debug, Clone)]
pub struct LanHostConfig {
    pub bind_addr: SocketAddr,
    pub beacon_port: u16,
    pub beacon_target: Option<SocketAddr>,
    pub beacon_interval: Duration,
    pub host_name: String,
    pub host_steam_id: u64,
    pub zone_name: String,
    pub max_players: u8,
    pub enable_beacon: bool,
}

impl Default for LanHostConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_LAN_PORT)),
            beacon_port: DEFAULT_LAN_BEACON_PORT,
            beacon_target: None,
            beacon_interval: DEFAULT_BEACON_INTERVAL,
            host_name: "Host".to_string(),
            host_steam_id: 0,
            zone_name: "TutHome".to_string(),
            max_players: 4,
            enable_beacon: true,
        }
    }
}

/// Configuration for connecting to a pure-Rust UDP LAN/Direct-IP host.
#[derive(Debug, Clone)]
pub struct LanClientConfig {
    pub host_addr: SocketAddr,
    pub local_bind: SocketAddr,
    pub display_name: String,
    pub steam_id: u64,
}

impl LanClientConfig {
    pub fn new(host_addr: SocketAddr, display_name: impl Into<String>, steam_id: u64) -> Self {
        Self {
            host_addr,
            local_bind: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
            display_name: display_name.into(),
            steam_id,
        }
    }
}

struct LanPeerState {
    peer_id: PeerId,
    addr: SocketAddr,
    steam_id: u64,
    display_name: String,
    zone: String,
    ready: bool,
    handshaken: bool,
    cipher: SessionCipher,
    ch0: ReliableChannel,
    ch1: ReliableChannel,
    unreliable_tx_seq: u32,
    unreliable_rx_seq: Option<u32>,
    router: InboundChunkRouter,
    rtt: RttTracker,
    last_rx: Instant,
    server_hello_cache: Vec<u8>,
}

enum ClientHandshakeState {
    AwaitingServerHello {
        keypair: EphemeralKeypair,
        started: Instant,
        last_hello: Option<Instant>,
    },
    Connected {
        assigned_peer_id: PeerId,
        finish_acks_remaining: u8,
        last_finish_sent: Instant,
    },
    Closed,
}

/// Inner synchronized protocol state driven by both `poll()` and the background UDP pump thread.
struct LanCore {
    socket: UdpSocket,
    local_addr: SocketAddr,
    is_host: bool,
    local_name: String,
    local_steam_id: u64,
    local_zone: String,
    max_players: u8,
    in_progress: bool,
    peers: HashMap<PeerId, LanPeerState>,
    addr_to_peer: HashMap<SocketAddr, PeerId>,
    banned_steam_ids: HashSet<u64>,
    banned_names: HashSet<String>,
    banned_ips: HashSet<IpAddr>,
    beacon: Option<LanBeaconBroadcaster>,
    client_host_addr: Option<SocketAddr>,
    client_state: ClientHandshakeState,
    pending_events: Vec<TransportEvent>,
    closed: bool,
}

/// Pure-Rust UDP LAN/Direct-IP implementation of `CoopTransport` with a lightweight
/// background keepalive/recv pump thread so game-thread stalls (12–16s) never drop peers.
pub struct LanTransport {
    core: Arc<Mutex<LanCore>>,
    local_addr: SocketAddr,
    is_host: bool,
    pump_stop: Arc<(Mutex<bool>, Condvar)>,
    pump_thread: Option<thread::JoinHandle<()>>,
}

impl LanTransport {
    fn from_core(core: LanCore) -> Self {
        let local_addr = core.local_addr;
        let is_host = core.is_host;
        let core = Arc::new(Mutex::new(core));
        let pump_stop = Arc::new((Mutex::new(false), Condvar::new()));
        let pump_thread = Self::spawn_pump(Arc::clone(&core), Arc::clone(&pump_stop));
        Self {
            core,
            local_addr,
            is_host,
            pump_stop,
            pump_thread,
        }
    }

    fn spawn_pump(
        core: Arc<Mutex<LanCore>>,
        stop: Arc<(Mutex<bool>, Condvar)>,
    ) -> Option<thread::JoinHandle<()>> {
        thread::Builder::new()
            .name("lutt-lan-pump".into())
            .spawn(move || {
                let (lock, cvar) = &*stop;
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !*guard {
                    let wait_res = cvar
                        .wait_timeout(guard, PUMP_INTERVAL)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = wait_res.0;
                    if *guard {
                        break;
                    }
                    drop(guard);
                    let should_exit = {
                        let mut c = core.lock().unwrap_or_else(|e| e.into_inner());
                        if c.closed {
                            true
                        } else {
                            c.pump_network();
                            c.closed
                        }
                    };
                    if should_exit {
                        break;
                    }
                    guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                }
            })
            .ok()
    }

    fn stop_pump(&mut self) {
        let (lock, cvar) = &*self.pump_stop;
        {
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.pump_thread.take() {
            let _ = handle.join();
        }
    }

    /// Binds a LAN/Direct-IP host UDP socket and optional UDP:27778 LAN beacon broadcaster.
    pub fn bind_host(cfg: LanHostConfig) -> Result<Self, TransportError> {
        let core = LanCore::bind_host(cfg)?;
        Ok(Self::from_core(core))
    }

    /// Initiates a pure-Rust UDP connection to `cfg.host_addr` with an ephemeral X25519 keypair.
    pub fn connect(cfg: LanClientConfig) -> Result<Self, TransportError> {
        let core = LanCore::connect(cfg)?;
        Ok(Self::from_core(core))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Updates live LAN beacon metadata (zone, max players, in-progress flag).
    pub fn update_beacon_info(&mut self, zone: &str, max_players: u8, in_progress: bool) {
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.update_beacon_info(zone, max_players, in_progress);
    }
}

impl Drop for LanTransport {
    fn drop(&mut self) {
        // Stop and join the background pump cleanly without sending DISCONNECT,
        // preserving abrupt-drop semantics when callers drop without shutdown().
        self.stop_pump();
    }
}

impl LanCore {
    fn bind_host(cfg: LanHostConfig) -> Result<Self, TransportError> {
        let socket = bind_reusable_udp(cfg.bind_addr)?;
        let local_addr = socket.local_addr()?;
        let max_players = cfg.max_players.clamp(2, 8);
        let beacon = if cfg.enable_beacon {
            let b = LanBeacon {
                protocol_version: PROTOCOL_VERSION,
                game_port: local_addr.port(),
                current_players: 1,
                max_players,
                in_progress: false,
                host_name: cfg.host_name.clone(),
                zone_name: cfg.zone_name.clone(),
            };
            let mut bc = LanBeaconBroadcaster::new(
                b,
                cfg.beacon_port,
                cfg.beacon_target,
                cfg.beacon_interval,
            )?;
            bc.send_now();
            Some(bc)
        } else {
            None
        };
        Ok(Self {
            socket,
            local_addr,
            is_host: true,
            local_name: cfg.host_name,
            local_steam_id: cfg.host_steam_id,
            local_zone: cfg.zone_name,
            max_players,
            in_progress: false,
            peers: HashMap::new(),
            addr_to_peer: HashMap::new(),
            banned_steam_ids: HashSet::new(),
            banned_names: HashSet::new(),
            banned_ips: HashSet::new(),
            beacon,
            client_host_addr: None,
            client_state: ClientHandshakeState::Closed,
            pending_events: Vec::new(),
            closed: false,
        })
    }

    fn connect(cfg: LanClientConfig) -> Result<Self, TransportError> {
        let socket = bind_reusable_udp(cfg.local_bind)?;
        let local_addr = socket.local_addr()?;
        let keypair = EphemeralKeypair::generate();
        let mut transport = Self {
            socket,
            local_addr,
            is_host: false,
            local_name: cfg.display_name,
            local_steam_id: cfg.steam_id,
            local_zone: String::new(),
            max_players: 8,
            in_progress: false,
            peers: HashMap::new(),
            addr_to_peer: HashMap::new(),
            banned_steam_ids: HashSet::new(),
            banned_names: HashSet::new(),
            banned_ips: HashSet::new(),
            beacon: None,
            client_host_addr: Some(cfg.host_addr),
            client_state: ClientHandshakeState::AwaitingServerHello {
                keypair,
                started: Instant::now(),
                last_hello: None,
            },
            pending_events: Vec::new(),
            closed: false,
        };
        transport.send_client_hello();
        Ok(transport)
    }

    fn update_beacon_info(&mut self, zone: &str, max_players: u8, in_progress: bool) {
        self.local_zone = zone.to_string();
        self.max_players = max_players.clamp(2, 8);
        self.in_progress = in_progress;
        self.sync_beacon();
    }

    fn sync_beacon(&mut self) {
        let active_guests = self.peers.values().filter(|p| p.handshaken).count();
        let cur = (1 + active_guests).min(u8::MAX as usize) as u8;
        if let Some(bc) = self.beacon.as_mut() {
            let b = bc.beacon_mut();
            b.current_players = cur;
            b.max_players = self.max_players;
            b.in_progress = self.in_progress;
            b.zone_name = self.local_zone.clone();
            b.host_name = self.local_name.clone();
        }
    }

    fn send_client_hello(&mut self) {
        let Some(host_addr) = self.client_host_addr else {
            return;
        };
        let ClientHandshakeState::AwaitingServerHello {
            keypair,
            last_hello,
            ..
        } = &mut self.client_state
        else {
            return;
        };
        let name_bytes = utf8_prefix_bytes(&self.local_name, 64);
        let name_len = name_bytes.len();
        let mut pkt = Vec::with_capacity(46 + name_len);
        pkt.extend_from_slice(&HANDSHAKE_MAGIC);
        pkt.push(pkt_type::CLIENT_HELLO);
        pkt.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        pkt.extend_from_slice(&keypair.public_bytes());
        pkt.extend_from_slice(&self.local_steam_id.to_le_bytes());
        pkt.push(name_len as u8);
        pkt.extend_from_slice(name_bytes);
        let _ = self.socket.send_to(&pkt, host_addr);
        *last_hello = Some(Instant::now());
    }

    fn send_encrypted_to_peer(&mut self, peer_id: PeerId, ty: u8, plaintext: &[u8]) {
        let Some(peer) = self.peers.get_mut(&peer_id) else {
            return;
        };
        let header_peer_id = if self.is_host {
            HOST_PEER_ID
        } else {
            match self.client_state {
                ClientHandshakeState::Connected {
                    assigned_peer_id, ..
                } => assigned_peer_id,
                _ => 0,
            }
        };
        let addr = peer.addr;
        if let Ok(wire) = encrypt_datagram(&mut peer.cipher, ty, header_peer_id, plaintext) {
            let _ = self.socket.send_to(&wire, addr);
        }
    }

    fn handle_datagram(&mut self, buf: &[u8], src: SocketAddr) {
        if buf.len() < 3 {
            return;
        }
        if buf[0..2] == HANDSHAKE_MAGIC {
            match buf[2] {
                pkt_type::CLIENT_HELLO if self.is_host => self.on_client_hello(buf, src),
                pkt_type::SERVER_HELLO if !self.is_host => self.on_server_hello(buf, src),
                pkt_type::REJECT if !self.is_host => self.on_reject(buf, src),
                _ => {}
            }
            return;
        }
        if buf[0..2] == ENCRYPTED_MAGIC && buf.len() >= ENCRYPTED_HDR_LEN + 16 {
            self.on_encrypted_datagram(buf, src);
        }
    }

    fn on_client_hello(&mut self, buf: &[u8], src: SocketAddr) {
        if buf.len() < 46 {
            return;
        }
        let remote_proto = u16::from_le_bytes([buf[3], buf[4]]);
        if remote_proto != PROTOCOL_VERSION {
            self.send_reject(
                src,
                reject_code::PROTOCOL_MISMATCH,
                &format!("protocol mismatch (host={PROTOCOL_VERSION}, client={remote_proto})"),
            );
            return;
        }
        let mut client_pub = [0u8; 32];
        client_pub.copy_from_slice(&buf[5..37]);
        let steam_id = u64::from_le_bytes([
            buf[37], buf[38], buf[39], buf[40], buf[41], buf[42], buf[43], buf[44],
        ]);
        let name_len = buf[45] as usize;
        if buf.len() < 46 + name_len {
            return;
        }
        let display_name = String::from_utf8_lossy(&buf[46..46 + name_len]).into_owned();

        // Check bans (never ban 127.0.0.1 globally so loopback peers stay independent).
        let is_banned = (steam_id != 0 && self.banned_steam_ids.contains(&steam_id))
            || (steam_id == 0 && self.banned_names.contains(&display_name))
            || (!src.ip().is_loopback() && self.banned_ips.contains(&src.ip()));
        if is_banned {
            self.send_reject(src, reject_code::BANNED, "You are banned from this session");
            return;
        }

        // Duplicate ClientHello retry from an already-handshaking peer: re-send ServerHello.
        if let Some(&existing_id) = self.addr_to_peer.get(&src) {
            if let Some(p) = self.peers.get(&existing_id) {
                if !p.handshaken {
                    let _ = self.socket.send_to(&p.server_hello_cache, src);
                }
            }
            return;
        }

        // Capacity check: Host occupies slot 0, guests occupy 1..max_players.
        if self.peers.len() + 1 >= self.max_players as usize {
            self.send_reject(src, reject_code::SESSION_FULL, "Session is full");
            return;
        }
        let Some(assigned_peer_id) = (1..self.max_players).find(|id| !self.peers.contains_key(id))
        else {
            self.send_reject(src, reject_code::SESSION_FULL, "Session is full");
            return;
        };

        let host_kp = EphemeralKeypair::generate();
        let Ok(cipher) = host_kp.derive_session(client_pub, true) else {
            return;
        };
        let host_name_bytes = utf8_prefix_bytes(&self.local_name, 64);
        let host_name_len = host_name_bytes.len();
        let mut resp = Vec::with_capacity(46 + host_name_len);
        resp.extend_from_slice(&HANDSHAKE_MAGIC);
        resp.push(pkt_type::SERVER_HELLO);
        resp.push(assigned_peer_id);
        resp.extend_from_slice(&host_kp.public_bytes());
        resp.extend_from_slice(&self.local_steam_id.to_le_bytes());
        resp.push(self.max_players);
        resp.push(host_name_len as u8);
        resp.extend_from_slice(host_name_bytes);

        let _ = self.socket.send_to(&resp, src);
        self.addr_to_peer.insert(src, assigned_peer_id);
        self.peers.insert(
            assigned_peer_id,
            LanPeerState {
                peer_id: assigned_peer_id,
                addr: src,
                steam_id,
                display_name,
                zone: String::new(),
                ready: false,
                handshaken: false,
                cipher,
                ch0: ReliableChannel::new(0),
                ch1: ReliableChannel::new(1),
                unreliable_tx_seq: 0,
                unreliable_rx_seq: None,
                router: InboundChunkRouter::new(),
                rtt: RttTracker::new(),
                last_rx: Instant::now(),
                server_hello_cache: resp,
            },
        );
    }

    fn send_reject(&self, dst: SocketAddr, code: u8, reason: &str) {
        let rb = reason.as_bytes();
        let rlen = rb.len().min(120);
        let mut pkt = Vec::with_capacity(5 + rlen);
        pkt.extend_from_slice(&HANDSHAKE_MAGIC);
        pkt.push(pkt_type::REJECT);
        pkt.push(code);
        pkt.push(rlen as u8);
        pkt.extend_from_slice(&rb[..rlen]);
        let _ = self.socket.send_to(&pkt, dst);
    }

    fn on_server_hello(&mut self, buf: &[u8], src: SocketAddr) {
        if self.client_host_addr != Some(src) || buf.len() < 46 {
            return;
        }
        let assigned_peer_id = buf[3];
        if assigned_peer_id == HOST_PEER_ID {
            return;
        }
        let mut host_pub = [0u8; 32];
        host_pub.copy_from_slice(&buf[4..36]);
        let host_steam_id = u64::from_le_bytes([
            buf[36], buf[37], buf[38], buf[39], buf[40], buf[41], buf[42], buf[43],
        ]);
        let max_players = buf[44];
        let name_len = buf[45] as usize;
        if buf.len() < 46 + name_len {
            return;
        }
        let host_name = String::from_utf8_lossy(&buf[46..46 + name_len]).into_owned();

        let cipher = {
            let ClientHandshakeState::AwaitingServerHello { keypair, .. } = &self.client_state
            else {
                return;
            };
            let Ok(cipher) = keypair.derive_session(host_pub, false) else {
                // Keep AwaitingServerHello alive so a corrupt/spoofed packet cannot brick handshake.
                return;
            };
            cipher
        };

        self.max_players = max_players.clamp(2, 8);
        self.client_host_addr = Some(src);
        self.addr_to_peer.insert(src, HOST_PEER_ID);
        self.peers.insert(
            HOST_PEER_ID,
            LanPeerState {
                peer_id: HOST_PEER_ID,
                addr: src,
                steam_id: host_steam_id,
                display_name: host_name.clone(),
                zone: String::new(),
                ready: true,
                handshaken: true,
                cipher,
                ch0: ReliableChannel::new(0),
                ch1: ReliableChannel::new(1),
                unreliable_tx_seq: 0,
                unreliable_rx_seq: None,
                router: InboundChunkRouter::new(),
                rtt: RttTracker::new(),
                last_rx: Instant::now(),
                server_hello_cache: Vec::new(),
            },
        );
        self.client_state = ClientHandshakeState::Connected {
            assigned_peer_id,
            finish_acks_remaining: 5,
            last_finish_sent: Instant::now(),
        };
        self.send_encrypted_to_peer(HOST_PEER_ID, pkt_type::CLIENT_FINISH, &[]);
        self.pending_events.push(TransportEvent::PeerConnected {
            peer_id: HOST_PEER_ID,
            steam_id: host_steam_id,
            display_name: host_name,
        });
    }

    fn on_reject(&mut self, buf: &[u8], src: SocketAddr) {
        if !matches!(
            self.client_state,
            ClientHandshakeState::AwaitingServerHello { .. }
        ) || self.client_host_addr != Some(src)
        {
            return;
        }
        if buf.len() < 5 {
            return;
        }
        let code = buf[3];
        let rlen = buf[4] as usize;
        if buf.len() < 5 + rlen {
            return;
        }
        let reason = String::from_utf8_lossy(&buf[5..5 + rlen]).into_owned();
        self.client_state = ClientHandshakeState::Closed;
        self.closed = true;
        if code == reject_code::BANNED {
            self.pending_events.push(TransportEvent::Kicked {
                banned: true,
                reason,
            });
        } else {
            self.pending_events.push(TransportEvent::Error(reason));
        }
    }

    fn on_encrypted_datagram(&mut self, buf: &[u8], src: SocketAddr) {
        let ty = buf[2];
        let header_peer = buf[3];
        let nonce = u64::from_le_bytes([
            buf[4], buf[5], buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
        ]);
        let peer_id = if self.is_host {
            match self.addr_to_peer.get(&src).copied() {
                Some(id) => id,
                None if self.peers.contains_key(&header_peer) => header_peer,
                None => return,
            }
        } else {
            HOST_PEER_ID
        };

        let (plaintext, newly_connected_ping, rebound_old_addr) = {
            let Some(peer) = self.peers.get_mut(&peer_id) else {
                return;
            };
            let Ok(pt) = peer
                .cipher
                .decrypt(nonce, &buf[..4], &buf[ENCRYPTED_HDR_LEN..])
            else {
                return;
            };
            peer.last_rx = Instant::now();
            let rebound_old = if peer.addr != src {
                let old = peer.addr;
                peer.addr = src;
                Some(old)
            } else {
                None
            };
            let mut ping = None;
            if self.is_host && !peer.handshaken {
                peer.handshaken = true;
                self.pending_events.push(TransportEvent::PeerConnected {
                    peer_id: peer.peer_id,
                    steam_id: peer.steam_id,
                    display_name: peer.display_name.clone(),
                });
                ping = peer.rtt.maybe_build_ping(Duration::ZERO);
            }
            (pt, ping, rebound_old)
        };
        if let Some(old_addr) = rebound_old_addr {
            if self.addr_to_peer.get(&old_addr) == Some(&peer_id) {
                self.addr_to_peer.remove(&old_addr);
            }
            self.addr_to_peer.insert(src, peer_id);
            if !self.is_host {
                self.client_host_addr = Some(src);
            }
        }
        if !self.is_host {
            if let ClientHandshakeState::Connected {
                finish_acks_remaining,
                ..
            } = &mut self.client_state
            {
                *finish_acks_remaining = 0;
            }
        }
        if let Some(p) = newly_connected_ping {
            self.sync_beacon();
            self.send_encrypted_to_peer(peer_id, pkt_type::KEEPALIVE_PING, &p);
        }

        match ty {
            pkt_type::CLIENT_FINISH => {}
            pkt_type::RELIABLE_SLICE => {
                let Some(slice) = decode_reliable_slice(&plaintext) else {
                    return;
                };
                let delivered = match self.peers.get_mut(&peer_id) {
                    Some(peer) => {
                        let (msgs, rtt_sample) = match slice.channel {
                            0 => peer.ch0.on_slice_sample_rtt(slice),
                            1 => peer.ch1.on_slice_sample_rtt(slice),
                            _ => (Vec::new(), None),
                        };
                        if let Some(rtt_ms) = rtt_sample {
                            peer.rtt.record_sample(rtt_ms);
                        }
                        msgs
                    }
                    None => Vec::new(),
                };
                for frame in delivered {
                    self.dispatch_decoded_frame(peer_id, &frame);
                }
            }
            pkt_type::UNRELIABLE => {
                if plaintext.len() < 4 {
                    return;
                }
                let seq = u32::from_le_bytes([plaintext[0], plaintext[1], plaintext[2], plaintext[3]]);
                let accept = match self.peers.get_mut(&peer_id) {
                    Some(peer) => {
                        let is_newer = match peer.unreliable_rx_seq {
                            None => true,
                            Some(last) => seq != last && seq.wrapping_sub(last) < 0x8000_0000,
                        };
                        if is_newer {
                            peer.unreliable_rx_seq = Some(seq);
                        }
                        is_newer
                    }
                    None => false,
                };
                if accept {
                    self.dispatch_decoded_frame(peer_id, &plaintext[4..]);
                }
            }
            pkt_type::ACK_ONLY => {
                if let Some((ch, cont, high, bits)) = decode_ack_only(&plaintext) {
                    if let Some(peer) = self.peers.get_mut(&peer_id) {
                        let rtt_sample = match ch {
                            0 => peer.ch0.process_ack_sample_rtt(cont, high, bits),
                            1 => peer.ch1.process_ack_sample_rtt(cont, high, bits),
                            _ => None,
                        };
                        if let Some(rtt_ms) = rtt_sample {
                            peer.rtt.record_sample(rtt_ms);
                        }
                    }
                }
            }
            pkt_type::KEEPALIVE_PING => {
                if plaintext.len() >= 12 {
                    self.send_encrypted_to_peer(peer_id, pkt_type::KEEPALIVE_PONG, &plaintext[..12]);
                }
            }
            pkt_type::KEEPALIVE_PONG => {
                if plaintext.len() >= 12 {
                    let sent_ms = u64::from_le_bytes([
                        plaintext[4], plaintext[5], plaintext[6], plaintext[7], plaintext[8],
                        plaintext[9], plaintext[10], plaintext[11],
                    ]);
                    if let Some(peer) = self.peers.get_mut(&peer_id) {
                        let rtt = peer.rtt.now_ms().saturating_sub(sent_ms);
                        peer.rtt.record_sample(rtt);
                    }
                }
            }
            pkt_type::DISCONNECT => {
                let banned = plaintext.first().copied().unwrap_or(0) != 0;
                let reason = if plaintext.len() > 1 {
                    String::from_utf8_lossy(&plaintext[1..]).into_owned()
                } else {
                    "Disconnected".to_string()
                };
                let removed = self.peers.remove(&peer_id);
                if let Some(p) = removed {
                    self.addr_to_peer.remove(&p.addr);
                    if !self.is_host {
                        self.pending_events.push(TransportEvent::Kicked {
                            banned,
                            reason: reason.clone(),
                        });
                        self.client_state = ClientHandshakeState::Closed;
                        self.closed = true;
                    }
                    self.pending_events.push(TransportEvent::PeerDisconnected {
                        peer_id: p.peer_id,
                        steam_id: p.steam_id,
                        reason,
                    });
                    self.sync_beacon();
                }
            }
            _ => {}
        }
    }

    fn dispatch_decoded_frame(&mut self, peer_id: PeerId, frame: &[u8]) {
        let Some(peer) = self.peers.get_mut(&peer_id) else {
            return;
        };
        match peer.router.push_frame(frame) {
            Ok(Some((channel, msg))) => {
                if let NetMessage::Kicked { banned, reason } = &msg {
                    // Only guests may accept Kicked, and strictly from HOST_PEER_ID.
                    if self.is_host || peer_id != HOST_PEER_ID {
                        return;
                    }
                    self.pending_events.push(TransportEvent::Kicked {
                        banned: *banned,
                        reason: reason.clone(),
                    });
                }
                if channel == Channel::UnreliableNoDelay
                    && self.pending_events.len() >= MAX_PENDING_UNRELIABLE_EVENTS
                {
                    return;
                }
                self.pending_events.push(TransportEvent::Packet {
                    from: peer_id,
                    channel,
                    msg,
                });
            }
            Ok(None) => {}
            Err(e) => {
                self.pending_events
                    .push(TransportEvent::Error(format!("peer {peer_id} frame decode: {e}")));
            }
        }
    }

    fn flush_outgoing(&mut self) {
        let peer_ids: Vec<PeerId> = self.peers.keys().copied().collect();
        for pid in peer_ids {
            let (ch0_pkts, ch1_pkts, ack0, ack1, ping) = {
                let Some(peer) = self.peers.get_mut(&pid) else {
                    continue;
                };
                if !peer.handshaken {
                    continue;
                }
                let rto = peer.rtt.rto();
                let p0 = peer.ch0.collect_outgoing(rto, 64);
                let p1 = peer.ch1.collect_outgoing(rto, 64);
                let a0 = peer.ch0.take_ack_only();
                let a1 = peer.ch1.take_ack_only();
                let ping = peer.rtt.maybe_build_ping(KEEPALIVE_INTERVAL);
                (p0, p1, a0, a1, ping)
            };
            for pkt in ch0_pkts {
                self.send_encrypted_to_peer(pid, pkt_type::RELIABLE_SLICE, &pkt);
            }
            for pkt in ch1_pkts {
                self.send_encrypted_to_peer(pid, pkt_type::RELIABLE_SLICE, &pkt);
            }
            if let Some(a) = ack0 {
                self.send_encrypted_to_peer(pid, pkt_type::ACK_ONLY, &a);
            }
            if let Some(a) = ack1 {
                self.send_encrypted_to_peer(pid, pkt_type::ACK_ONLY, &a);
            }
            if let Some(p) = ping {
                self.send_encrypted_to_peer(pid, pkt_type::KEEPALIVE_PING, &p);
            }
        }
    }
    fn pump_network(&mut self) {
        if self.closed {
            return;
        }

        // 1. Drain all available UDP datagrams non-blockingly.
        let mut buf = [0u8; 4096];
        for _ in 0..MAX_RECV_BATCH {
            match self.socket.recv_from(&mut buf) {
                Ok((len, src)) => self.handle_datagram(&buf[..len], src),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if is_transient_udp_recv_error(&e) => continue,
                Err(_) => break,
            }
        }

        // 2. Drive client handshake retries & timeout.
        if !self.is_host {
            let mut retry_hello = false;
            let mut timed_out = false;
            let mut retry_finish = false;
            match &mut self.client_state {
                ClientHandshakeState::AwaitingServerHello {
                    started,
                    last_hello,
                    ..
                } => {
                    if started.elapsed() >= HANDSHAKE_TIMEOUT {
                        timed_out = true;
                    } else if last_hello
                        .map(|t| t.elapsed() >= HANDSHAKE_RETRY_INTERVAL)
                        .unwrap_or(true)
                    {
                        retry_hello = true;
                    }
                }
                ClientHandshakeState::Connected {
                    finish_acks_remaining,
                    last_finish_sent,
                    ..
                } => {
                    if *finish_acks_remaining > 0
                        && last_finish_sent.elapsed() >= Duration::from_millis(200)
                    {
                        *finish_acks_remaining -= 1;
                        *last_finish_sent = Instant::now();
                        retry_finish = true;
                    }
                }
                ClientHandshakeState::Closed => {}
            }
            if timed_out {
                self.client_state = ClientHandshakeState::Closed;
                self.closed = true;
                self.pending_events
                    .push(TransportEvent::Error("LAN handshake timed out".into()));
            } else if retry_hello {
                self.send_client_hello();
            } else if retry_finish {
                self.send_encrypted_to_peer(HOST_PEER_ID, pkt_type::CLIENT_FINISH, &[]);
            }
        }

        // 3. Flush outgoing ARQ slices, ACKs, and keepalives.
        self.flush_outgoing();

        // 4. Evict timed-out peers.
        let now = Instant::now();
        let expired: Vec<PeerId> = self
            .peers
            .iter()
            .filter(|(_, p)| now.duration_since(p.last_rx) >= PEER_TIMEOUT)
            .map(|(&id, _)| id)
            .collect();
        for pid in expired {
            if let Some(p) = self.peers.remove(&pid) {
                self.addr_to_peer.remove(&p.addr);
                if p.handshaken {
                    self.pending_events.push(TransportEvent::PeerDisconnected {
                        peer_id: p.peer_id,
                        steam_id: p.steam_id,
                        reason: "Timed out".into(),
                    });
                }
                if !self.is_host {
                    self.client_state = ClientHandshakeState::Closed;
                    self.closed = true;
                }
            }
            self.sync_beacon();
        }

        // 5. Tick LAN beacon broadcaster (Host only).
        if let Some(bc) = self.beacon.as_mut() {
            bc.tick();
        }
    }

    fn send_frames(
        &mut self,
        peer: PeerId,
        ch: Channel,
        frames: &[Vec<u8>],
    ) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::NotConnected);
        }
        {
            let Some(p) = self.peers.get_mut(&peer) else {
                return Err(TransportError::PeerNotFound(peer));
            };
            match ch {
                Channel::ReliableNoNagle => {
                    if !p.ch0.can_enqueue_frames(frames) {
                        return Err(TransportError::InvalidState(
                            "LAN ARQ Ch0 outbound queue full".into(),
                        ));
                    }
                    for f in frames {
                        p.ch0
                            .enqueue(f)
                            .map_err(|e| TransportError::InvalidState(e.to_string()))?;
                    }
                }
                Channel::Reliable => {
                    if !p.ch1.can_enqueue_frames(frames) {
                        return Err(TransportError::InvalidState(
                            "LAN ARQ Ch1 outbound queue full".into(),
                        ));
                    }
                    for f in frames {
                        p.ch1
                            .enqueue(f)
                            .map_err(|e| TransportError::InvalidState(e.to_string()))?;
                    }
                }
                Channel::UnreliableNoDelay => {
                    for f in frames {
                        let Some(p) = self.peers.get_mut(&peer) else {
                            return Err(TransportError::PeerNotFound(peer));
                        };
                        p.unreliable_tx_seq = p.unreliable_tx_seq.wrapping_add(1);
                        let mut body = Vec::with_capacity(4 + f.len());
                        body.extend_from_slice(&p.unreliable_tx_seq.to_le_bytes());
                        body.extend_from_slice(f);
                        self.send_encrypted_to_peer(peer, pkt_type::UNRELIABLE, &body);
                    }
                    return Ok(());
                }
            }
        }
        self.flush_outgoing();
        Ok(())
    }

    fn poll(&mut self) -> Vec<TransportEvent> {
        if self.closed {
            return std::mem::take(&mut self.pending_events);
        }
        self.pump_network();
        std::mem::take(&mut self.pending_events)
    }

    fn send(&mut self, peer: PeerId, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::NotConnected);
        }
        let Some(p) = self.peers.get_mut(&peer) else {
            return Err(TransportError::PeerNotFound(peer));
        };
        match ch {
            Channel::ReliableNoNagle => p
                .ch0
                .enqueue(payload)
                .map_err(|e| TransportError::InvalidState(e.to_string()))?,
            Channel::Reliable => p
                .ch1
                .enqueue(payload)
                .map_err(|e| TransportError::InvalidState(e.to_string()))?,
            Channel::UnreliableNoDelay => {
                p.unreliable_tx_seq = p.unreliable_tx_seq.wrapping_add(1);
                let mut body = Vec::with_capacity(4 + payload.len());
                body.extend_from_slice(&p.unreliable_tx_seq.to_le_bytes());
                body.extend_from_slice(payload);
                self.send_encrypted_to_peer(peer, pkt_type::UNRELIABLE, &body);
                return Ok(());
            }
        }
        self.flush_outgoing();
        Ok(())
    }

    fn send_message(&mut self, peer: PeerId, msg: &NetMessage) -> Result<(), TransportError> {
        let (ch, frames) = encode_framed_message(msg)?;
        self.send_frames(peer, ch, &frames)
    }

    fn broadcast(&mut self, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::NotConnected);
        }
        let targets: Vec<PeerId> = self
            .peers
            .iter()
            .filter(|(_, p)| p.handshaken)
            .map(|(&id, _)| id)
            .collect();
        let mut first_err: Option<TransportError> = None;
        for pid in targets {
            if let Err(e) = self.send(pid, ch, payload) {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn broadcast_message(&mut self, msg: &NetMessage) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::NotConnected);
        }
        let (ch, frames) = encode_framed_message(msg)?;
        let targets: Vec<PeerId> = self
            .peers
            .iter()
            .filter(|(_, p)| p.handshaken)
            .map(|(&id, _)| id)
            .collect();
        let mut first_err: Option<TransportError> = None;
        for pid in targets {
            if let Err(e) = self.send_frames(pid, ch, &frames) {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn kick(&mut self, peer: PeerId, reason: &str, ban: bool) {
        if !self.is_host {
            return;
        }
        if let Some(p) = self.peers.get(&peer) {
            if ban {
                if p.steam_id != 0 {
                    self.banned_steam_ids.insert(p.steam_id);
                } else {
                    self.banned_names.insert(p.display_name.clone());
                }
                if !p.addr.ip().is_loopback() {
                    self.banned_ips.insert(p.addr.ip());
                }
            }
        } else {
            return;
        }

        let mut payload = Vec::with_capacity(1 + reason.len());
        payload.push(u8::from(ban));
        payload.extend_from_slice(reason.as_bytes());
        // Send redundant disconnect notifications so guest receives immediate kick over UDP.
        for _ in 0..3 {
            self.send_encrypted_to_peer(peer, pkt_type::DISCONNECT, &payload);
        }

        if let Some(p) = self.peers.remove(&peer) {
            self.addr_to_peer.remove(&p.addr);
            self.pending_events.push(TransportEvent::PeerDisconnected {
                peer_id: p.peer_id,
                steam_id: p.steam_id,
                reason: reason.to_string(),
            });
            self.sync_beacon();
        }
    }

    fn peer_ping_ms(&self, peer: PeerId) -> Option<u32> {
        self.peers.get(&peer).and_then(|p| p.rtt.ping_ms())
    }

    fn peers(&self) -> Vec<PeerInfo> {
        let mut list = Vec::with_capacity(self.peers.len() + usize::from(self.is_host));
        if self.is_host {
            list.push(PeerInfo {
                peer_id: HOST_PEER_ID,
                steam_id: self.local_steam_id,
                display_name: self.local_name.clone(),
                is_host: true,
                ping_ms: Some(0),
                zone: self.local_zone.clone(),
                ready: true,
            });
        }
        let mut remote: Vec<&LanPeerState> = self.peers.values().filter(|p| p.handshaken).collect();
        remote.sort_by_key(|p| p.peer_id);
        for p in remote {
            list.push(PeerInfo {
                peer_id: p.peer_id,
                steam_id: p.steam_id,
                display_name: p.display_name.clone(),
                is_host: p.peer_id == HOST_PEER_ID,
                ping_ms: p.rtt.ping_ms(),
                zone: p.zone.clone(),
                ready: p.ready,
            });
        }
        list
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        let peer_ids: Vec<PeerId> = self.peers.keys().copied().collect();
        let mut payload = Vec::with_capacity(16);
        payload.push(0);
        payload.extend_from_slice(b"Session closed");
        for pid in peer_ids {
            self.send_encrypted_to_peer(pid, pkt_type::DISCONNECT, &payload);
        }
        self.peers.clear();
        self.addr_to_peer.clear();
        self.beacon = None;
        self.client_state = ClientHandshakeState::Closed;
        self.closed = true;
    }
}

fn utf8_prefix_bytes(s: &str, max_bytes: usize) -> &[u8] {
    if s.len() <= max_bytes {
        return s.as_bytes();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s.as_bytes()[..end]
}

fn encrypt_datagram(
    cipher: &mut SessionCipher,
    ty: u8,
    header_peer_id: PeerId,
    plaintext: &[u8],
) -> Result<Vec<u8>, TransportError> {
    // Notice `SessionCipher::encrypt` returns `counter`; we bind `type + peer_id` in AAD
    // while `counter` is already authenticated as ChaCha20-Poly1305's AEAD nonce!
    let aad = [ENCRYPTED_MAGIC[0], ENCRYPTED_MAGIC[1], ty, header_peer_id];
    let (nonce, ct) = cipher.encrypt(&aad, plaintext)?;
    let mut out = Vec::with_capacity(ENCRYPTED_HDR_LEN + ct.len());
    out.extend_from_slice(&aad);
    out.extend_from_slice(&nonce.to_le_bytes());
    out.extend_from_slice(&ct);
    Ok(out)
}

impl CoopTransport for LanTransport {
    fn poll(&mut self) -> Vec<TransportEvent> {
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.poll()
    }

    fn send(&mut self, peer: PeerId, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.send(peer, ch, payload)
    }

    fn send_message(&mut self, peer: PeerId, msg: &NetMessage) -> Result<(), TransportError> {
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.send_message(peer, msg)
    }

    fn broadcast(&mut self, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.broadcast(ch, payload)
    }

    fn broadcast_message(&mut self, msg: &NetMessage) -> Result<(), TransportError> {
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.broadcast_message(msg)
    }

    fn kick(&mut self, peer: PeerId, reason: &str, ban: bool) {
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.kick(peer, reason, ban);
    }

    fn peer_ping_ms(&self, peer: PeerId) -> Option<u32> {
        let g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.peer_ping_ms(peer)
    }

    fn peers(&self) -> Vec<PeerInfo> {
        let g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.peers()
    }

    fn mode(&self) -> TransportMode {
        TransportMode::LanUdp
    }

    fn is_host(&self) -> bool {
        self.is_host
    }

    fn shutdown(&mut self) {
        self.stop_pump();
        let mut g = self.core.lock().unwrap_or_else(|e| e.into_inner());
        g.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lutt_protocol::messages::PlayerPose;

    fn lo_any() -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
    }

    fn connect_pair() -> (LanTransport, LanTransport) {
        let mut host = LanTransport::bind_host(LanHostConfig {
            bind_addr: lo_any(),
            enable_beacon: false,
            ..LanHostConfig::default()
        })
        .unwrap();
        let mut client =
            LanTransport::connect(LanClientConfig::new(host.local_addr(), "Guest", 42)).unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            let _ = host.poll();
            let _ = client.poll();
            if host.peers().len() == 2 && client.peers().len() == 1 {
                return (host, client);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("LAN loopback handshake timed out");
    }

    #[test]
    fn unreliable_ch2_drops_stale_out_of_order_packets_and_nat_rebind_updates_addr() {
        let (mut host, mut client) = connect_pair();
        // Freeze background pumps for deterministic white-box injection.
        host.stop_pump();
        client.stop_pump();

        let guest_id = 1u8;
        let orig_addr = host.core.lock().unwrap().peers.get(&guest_id).unwrap().addr;
        let rebind_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 45_555));

        // Build two authenticated Ch2 PlayerPose packets with seq=10 and stale seq=8.
        let make_pose = |x: f32| {
            let (_, frames) = encode_framed_message(&NetMessage::PlayerPose(PlayerPose {
                peer_id: guest_id,
                location_id_hash: 1,
                pos: [x, 0.0, 0.0],
                yaw_i16: 0,
                vel: [0; 3],
                flags: 0,
                aim_pitch_i8: 0,
                flight_sparkle: 0,
            }))
            .unwrap();
            frames.into_iter().next().unwrap()
        };

        let mut body_new = Vec::new();
        body_new.extend_from_slice(&10u32.to_le_bytes());
        body_new.extend_from_slice(&make_pose(10.0));
        let wire_new = encrypt_datagram(
            &mut client
                .core
                .lock()
                .unwrap()
                .peers
                .get_mut(&HOST_PEER_ID)
                .unwrap()
                .cipher,
            pkt_type::UNRELIABLE,
            guest_id,
            &body_new,
        )
        .unwrap();

        let mut body_stale = Vec::new();
        body_stale.extend_from_slice(&8u32.to_le_bytes());
        body_stale.extend_from_slice(&make_pose(8.0));
        let wire_stale = encrypt_datagram(
            &mut client
                .core
                .lock()
                .unwrap()
                .peers
                .get_mut(&HOST_PEER_ID)
                .unwrap()
                .cipher,
            pkt_type::UNRELIABLE,
            guest_id,
            &body_stale,
        )
        .unwrap();

        {
            let mut h = host.core.lock().unwrap();
            // Unauthenticated forged datagram from rogue addr must NOT rebind peer.addr.
            let mut forged = wire_new.clone();
            *forged.last_mut().unwrap() ^= 0xFF;
            h.on_encrypted_datagram(&forged, rebind_addr);
            assert_eq!(h.peers.get(&guest_id).unwrap().addr, orig_addr);

            // Authenticated datagram from new NAT port updates peer.addr + addr_to_peer and delivers seq=10.
            h.on_encrypted_datagram(&wire_new, rebind_addr);
            assert_eq!(h.peers.get(&guest_id).unwrap().addr, rebind_addr);
            assert_eq!(h.addr_to_peer.get(&rebind_addr), Some(&guest_id));
            assert!(!h.addr_to_peer.contains_key(&orig_addr));

            // Stale seq=8 arriving after seq=10 must be dropped on Ch2.
            h.on_encrypted_datagram(&wire_stale, rebind_addr);
        }

        let poses: Vec<f32> = host
            .poll()
            .into_iter()
            .filter_map(|ev| match ev {
                TransportEvent::Packet {
                    msg: NetMessage::PlayerPose(p),
                    ..
                } => Some(p.pos[0]),
                _ => None,
            })
            .collect();
        assert_eq!(poses, vec![10.0]);
        host.shutdown();
        client.shutdown();
    }

    #[test]
    fn host_rejects_spoofed_kicked_message_from_guest() {
        let (mut host, mut client) = connect_pair();
        client
            .send_message(
                HOST_PEER_ID,
                &NetMessage::Kicked {
                    banned: true,
                    reason: "spoofed kick".into(),
                },
            )
            .unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(250) {
            for ev in host.poll() {
                assert!(
                    !matches!(ev, TransportEvent::Kicked { .. }),
                    "Host emitted TransportEvent::Kicked from spoofed guest message!"
                );
                assert!(
                    !matches!(
                        ev,
                        TransportEvent::Packet {
                            msg: NetMessage::Kicked { .. },
                            ..
                        }
                    ),
                    "Host forwarded spoofed NetMessage::Kicked packet!"
                );
            }
            let _ = client.poll();
            thread::sleep(Duration::from_millis(5));
        }
        host.shutdown();
        client.shutdown();
    }
}
