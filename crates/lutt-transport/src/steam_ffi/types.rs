//! Binary-verified Steamworks SDK v157 (Win64 `#pragma pack(push, 8)`) ABI types & constants.
//!
//! All struct layouts and field offsets are verified directly against `Light Up The Town`'s
//! shipped `Engine\Binaries\ThirdParty\Steamworks\Steamv157\Win64\steam_api64.dll`.

use std::ffi::c_void;
use std::net::{IpAddr, SocketAddr};

pub type HSteamUser = i32;
pub type SteamAPICallT = u64;
pub type HSteamListenSocket = u32;
pub type HSteamNetConnection = u32;
pub type HSteamNetPollGroup = u32;

pub const INVALID_LISTEN_SOCKET: HSteamListenSocket = 0;
pub const INVALID_NET_CONNECTION: HSteamNetConnection = 0;
pub const INVALID_POLL_GROUP: HSteamNetPollGroup = 0;
pub const INVALID_API_CALL: SteamAPICallT = 0;

/// Verified Steamworks v157 `k_iCallback` numeric identifiers.
pub mod callback_id {
    pub const GAME_LOBBY_JOIN_REQUESTED: i32 = 333;
    pub const GAME_RICH_PRESENCE_JOIN_REQUESTED: i32 = 337;
    pub const LOBBY_ENTER: i32 = 504;
    pub const LOBBY_DATA_UPDATE: i32 = 505;
    pub const LOBBY_CHAT_UPDATE: i32 = 506;
    pub const LOBBY_CHAT_MSG: i32 = 507;
    pub const LOBBY_MATCH_LIST: i32 = 510;
    pub const LOBBY_CREATED: i32 = 513;
    pub const STEAM_NET_CONNECTION_STATUS_CHANGED: i32 = 1221;
    pub const STEAM_RELAY_NETWORK_STATUS: i32 = 1281;
}

/// Verified `ESteamNetworkingConnectionState` values.
pub mod conn_state {
    pub const NONE: i32 = 0;
    pub const CONNECTING: i32 = 1;
    pub const FINDING_ROUTE: i32 = 2;
    pub const CONNECTED: i32 = 3;
    pub const CLOSED_BY_PEER: i32 = 4;
    pub const PROBLEM_DETECTED_LOCALLY: i32 = 5;
}

/// Verified `ESteamNetworkingConfigValue` keys for Direct-IP & global options.
pub mod net_config {
    pub const SEND_BUFFER_SIZE: i32 = 9;
    pub const SEND_RATE_MIN: i32 = 10;
    pub const SEND_RATE_MAX: i32 = 11;
    pub const IP_ALLOW_WITHOUT_AUTH: i32 = 23;
    pub const IP_LOCALHOST_ALLOW_WITHOUT_AUTH: i32 = 52;
}

/// Verified Steamworks `EResult` codes relevant to `ISteamNetworkingSockets`.
pub mod eresult {
    pub const OK: i32 = 1;
    pub const LIMIT_EXCEEDED: i32 = 25;
}

/// Verified `ESteamNetworkingConfigDataType` values (`SteamAPI_SteamNetworkingConfigValue_t_Set*`).
pub mod net_config_type {
    pub const INT32: i32 = 1;
    pub const INT64: i32 = 2;
    pub const FLOAT: i32 = 3;
    pub const STRING: i32 = 4;
    pub const PTR: i32 = 5;
}

/// Verified `ELobbyComparison` / `ELobbyDistanceFilter` constants.
pub mod lobby_filter {
    pub const COMPARISON_EQUAL: i32 = 0;
    pub const DISTANCE_WORLDWIDE: i32 = 3;
}

/// Verified `EChatMemberStateChange` bitmask flags (`LobbyChatUpdate_t`).
pub mod member_state {
    pub const ENTERED: u32 = 0x0001;
    pub const LEFT: u32 = 0x0002;
    pub const DISCONNECTED: u32 = 0x0004;
    pub const KICKED: u32 = 0x0008;
    pub const BANNED: u32 = 0x0010;
}

/// Custom app-range `ESteamNetConnectionEnd` close reason codes (4000..4999).
pub mod close_reason {
    pub const NORMAL: i32 = 4000;
    pub const SESSION_FULL: i32 = 4001;
    pub const KICKED: i32 = 4002;
    pub const BANNED: i32 = 4003;
}

/// MSVC x64 `CCallbackBase` vtable layout.
///
/// MSVC ABI note: MSVC reverses vtable slot order for overloaded virtual
/// functions of the same name (`Run`). Slot 0 MUST be the 3-arg `Run`, Slot 1 MUST be
/// the 1-arg `Run`, and Slot 2 is `GetCallbackSizeBytes`.
#[repr(C)]
pub struct CCallbackVtable {
    /// Slot 0: `virtual void Run(void *pvParam, bool bIOFailure, SteamAPICall_t hSteamAPICall)`
    pub run_with_io_failure: unsafe extern "C" fn(*mut CCallbackBase, *mut c_void, bool, u64),
    /// Slot 1: `virtual void Run(void *pvParam)`
    pub run: unsafe extern "C" fn(*mut CCallbackBase, *mut c_void),
    /// Slot 2: `virtual int GetCallbackSizeBytes()`
    pub get_callback_size_bytes: unsafe extern "C" fn(*mut CCallbackBase) -> i32,
}

/// Exact 16-byte `CCallbackBase` header registered via `SteamAPI_RegisterCallback`.
#[repr(C)]
pub struct CCallbackBase {
    pub vtable: *const CCallbackVtable,
    pub m_n_callback_flags: u8,
    pub _pad: [u8; 3],
    pub m_i_callback: i32,
}

/// Exact 136-byte `SteamNetworkingIdentity` (`#pragma pack(push, 1)`).
/// Binary-verified from `SteamAPI_SteamNetworkingIdentity_Clear` (zeroes `0x88` bytes).
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct SteamNetworkingIdentity {
    pub m_e_type: i32,
    pub m_cb_size: i32,
    pub m_raw: [u8; 128],
}

impl Default for SteamNetworkingIdentity {
    fn default() -> Self {
        Self {
            m_e_type: 0,
            m_cb_size: 0,
            m_raw: [0u8; 128],
        }
    }
}

impl SteamNetworkingIdentity {
    pub const TYPE_IP_ADDRESS: i32 = 1;
    pub const TYPE_STEAM_ID: i32 = 16;

    pub fn from_steam_id64(steam_id: u64) -> Self {
        let mut id = Self {
            m_e_type: Self::TYPE_STEAM_ID,
            m_cb_size: 8,
            m_raw: [0u8; 128],
        };
        id.m_raw[0..8].copy_from_slice(&steam_id.to_le_bytes());
        id
    }

    pub fn steam_id64(&self) -> u64 {
        let ty = self.m_e_type;
        if ty == Self::TYPE_STEAM_ID {
            u64::from_le_bytes([
                self.m_raw[0],
                self.m_raw[1],
                self.m_raw[2],
                self.m_raw[3],
                self.m_raw[4],
                self.m_raw[5],
                self.m_raw[6],
                self.m_raw[7],
            ])
        } else {
            0
        }
    }
}

/// Exact 18-byte `SteamNetworkingIPAddr` (`#pragma pack(push, 1)`).
/// Binary-verified from `SteamAPI_SteamNetworkingIPAddr_Clear` & `SetIPv4`.
#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
pub struct SteamNetworkingIPAddr {
    pub m_ipv6: [u8; 16],
    pub m_port: u16,
}

impl SteamNetworkingIPAddr {
    pub fn from_socket_addr(addr: SocketAddr) -> Self {
        let mut out = Self::default();
        match addr.ip() {
            IpAddr::V4(v4) => {
                out.m_ipv6[10] = 0xFF;
                out.m_ipv6[11] = 0xFF;
                out.m_ipv6[12..16].copy_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                out.m_ipv6.copy_from_slice(&v6.octets());
            }
        }
        out.m_port = addr.port();
        out
    }
}

/// Exact 16-byte `SteamNetworkingConfigValue_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SteamNetworkingConfigValueT {
    pub m_e_value: i32,
    pub m_e_data_type: i32,
    pub m_val: u64,
}

impl SteamNetworkingConfigValueT {
    pub const fn int32(key: i32, value: i32) -> Self {
        Self {
            m_e_value: key,
            m_e_data_type: net_config_type::INT32,
            m_val: (value as u32) as u64,
        }
    }
}

/// Exact 216-byte `SteamNetworkingMessage_t` (`m_pfnRelease` verified at `+0xB8`).
#[repr(C)]
pub struct SteamNetworkingMessageT {
    pub m_p_data: *mut c_void,
    pub m_cb_size: i32,
    pub m_conn: HSteamNetConnection,
    pub m_identity_peer: SteamNetworkingIdentity,
    pub m_n_conn_user_data: i64,
    pub m_usec_time_received: i64,
    pub m_n_message_number: i64,
    pub m_pfn_free_data: *const c_void,
    pub m_pfn_release: Option<unsafe extern "C" fn(*mut SteamNetworkingMessageT)>,
    pub m_n_channel: i32,
    pub m_n_flags: i32,
    pub m_n_user_data: i64,
    pub m_idx_lane: u16,
    pub _pad1: u16,
    pub _pad2: u32,
}

/// Exact 696-byte `SteamNetConnectionInfo_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SteamNetConnectionInfoT {
    pub m_identity_remote: SteamNetworkingIdentity,
    pub m_n_user_data: i64,
    pub m_h_listen_socket: HSteamListenSocket,
    pub m_addr_remote: SteamNetworkingIPAddr,
    pub m_pad1: u16,
    pub m_id_pop_remote: u32,
    pub m_id_pop_relay: u32,
    pub m_e_state: i32,
    pub m_e_end_reason: i32,
    pub m_sz_end_debug: [u8; 128],
    pub m_sz_connection_description: [u8; 128],
    pub m_n_flags: u32,
    pub reserved: [u32; 63],
}

/// Exact 712-byte `SteamNetConnectionStatusChangedCallback_t` (`k_iCallback = 1221`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SteamNetConnectionStatusChangedCallbackT {
    pub m_h_conn: HSteamNetConnection,
    pub _pad0: u32,
    pub m_info: SteamNetConnectionInfoT,
    pub m_e_old_state: i32,
    pub _pad1: u32,
}

/// Exact 120-byte `SteamNetConnectionRealTimeStatus_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SteamNetConnectionRealTimeStatusT {
    pub m_e_state: i32,
    pub m_n_ping: i32,
    pub m_fl_connection_quality_local: f32,
    pub m_fl_connection_quality_remote: f32,
    pub m_fl_out_packets_per_sec: f32,
    pub m_fl_out_bytes_per_sec: f32,
    pub m_fl_in_packets_per_sec: f32,
    pub m_fl_in_bytes_per_sec: f32,
    pub m_n_send_rate_bytes_per_second: i32,
    pub m_cb_pending_unreliable: i32,
    pub m_cb_pending_reliable: i32,
    pub m_cb_sent_unacked_reliable: i32,
    pub m_usec_queue_time: i64,
    pub reserved: [u32; 16],
}

impl Default for SteamNetConnectionRealTimeStatusT {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// Exact 272-byte `SteamRelayNetworkStatus_t` (`k_iCallback = 1281`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SteamRelayNetworkStatusT {
    pub m_e_avail: i32,
    pub m_b_ping_measurement_in_progress: i32,
    pub m_e_avail_network_config: i32,
    pub m_e_avail_any_relay: i32,
    pub m_debug_msg: [u8; 256],
}

impl Default for SteamRelayNetworkStatusT {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GameLobbyJoinRequestedT {
    pub m_steam_id_lobby: u64,
    pub m_steam_id_friend: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GameRichPresenceJoinRequestedT {
    pub m_steam_id_friend: u64,
    pub m_rgch_connect: [u8; 256],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LobbyEnterT {
    pub m_ul_steam_id_lobby: u64,
    pub m_rgf_chat_permissions: u32,
    pub m_b_locked: u8,
    pub _pad: [u8; 3],
    pub m_e_chat_room_enter_response: u32,
    pub _pad2: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LobbyDataUpdateT {
    pub m_ul_steam_id_lobby: u64,
    pub m_ul_steam_id_member: u64,
    pub m_b_success: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LobbyChatUpdateT {
    pub m_ul_steam_id_lobby: u64,
    pub m_ul_steam_id_user_changed: u64,
    pub m_ul_steam_id_making_change: u64,
    pub m_rgf_chat_member_state_change: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LobbyChatMsgT {
    pub m_ul_steam_id_lobby: u64,
    pub m_ul_steam_id_user: u64,
    pub m_e_chat_entry_type: u8,
    pub _pad: [u8; 3],
    pub m_i_chat_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct LobbyMatchListT {
    pub m_n_lobbies_matching: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct LobbyCreatedT {
    pub m_e_result: i32,
    pub _pad: u32,
    pub m_ul_steam_id_lobby: u64,
}

/// Converts a NUL-terminated ASCII/UTF-8 byte buffer into a `String`.
pub fn c_bytes_to_string(buf: &[u8]) -> String {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    #[test]
    fn steam_v157_abi_sizes_and_offsets() {
        assert_eq!(size_of::<CCallbackBase>(), 16);
        assert_eq!(align_of::<CCallbackBase>(), 8);
        assert_eq!(offset_of!(CCallbackBase, m_n_callback_flags), 8);
        assert_eq!(offset_of!(CCallbackBase, m_i_callback), 12);

        assert_eq!(size_of::<SteamNetworkingIdentity>(), 136);
        assert_eq!(size_of::<SteamNetworkingIPAddr>(), 18);
        assert_eq!(size_of::<SteamNetworkingConfigValueT>(), 16);
        assert_eq!(size_of::<SteamNetworkingMessageT>(), 216);
        assert_eq!(offset_of!(SteamNetworkingMessageT, m_pfn_release), 0xB8);

        assert_eq!(size_of::<SteamNetConnectionInfoT>(), 696);
        assert_eq!(offset_of!(SteamNetConnectionInfoT, m_e_state), 0xB0);
        assert_eq!(size_of::<SteamNetConnectionStatusChangedCallbackT>(), 712);
        assert_eq!(size_of::<SteamNetConnectionRealTimeStatusT>(), 120);
        assert_eq!(size_of::<SteamRelayNetworkStatusT>(), 272);

        assert_eq!(size_of::<GameLobbyJoinRequestedT>(), 16);
        assert_eq!(size_of::<GameRichPresenceJoinRequestedT>(), 264);
        assert_eq!(size_of::<LobbyEnterT>(), 24);
        assert_eq!(size_of::<LobbyDataUpdateT>(), 24);
        assert_eq!(size_of::<LobbyChatUpdateT>(), 32);
        assert_eq!(size_of::<LobbyChatMsgT>(), 24);
        assert_eq!(size_of::<LobbyMatchListT>(), 4);
        assert_eq!(size_of::<LobbyCreatedT>(), 16);
    }
}
