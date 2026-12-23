//! Transport abstraction, zero-hook Steamworks v157 SDR FFI, Steam Direct-IP,
//! and pure-Rust UDP LAN/Direct-IP transport with UDP:27778 LAN discovery beacons.

pub mod framing;
pub mod join_code;
pub mod lan;
pub mod manager;
pub mod steam_bridge;
pub mod steam_callbacks;
pub mod steam_ffi;
pub mod steam_transport;
pub mod types;

pub use crate::join_code::{generate_join_code, normalize_join_code, CROCKFORD_ALPHABET, JOIN_CODE_LEN};
pub use crate::lan::beacon::{LanBeaconBroadcaster, LanDiscoverer, DEFAULT_BEACON_INTERVAL};
pub use crate::lan::{LanClientConfig, LanHostConfig, LanTransport};
pub use crate::manager::{TransportManager, TransportStatusSnapshot};
pub use crate::steam_bridge::{
    is_force_lan_env, parse_connect_lobby_str, skip_mode_label, SteamBridge, SteamStatusSnapshot,
};
pub use crate::steam_transport::{SteamDirectIpTransport, SteamP2pTransport};
pub use crate::types::{
    CoopTransport, DiscoveredLanHost, LobbySummary, PeerInfo, TransportError, TransportEvent,
    TransportMode,
};
pub use lutt_protocol::wire::Channel;
