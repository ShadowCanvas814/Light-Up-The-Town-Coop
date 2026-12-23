//! SteamNetworkingSockets v012 transports: `SteamP2pTransport` (SDR) and `SteamDirectIpTransport`.

use crate::framing::{encode_framed_message, InboundChunkRouter};
use crate::steam_callbacks::drain_conn_status_callbacks;
use crate::steam_ffi::types::*;
use crate::steam_ffi::SteamApi;
use crate::types::{CoopTransport, PeerInfo, TransportError, TransportEvent, TransportMode};
use lutt_protocol::messages::NetMessage;
use lutt_protocol::wire::Channel;
use lutt_protocol::{PeerId, HOST_PEER_ID};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_void, CString};
use std::net::SocketAddr;
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PING_POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAX_RECV_BATCH: usize = 64;

/// Tuned SteamNetworkingSockets send buffer size (4 MiB vs GNS 512 KiB default, `GNS#198/#464`).
pub const GNS_SEND_BUFFER_SIZE_BYTES: i32 = 4 * 1024 * 1024;
/// Minimum GNS send rate clamp (512 KiB/s).
pub const GNS_SEND_RATE_MIN_BPS: i32 = 512 * 1024;
/// Maximum GNS send rate clamp (4 MiB/s).
pub const GNS_SEND_RATE_MAX_BPS: i32 = 4 * 1024 * 1024;

/// Bounded per-peer outbound FIFO retry queue cap for `k_EResultLimitExceeded` (8 MiB / 2048 frames).
pub const MAX_PEER_RETRY_QUEUE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PEER_RETRY_QUEUE_FRAMES: usize = 2048;

const RECONNECT_MAX_ATTEMPTS: u32 = 6;
const RECONNECT_BASE_BACKOFF: Duration = Duration::from_millis(150);
const RECONNECT_MAX_BACKOFF: Duration = Duration::from_millis(3000);

struct PendingP2pReconnect {
    host_steam_id: u64,
    host_name: String,
    attempt: u32,
    max_attempts: u32,
    next_retry_at: Option<Instant>,
    base_backoff: Duration,
    max_backoff: Duration,
}

impl PendingP2pReconnect {
    fn new(host_steam_id: u64, host_name: String) -> Self {
        Self {
            host_steam_id,
            host_name,
            attempt: 0,
            max_attempts: RECONNECT_MAX_ATTEMPTS,
            next_retry_at: None,
            base_backoff: RECONNECT_BASE_BACKOFF,
            max_backoff: RECONNECT_MAX_BACKOFF,
        }
    }

    fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(5);
        self.base_backoff
            .saturating_mul(1u32 << shift)
            .min(self.max_backoff)
    }
}

struct SteamPeerEntry {
    peer_id: PeerId,
    conn: HSteamNetConnection,
    steam_id: u64,
    display_name: String,
    zone: String,
    ready: bool,
    connected: bool,
    ping_ms: Option<u32>,
    router: InboundChunkRouter,
    reliable_tx_queue: VecDeque<(Channel, Vec<u8>)>,
    reliable_tx_queued_bytes: usize,
}

struct SteamSocketsCore {
    api: Arc<SteamApi>,
    mode: TransportMode,
    is_host: bool,
    local_steam_id: u64,
    local_name: String,
    local_zone: String,
    max_players: u8,
    listen_socket: HSteamListenSocket,
    poll_group: HSteamNetPollGroup,
    client_conn: HSteamNetConnection,
    peers: HashMap<PeerId, SteamPeerEntry>,
    conn_to_peer: HashMap<HSteamNetConnection, PeerId>,
    banned_steam_ids: HashSet<u64>,
    last_ping_poll: Instant,
    pending_events: Vec<TransportEvent>,
    session_epoch: u64,
    pending_reconnect: Option<PendingP2pReconnect>,
    closed: bool,
}

impl SteamSocketsCore {
    fn apply_gns_tuning_config(api: &SteamApi) -> [SteamNetworkingConfigValueT; 3] {
        unsafe {
            let utils = (api.SteamNetworkingUtils_v004)();
            if !utils.is_null() {
                (api.NetUtils_SetGlobalConfigValueInt32)(
                    utils,
                    net_config::SEND_BUFFER_SIZE,
                    GNS_SEND_BUFFER_SIZE_BYTES,
                );
                (api.NetUtils_SetGlobalConfigValueInt32)(
                    utils,
                    net_config::SEND_RATE_MIN,
                    GNS_SEND_RATE_MIN_BPS,
                );
                (api.NetUtils_SetGlobalConfigValueInt32)(
                    utils,
                    net_config::SEND_RATE_MAX,
                    GNS_SEND_RATE_MAX_BPS,
                );
            }
        }
        [
            SteamNetworkingConfigValueT::int32(
                net_config::SEND_BUFFER_SIZE,
                GNS_SEND_BUFFER_SIZE_BYTES,
            ),
            SteamNetworkingConfigValueT::int32(net_config::SEND_RATE_MIN, GNS_SEND_RATE_MIN_BPS),
            SteamNetworkingConfigValueT::int32(net_config::SEND_RATE_MAX, GNS_SEND_RATE_MAX_BPS),
        ]
    }

    fn new_host_p2p(
        api: Arc<SteamApi>,
        local_steam_id: u64,
        local_name: String,
        max_players: u8,
    ) -> Result<Self, TransportError> {
        let sockets = unsafe { (api.SteamNetworkingSockets_v012)() };
        if sockets.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let opts = Self::apply_gns_tuning_config(&api);
        let listen_socket = unsafe {
            (api.NetSockets_CreateListenSocketP2P)(sockets, 0, opts.len() as i32, opts.as_ptr())
        };
        if listen_socket == INVALID_LISTEN_SOCKET {
            return Err(TransportError::SteamApiError(
                "CreateListenSocketP2P returned invalid socket".into(),
            ));
        }
        let poll_group = unsafe { (api.NetSockets_CreatePollGroup)(sockets) };
        if poll_group == INVALID_POLL_GROUP {
            unsafe { (api.NetSockets_CloseListenSocket)(sockets, listen_socket) };
            return Err(TransportError::SteamApiError(
                "CreatePollGroup returned invalid group".into(),
            ));
        }
        Ok(Self {
            api,
            mode: TransportMode::SteamP2p,
            is_host: true,
            local_steam_id,
            local_name,
            local_zone: String::new(),
            max_players: max_players.clamp(2, 8),
            listen_socket,
            poll_group,
            client_conn: INVALID_NET_CONNECTION,
            peers: HashMap::new(),
            conn_to_peer: HashMap::new(),
            banned_steam_ids: HashSet::new(),
            last_ping_poll: Instant::now(),
            pending_events: Vec::new(),
            session_epoch: 1,
            pending_reconnect: None,
            closed: false,
        })
    }

    fn new_client_p2p(
        api: Arc<SteamApi>,
        local_steam_id: u64,
        local_name: String,
        host_steam_id: u64,
        host_name: String,
    ) -> Result<Self, TransportError> {
        let sockets = unsafe { (api.SteamNetworkingSockets_v012)() };
        if sockets.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let opts = Self::apply_gns_tuning_config(&api);
        let mut ident = SteamNetworkingIdentity::default();
        unsafe {
            (api.Identity_Clear)(&mut ident);
            (api.Identity_SetSteamID64)(&mut ident, host_steam_id);
        }
        let conn = unsafe {
            (api.NetSockets_ConnectP2P)(sockets, &ident, 0, opts.len() as i32, opts.as_ptr())
        };
        if conn == INVALID_NET_CONNECTION {
            return Err(TransportError::SteamApiError(
                "ConnectP2P returned invalid handle".into(),
            ));
        }
        let mut core = Self {
            api,
            mode: TransportMode::SteamP2p,
            is_host: false,
            local_steam_id,
            local_name,
            local_zone: String::new(),
            max_players: 8,
            listen_socket: INVALID_LISTEN_SOCKET,
            poll_group: INVALID_POLL_GROUP,
            client_conn: conn,
            peers: HashMap::new(),
            conn_to_peer: HashMap::new(),
            banned_steam_ids: HashSet::new(),
            last_ping_poll: Instant::now(),
            pending_events: Vec::new(),
            session_epoch: 1,
            pending_reconnect: None,
            closed: false,
        };
        core.insert_host_client_entry(conn, host_steam_id, host_name);
        Ok(core)
    }

    fn apply_direct_ip_no_auth_config(api: &SteamApi) -> [SteamNetworkingConfigValueT; 5] {
        let gns = Self::apply_gns_tuning_config(api);
        unsafe {
            let utils = (api.SteamNetworkingUtils_v004)();
            if !utils.is_null() {
                (api.NetUtils_SetGlobalConfigValueInt32)(
                    utils,
                    net_config::IP_ALLOW_WITHOUT_AUTH,
                    1,
                );
                (api.NetUtils_SetGlobalConfigValueInt32)(
                    utils,
                    net_config::IP_LOCALHOST_ALLOW_WITHOUT_AUTH,
                    1,
                );
            }
        }
        [
            SteamNetworkingConfigValueT::int32(net_config::IP_ALLOW_WITHOUT_AUTH, 1),
            SteamNetworkingConfigValueT::int32(net_config::IP_LOCALHOST_ALLOW_WITHOUT_AUTH, 1),
            gns[0],
            gns[1],
            gns[2],
        ]
    }

    fn new_host_direct_ip(
        api: Arc<SteamApi>,
        bind_addr: SocketAddr,
        local_steam_id: u64,
        local_name: String,
        max_players: u8,
    ) -> Result<Self, TransportError> {
        let sockets = unsafe { (api.SteamNetworkingSockets_v012)() };
        if sockets.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let opts = Self::apply_direct_ip_no_auth_config(&api);
        let ip = SteamNetworkingIPAddr::from_socket_addr(bind_addr);
        let listen_socket = unsafe {
            (api.NetSockets_CreateListenSocketIP)(sockets, &ip, opts.len() as i32, opts.as_ptr())
        };
        if listen_socket == INVALID_LISTEN_SOCKET {
            return Err(TransportError::SteamApiError(
                "CreateListenSocketIP returned invalid socket".into(),
            ));
        }
        let poll_group = unsafe { (api.NetSockets_CreatePollGroup)(sockets) };
        if poll_group == INVALID_POLL_GROUP {
            unsafe { (api.NetSockets_CloseListenSocket)(sockets, listen_socket) };
            return Err(TransportError::SteamApiError(
                "CreatePollGroup returned invalid group".into(),
            ));
        }
        Ok(Self {
            api,
            mode: TransportMode::SteamDirectIp,
            is_host: true,
            local_steam_id,
            local_name,
            local_zone: String::new(),
            max_players: max_players.clamp(2, 8),
            listen_socket,
            poll_group,
            client_conn: INVALID_NET_CONNECTION,
            peers: HashMap::new(),
            conn_to_peer: HashMap::new(),
            banned_steam_ids: HashSet::new(),
            last_ping_poll: Instant::now(),
            pending_events: Vec::new(),
            session_epoch: 1,
            pending_reconnect: None,
            closed: false,
        })
    }

    fn new_client_direct_ip(
        api: Arc<SteamApi>,
        remote_addr: SocketAddr,
        local_steam_id: u64,
        local_name: String,
    ) -> Result<Self, TransportError> {
        let sockets = unsafe { (api.SteamNetworkingSockets_v012)() };
        if sockets.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let opts = Self::apply_direct_ip_no_auth_config(&api);
        let ip = SteamNetworkingIPAddr::from_socket_addr(remote_addr);
        let conn = unsafe {
            (api.NetSockets_ConnectByIPAddress)(sockets, &ip, opts.len() as i32, opts.as_ptr())
        };
        if conn == INVALID_NET_CONNECTION {
            return Err(TransportError::SteamApiError(
                "ConnectByIPAddress returned invalid handle".into(),
            ));
        }
        let mut core = Self {
            api,
            mode: TransportMode::SteamDirectIp,
            is_host: false,
            local_steam_id,
            local_name,
            local_zone: String::new(),
            max_players: 8,
            listen_socket: INVALID_LISTEN_SOCKET,
            poll_group: INVALID_POLL_GROUP,
            client_conn: conn,
            peers: HashMap::new(),
            conn_to_peer: HashMap::new(),
            banned_steam_ids: HashSet::new(),
            last_ping_poll: Instant::now(),
            pending_events: Vec::new(),
            session_epoch: 1,
            pending_reconnect: None,
            closed: false,
        };
        core.insert_host_client_entry(conn, 0, format!("{remote_addr}"));
        Ok(core)
    }

    fn insert_host_client_entry(
        &mut self,
        conn: HSteamNetConnection,
        host_steam_id: u64,
        host_name: String,
    ) {
        self.conn_to_peer.insert(conn, HOST_PEER_ID);
        self.peers.insert(
            HOST_PEER_ID,
            SteamPeerEntry {
                peer_id: HOST_PEER_ID,
                conn,
                steam_id: host_steam_id,
                display_name: host_name,
                zone: String::new(),
                ready: true,
                connected: false,
                ping_ms: None,
                router: InboundChunkRouter::new(),
                reliable_tx_queue: VecDeque::new(),
                reliable_tx_queued_bytes: 0,
            },
        );
    }

    /// Closes every active connection, listen socket, and poll group handle, then drains
    /// stale connection-status callbacks so retired handles never contaminate the next epoch.
    fn close_all_handles_and_drain_callbacks(&mut self, sockets: *mut c_void) {
        let mut closed_conns: HashSet<HSteamNetConnection> = HashSet::new();
        for (_, p) in self.peers.drain() {
            if p.conn != INVALID_NET_CONNECTION && closed_conns.insert(p.conn) {
                unsafe {
                    (self.api.NetSockets_CloseConnection)(
                        sockets,
                        p.conn,
                        close_reason::NORMAL,
                        ptr::null(),
                        false,
                    );
                }
            }
        }
        if self.client_conn != INVALID_NET_CONNECTION && closed_conns.insert(self.client_conn) {
            unsafe {
                (self.api.NetSockets_CloseConnection)(
                    sockets,
                    self.client_conn,
                    close_reason::NORMAL,
                    ptr::null(),
                    false,
                );
            }
        }
        self.client_conn = INVALID_NET_CONNECTION;
        if self.listen_socket != INVALID_LISTEN_SOCKET {
            unsafe { (self.api.NetSockets_CloseListenSocket)(sockets, self.listen_socket) };
            self.listen_socket = INVALID_LISTEN_SOCKET;
        }
        if self.poll_group != INVALID_POLL_GROUP {
            unsafe { (self.api.NetSockets_DestroyPollGroup)(sockets, self.poll_group) };
            self.poll_group = INVALID_POLL_GROUP;
        }
        self.conn_to_peer.clear();
        self.pending_reconnect = None;
        unsafe { (self.api.NetSockets_RunCallbacks)(sockets) };
        let _ = drain_conn_status_callbacks();
    }

    fn promote_to_p2p_host(&mut self) -> Result<(), TransportError> {
        let sockets = unsafe { (self.api.SteamNetworkingSockets_v012)() };
        if sockets.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        self.close_all_handles_and_drain_callbacks(sockets);
        self.session_epoch = self.session_epoch.saturating_add(1);

        let opts = Self::apply_gns_tuning_config(&self.api);
        let listen_socket = unsafe {
            (self.api.NetSockets_CreateListenSocketP2P)(
                sockets,
                0,
                opts.len() as i32,
                opts.as_ptr(),
            )
        };
        if listen_socket == INVALID_LISTEN_SOCKET {
            return Err(TransportError::SteamApiError(
                "Host migration CreateListenSocketP2P failed".into(),
            ));
        }
        let poll_group = unsafe { (self.api.NetSockets_CreatePollGroup)(sockets) };
        if poll_group == INVALID_POLL_GROUP {
            unsafe { (self.api.NetSockets_CloseListenSocket)(sockets, listen_socket) };
            return Err(TransportError::SteamApiError(
                "Host migration CreatePollGroup failed".into(),
            ));
        }
        self.is_host = true;
        self.listen_socket = listen_socket;
        self.poll_group = poll_group;
        self.closed = false;
        Ok(())
    }

    fn attempt_p2p_reconnect(&mut self, sockets: *mut c_void) -> Result<(), TransportError> {
        let (host_steam_id, host_name) = match self.pending_reconnect.as_mut() {
            Some(r) => {
                r.attempt = r.attempt.saturating_add(1);
                r.next_retry_at = None;
                (r.host_steam_id, r.host_name.clone())
            }
            None => return Ok(()),
        };
        let opts = Self::apply_gns_tuning_config(&self.api);
        let mut ident = SteamNetworkingIdentity::default();
        unsafe {
            (self.api.Identity_Clear)(&mut ident);
            (self.api.Identity_SetSteamID64)(&mut ident, host_steam_id);
        }
        let conn = unsafe {
            (self.api.NetSockets_ConnectP2P)(sockets, &ident, 0, opts.len() as i32, opts.as_ptr())
        };
        if conn == INVALID_NET_CONNECTION {
            if let Some(r) = self.pending_reconnect.as_mut() {
                if r.attempt < r.max_attempts {
                    let delay = r.backoff_for_attempt(r.attempt);
                    r.next_retry_at = Some(Instant::now() + delay);
                    return Ok(());
                }
            }
            self.pending_reconnect = None;
            return Err(TransportError::SteamApiError(
                "Host migration ConnectP2P failed after max retries".into(),
            ));
        }
        self.client_conn = conn;
        self.insert_host_client_entry(conn, host_steam_id, host_name);
        Ok(())
    }

    fn tick_pending_reconnect(&mut self, sockets: *mut c_void) {
        let due = self
            .pending_reconnect
            .as_ref()
            .and_then(|r| r.next_retry_at)
            .map(|t| Instant::now() >= t)
            .unwrap_or(false);
        if !due {
            return;
        }
        if let Err(e) = self.attempt_p2p_reconnect(sockets) {
            self.pending_events.push(TransportEvent::Error(e.to_string()));
        }
    }

    fn reconnect_to_p2p_host(
        &mut self,
        new_host_steam_id: u64,
        host_name: String,
    ) -> Result<(), TransportError> {
        let sockets = unsafe { (self.api.SteamNetworkingSockets_v012)() };
        if sockets.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        self.close_all_handles_and_drain_callbacks(sockets);
        self.session_epoch = self.session_epoch.saturating_add(1);
        self.is_host = false;
        self.closed = false;
        self.pending_reconnect = Some(PendingP2pReconnect::new(new_host_steam_id, host_name));
        self.attempt_p2p_reconnect(sockets)
    }

    fn resolve_friend_name(&self, steam_id: u64) -> String {
        if steam_id == 0 {
            return String::new();
        }
        unsafe {
            let friends = (self.api.SteamFriends_v017)();
            if friends.is_null() {
                format!("Steam_{steam_id}")
            } else {
                let s = SteamApi::cstr_to_string((self.api.Friends_GetFriendPersonaName)(
                    friends, steam_id,
                ));
                if s.is_empty() {
                    format!("Steam_{steam_id}")
                } else {
                    s
                }
            }
        }
    }

    fn handle_conn_status(&mut self, sockets: *mut c_void, cb: SteamNetConnectionStatusChangedCallbackT) {
        let h_conn = cb.m_h_conn;
        let state = cb.m_info.m_e_state;
        let remote_steam_id = unsafe {
            (self.api.Identity_GetSteamID64)(&cb.m_info.m_identity_remote)
        };

        match state {
            conn_state::CONNECTING if self.is_host && cb.m_info.m_h_listen_socket == self.listen_socket => {
                if remote_steam_id != 0 && self.banned_steam_ids.contains(&remote_steam_id) {
                    let msg = CString::new("Banned").unwrap();
                    unsafe {
                        (self.api.NetSockets_CloseConnection)(
                            sockets,
                            h_conn,
                            close_reason::BANNED,
                            msg.as_ptr(),
                            false,
                        );
                    }
                    return;
                }
                if self.peers.len() + 1 >= self.max_players as usize {
                    let msg = CString::new("Session full").unwrap();
                    unsafe {
                        (self.api.NetSockets_CloseConnection)(
                            sockets,
                            h_conn,
                            close_reason::SESSION_FULL,
                            msg.as_ptr(),
                            false,
                        );
                    }
                    return;
                }
                let Some(peer_id) = (1..self.max_players).find(|id| !self.peers.contains_key(id)) else {
                    return;
                };
                let accept_res = unsafe { (self.api.NetSockets_AcceptConnection)(sockets, h_conn) };
                if accept_res != 1 {
                    unsafe {
                        (self.api.NetSockets_CloseConnection)(sockets, h_conn, 0, ptr::null(), false);
                    }
                    return;
                }
                unsafe {
                    (self.api.NetSockets_SetConnectionPollGroup)(sockets, h_conn, self.poll_group);
                }
                let display_name = self.resolve_friend_name(remote_steam_id);
                self.conn_to_peer.insert(h_conn, peer_id);
                self.peers.insert(
                    peer_id,
                    SteamPeerEntry {
                        peer_id,
                        conn: h_conn,
                        steam_id: remote_steam_id,
                        display_name,
                        zone: String::new(),
                        ready: false,
                        connected: false,
                        ping_ms: None,
                        router: InboundChunkRouter::new(),
                        reliable_tx_queue: VecDeque::new(),
                        reliable_tx_queued_bytes: 0,
                    },
                );
            }
            conn_state::CONNECTED => {
                if let Some(&pid) = self.conn_to_peer.get(&h_conn) {
                    if !self.is_host && h_conn == self.client_conn {
                        self.pending_reconnect = None;
                    }
                    if let Some(p) = self.peers.get_mut(&pid) {
                        if !p.connected {
                            p.connected = true;
                            if p.steam_id == 0 && remote_steam_id != 0 {
                                p.steam_id = remote_steam_id;
                            }
                            self.pending_events.push(TransportEvent::PeerConnected {
                                peer_id: p.peer_id,
                                steam_id: p.steam_id,
                                display_name: p.display_name.clone(),
                            });
                        }
                    }
                }
            }
            conn_state::CLOSED_BY_PEER | conn_state::PROBLEM_DETECTED_LOCALLY => {
                let is_known = h_conn == self.client_conn || self.conn_to_peer.contains_key(&h_conn);
                if !is_known {
                    return;
                }
                unsafe {
                    (self.api.NetSockets_CloseConnection)(sockets, h_conn, 0, ptr::null(), false);
                }
                let was_client_conn = h_conn == self.client_conn;
                if was_client_conn {
                    self.client_conn = INVALID_NET_CONNECTION;
                }
                if let Some(pid) = self.conn_to_peer.remove(&h_conn) {
                    if let Some(p) = self.peers.remove(&pid) {
                        let is_kick_or_ban = cb.m_info.m_e_end_reason == close_reason::KICKED
                            || cb.m_info.m_e_end_reason == close_reason::BANNED;
                        // If a migrated guest races ahead of the new host's CreateListenSocketP2P,
                        // retry ConnectP2P with bounded exponential backoff instead of bailing out.
                        if !self.is_host && was_client_conn && !p.connected && !is_kick_or_ban {
                            if let Some(r) = self.pending_reconnect.as_mut() {
                                if r.attempt < r.max_attempts {
                                    let delay = r.backoff_for_attempt(r.attempt);
                                    r.next_retry_at = Some(Instant::now() + delay);
                                    return;
                                }
                            }
                            self.pending_reconnect = None;
                        }
                        let reason = c_bytes_to_string(&cb.m_info.m_sz_end_debug);
                        let reason = if reason.is_empty() {
                            format!("Connection ended ({})", cb.m_info.m_e_end_reason)
                        } else {
                            reason
                        };
                        if !self.is_host && is_kick_or_ban {
                            self.pending_events.push(TransportEvent::Kicked {
                                banned: cb.m_info.m_e_end_reason == close_reason::BANNED,
                                reason: reason.clone(),
                            });
                        }
                        self.pending_events.push(TransportEvent::PeerDisconnected {
                            peer_id: p.peer_id,
                            steam_id: p.steam_id,
                            reason,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn drain_messages(&mut self, sockets: *mut c_void) {
        let mut msgs: [*mut SteamNetworkingMessageT; MAX_RECV_BATCH] =
            [ptr::null_mut(); MAX_RECV_BATCH];
        loop {
            let count = unsafe {
                if self.is_host {
                    if self.poll_group == INVALID_POLL_GROUP {
                        0
                    } else {
                        (self.api.NetSockets_ReceiveMessagesOnPollGroup)(
                            sockets,
                            self.poll_group,
                            msgs.as_mut_ptr(),
                            MAX_RECV_BATCH as i32,
                        )
                    }
                } else if self.client_conn == INVALID_NET_CONNECTION {
                    0
                } else {
                    (self.api.NetSockets_ReceiveMessagesOnConnection)(
                        sockets,
                        self.client_conn,
                        msgs.as_mut_ptr(),
                        MAX_RECV_BATCH as i32,
                    )
                }
            };
            if count <= 0 {
                break;
            }
            for &msg_ptr in &msgs[..(count as usize).min(MAX_RECV_BATCH)] {
                if msg_ptr.is_null() {
                    continue;
                }
                let (conn, bytes) = unsafe {
                    let m = &*msg_ptr;
                    let slice = if m.m_p_data.is_null() || m.m_cb_size <= 0 {
                        &[]
                    } else {
                        std::slice::from_raw_parts(m.m_p_data as *const u8, m.m_cb_size as usize)
                    };
                    let owned = slice.to_vec();
                    let conn = m.m_conn;
                    if let Some(release_fn) = m.m_pfn_release {
                        release_fn(msg_ptr);
                    } else {
                        (self.api.Message_Release)(msg_ptr);
                    }
                    (conn, owned)
                };
                if let Some(&pid) = self.conn_to_peer.get(&conn) {
                    if let Some(peer) = self.peers.get_mut(&pid) {
                        match peer.router.push_frame(&bytes) {
                            Ok(Some((channel, msg))) => {
                                if let NetMessage::Kicked { banned, reason } = &msg {
                                    // Reject spoofed Kicked packets on Host or from non-host peers.
                                    if self.is_host || pid != HOST_PEER_ID {
                                        continue;
                                    }
                                    self.pending_events.push(TransportEvent::Kicked {
                                        banned: *banned,
                                        reason: reason.clone(),
                                    });
                                }
                                self.pending_events.push(TransportEvent::Packet {
                                    from: pid,
                                    channel,
                                    msg,
                                });
                            }
                            Ok(None) => {}
                            Err(e) => {
                                self.pending_events.push(TransportEvent::Error(format!(
                                    "Steam decode error from peer {pid}: {e}"
                                )));
                            }
                        }
                    }
                }
            }
            if (count as usize) < MAX_RECV_BATCH {
                break;
            }
        }
    }

    fn poll_pings(&mut self, sockets: *mut c_void) {
        if self.last_ping_poll.elapsed() < PING_POLL_INTERVAL {
            return;
        }
        self.last_ping_poll = Instant::now();
        for peer in self.peers.values_mut() {
            if !peer.connected {
                continue;
            }
            let mut rt = SteamNetConnectionRealTimeStatusT::default();
            let res = unsafe {
                (self.api.NetSockets_GetConnectionRealTimeStatus)(
                    sockets,
                    peer.conn,
                    &mut rt,
                    0,
                    ptr::null_mut(),
                )
            };
            if res == 1 && rt.m_n_ping >= 0 {
                peer.ping_ms = Some(rt.m_n_ping as u32);
            }
        }
    }
    fn send_raw_once(
        api: &SteamApi,
        sockets: *mut c_void,
        conn: HSteamNetConnection,
        ch: Channel,
        payload: &[u8],
    ) -> i32 {
        let mut msg_num: i64 = 0;
        unsafe {
            (api.NetSockets_SendMessageToConnection)(
                sockets,
                conn,
                payload.as_ptr() as *const c_void,
                payload.len() as u32,
                ch.steam_send_flags(),
                &mut msg_num,
            )
        }
    }

    fn flush_peer_tx_queue(
        api: &SteamApi,
        sockets: *mut c_void,
        peer: &mut SteamPeerEntry,
    ) -> Result<(), i32> {
        while let Some((ch, payload)) = peer.reliable_tx_queue.front() {
            let res = Self::send_raw_once(api, sockets, peer.conn, *ch, payload);
            if res == eresult::OK {
                if let Some((_, sent)) = peer.reliable_tx_queue.pop_front() {
                    peer.reliable_tx_queued_bytes =
                        peer.reliable_tx_queued_bytes.saturating_sub(sent.len());
                }
            } else if res == eresult::LIMIT_EXCEEDED {
                // Keep head in place to preserve strict reliable FIFO order.
                break;
            } else {
                return Err(res);
            }
        }
        Ok(())
    }

    fn flush_all_peer_tx_queues(&mut self, sockets: *mut c_void) {
        let mut errs = Vec::new();
        for (&pid, peer) in self.peers.iter_mut() {
            if peer.reliable_tx_queue.is_empty() {
                continue;
            }
            if let Err(code) = Self::flush_peer_tx_queue(&self.api, sockets, peer) {
                errs.push((pid, code));
            }
        }
        for (pid, code) in errs {
            self.pending_events.push(TransportEvent::Error(format!(
                "Steam reliable retry flush for peer {pid} returned EResult({code})"
            )));
        }
    }

    fn send_frames(
        &mut self,
        peer_id: PeerId,
        ch: Channel,
        frames: &[Vec<u8>],
    ) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::NotConnected);
        }
        let sockets = unsafe { (self.api.SteamNetworkingSockets_v012)() };
        if sockets.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let is_reliable = ch != Channel::UnreliableNoDelay;
        if is_reliable {
            let peer = self
                .peers
                .get_mut(&peer_id)
                .ok_or(TransportError::PeerNotFound(peer_id))?;
            if !peer.reliable_tx_queue.is_empty() {
                let _ = Self::flush_peer_tx_queue(&self.api, sockets, peer);
            }
            let total_bytes: usize = frames.iter().map(Vec::len).sum();
            if peer.reliable_tx_queue.len().saturating_add(frames.len())
                > MAX_PEER_RETRY_QUEUE_FRAMES
                || peer.reliable_tx_queued_bytes.saturating_add(total_bytes)
                    > MAX_PEER_RETRY_QUEUE_BYTES
            {
                return Err(TransportError::SteamApiError(format!(
                    "peer {peer_id} outbound reliable retry queue full ({} frames, {} bytes)",
                    peer.reliable_tx_queue.len(),
                    peer.reliable_tx_queued_bytes
                )));
            }
        }
        for frame in frames {
            self.send(peer_id, ch, frame)?;
        }
        Ok(())
    }
}

impl CoopTransport for SteamSocketsCore {
    fn poll(&mut self) -> Vec<TransportEvent> {
        if self.closed {
            return std::mem::take(&mut self.pending_events);
        }
        let sockets = unsafe { (self.api.SteamNetworkingSockets_v012)() };
        if !sockets.is_null() {
            unsafe { (self.api.NetSockets_RunCallbacks)(sockets) };
            for cb in drain_conn_status_callbacks() {
                self.handle_conn_status(sockets, cb);
            }
            self.tick_pending_reconnect(sockets);
            self.flush_all_peer_tx_queues(sockets);
            self.drain_messages(sockets);
            self.poll_pings(sockets);
        }
        std::mem::take(&mut self.pending_events)
    }

    fn send(&mut self, peer: PeerId, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::NotConnected);
        }
        let sockets = unsafe { (self.api.SteamNetworkingSockets_v012)() };
        if sockets.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let entry = self
            .peers
            .get_mut(&peer)
            .ok_or(TransportError::PeerNotFound(peer))?;

        if ch == Channel::UnreliableNoDelay {
            let res = Self::send_raw_once(&self.api, sockets, entry.conn, ch, payload);
            return if res == eresult::OK || res == eresult::LIMIT_EXCEEDED {
                Ok(())
            } else {
                Err(TransportError::SteamApiError(format!(
                    "SendMessageToConnection returned EResult({res})"
                )))
            };
        }

        // Reliable channels: drain any queued backpressured frames first so FIFO order is strict.
        if !entry.reliable_tx_queue.is_empty() {
            if let Err(code) = Self::flush_peer_tx_queue(&self.api, sockets, entry) {
                return Err(TransportError::SteamApiError(format!(
                    "SendMessageToConnection returned EResult({code})"
                )));
            }
            if !entry.reliable_tx_queue.is_empty() {
                if entry.reliable_tx_queue.len() >= MAX_PEER_RETRY_QUEUE_FRAMES
                    || entry
                        .reliable_tx_queued_bytes
                        .saturating_add(payload.len())
                        > MAX_PEER_RETRY_QUEUE_BYTES
                {
                    return Err(TransportError::SteamApiError(format!(
                        "peer {peer} outbound reliable retry queue full"
                    )));
                }
                entry.reliable_tx_queued_bytes = entry
                    .reliable_tx_queued_bytes
                    .saturating_add(payload.len());
                entry.reliable_tx_queue.push_back((ch, payload.to_vec()));
                return Ok(());
            }
        }

        let res = Self::send_raw_once(&self.api, sockets, entry.conn, ch, payload);
        if res == eresult::OK {
            Ok(())
        } else if res == eresult::LIMIT_EXCEEDED {
            if entry.reliable_tx_queue.len() >= MAX_PEER_RETRY_QUEUE_FRAMES
                || entry
                    .reliable_tx_queued_bytes
                    .saturating_add(payload.len())
                    > MAX_PEER_RETRY_QUEUE_BYTES
            {
                return Err(TransportError::SteamApiError(format!(
                    "peer {peer} outbound reliable retry queue full on EResult(25)"
                )));
            }
            entry.reliable_tx_queued_bytes = entry
                .reliable_tx_queued_bytes
                .saturating_add(payload.len());
            entry.reliable_tx_queue.push_back((ch, payload.to_vec()));
            Ok(())
        } else {
            Err(TransportError::SteamApiError(format!(
                "SendMessageToConnection returned EResult({res})"
            )))
        }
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
            .filter(|(_, p)| p.connected)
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
            .filter(|(_, p)| p.connected)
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
        let _ = self.send_message(
            peer,
            &NetMessage::Kicked {
                banned: ban,
                reason: reason.to_string(),
            },
        );
        let Some(p) = self.peers.remove(&peer) else {
            return;
        };
        self.conn_to_peer.remove(&p.conn);
        if ban && p.steam_id != 0 {
            self.banned_steam_ids.insert(p.steam_id);
        }
        let sockets = unsafe { (self.api.SteamNetworkingSockets_v012)() };
        if !sockets.is_null() {
            let c_reason = CString::new(reason).unwrap_or_else(|_| CString::new("Kicked").unwrap());
            let code = if ban {
                close_reason::BANNED
            } else {
                close_reason::KICKED
            };
            unsafe {
                (self.api.NetSockets_FlushMessagesOnConnection)(sockets, p.conn);
                (self.api.NetSockets_CloseConnection)(sockets, p.conn, code, c_reason.as_ptr(), true);
            }
        }
        self.pending_events.push(TransportEvent::PeerDisconnected {
            peer_id: p.peer_id,
            steam_id: p.steam_id,
            reason: reason.to_string(),
        });
    }

    fn peer_ping_ms(&self, peer: PeerId) -> Option<u32> {
        self.peers.get(&peer).and_then(|p| p.ping_ms)
    }

    fn peers(&self) -> Vec<PeerInfo> {
        let mut out = Vec::with_capacity(self.peers.len() + usize::from(self.is_host));
        if self.is_host {
            out.push(PeerInfo {
                peer_id: HOST_PEER_ID,
                steam_id: self.local_steam_id,
                display_name: self.local_name.clone(),
                is_host: true,
                ping_ms: Some(0),
                zone: self.local_zone.clone(),
                ready: true,
            });
        }
        let mut remote: Vec<&SteamPeerEntry> = self.peers.values().filter(|p| p.connected).collect();
        remote.sort_by_key(|p| p.peer_id);
        for p in remote {
            out.push(PeerInfo {
                peer_id: p.peer_id,
                steam_id: p.steam_id,
                display_name: p.display_name.clone(),
                is_host: p.peer_id == HOST_PEER_ID,
                ping_ms: p.ping_ms,
                zone: p.zone.clone(),
                ready: p.ready,
            });
        }
        out
    }

    fn mode(&self) -> TransportMode {
        self.mode
    }

    fn is_host(&self) -> bool {
        self.is_host
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let sockets = unsafe { (self.api.SteamNetworkingSockets_v012)() };
        if !sockets.is_null() {
            self.close_all_handles_and_drain_callbacks(sockets);
        } else {
            self.peers.clear();
            self.conn_to_peer.clear();
            self.pending_reconnect = None;
            self.client_conn = INVALID_NET_CONNECTION;
            self.listen_socket = INVALID_LISTEN_SOCKET;
            self.poll_group = INVALID_POLL_GROUP;
        }
    }
}

impl Drop for SteamSocketsCore {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Steam Datagram Relay P2P transport (`CreateListenSocketP2P` / `ConnectP2P`).
pub struct SteamP2pTransport {
    core: SteamSocketsCore,
}

impl SteamP2pTransport {
    pub fn host(
        api: Arc<SteamApi>,
        local_steam_id: u64,
        local_name: impl Into<String>,
        max_players: u8,
    ) -> Result<Self, TransportError> {
        Ok(Self {
            core: SteamSocketsCore::new_host_p2p(api, local_steam_id, local_name.into(), max_players)?,
        })
    }

    pub fn client(
        api: Arc<SteamApi>,
        local_steam_id: u64,
        local_name: impl Into<String>,
        host_steam_id: u64,
        host_name: impl Into<String>,
    ) -> Result<Self, TransportError> {
        Ok(Self {
            core: SteamSocketsCore::new_client_p2p(
                api,
                local_steam_id,
                local_name.into(),
                host_steam_id,
                host_name.into(),
            )?,
        })
    }

    /// Promotes this peer to P2P host following Steam Lobby ownership migration.
    pub fn promote_to_host(&mut self) -> Result<(), TransportError> {
        self.core.promote_to_p2p_host()
    }

    /// Reconnects P2P client socket to the new migrated lobby owner with bounded exponential-backoff retries.
    pub fn reconnect_to_host(
        &mut self,
        new_host_steam_id: u64,
        host_name: impl Into<String>,
    ) -> Result<(), TransportError> {
        self.core.reconnect_to_p2p_host(new_host_steam_id, host_name.into())
    }

    /// Monotonic session epoch bumped on every host migration (`promote_to_host` / `reconnect_to_host`).
    pub fn session_epoch(&self) -> u64 {
        self.core.session_epoch
    }

    /// Current backpressured reliable frames queued for `peer` awaiting GNS send buffer space.
    pub fn queued_retry_frames(&self, peer: PeerId) -> usize {
        self.core
            .peers
            .get(&peer)
            .map(|p| p.reliable_tx_queue.len())
            .unwrap_or(0)
    }

    /// Current backpressured reliable bytes queued for `peer` awaiting GNS send buffer space.
    pub fn queued_retry_bytes(&self, peer: PeerId) -> usize {
        self.core
            .peers
            .get(&peer)
            .map(|p| p.reliable_tx_queued_bytes)
            .unwrap_or(0)
    }
}

/// Steam Direct-IP transport (`CreateListenSocketIP` / `ConnectByIPAddress` with `IP_AllowWithoutAuth=1`).
pub struct SteamDirectIpTransport {
    core: SteamSocketsCore,
}

impl SteamDirectIpTransport {
    pub fn host(
        api: Arc<SteamApi>,
        bind_addr: SocketAddr,
        local_steam_id: u64,
        local_name: impl Into<String>,
        max_players: u8,
    ) -> Result<Self, TransportError> {
        Ok(Self {
            core: SteamSocketsCore::new_host_direct_ip(
                api,
                bind_addr,
                local_steam_id,
                local_name.into(),
                max_players,
            )?,
        })
    }

    pub fn client(
        api: Arc<SteamApi>,
        remote_addr: SocketAddr,
        local_steam_id: u64,
        local_name: impl Into<String>,
    ) -> Result<Self, TransportError> {
        Ok(Self {
            core: SteamSocketsCore::new_client_direct_ip(
                api,
                remote_addr,
                local_steam_id,
                local_name.into(),
            )?,
        })
    }
}

macro_rules! forward_coop_transport {
    ($wrapper:ty) => {
        impl CoopTransport for $wrapper {
            fn poll(&mut self) -> Vec<TransportEvent> {
                self.core.poll()
            }
            fn send(&mut self, peer: PeerId, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
                self.core.send(peer, ch, payload)
            }
            fn send_message(&mut self, peer: PeerId, msg: &NetMessage) -> Result<(), TransportError> {
                self.core.send_message(peer, msg)
            }
            fn broadcast(&mut self, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
                self.core.broadcast(ch, payload)
            }
            fn broadcast_message(&mut self, msg: &NetMessage) -> Result<(), TransportError> {
                self.core.broadcast_message(msg)
            }
            fn kick(&mut self, peer: PeerId, reason: &str, ban: bool) {
                self.core.kick(peer, reason, ban)
            }
            fn peer_ping_ms(&self, peer: PeerId) -> Option<u32> {
                self.core.peer_ping_ms(peer)
            }
            fn peers(&self) -> Vec<PeerInfo> {
                self.core.peers()
            }
            fn mode(&self) -> TransportMode {
                self.core.mode()
            }
            fn is_host(&self) -> bool {
                self.core.is_host()
            }
            fn shutdown(&mut self) {
                self.core.shutdown()
            }
        }
    };
}

forward_coop_transport!(SteamP2pTransport);
forward_coop_transport!(SteamDirectIpTransport);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steam_callbacks::on_conn_status_changed;
    use std::ffi::c_char;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::{Mutex, OnceLock};

    struct MockSteamState {
        next_listen: HSteamListenSocket,
        next_poll_group: HSteamNetPollGroup,
        next_conn: HSteamNetConnection,
        global_configs: Vec<(i32, i32)>,
        socket_opts: Vec<(i32, i32)>,
        closed_conns: Vec<HSteamNetConnection>,
        closed_listen_sockets: Vec<HSteamListenSocket>,
        destroyed_poll_groups: Vec<HSteamNetPollGroup>,
        /// Per-connection remaining `k_EResultLimitExceeded` (25) responses before returning OK (1).
        limit_exceeded_remaining: HashMap<HSteamNetConnection, usize>,
        /// If true for a connection, always return `k_EResultLimitExceeded` (25).
        permanent_limit_exceeded: HashSet<HSteamNetConnection>,
        /// Captured frames sent per connection in exact call order (only those that returned OK).
        sent_by_conn: HashMap<HSteamNetConnection, Vec<(i32, Vec<u8>)>>,
        /// Number of `ConnectP2P` calls that should synchronously fail with `INVALID_NET_CONNECTION`.
        connect_p2p_sync_failures: usize,
        connect_p2p_calls: usize,
        /// Outbound mock messages waiting to be delivered via `ReceiveMessages*`.
        inbound_msgs: VecDeque<(HSteamNetConnection, Vec<u8>)>,
        released_msgs: usize,
    }

    impl Default for MockSteamState {
        fn default() -> Self {
            Self {
                next_listen: 100,
                next_poll_group: 200,
                next_conn: 1000,
                global_configs: Vec::new(),
                socket_opts: Vec::new(),
                closed_conns: Vec::new(),
                closed_listen_sockets: Vec::new(),
                destroyed_poll_groups: Vec::new(),
                limit_exceeded_remaining: HashMap::new(),
                permanent_limit_exceeded: HashSet::new(),
                sent_by_conn: HashMap::new(),
                connect_p2p_sync_failures: 0,
                connect_p2p_calls: 0,
                inbound_msgs: VecDeque::new(),
                released_msgs: 0,
            }
        }
    }

    static TEST_SERIAL: OnceLock<Mutex<()>> = OnceLock::new();
    static MOCK_STATE: OnceLock<Mutex<MockSteamState>> = OnceLock::new();

    fn mock_state() -> &'static Mutex<MockSteamState> {
        MOCK_STATE.get_or_init(|| Mutex::new(MockSteamState::default()))
    }

    fn reset_mock() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_SERIAL
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = drain_conn_status_callbacks();
        *mock_state().lock().unwrap_or_else(|e| e.into_inner()) = MockSteamState::default();
        guard
    }

    static DUMMY_IFACE: usize = 0x1234;
    static EMPTY_CSTR: &[u8] = b"\0";

    unsafe extern "C" fn mock_get_hsteam_user() -> HSteamUser { 1 }
    unsafe extern "C" fn mock_reg_cb(_: *mut CCallbackBase, _: i32) {}
    unsafe extern "C" fn mock_unreg_cb(_: *mut CCallbackBase) {}
    unsafe extern "C" fn mock_iface() -> *mut c_void { &DUMMY_IFACE as *const usize as *mut c_void }
    unsafe extern "C" fn mock_create_lobby(_: *mut c_void, _: i32, _: i32) -> SteamAPICallT { 0 }
    unsafe extern "C" fn mock_join_lobby(_: *mut c_void, _: u64) -> SteamAPICallT { 0 }
    unsafe extern "C" fn mock_leave_lobby(_: *mut c_void, _: u64) {}
    unsafe extern "C" fn mock_set_lobby_data(_: *mut c_void, _: u64, _: *const c_char, _: *const c_char) -> bool { true }
    unsafe extern "C" fn mock_get_lobby_data(_: *mut c_void, _: u64, _: *const c_char) -> *const c_char { EMPTY_CSTR.as_ptr() as *const c_char }
    unsafe extern "C" fn mock_set_lobby_member_data(_: *mut c_void, _: u64, _: *const c_char, _: *const c_char) {}
    unsafe extern "C" fn mock_get_lobby_member_data(_: *mut c_void, _: u64, _: u64, _: *const c_char) -> *const c_char { EMPTY_CSTR.as_ptr() as *const c_char }
    unsafe extern "C" fn mock_set_lobby_type(_: *mut c_void, _: u64, _: i32) -> bool { true }
    unsafe extern "C" fn mock_set_lobby_joinable(_: *mut c_void, _: u64, _: bool) -> bool { true }
    unsafe extern "C" fn mock_set_lobby_member_limit(_: *mut c_void, _: u64, _: i32) -> bool { true }
    unsafe extern "C" fn mock_get_lobby_i32(_: *mut c_void, _: u64) -> i32 { 0 }
    unsafe extern "C" fn mock_get_lobby_member_by_idx(_: *mut c_void, _: u64, _: i32) -> u64 { 0 }
    unsafe extern "C" fn mock_get_lobby_owner(_: *mut c_void, _: u64) -> u64 { 0 }
    unsafe extern "C" fn mock_req_lobby_list(_: *mut c_void) -> SteamAPICallT { 0 }
    unsafe extern "C" fn mock_add_str_filter(_: *mut c_void, _: *const c_char, _: *const c_char, _: i32) {}
    unsafe extern "C" fn mock_add_i32_filter(_: *mut c_void, _: i32) {}
    unsafe extern "C" fn mock_get_lobby_by_idx(_: *mut c_void, _: i32) -> u64 { 0 }
    unsafe extern "C" fn mock_send_chat(_: *mut c_void, _: u64, _: *const c_void, _: i32) -> bool { true }
    unsafe extern "C" fn mock_get_chat(_: *mut c_void, _: u64, _: i32, _: *mut u64, _: *mut c_void, _: i32, _: *mut i32) -> i32 { 0 }
    unsafe extern "C" fn mock_persona(_: *mut c_void) -> *const c_char { EMPTY_CSTR.as_ptr() as *const c_char }
    unsafe extern "C" fn mock_friend_persona(_: *mut c_void, _: u64) -> *const c_char { EMPTY_CSTR.as_ptr() as *const c_char }
    unsafe extern "C" fn mock_invite(_: *mut c_void, _: u64) {}
    unsafe extern "C" fn mock_set_rp(_: *mut c_void, _: *const c_char, _: *const c_char) -> bool { true }
    unsafe extern "C" fn mock_clear_rp(_: *mut c_void) {}
    unsafe extern "C" fn mock_avatar(_: *mut c_void, _: u64) -> i32 { 0 }

    unsafe fn record_opts(n_opts: i32, p_opts: *const SteamNetworkingConfigValueT) {
        if n_opts <= 0 || p_opts.is_null() {
            return;
        }
        let slice = std::slice::from_raw_parts(p_opts, n_opts as usize);
        let mut st = mock_state().lock().unwrap_or_else(|e| e.into_inner());
        for opt in slice {
            st.socket_opts.push((opt.m_e_value, opt.m_val as i32));
        }
    }

    unsafe extern "C" fn mock_create_listen_p2p(
        _: *mut c_void,
        _: i32,
        n_opts: i32,
        p_opts: *const SteamNetworkingConfigValueT,
    ) -> HSteamListenSocket {
        record_opts(n_opts, p_opts);
        let mut st = mock_state().lock().unwrap_or_else(|e| e.into_inner());
        st.next_listen += 1;
        st.next_listen
    }

    unsafe extern "C" fn mock_connect_p2p(
        _: *mut c_void,
        _: *const SteamNetworkingIdentity,
        _: i32,
        n_opts: i32,
        p_opts: *const SteamNetworkingConfigValueT,
    ) -> HSteamNetConnection {
        record_opts(n_opts, p_opts);
        let mut st = mock_state().lock().unwrap_or_else(|e| e.into_inner());
        st.connect_p2p_calls += 1;
        if st.connect_p2p_sync_failures > 0 {
            st.connect_p2p_sync_failures -= 1;
            return INVALID_NET_CONNECTION;
        }
        st.next_conn += 1;
        st.next_conn
    }

    unsafe extern "C" fn mock_create_listen_ip(
        _: *mut c_void,
        _: *const SteamNetworkingIPAddr,
        n_opts: i32,
        p_opts: *const SteamNetworkingConfigValueT,
    ) -> HSteamListenSocket {
        record_opts(n_opts, p_opts);
        let mut st = mock_state().lock().unwrap_or_else(|e| e.into_inner());
        st.next_listen += 1;
        st.next_listen
    }

    unsafe extern "C" fn mock_connect_ip(
        _: *mut c_void,
        _: *const SteamNetworkingIPAddr,
        n_opts: i32,
        p_opts: *const SteamNetworkingConfigValueT,
    ) -> HSteamNetConnection {
        record_opts(n_opts, p_opts);
        let mut st = mock_state().lock().unwrap_or_else(|e| e.into_inner());
        st.next_conn += 1;
        st.next_conn
    }

    unsafe extern "C" fn mock_accept_conn(_: *mut c_void, _: HSteamNetConnection) -> i32 {
        eresult::OK
    }

    unsafe extern "C" fn mock_close_conn(
        _: *mut c_void,
        h_conn: HSteamNetConnection,
        _: i32,
        _: *const c_char,
        _: bool,
    ) -> bool {
        mock_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed_conns
            .push(h_conn);
        true
    }

    unsafe extern "C" fn mock_close_listen(_: *mut c_void, h: HSteamListenSocket) -> bool {
        mock_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed_listen_sockets
            .push(h);
        true
    }

    unsafe extern "C" fn mock_create_pg(_: *mut c_void) -> HSteamNetPollGroup {
        let mut st = mock_state().lock().unwrap_or_else(|e| e.into_inner());
        st.next_poll_group += 1;
        st.next_poll_group
    }

    unsafe extern "C" fn mock_destroy_pg(_: *mut c_void, pg: HSteamNetPollGroup) -> bool {
        mock_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .destroyed_poll_groups
            .push(pg);
        true
    }

    unsafe extern "C" fn mock_set_pg(_: *mut c_void, _: HSteamNetConnection, _: HSteamNetPollGroup) -> bool {
        true
    }

    unsafe extern "C" fn mock_send_msg(
        _: *mut c_void,
        conn: HSteamNetConnection,
        data: *const c_void,
        len: u32,
        flags: i32,
        msg_num: *mut i64,
    ) -> i32 {
        let mut st = mock_state().lock().unwrap_or_else(|e| e.into_inner());
        if st.permanent_limit_exceeded.contains(&conn) {
            return eresult::LIMIT_EXCEEDED;
        }
        if let Some(rem) = st.limit_exceeded_remaining.get_mut(&conn) {
            if *rem > 0 {
                *rem -= 1;
                return eresult::LIMIT_EXCEEDED;
            }
        }
        let bytes = std::slice::from_raw_parts(data as *const u8, len as usize).to_vec();
        st.sent_by_conn.entry(conn).or_default().push((flags, bytes));
        if !msg_num.is_null() {
            *msg_num = 1;
        }
        eresult::OK
    }

    unsafe extern "C" fn mock_msg_release(msg: *mut SteamNetworkingMessageT) {
        if msg.is_null() {
            return;
        }
        let boxed = Box::from_raw(msg);
        if !boxed.m_p_data.is_null() && boxed.m_cb_size > 0 {
            let _ = Vec::from_raw_parts(
                boxed.m_p_data as *mut u8,
                boxed.m_cb_size as usize,
                boxed.m_cb_size as usize,
            );
        }
        mock_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .released_msgs += 1;
    }

    unsafe fn drain_mock_inbound(
        out: *mut *mut SteamNetworkingMessageT,
        max_msgs: i32,
        filter_conn: Option<HSteamNetConnection>,
    ) -> i32 {
        let mut st = mock_state().lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0i32;
        let mut kept = VecDeque::new();
        while let Some((conn, mut payload)) = st.inbound_msgs.pop_front() {
            if count < max_msgs && filter_conn.map(|c| c == conn).unwrap_or(true) {
                let len = payload.len() as i32;
                payload.shrink_to_fit();
                let ptr = payload.as_mut_ptr() as *mut c_void;
                std::mem::forget(payload);
                let mut m: SteamNetworkingMessageT = std::mem::zeroed();
                m.m_p_data = ptr;
                m.m_cb_size = len;
                m.m_conn = conn;
                m.m_pfn_release = Some(mock_msg_release);
                let raw = Box::into_raw(Box::new(m));
                *out.add(count as usize) = raw;
                count += 1;
            } else {
                kept.push_back((conn, payload));
            }
        }
        st.inbound_msgs = kept;
        count
    }

    unsafe extern "C" fn mock_recv_conn(
        _: *mut c_void,
        conn: HSteamNetConnection,
        out: *mut *mut SteamNetworkingMessageT,
        max_msgs: i32,
    ) -> i32 {
        drain_mock_inbound(out, max_msgs, Some(conn))
    }

    unsafe extern "C" fn mock_recv_pg(
        _: *mut c_void,
        _: HSteamNetPollGroup,
        out: *mut *mut SteamNetworkingMessageT,
        max_msgs: i32,
    ) -> i32 {
        drain_mock_inbound(out, max_msgs, None)
    }

    unsafe extern "C" fn mock_rt_status(
        _: *mut c_void,
        _: HSteamNetConnection,
        _: *mut SteamNetConnectionRealTimeStatusT,
        _: i32,
        _: *mut c_void,
    ) -> i32 {
        0
    }

    unsafe extern "C" fn mock_conn_info(_: *mut c_void, _: HSteamNetConnection, _: *mut SteamNetConnectionInfoT) -> bool { false }
    unsafe extern "C" fn mock_run_cbs(_: *mut c_void) {}
    unsafe extern "C" fn mock_flush_conn(_: *mut c_void, _: HSteamNetConnection) -> i32 { eresult::OK }
    unsafe extern "C" fn mock_init_relay(_: *mut c_void) {}
    unsafe extern "C" fn mock_relay_status(_: *mut c_void, _: *mut SteamRelayNetworkStatusT) -> i32 { 100 }

    unsafe extern "C" fn mock_set_global_i32(_: *mut c_void, key: i32, val: i32) -> bool {
        mock_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .global_configs
            .push((key, val));
        true
    }

    unsafe extern "C" fn mock_set_cb_conn(_: *mut c_void, _: Option<unsafe extern "C" fn(*mut SteamNetConnectionStatusChangedCallbackT)>) -> bool { true }
    unsafe extern "C" fn mock_set_cb_relay(_: *mut c_void, _: Option<unsafe extern "C" fn(*mut SteamRelayNetworkStatusT)>) -> bool { true }
    unsafe extern "C" fn mock_user_sid(_: *mut c_void) -> u64 { 76561198000000001 }
    unsafe extern "C" fn mock_user_logged_on(_: *mut c_void) -> bool { true }
    unsafe extern "C" fn mock_app_id(_: *mut c_void) -> u32 { 3419910 }
    unsafe extern "C" fn mock_api_call_done(_: *mut c_void, _: SteamAPICallT, _: *mut bool) -> bool { false }
    unsafe extern "C" fn mock_api_call_res(_: *mut c_void, _: SteamAPICallT, _: *mut c_void, _: i32, _: i32, _: *mut bool) -> bool { false }
    unsafe extern "C" fn mock_img_size(_: *mut c_void, _: i32, _: *mut u32, _: *mut u32) -> bool { false }
    unsafe extern "C" fn mock_img_rgba(_: *mut c_void, _: i32, _: *mut u8, _: i32) -> bool { false }
    unsafe extern "C" fn mock_launch_param(_: *mut c_void, _: *const c_char) -> *const c_char { EMPTY_CSTR.as_ptr() as *const c_char }
    unsafe extern "C" fn mock_ident_clear(id: *mut SteamNetworkingIdentity) { *id = SteamNetworkingIdentity::default(); }
    unsafe extern "C" fn mock_ident_set_sid(id: *mut SteamNetworkingIdentity, sid: u64) { *id = SteamNetworkingIdentity::from_steam_id64(sid); }
    unsafe extern "C" fn mock_ident_get_sid(id: *const SteamNetworkingIdentity) -> u64 { (*id).steam_id64() }
    unsafe extern "C" fn mock_ip_clear(ip: *mut SteamNetworkingIPAddr) { *ip = SteamNetworkingIPAddr::default(); }
    unsafe extern "C" fn mock_ip_set_v4(_: *mut SteamNetworkingIPAddr, _: u32, _: u16) {}

    fn make_mock_api() -> Arc<SteamApi> {
        Arc::new(SteamApi {
            GetHSteamUser: mock_get_hsteam_user,
            RegisterCallback: mock_reg_cb,
            UnregisterCallback: mock_unreg_cb,
            SteamMatchmaking_v009: mock_iface,
            SteamFriends_v017: mock_iface,
            SteamNetworkingSockets_v012: mock_iface,
            SteamNetworkingUtils_v004: mock_iface,
            SteamUser_v021: mock_iface,
            SteamUtils_v010: mock_iface,
            SteamApps_v008: mock_iface,
            Matchmaking_CreateLobby: mock_create_lobby,
            Matchmaking_JoinLobby: mock_join_lobby,
            Matchmaking_LeaveLobby: mock_leave_lobby,
            Matchmaking_SetLobbyData: mock_set_lobby_data,
            Matchmaking_GetLobbyData: mock_get_lobby_data,
            Matchmaking_SetLobbyMemberData: mock_set_lobby_member_data,
            Matchmaking_GetLobbyMemberData: mock_get_lobby_member_data,
            Matchmaking_SetLobbyType: mock_set_lobby_type,
            Matchmaking_SetLobbyJoinable: mock_set_lobby_joinable,
            Matchmaking_SetLobbyMemberLimit: mock_set_lobby_member_limit,
            Matchmaking_GetLobbyMemberLimit: mock_get_lobby_i32,
            Matchmaking_GetNumLobbyMembers: mock_get_lobby_i32,
            Matchmaking_GetLobbyMemberByIndex: mock_get_lobby_member_by_idx,
            Matchmaking_GetLobbyOwner: mock_get_lobby_owner,
            Matchmaking_RequestLobbyList: mock_req_lobby_list,
            Matchmaking_AddRequestLobbyListStringFilter: mock_add_str_filter,
            Matchmaking_AddRequestLobbyListDistanceFilter: mock_add_i32_filter,
            Matchmaking_AddRequestLobbyListResultCountFilter: mock_add_i32_filter,
            Matchmaking_GetLobbyByIndex: mock_get_lobby_by_idx,
            Matchmaking_SendLobbyChatMsg: mock_send_chat,
            Matchmaking_GetLobbyChatEntry: mock_get_chat,
            Friends_GetPersonaName: mock_persona,
            Friends_GetFriendPersonaName: mock_friend_persona,
            Friends_ActivateGameOverlayInviteDialog: mock_invite,
            Friends_SetRichPresence: mock_set_rp,
            Friends_ClearRichPresence: mock_clear_rp,
            Friends_GetSmallFriendAvatar: mock_avatar,
            NetSockets_CreateListenSocketP2P: mock_create_listen_p2p,
            NetSockets_ConnectP2P: mock_connect_p2p,
            NetSockets_CreateListenSocketIP: mock_create_listen_ip,
            NetSockets_ConnectByIPAddress: mock_connect_ip,
            NetSockets_AcceptConnection: mock_accept_conn,
            NetSockets_CloseConnection: mock_close_conn,
            NetSockets_CloseListenSocket: mock_close_listen,
            NetSockets_CreatePollGroup: mock_create_pg,
            NetSockets_DestroyPollGroup: mock_destroy_pg,
            NetSockets_SetConnectionPollGroup: mock_set_pg,
            NetSockets_SendMessageToConnection: mock_send_msg,
            NetSockets_ReceiveMessagesOnConnection: mock_recv_conn,
            NetSockets_ReceiveMessagesOnPollGroup: mock_recv_pg,
            NetSockets_GetConnectionRealTimeStatus: mock_rt_status,
            NetSockets_GetConnectionInfo: mock_conn_info,
            NetSockets_RunCallbacks: mock_run_cbs,
            NetSockets_FlushMessagesOnConnection: mock_flush_conn,
            NetUtils_InitRelayNetworkAccess: mock_init_relay,
            NetUtils_GetRelayNetworkStatus: mock_relay_status,
            NetUtils_SetGlobalConfigValueInt32: mock_set_global_i32,
            NetUtils_SetGlobalCallback_ConnStatusChanged: mock_set_cb_conn,
            NetUtils_SetGlobalCallback_RelayStatusChanged: mock_set_cb_relay,
            User_GetSteamID: mock_user_sid,
            User_BLoggedOn: mock_user_logged_on,
            Utils_GetAppID: mock_app_id,
            Utils_IsAPICallCompleted: mock_api_call_done,
            Utils_GetAPICallResult: mock_api_call_res,
            Utils_GetImageSize: mock_img_size,
            Utils_GetImageRGBA: mock_img_rgba,
            Apps_GetLaunchQueryParam: mock_launch_param,
            Identity_Clear: mock_ident_clear,
            Identity_SetSteamID64: mock_ident_set_sid,
            Identity_GetSteamID64: mock_ident_get_sid,
            IPAddr_Clear: mock_ip_clear,
            IPAddr_SetIPv4: mock_ip_set_v4,
            Message_Release: mock_msg_release,
        })
    }

    fn push_conn_cb(
        conn: HSteamNetConnection,
        listen: HSteamListenSocket,
        steam_id: u64,
        state: i32,
        end_reason: i32,
    ) {
        let mut cb: SteamNetConnectionStatusChangedCallbackT = unsafe { std::mem::zeroed() };
        cb.m_h_conn = conn;
        cb.m_info.m_h_listen_socket = listen;
        cb.m_info.m_identity_remote = SteamNetworkingIdentity::from_steam_id64(steam_id);
        cb.m_info.m_e_state = state;
        cb.m_info.m_e_end_reason = end_reason;
        unsafe {
            on_conn_status_changed(&mut cb);
        }
    }

    fn connect_mock_guest(host: &mut SteamP2pTransport, conn: HSteamNetConnection, steam_id: u64) -> PeerId {
        let listen = host.core.listen_socket;
        push_conn_cb(conn, listen, steam_id, conn_state::CONNECTING, 0);
        push_conn_cb(conn, listen, steam_id, conn_state::CONNECTED, 0);
        let evs = host.poll();
        evs.into_iter()
            .find_map(|e| match e {
                TransportEvent::PeerConnected { peer_id, .. } => Some(peer_id),
                _ => None,
            })
            .expect("peer connected")
    }

    #[test]
    fn steam_gns_config_and_eresult25_backpressure_fifo_broadcast_zero_drops() {
        let _guard = reset_mock();
        let api = make_mock_api();

        let mut host = SteamP2pTransport::host(Arc::clone(&api), 100, "Host", 8).unwrap();
        let mut direct_h = SteamDirectIpTransport::host(
            Arc::clone(&api),
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 27777)),
            100,
            "Host",
            4,
        )
        .unwrap();
        let mut direct_c = SteamDirectIpTransport::client(
            Arc::clone(&api),
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 27777)),
            101,
            "Guest",
        )
        .unwrap();

        // Verify GNS buffer/rate tuning applied globally AND per-socket (>=4MiB, >=512KiB/s, >=4MiB/s).
        {
            let st = mock_state().lock().unwrap();
            assert!(st.global_configs.contains(&(net_config::SEND_BUFFER_SIZE, GNS_SEND_BUFFER_SIZE_BYTES)));
            assert!(st.global_configs.contains(&(net_config::SEND_RATE_MIN, GNS_SEND_RATE_MIN_BPS)));
            assert!(st.global_configs.contains(&(net_config::SEND_RATE_MAX, GNS_SEND_RATE_MAX_BPS)));
            assert!(st.socket_opts.contains(&(net_config::SEND_BUFFER_SIZE, GNS_SEND_BUFFER_SIZE_BYTES)));
            assert!(st.socket_opts.contains(&(net_config::SEND_RATE_MIN, GNS_SEND_RATE_MIN_BPS)));
            assert!(st.socket_opts.contains(&(net_config::SEND_RATE_MAX, GNS_SEND_RATE_MAX_BPS)));
        }
        direct_c.shutdown();
        direct_h.shutdown();

        // Connect 3 peers; Peer 1 suffers EResult(25) for its first 6 sends while Peers 2 & 3 succeed.
        let p1 = connect_mock_guest(&mut host, 5001, 2001);
        let p2 = connect_mock_guest(&mut host, 5002, 2002);
        let p3 = connect_mock_guest(&mut host, 5003, 2003);
        assert_eq!((p1, p2, p3), (1, 2, 3));

        mock_state()
            .lock()
            .unwrap()
            .limit_exceeded_remaining
            .insert(5001, 30);

        // Broadcast an incompressible 192 KiB multi-chunk SaveBundleChunk + 8 sequential Ch0 votes!
        let mut blob = vec![0u8; 192 * 1024];
        let mut rng: u64 = 0xCAFE_BEEF_1234_5678;
        for b in &mut blob {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            *b = (rng & 0xFF) as u8;
        }
        let big = NetMessage::SaveBundleChunk {
            transfer_id: 77,
            campaign_id: "camp".into(),
            file_name: "mega.zst".into(),
            chunk_index: 0,
            total_chunks: 1,
            compressed_bytes: blob,
        };
        host.broadcast_message(&big).unwrap();
        for i in 0..8u32 {
            host.broadcast_message(&NetMessage::CutsceneSkipVote {
                seq_name: format!("LS_Order_{i}"),
                peer_id: 0,
                voted: true,
            })
            .unwrap();
        }

        // Peer 1 must have ALL backpressured frames queued (0 dropped!), while Peers 2 & 3 already drained.
        assert!(host.queued_retry_frames(p1) >= 11);
        assert!(host.queued_retry_bytes(p1) >= 192 * 1024);
        assert_eq!(host.queued_retry_frames(p2), 0);
        assert_eq!(host.queued_retry_frames(p3), 0);

        // Lift backpressure gradually (2 more EResult(25) ticks, then OK) and drain on poll().
        mock_state()
            .lock()
            .unwrap()
            .limit_exceeded_remaining
            .insert(5001, 2);
        for _ in 0..10 {
            let _ = host.poll();
            if host.queued_retry_frames(p1) == 0 {
                break;
            }
        }
        assert_eq!(host.queued_retry_frames(p1), 0);
        assert_eq!(host.queued_retry_bytes(p1), 0);

        // Decode captured frames for ALL 3 peers and assert 100% identical FIFO delivery!
        let sent = mock_state().lock().unwrap().sent_by_conn.clone();
        for conn in [5001u32, 5002, 5003] {
            let mut router = InboundChunkRouter::new();
            let mut decoded = Vec::new();
            for (_flags, frame) in &sent[&conn] {
                if let Some((_ch, msg)) = router.push_frame(frame).unwrap() {
                    decoded.push(msg);
                }
            }
            assert_eq!(decoded.len(), 9, "conn {conn} missed frames under EResult(25)!");
            assert_eq!(decoded[0], big);
            for i in 0..8usize {
                assert_eq!(
                    decoded[i + 1],
                    NetMessage::CutsceneSkipVote {
                        seq_name: format!("LS_Order_{i}"),
                        peer_id: 0,
                        voted: true,
                    },
                    "conn {conn} violated FIFO reliable ordering at index {i}"
                );
            }
        }

        // Bounded queue cap: permanent EResult(25) on Peer 1 must eventually return Err without OOM,
        // while broadcast() STILL delivers to healthy Peers 2 & 3!
        mock_state()
            .lock()
            .unwrap()
            .permanent_limit_exceeded
            .insert(5001);
        let p2_before = mock_state().lock().unwrap().sent_by_conn[&5002].len();
        let big_frame = vec![0xAAu8; 256 * 1024];
        let mut hit_cap = false;
        for _ in 0..64 {
            if host.broadcast(Channel::Reliable, &big_frame).is_err() {
                hit_cap = true;
                break;
            }
        }
        assert!(hit_cap, "retry queue must enforce MAX_PEER_RETRY_QUEUE_BYTES cap");
        assert!(host.queued_retry_bytes(p1) <= MAX_PEER_RETRY_QUEUE_BYTES);
        let p2_after = mock_state().lock().unwrap().sent_by_conn[&5002].len();
        assert!(p2_after > p2_before, "healthy peer 2 must still receive broadcasts when peer 1 hits queue cap");

        host.shutdown();
    }

    #[test]
    fn steam_host_migration_closes_handles_drains_callbacks_and_retries_connect_p2p() {
        let _guard = reset_mock();
        let api = make_mock_api();

        // 1. Client -> promote_to_host closes old client_conn, drains stale callbacks, bumps epoch.
        let mut peer_b = SteamP2pTransport::client(Arc::clone(&api), 200, "PeerB", 100, "HostA").unwrap();
        let old_client_conn = peer_b.core.client_conn;
        assert_eq!(peer_b.session_epoch(), 1);
        // Inject a stale callback for old_client_conn before promotion.
        push_conn_cb(old_client_conn, 0, 100, conn_state::PROBLEM_DETECTED_LOCALLY, 5002);

        peer_b.promote_to_host().unwrap();
        assert!(peer_b.is_host());
        assert_eq!(peer_b.session_epoch(), 2);
        assert!(mock_state().lock().unwrap().closed_conns.contains(&old_client_conn));
        // Stale callback must have been drained and NOT emitted on poll()!
        assert!(peer_b.poll().is_empty());

        // Promote a second time (chained migration) -> previous listen_socket & poll_group must be closed!
        let prev_listen = peer_b.core.listen_socket;
        let prev_pg = peer_b.core.poll_group;
        let guest_conn = 6001;
        let _ = connect_mock_guest(&mut peer_b, guest_conn, 300);
        peer_b.promote_to_host().unwrap();
        assert_eq!(peer_b.session_epoch(), 3);
        {
            let st = mock_state().lock().unwrap();
            assert!(st.closed_conns.contains(&guest_conn));
            assert!(st.closed_listen_sockets.contains(&prev_listen));
            assert!(st.destroyed_poll_groups.contains(&prev_pg));
        }
        peer_b.shutdown();

        // 2. Surviving guest reconnect_to_host retries ConnectP2P across BOTH sync INVALID handle
        //    and async pre-CONNECTED PROBLEM_DETECTED_LOCALLY (racing ahead of new host socket).
        let mut peer_c = SteamP2pTransport::client(Arc::clone(&api), 300, "PeerC", 100, "HostA").unwrap();
        let orig_conn = peer_c.core.client_conn;
        mock_state().lock().unwrap().connect_p2p_sync_failures = 1;
        mock_state().lock().unwrap().connect_p2p_calls = 0;

        peer_c.reconnect_to_host(200, "PeerB").unwrap();
        assert_eq!(peer_c.session_epoch(), 2);
        assert!(mock_state().lock().unwrap().closed_conns.contains(&orig_conn));
        // Shrink test backoff to 5ms for fast deterministic retry test.
        if let Some(r) = peer_c.core.pending_reconnect.as_mut() {
            r.base_backoff = Duration::from_millis(5);
            r.next_retry_at = Some(Instant::now());
        }

        // Attempt 2 succeeds synchronously -> returns a valid handle.
        let _ = peer_c.poll();
        let attempt2_conn = peer_c.core.client_conn;
        assert_ne!(attempt2_conn, INVALID_NET_CONNECTION);
        assert_eq!(mock_state().lock().unwrap().connect_p2p_calls, 2);

        // Simulate new Host still opening listen socket -> GNS reports PROBLEM_DETECTED_LOCALLY on attempt 2!
        push_conn_cb(attempt2_conn, 0, 200, conn_state::PROBLEM_DETECTED_LOCALLY, 5003);
        let evs = peer_c.poll();
        assert!(
            !evs.iter().any(|e| matches!(e, TransportEvent::PeerDisconnected { .. })),
            "transient migration ConnectP2P race must schedule backoff retry, not emit fatal PeerDisconnected!"
        );
        assert!(peer_c.core.pending_reconnect.is_some());
        if let Some(r) = peer_c.core.pending_reconnect.as_mut() {
            r.next_retry_at = Some(Instant::now());
        }

        // Attempt 3 succeeds and reaches CONNECTED -> emits PeerConnected and clears pending_reconnect!
        let _ = peer_c.poll();
        let attempt3_conn = peer_c.core.client_conn;
        assert_ne!(attempt3_conn, INVALID_NET_CONNECTION);
        assert_ne!(attempt3_conn, attempt2_conn);
        push_conn_cb(attempt3_conn, 0, 200, conn_state::CONNECTED, 0);
        let connected_evs = peer_c.poll();
        assert!(connected_evs.iter().any(|e| matches!(e, TransportEvent::PeerConnected { peer_id: HOST_PEER_ID, .. })));
        assert!(peer_c.core.pending_reconnect.is_none());
        peer_c.shutdown();
    }

    #[test]
    fn steam_host_rejects_spoofed_kicked_and_releases_every_message() {
        let _guard = reset_mock();
        let api = make_mock_api();

        // 1. Host receives spoofed NetMessage::Kicked from Guest 1 -> must NOT emit Kicked or Packet(Kicked)!
        let mut host = SteamP2pTransport::host(Arc::clone(&api), 100, "Host", 4).unwrap();
        let guest_conn = 7001;
        let _pid = connect_mock_guest(&mut host, guest_conn, 200);
        let (_, frames) = encode_framed_message(&NetMessage::Kicked {
            banned: true,
            reason: "spoof".into(),
        })
        .unwrap();
        for f in frames {
            mock_state().lock().unwrap().inbound_msgs.push_back((guest_conn, f));
        }
        let host_evs = host.poll();
        assert!(!host_evs.iter().any(|e| matches!(e, TransportEvent::Kicked { .. })));
        assert!(!host_evs.iter().any(|e| matches!(
            e,
            TransportEvent::Packet {
                msg: NetMessage::Kicked { .. },
                ..
            }
        )));
        assert_eq!(mock_state().lock().unwrap().released_msgs, 1, "received message must be released");
        host.shutdown();

        // 2. Guest receives genuine NetMessage::Kicked from HOST_PEER_ID -> MUST emit Kicked!
        let mut client = SteamP2pTransport::client(Arc::clone(&api), 200, "Guest", 100, "Host").unwrap();
        let c_conn = client.core.client_conn;
        push_conn_cb(c_conn, 0, 100, conn_state::CONNECTED, 0);
        let _ = client.poll();
        let (_, frames) = encode_framed_message(&NetMessage::Kicked {
            banned: false,
            reason: "AFK".into(),
        })
        .unwrap();
        for f in frames {
            mock_state().lock().unwrap().inbound_msgs.push_back((c_conn, f));
        }
        let client_evs = client.poll();
        assert!(client_evs.iter().any(|e| matches!(
            e,
            TransportEvent::Kicked { banned: false, ref reason } if reason == "AFK"
        )));
        assert_eq!(mock_state().lock().unwrap().released_msgs, 2);
        client.shutdown();
    }
}
