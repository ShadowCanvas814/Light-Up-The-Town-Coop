//! Core transport types, events, errors, and the `CoopTransport` trait.

use lutt_protocol::messages::NetMessage;
use lutt_protocol::wire::{Channel, LanBeacon, WireError};
use lutt_protocol::PeerId;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Active multiplayer transport backend mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransportMode {
    /// Valve Steam Datagram Relay P2P via `ISteamNetworkingSockets012`.
    SteamP2p,
    /// Direct IPv4/IPv6 over `ISteamNetworkingSockets012` (DTLS without Steam Lobby).
    SteamDirectIp,
    /// Pure-Rust UDP ARQ + X25519/ChaCha20-Poly1305 + UDP:27778 LAN beacons.
    LanUdp,
}

/// Errors returned by transport and Steamworks bridge operations.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("transport is not connected")]
    NotConnected,

    #[error("unknown peer id: {0}")]
    PeerNotFound(PeerId),

    #[error("steam_api64.dll is unavailable or Steam is offline")]
    SteamUnavailable,

    #[error("Steam API error: {0}")]
    SteamApiError(String),

    #[error("Steam lobby error: {0}")]
    LobbyError(String),

    #[error("invalid 6-char Crockford join code: {0}")]
    InvalidJoinCode(String),

    #[error("wire framing error: {0}")]
    Wire(#[from] WireError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("cryptographic error: {0}")]
    Crypto(String),

    #[error("compression error: {0}")]
    Compression(String),

    #[error("session is full")]
    SessionFull,

    #[error("peer is banned from this session")]
    Banned,

    #[error("protocol version mismatch (local={local}, remote={remote})")]
    ProtocolMismatch { local: u16, remote: u16 },

    #[error("invalid transport state: {0}")]
    InvalidState(String),
}

/// Public or code-searchable Steam Lobby summary returned by lobby browser queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbySummary {
    pub lobby_id: u64,
    pub host_name: String,
    pub join_code: String,
    pub world_id: String,
    pub map_name: String,
    pub skip_mode: String,
    pub members: u32,
    pub max_members: u32,
    pub in_progress: bool,
}

/// Transport-layer view of a connected peer (used by Pause Menu `PLAYERS` tab & sync).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub peer_id: PeerId,
    pub steam_id: u64,
    pub display_name: String,
    pub is_host: bool,
    pub ping_ms: Option<u32>,
    pub zone: String,
    pub ready: bool,
}

/// Discovered LAN host entry pairing the decoded 96-byte beacon with its sender address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredLanHost {
    pub addr: SocketAddr,
    pub beacon: LanBeacon,
    pub last_seen_unix_ms: u64,
}

/// Events emitted by `CoopTransport::poll`, `SteamBridge::poll_events`, and `TransportManager::poll`.
#[derive(Debug, Clone, PartialEq)]
pub enum TransportEvent {
    PeerConnected {
        peer_id: PeerId,
        steam_id: u64,
        display_name: String,
    },
    PeerDisconnected {
        peer_id: PeerId,
        steam_id: u64,
        reason: String,
    },
    Packet {
        from: PeerId,
        channel: Channel,
        msg: NetMessage,
    },
    LanHostDiscovered(LanBeacon),
    LobbyCreated {
        lobby_id: u64,
        join_code: String,
        result_code: i32,
    },
    LobbyEntered {
        lobby_id: u64,
        join_code: String,
        host_steam_id: u64,
        host_name: String,
        response_code: u32,
    },
    LobbyListReceived(Vec<LobbySummary>),
    LobbyMemberUpdated {
        steam_id: u64,
        name: String,
        state_change: u32,
    },
    LobbyJoinRequested {
        lobby_id: u64,
        friend_steam_id: u64,
        source: &'static str,
    },
    HostMigrated {
        new_host_steam_id: u64,
        is_local_host: bool,
    },
    Kicked {
        banned: bool,
        reason: String,
    },
    RelayStatusChanged {
        avail: i32,
        status_msg: String,
    },
    Error(String),
}

/// Unified transport-agnostic trait implemented by Steam P2P SDR, Steam Direct-IP, and Pure-Rust LAN UDP.
pub trait CoopTransport: Send {
    fn poll(&mut self) -> Vec<TransportEvent>;
    fn send(&mut self, peer: PeerId, ch: Channel, payload: &[u8]) -> Result<(), TransportError>;
    fn send_message(&mut self, peer: PeerId, msg: &NetMessage) -> Result<(), TransportError>;
    fn broadcast(&mut self, ch: Channel, payload: &[u8]) -> Result<(), TransportError>;
    fn broadcast_message(&mut self, msg: &NetMessage) -> Result<(), TransportError>;
    fn kick(&mut self, peer: PeerId, reason: &str, ban: bool);
    fn peer_ping_ms(&self, peer: PeerId) -> Option<u32>;
    fn peers(&self) -> Vec<PeerInfo>;
    fn mode(&self) -> TransportMode;
    fn is_host(&self) -> bool;
    fn shutdown(&mut self);
}
