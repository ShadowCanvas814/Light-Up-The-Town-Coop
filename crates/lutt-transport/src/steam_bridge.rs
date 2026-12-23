//! Zero-hook `SteamBridge` managing Steamworks v157 lobbies, invites, Rich Presence,
//! avatars, SDR relay status, launch parameters, and lobby-owner host migration.

use crate::join_code::{generate_join_code, normalize_join_code};
use crate::steam_callbacks::{
    drain_bridge_callbacks, on_conn_status_changed, on_relay_status_changed,
    register_bridge_callbacks, RawSteamCallback,
};
use crate::steam_ffi::types::*;
use crate::steam_ffi::{RegisteredCallback, SteamApi};
use crate::types::{LobbySummary, TransportError, TransportEvent};
use lutt_protocol::messages::{CutsceneSkipMode, LobbyPrivacy, SessionConfig};
use lutt_protocol::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use std::ffi::{c_void, CString};
use std::mem::size_of;
use std::sync::{Arc, OnceLock};

/// Maximum accepted Steam avatar dimension (Large is 184x184; 512 caps hostile/corrupt sizes).
const MAX_STEAM_AVATAR_DIM: u32 = 512;

type GetFriendAvatarFn = unsafe extern "C" fn(*mut c_void, u64) -> i32;

#[derive(Clone, Copy, Debug)]
struct ExtraAvatarFns {
    get_large: Option<GetFriendAvatarFn>,
    get_medium: Option<GetFriendAvatarFn>,
}

/// Resolves `GetLargeFriendAvatar` (`184x184`) and `GetMediumFriendAvatar` (`64x64`) from an
/// already-loaded `steam_api64.dll` without ever calling `LoadLibrary` or modifying `steam_ffi`.
fn resolve_extra_avatar_fns() -> ExtraAvatarFns {
    static CACHE: OnceLock<ExtraAvatarFns> = OnceLock::new();
    *CACHE.get_or_init(|| {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
            unsafe {
                let hmod = GetModuleHandleA(b"steam_api64.dll\0".as_ptr());
                if hmod.is_null() {
                    return ExtraAvatarFns {
                        get_large: None,
                        get_medium: None,
                    };
                }
                let get_large = GetProcAddress(
                    hmod,
                    b"SteamAPI_ISteamFriends_GetLargeFriendAvatar\0".as_ptr(),
                )
                .map(|p| std::mem::transmute::<_, GetFriendAvatarFn>(p));
                let get_medium = GetProcAddress(
                    hmod,
                    b"SteamAPI_ISteamFriends_GetMediumFriendAvatar\0".as_ptr(),
                )
                .map(|p| std::mem::transmute::<_, GetFriendAvatarFn>(p));
                ExtraAvatarFns {
                    get_large,
                    get_medium,
                }
            }
        }
        #[cfg(not(windows))]
        {
            ExtraAvatarFns {
                get_large: None,
                get_medium: None,
            }
        }
    })
}

fn validate_avatar_dims(w: u32, h: u32) -> Option<usize> {
    if w == 0 || h == 0 || w > MAX_STEAM_AVATAR_DIM || h > MAX_STEAM_AVATAR_DIM {
        return None;
    }
    (w as usize).checked_mul(h as usize)?.checked_mul(4)
}

fn try_fetch_avatar_tiers<F>(handles: [i32; 3], mut fetch: F) -> Option<(u32, u32, Vec<u8>)>
where
    F: FnMut(i32) -> Option<(u32, u32, Vec<u8>)>,
{
    for handle in handles {
        if handle <= 0 {
            continue;
        }
        if let Some((w, h, rgba)) = fetch(handle) {
            if validate_avatar_dims(w, h) == Some(rgba.len()) {
                return Some((w, h, rgba));
            }
        }
    }
    None
}

pub const MOD_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Steam lobby metadata keys.
pub mod lobby_key {
    pub const PROTO: &str = "lutt_proto";
    pub const MOD_VER: &str = "lutt_mod_ver";
    pub const HOST_NAME: &str = "lutt_host_name";
    pub const JOIN_CODE: &str = "lutt_join_code";
    pub const WORLD_ID: &str = "lutt_world_id";
    pub const MAP: &str = "lutt_map";
    pub const SKIP_MODE: &str = "lutt_skip_mode";
    pub const IN_PROGRESS: &str = "lutt_in_progress";
}

/// Serializable diagnostic snapshot returned by `SteamBridge::status_snapshot()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamStatusSnapshot {
    pub bound: bool,
    pub force_lan: bool,
    pub steam_id: u64,
    pub persona_name: String,
    pub app_id: u32,
    pub relay_avail: i32,
    pub relay_status_msg: String,
    pub active_lobby_id: Option<u64>,
    pub join_code: Option<String>,
    pub is_lobby_owner: bool,
    pub lobby_members: u32,
}

enum PendingCall {
    CreateLobby {
        handle: SteamAPICallT,
        join_code: String,
        world_id: String,
        map: String,
        skip_mode: String,
    },
    JoinLobby {
        handle: SteamAPICallT,
    },
    RequestPublicLobbies {
        handle: SteamAPICallT,
    },
    FindLobbyByCode {
        handle: SteamAPICallT,
        code: String,
    },
}

/// Returns true when `LUTT_FORCE_LAN` env var forces offline LAN mode (`1`, `true`, `yes`).
pub fn is_force_lan_env() -> bool {
    std::env::var("LUTT_FORCE_LAN")
        .ok()
        .map(|v| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

/// Parses a `+connect_lobby <u64>` token from a command line or Steam Rich Presence string.
pub fn parse_connect_lobby_str(input: &str) -> Option<u64> {
    let trimmed = input.trim();
    if let Ok(id) = trimmed.parse::<u64>() {
        return (id > 0).then_some(id);
    }
    let mut parts = trimmed.split_whitespace();
    while let Some(tok) = parts.next() {
        if tok.eq_ignore_ascii_case("+connect_lobby") {
            if let Some(next) = parts.next() {
                if let Ok(id) = next.trim_matches('"').parse::<u64>() {
                    return (id > 0).then_some(id);
                }
            }
        } else if let Some(rest) = tok
            .strip_prefix("+connect_lobby=")
            .or_else(|| tok.strip_prefix("+CONNECT_LOBBY="))
        {
            if let Ok(id) = rest.trim_matches('"').parse::<u64>() {
                return (id > 0).then_some(id);
            }
        }
    }
    None
}

/// Dynamic zero-hook bridge into UE5's already-loaded `steam_api64.dll` v157.
pub struct SteamBridge {
    api: Option<Arc<SteamApi>>,
    force_lan: bool,
    callbacks: Vec<RegisteredCallback>,
    pending_calls: Vec<PendingCall>,
    active_lobby_id: Option<u64>,
    active_join_code: Option<String>,
    known_host_steam_id: u64,
    last_relay_avail: i32,
    last_relay_msg: String,
}

impl Default for SteamBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl SteamBridge {
    pub fn new() -> Self {
        Self {
            api: None,
            force_lan: is_force_lan_env(),
            callbacks: Vec::new(),
            pending_calls: Vec::new(),
            active_lobby_id: None,
            active_join_code: None,
            known_host_steam_id: 0,
            last_relay_avail: 0,
            last_relay_msg: String::new(),
        }
    }

    pub fn set_force_lan(&mut self, force: bool) {
        self.force_lan = force;
        if force && self.api.is_some() {
            self.leave_lobby();
            self.callbacks.clear();
            self.api = None;
        }
    }

    pub fn is_force_lan(&self) -> bool {
        self.force_lan
    }

    /// Attempts to bind lazily to an already-loaded `steam_api64.dll` (no-op if `LUTT_FORCE_LAN=1`).
    pub fn try_bind(&mut self) -> bool {
        if self.force_lan {
            return false;
        }
        if self.api.is_some() {
            return true;
        }
        let Some(api) = SteamApi::try_load_loaded_module() else {
            return false;
        };
        let callbacks = register_bridge_callbacks(&api);
        unsafe {
            let utils = (api.SteamNetworkingUtils_v004)();
            if !utils.is_null() {
                (api.NetUtils_SetGlobalCallback_ConnStatusChanged)(
                    utils,
                    Some(on_conn_status_changed),
                );
                (api.NetUtils_SetGlobalCallback_RelayStatusChanged)(
                    utils,
                    Some(on_relay_status_changed),
                );
            }
        }
        self.callbacks = callbacks;
        self.api = Some(api);
        true
    }

    pub fn is_bound(&self) -> bool {
        self.api.is_some()
    }

    pub fn api(&self) -> Option<Arc<SteamApi>> {
        self.api.as_ref().map(Arc::clone)
    }

    pub fn steam_id64(&self) -> u64 {
        let Some(api) = &self.api else { return 0 };
        unsafe {
            let user = (api.SteamUser_v021)();
            if user.is_null() {
                0
            } else {
                (api.User_GetSteamID)(user)
            }
        }
    }

    pub fn persona_name(&self) -> String {
        let Some(api) = &self.api else {
            return String::new();
        };
        unsafe {
            let friends = (api.SteamFriends_v017)();
            if friends.is_null() {
                String::new()
            } else {
                SteamApi::cstr_to_string((api.Friends_GetPersonaName)(friends))
            }
        }
    }

    pub fn friend_persona_name(&self, steam_id: u64) -> String {
        let Some(api) = &self.api else {
            return String::new();
        };
        unsafe {
            let friends = (api.SteamFriends_v017)();
            if friends.is_null() {
                String::new()
            } else {
                SteamApi::cstr_to_string((api.Friends_GetFriendPersonaName)(friends, steam_id))
            }
        }
    }

    pub fn app_id(&self) -> u32 {
        let Some(api) = &self.api else { return 0 };
        unsafe {
            let utils = (api.SteamUtils_v010)();
            if utils.is_null() {
                0
            } else {
                (api.Utils_GetAppID)(utils)
            }
        }
    }

    pub fn active_lobby_id(&self) -> Option<u64> {
        self.active_lobby_id
    }

    pub fn active_join_code(&self) -> Option<&str> {
        self.active_join_code.as_deref()
    }

    pub fn is_lobby_owner(&self) -> bool {
        let (Some(api), Some(lobby_id)) = (&self.api, self.active_lobby_id) else {
            return false;
        };
        let local_id = self.steam_id64();
        if local_id == 0 {
            return false;
        }
        unsafe {
            let mm = (api.SteamMatchmaking_v009)();
            !mm.is_null() && (api.Matchmaking_GetLobbyOwner)(mm, lobby_id) == local_id
        }
    }

    /// Pre-warms Valve SDR certificates and POP ping measurements.
    pub fn init_relay_network_access(&self) {
        let Some(api) = &self.api else { return };
        unsafe {
            let utils = (api.SteamNetworkingUtils_v004)();
            if !utils.is_null() {
                (api.NetUtils_InitRelayNetworkAccess)(utils);
            }
        }
    }

    /// Queries current SDR relay availability and status message.
    pub fn relay_network_status(&self) -> (i32, String) {
        let Some(api) = &self.api else {
            return (0, "Steam offline".to_string());
        };
        unsafe {
            let utils = (api.SteamNetworkingUtils_v004)();
            if utils.is_null() {
                return (0, "SteamNetworkingUtils unavailable".to_string());
            }
            let mut details = SteamRelayNetworkStatusT::default();
            let avail = (api.NetUtils_GetRelayNetworkStatus)(utils, &mut details);
            (avail, c_bytes_to_string(&details.m_debug_msg))
        }
    }

    /// Inspects both `ISteamApps::GetLaunchQueryParam("connect_lobby")` and process argv for cold-launch invites.
    pub fn check_launch_connect_lobby(&self) -> Option<u64> {
        if let Some(api) = &self.api {
            unsafe {
                let apps = (api.SteamApps_v008)();
                if !apps.is_null() {
                    let key = CString::new("connect_lobby").ok()?;
                    let raw = SteamApi::cstr_to_string((api.Apps_GetLaunchQueryParam)(
                        apps,
                        key.as_ptr(),
                    ));
                    if let Some(id) = parse_connect_lobby_str(&raw) {
                        return Some(id);
                    }
                }
            }
        }
        let args: Vec<String> = std::env::args().collect();
        parse_connect_lobby_str(&args.join(" "))
    }

    /// Creates a Steam Lobby (`2..=8` players) with a fresh 6-char Crockford Base32 join code.
    pub fn create_lobby(
        &mut self,
        privacy: LobbyPrivacy,
        max_players: u8,
        world_id: &str,
        map: &str,
        skip_mode: &str,
    ) -> Result<String, TransportError> {
        let api = self.api.as_ref().ok_or(TransportError::SteamUnavailable)?;
        let mm = unsafe { (api.SteamMatchmaking_v009)() };
        if mm.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let join_code = generate_join_code();
        let clamped_max = max_players.clamp(2, 8) as i32;
        let handle = unsafe { (api.Matchmaking_CreateLobby)(mm, privacy as i32, clamped_max) };
        if handle == INVALID_API_CALL {
            return Err(TransportError::LobbyError("CreateLobby returned invalid call handle".into()));
        }
        self.pending_calls.push(PendingCall::CreateLobby {
            handle,
            join_code: join_code.clone(),
            world_id: world_id.to_string(),
            map: map.to_string(),
            skip_mode: skip_mode.to_string(),
        });
        Ok(join_code)
    }

    /// Joins an existing Steam Lobby by 64-bit `CSteamID`.
    pub fn join_lobby(&mut self, lobby_id: u64) -> Result<(), TransportError> {
        let api = self.api.as_ref().ok_or(TransportError::SteamUnavailable)?;
        let mm = unsafe { (api.SteamMatchmaking_v009)() };
        if mm.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let handle = unsafe { (api.Matchmaking_JoinLobby)(mm, lobby_id) };
        if handle == INVALID_API_CALL {
            return Err(TransportError::LobbyError("JoinLobby returned invalid call handle".into()));
        }
        self.pending_calls.push(PendingCall::JoinLobby { handle });
        Ok(())
    }

    /// Searches Worldwide Steam lobbies matching `lutt_proto == "2"` and normalized 6-char `lutt_join_code`.
    pub fn find_lobby_by_code(&mut self, code: &str) -> Result<(), TransportError> {
        let norm = normalize_join_code(code)
            .ok_or_else(|| TransportError::InvalidJoinCode(code.to_string()))?;
        let api = self.api.as_ref().ok_or(TransportError::SteamUnavailable)?;
        let mm = unsafe { (api.SteamMatchmaking_v009)() };
        if mm.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let proto_k = CString::new(lobby_key::PROTO).unwrap();
        let proto_v = CString::new(PROTOCOL_VERSION.to_string()).unwrap();
        let code_k = CString::new(lobby_key::JOIN_CODE).unwrap();
        let code_v = CString::new(norm.as_str()).unwrap();
        let handle = unsafe {
            (api.Matchmaking_AddRequestLobbyListStringFilter)(
                mm,
                proto_k.as_ptr(),
                proto_v.as_ptr(),
                lobby_filter::COMPARISON_EQUAL,
            );
            (api.Matchmaking_AddRequestLobbyListStringFilter)(
                mm,
                code_k.as_ptr(),
                code_v.as_ptr(),
                lobby_filter::COMPARISON_EQUAL,
            );
            (api.Matchmaking_AddRequestLobbyListDistanceFilter)(
                mm,
                lobby_filter::DISTANCE_WORLDWIDE,
            );
            (api.Matchmaking_AddRequestLobbyListResultCountFilter)(mm, 10);
            (api.Matchmaking_RequestLobbyList)(mm)
        };
        if handle == INVALID_API_CALL {
            return Err(TransportError::LobbyError("RequestLobbyList failed".into()));
        }
        self.pending_calls
            .push(PendingCall::FindLobbyByCode { handle, code: norm });
        Ok(())
    }

    /// Queries up to 50 Worldwide public lobbies matching `lutt_proto == "2"`.
    pub fn request_public_lobbies(&mut self) -> Result<(), TransportError> {
        let api = self.api.as_ref().ok_or(TransportError::SteamUnavailable)?;
        let mm = unsafe { (api.SteamMatchmaking_v009)() };
        if mm.is_null() {
            return Err(TransportError::SteamUnavailable);
        }
        let proto_k = CString::new(lobby_key::PROTO).unwrap();
        let proto_v = CString::new(PROTOCOL_VERSION.to_string()).unwrap();
        let handle = unsafe {
            (api.Matchmaking_AddRequestLobbyListStringFilter)(
                mm,
                proto_k.as_ptr(),
                proto_v.as_ptr(),
                lobby_filter::COMPARISON_EQUAL,
            );
            (api.Matchmaking_AddRequestLobbyListDistanceFilter)(
                mm,
                lobby_filter::DISTANCE_WORLDWIDE,
            );
            (api.Matchmaking_AddRequestLobbyListResultCountFilter)(mm, 50);
            (api.Matchmaking_RequestLobbyList)(mm)
        };
        if handle == INVALID_API_CALL {
            return Err(TransportError::LobbyError("RequestLobbyList failed".into()));
        }
        self.pending_calls
            .push(PendingCall::RequestPublicLobbies { handle });
        Ok(())
    }

    /// Leaves the active Steam Lobby (if any) and clears Steam Rich Presence.
    pub fn leave_lobby(&mut self) {
        if let (Some(api), Some(lobby_id)) = (&self.api, self.active_lobby_id.take()) {
            unsafe {
                let mm = (api.SteamMatchmaking_v009)();
                if !mm.is_null() {
                    (api.Matchmaking_LeaveLobby)(mm, lobby_id);
                }
            }
        }
        self.active_join_code = None;
        self.known_host_steam_id = 0;
        self.clear_rich_presence();
    }

    /// Updates live Steam Lobby metadata, privacy, member limit, and joinability (Host only).
    pub fn update_lobby_config(&mut self, config: &SessionConfig, map: &str, in_progress: bool) {
        let (Some(api), Some(lobby_id)) = (&self.api, self.active_lobby_id) else {
            return;
        };
        if !self.is_lobby_owner() {
            return;
        }
        let skip_str = skip_mode_label(config.cutscene_skip_mode);
        let in_prog_str = if in_progress { "1" } else { "0" };
        unsafe {
            let mm = (api.SteamMatchmaking_v009)();
            if mm.is_null() {
                return;
            }
            (api.Matchmaking_SetLobbyType)(mm, lobby_id, config.privacy as i32);
            (api.Matchmaking_SetLobbyMemberLimit)(mm, lobby_id, config.max_players.clamp(2, 8) as i32);
            (api.Matchmaking_SetLobbyJoinable)(mm, lobby_id, config.allow_drop_in);
            set_lobby_kv(api, mm, lobby_id, lobby_key::MAP, map);
            set_lobby_kv(api, mm, lobby_id, lobby_key::SKIP_MODE, skip_str);
            set_lobby_kv(api, mm, lobby_id, lobby_key::IN_PROGRESS, in_prog_str);
        }
    }

    /// Sets a per-member lobby attribute (`lutt_ready`, `lutt_zone`, `lutt_outfit_hash`).
    pub fn set_lobby_member_data(&self, key: &str, value: &str) {
        let (Some(api), Some(lobby_id)) = (&self.api, self.active_lobby_id) else {
            return;
        };
        let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) else {
            return;
        };
        unsafe {
            let mm = (api.SteamMatchmaking_v009)();
            if !mm.is_null() {
                (api.Matchmaking_SetLobbyMemberData)(mm, lobby_id, k.as_ptr(), v.as_ptr());
            }
        }
    }

    /// Opens Steam's native Friend Invite Overlay dialog for the active lobby.
    pub fn open_invite_overlay(&self) -> bool {
        let (Some(api), Some(lobby_id)) = (&self.api, self.active_lobby_id) else {
            return false;
        };
        unsafe {
            let friends = (api.SteamFriends_v017)();
            if friends.is_null() {
                return false;
            }
            (api.Friends_ActivateGameOverlayInviteDialog)(friends, lobby_id);
        }
        true
    }

    /// Updates Steam Rich Presence (`connect`, `status`, `steam_player_group`, `steam_player_group_size`).
    pub fn set_rich_presence(&self, zone: &str, cur_players: u32, max_players: u32) {
        let Some(api) = &self.api else { return };
        unsafe {
            let friends = (api.SteamFriends_v017)();
            if friends.is_null() {
                return;
            }
            let status = format!("Co-op: {zone} ({cur_players}/{max_players})");
            set_rp_kv(api, friends, "status", &status);
            if let Some(lobby_id) = self.active_lobby_id {
                let connect = format!("+connect_lobby {lobby_id}");
                let group = lobby_id.to_string();
                let size = cur_players.to_string();
                set_rp_kv(api, friends, "connect", &connect);
                set_rp_kv(api, friends, "steam_player_group", &group);
                set_rp_kv(api, friends, "steam_player_group_size", &size);
            }
        }
    }

    pub fn clear_rich_presence(&self) {
        let Some(api) = &self.api else { return };
        unsafe {
            let friends = (api.SteamFriends_v017)();
            if !friends.is_null() {
                (api.Friends_ClearRichPresence)(friends);
            }
        }
    }

    /// Fetches the crispest available RGBA8 Steam avatar (`Large 184x184` -> `Medium 64x64` ->
    /// `Small 32x32`) via `ISteamFriends` + `GetImageSize` + `GetImageRGBA`, bounded to `<=512x512`.
    pub fn get_small_avatar_rgba(&self, steam_id: u64) -> Option<(u32, u32, Vec<u8>)> {
        let api = self.api.as_ref()?;
        unsafe {
            let friends = (api.SteamFriends_v017)();
            let utils = (api.SteamUtils_v010)();
            if friends.is_null() || utils.is_null() {
                return None;
            }
            let extra = resolve_extra_avatar_fns();
            let large_handle = extra.get_large.map(|f| f(friends, steam_id)).unwrap_or(0);
            let medium_handle = extra.get_medium.map(|f| f(friends, steam_id)).unwrap_or(0);
            let small_handle = (api.Friends_GetSmallFriendAvatar)(friends, steam_id);

            try_fetch_avatar_tiers([large_handle, medium_handle, small_handle], |handle| {
                let (mut w, mut h) = (0u32, 0u32);
                if !(api.Utils_GetImageSize)(utils, handle, &mut w, &mut h) {
                    return None;
                }
                let byte_len = validate_avatar_dims(w, h)?;
                let mut rgba = vec![0u8; byte_len];
                if !(api.Utils_GetImageRGBA)(utils, handle, rgba.as_mut_ptr(), byte_len as i32) {
                    return None;
                }
                Some((w, h, rgba))
            })
        }
    }

    /// Polls pending `SteamAPICall_t` results and drains Steam push callbacks into `TransportEvent`s.
    pub fn poll_events(&mut self) -> Vec<TransportEvent> {
        let mut events = Vec::new();
        self.poll_pending_calls(&mut events);
        self.poll_push_callbacks(&mut events);
        events
    }

    /// Returns a serializable status snapshot for UI and RPC diagnostics.
    pub fn status_snapshot(&self) -> SteamStatusSnapshot {
        let (relay_avail, relay_status_msg) = if self.api.is_some() {
            self.relay_network_status()
        } else {
            (self.last_relay_avail, self.last_relay_msg.clone())
        };
        let lobby_members = match (&self.api, self.active_lobby_id) {
            (Some(api), Some(lid)) => unsafe {
                let mm = (api.SteamMatchmaking_v009)();
                if mm.is_null() {
                    0
                } else {
                    (api.Matchmaking_GetNumLobbyMembers)(mm, lid).max(0) as u32
                }
            },
            _ => 0,
        };
        SteamStatusSnapshot {
            bound: self.is_bound(),
            force_lan: self.force_lan,
            steam_id: self.steam_id64(),
            persona_name: self.persona_name(),
            app_id: self.app_id(),
            relay_avail,
            relay_status_msg,
            active_lobby_id: self.active_lobby_id,
            join_code: self.active_join_code.clone(),
            is_lobby_owner: self.is_lobby_owner(),
            lobby_members,
        }
    }

    fn poll_pending_calls(&mut self, events: &mut Vec<TransportEvent>) {
        let Some(api) = self.api.as_ref().map(Arc::clone) else {
            return;
        };
        let utils = unsafe { (api.SteamUtils_v010)() };
        if utils.is_null() {
            return;
        }

        let mut remaining = Vec::with_capacity(self.pending_calls.len());
        for call in std::mem::take(&mut self.pending_calls) {
            let handle = match &call {
                PendingCall::CreateLobby { handle, .. }
                | PendingCall::JoinLobby { handle }
                | PendingCall::RequestPublicLobbies { handle }
                | PendingCall::FindLobbyByCode { handle, .. } => *handle,
            };
            let mut failed = false;
            let done = unsafe { (api.Utils_IsAPICallCompleted)(utils, handle, &mut failed) };
            if !done {
                remaining.push(call);
                continue;
            }
            match call {
                PendingCall::CreateLobby {
                    handle,
                    join_code,
                    world_id,
                    map,
                    skip_mode,
                } => {
                    let mut res = LobbyCreatedT {
                        m_e_result: 0,
                        _pad: 0,
                        m_ul_steam_id_lobby: 0,
                    };
                    let mut io_fail = false;
                    let ok = unsafe {
                        (api.Utils_GetAPICallResult)(
                            utils,
                            handle,
                            &mut res as *mut _ as *mut c_void,
                            size_of::<LobbyCreatedT>() as i32,
                            callback_id::LOBBY_CREATED,
                            &mut io_fail,
                        )
                    };
                    if ok && !io_fail && res.m_e_result == 1 && res.m_ul_steam_id_lobby != 0 {
                        let lid = res.m_ul_steam_id_lobby;
                        self.active_lobby_id = Some(lid);
                        self.active_join_code = Some(join_code.clone());
                        self.known_host_steam_id = self.steam_id64();
                        let host_name = self.persona_name();
                        unsafe {
                            let mm = (api.SteamMatchmaking_v009)();
                            if !mm.is_null() {
                                set_lobby_kv(&api, mm, lid, lobby_key::PROTO, &PROTOCOL_VERSION.to_string());
                                set_lobby_kv(&api, mm, lid, lobby_key::MOD_VER, MOD_VERSION);
                                set_lobby_kv(&api, mm, lid, lobby_key::HOST_NAME, &host_name);
                                set_lobby_kv(&api, mm, lid, lobby_key::JOIN_CODE, &join_code);
                                set_lobby_kv(&api, mm, lid, lobby_key::WORLD_ID, &world_id);
                                set_lobby_kv(&api, mm, lid, lobby_key::MAP, &map);
                                set_lobby_kv(&api, mm, lid, lobby_key::SKIP_MODE, &skip_mode);
                                set_lobby_kv(&api, mm, lid, lobby_key::IN_PROGRESS, "0");
                            }
                        }
                    }
                    events.push(TransportEvent::LobbyCreated {
                        lobby_id: res.m_ul_steam_id_lobby,
                        join_code,
                        result_code: if io_fail { -1 } else { res.m_e_result },
                    });
                }
                PendingCall::JoinLobby { handle } => {
                    let mut res = LobbyEnterT {
                        m_ul_steam_id_lobby: 0,
                        m_rgf_chat_permissions: 0,
                        m_b_locked: 0,
                        _pad: [0; 3],
                        m_e_chat_room_enter_response: 0,
                        _pad2: 0,
                    };
                    let mut io_fail = false;
                    let ok = unsafe {
                        (api.Utils_GetAPICallResult)(
                            utils,
                            handle,
                            &mut res as *mut _ as *mut c_void,
                            size_of::<LobbyEnterT>() as i32,
                            callback_id::LOBBY_ENTER,
                            &mut io_fail,
                        )
                    };
                    let lid = res.m_ul_steam_id_lobby;
                    let (join_code, host_steam_id, host_name) = if ok && !io_fail && res.m_e_chat_room_enter_response == 1 && lid != 0 {
                        self.active_lobby_id = Some(lid);
                        let mm = unsafe { (api.SteamMatchmaking_v009)() };
                        let jc = unsafe { get_lobby_kv(&api, mm, lid, lobby_key::JOIN_CODE) };
                        let hn = unsafe { get_lobby_kv(&api, mm, lid, lobby_key::HOST_NAME) };
                        let owner = if mm.is_null() {
                            0
                        } else {
                            unsafe { (api.Matchmaking_GetLobbyOwner)(mm, lid) }
                        };
                        self.active_join_code = if jc.is_empty() { None } else { Some(jc.clone()) };
                        self.known_host_steam_id = owner;
                        (jc, owner, hn)
                    } else {
                        (String::new(), 0, String::new())
                    };
                    events.push(TransportEvent::LobbyEntered {
                        lobby_id: lid,
                        join_code,
                        host_steam_id,
                        host_name,
                        response_code: if io_fail { 0 } else { res.m_e_chat_room_enter_response },
                    });
                }
                PendingCall::RequestPublicLobbies { handle } => {
                    let summaries = read_lobby_list_result(&api, utils, handle);
                    events.push(TransportEvent::LobbyListReceived(summaries));
                }
                PendingCall::FindLobbyByCode { handle, code } => {
                    let summaries = read_lobby_list_result(&api, utils, handle);
                    if let Some(first) = summaries.first() {
                        let lid = first.lobby_id;
                        if let Err(e) = self.join_lobby(lid) {
                            events.push(TransportEvent::Error(format!("join code {code}: {e}")));
                        }
                    } else {
                        events.push(TransportEvent::Error(format!(
                            "No lobby found for code {code}"
                        )));
                    }
                    events.push(TransportEvent::LobbyListReceived(summaries));
                }
            }
        }
        self.pending_calls = remaining;
    }

    fn poll_push_callbacks(&mut self, events: &mut Vec<TransportEvent>) {
        let Some(api) = self.api.as_ref().map(Arc::clone) else {
            return;
        };
        for cb in drain_bridge_callbacks() {
            match cb {
                RawSteamCallback::GameLobbyJoinRequested(req) => {
                    events.push(TransportEvent::LobbyJoinRequested {
                        lobby_id: req.m_steam_id_lobby,
                        friend_steam_id: req.m_steam_id_friend,
                        source: "overlay",
                    });
                }
                RawSteamCallback::GameRichPresenceJoinRequested(req) => {
                    let connect = c_bytes_to_string(&req.m_rgch_connect);
                    if let Some(lobby_id) = parse_connect_lobby_str(&connect) {
                        events.push(TransportEvent::LobbyJoinRequested {
                            lobby_id,
                            friend_steam_id: req.m_steam_id_friend,
                            source: "rich_presence",
                        });
                    }
                }
                RawSteamCallback::LobbyChatUpdate(upd) => {
                    let name = self.friend_persona_name(upd.m_ul_steam_id_user_changed);
                    events.push(TransportEvent::LobbyMemberUpdated {
                        steam_id: upd.m_ul_steam_id_user_changed,
                        name,
                        state_change: upd.m_rgf_chat_member_state_change,
                    });
                    self.check_host_migration(&api, upd.m_ul_steam_id_lobby, events);
                }
                RawSteamCallback::LobbyDataUpdate(upd) => {
                    if upd.m_b_success != 0 {
                        self.check_host_migration(&api, upd.m_ul_steam_id_lobby, events);
                    }
                }
                RawSteamCallback::LobbyChatMsg(_) => {}
                RawSteamCallback::RelayNetworkStatus(st) => {
                    let msg = c_bytes_to_string(&st.m_debug_msg);
                    self.last_relay_avail = st.m_e_avail;
                    self.last_relay_msg = msg.clone();
                    events.push(TransportEvent::RelayStatusChanged {
                        avail: st.m_e_avail,
                        status_msg: msg,
                    });
                }
            }
        }
    }

    fn check_host_migration(
        &mut self,
        api: &Arc<SteamApi>,
        lobby_id: u64,
        events: &mut Vec<TransportEvent>,
    ) {
        if self.active_lobby_id != Some(lobby_id) {
            return;
        }
        let owner = unsafe {
            let mm = (api.SteamMatchmaking_v009)();
            if mm.is_null() {
                0
            } else {
                (api.Matchmaking_GetLobbyOwner)(mm, lobby_id)
            }
        };
        if owner != 0 && self.known_host_steam_id != 0 && owner != self.known_host_steam_id {
            self.known_host_steam_id = owner;
            let is_local_host = owner == self.steam_id64();
            if is_local_host {
                let host_name = self.persona_name();
                unsafe {
                    let mm = (api.SteamMatchmaking_v009)();
                    if !mm.is_null() {
                        set_lobby_kv(api, mm, lobby_id, lobby_key::HOST_NAME, &host_name);
                    }
                }
            }
            events.push(TransportEvent::HostMigrated {
                new_host_steam_id: owner,
                is_local_host,
            });
        }
    }
}

fn read_lobby_list_result(
    api: &Arc<SteamApi>,
    utils: *mut c_void,
    handle: SteamAPICallT,
) -> Vec<LobbySummary> {
    let mut res = LobbyMatchListT {
        m_n_lobbies_matching: 0,
    };
    let mut io_fail = false;
    let ok = unsafe {
        (api.Utils_GetAPICallResult)(
            utils,
            handle,
            &mut res as *mut _ as *mut c_void,
            size_of::<LobbyMatchListT>() as i32,
            callback_id::LOBBY_MATCH_LIST,
            &mut io_fail,
        )
    };
    if !ok || io_fail {
        return Vec::new();
    }
    let mm = unsafe { (api.SteamMatchmaking_v009)() };
    if mm.is_null() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(res.m_n_lobbies_matching as usize);
    for idx in 0..res.m_n_lobbies_matching {
        unsafe {
            let lid = (api.Matchmaking_GetLobbyByIndex)(mm, idx as i32);
            if lid == 0 {
                continue;
            }
            let members = (api.Matchmaking_GetNumLobbyMembers)(mm, lid).max(0) as u32;
            let max_members = (api.Matchmaking_GetLobbyMemberLimit)(mm, lid).max(0) as u32;
            out.push(LobbySummary {
                lobby_id: lid,
                host_name: get_lobby_kv(api, mm, lid, lobby_key::HOST_NAME),
                join_code: get_lobby_kv(api, mm, lid, lobby_key::JOIN_CODE),
                world_id: get_lobby_kv(api, mm, lid, lobby_key::WORLD_ID),
                map_name: get_lobby_kv(api, mm, lid, lobby_key::MAP),
                skip_mode: get_lobby_kv(api, mm, lid, lobby_key::SKIP_MODE),
                members,
                max_members,
                in_progress: get_lobby_kv(api, mm, lid, lobby_key::IN_PROGRESS) == "1",
            });
        }
    }
    out
}

unsafe fn set_lobby_kv(
    api: &SteamApi,
    mm: *mut c_void,
    lobby_id: u64,
    key: &str,
    value: &str,
) {
    if let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) {
        (api.Matchmaking_SetLobbyData)(mm, lobby_id, k.as_ptr(), v.as_ptr());
    }
}

unsafe fn get_lobby_kv(api: &SteamApi, mm: *mut c_void, lobby_id: u64, key: &str) -> String {
    if mm.is_null() {
        return String::new();
    }
    let Ok(k) = CString::new(key) else {
        return String::new();
    };
    SteamApi::cstr_to_string((api.Matchmaking_GetLobbyData)(mm, lobby_id, k.as_ptr()))
}

unsafe fn set_rp_kv(api: &SteamApi, friends: *mut c_void, key: &str, value: &str) {
    if let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) {
        (api.Friends_SetRichPresence)(friends, k.as_ptr(), v.as_ptr());
    }
}

pub fn skip_mode_label(mode: CutsceneSkipMode) -> &'static str {
    match mode {
        CutsceneSkipMode::Unanimous => "unanimous",
        CutsceneSkipMode::Majority => "majority",
        CutsceneSkipMode::HostOnly => "host",
        CutsceneSkipMode::Anyone => "any",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connect_lobby_variants() {
        assert_eq!(parse_connect_lobby_str("109775241234567890"), Some(109775241234567890));
        assert_eq!(
            parse_connect_lobby_str("LightUpTheTown.exe +connect_lobby 109775241234567890 -windowed"),
            Some(109775241234567890)
        );
        assert_eq!(
            parse_connect_lobby_str("+connect_lobby=109775241234567890"),
            Some(109775241234567890)
        );
        assert_eq!(parse_connect_lobby_str("+connect_lobby 0"), None);
        assert_eq!(parse_connect_lobby_str("--unrelated"), None);
    }

    #[test]
    fn steam_avatar_tiers_prefer_large_then_medium_then_small_with_bounds() {
        let make_rgba = |w: u32, h: u32, tag: u8| Some((w, h, vec![tag; (w * h * 4) as usize]));

        // Prefers Large (184x184) when all tiers are ready
        let got = try_fetch_avatar_tiers([30, 20, 10], |h| match h {
            30 => make_rgba(184, 184, 0xAA),
            20 => make_rgba(64, 64, 0xBB),
            10 => make_rgba(32, 32, 0xCC),
            _ => None,
        });
        let (w, h, rgba) = got.expect("large avatar must succeed");
        assert_eq!((w, h), (184, 184));
        assert_eq!(rgba[0], 0xAA);

        // Falls back to Medium (64x64) when Large is async-pending (-1)
        let got_med = try_fetch_avatar_tiers([-1, 20, 10], |h| match h {
            20 => make_rgba(64, 64, 0xBB),
            10 => make_rgba(32, 32, 0xCC),
            _ => None,
        });
        assert_eq!(got_med.as_ref().map(|v| (v.0, v.1, v.2[0])), Some((64, 64, 0xBB)));

        // Falls back to Small (32x32) when Large exceeds 512x512 bound and Medium is missing (0)
        let got_small = try_fetch_avatar_tiers([99, 0, 10], |h| match h {
            99 => make_rgba(513, 513, 0xFF),
            10 => make_rgba(32, 32, 0xCC),
            _ => None,
        });
        assert_eq!(got_small.as_ref().map(|v| (v.0, v.1, v.2[0])), Some((32, 32, 0xCC)));

        // Rejects zero or oversized dimensions
        assert_eq!(validate_avatar_dims(0, 32), None);
        assert_eq!(validate_avatar_dims(32, 0), None);
        assert_eq!(validate_avatar_dims(513, 184), None);
        assert_eq!(validate_avatar_dims(184, 184), Some(184 * 184 * 4));
        assert_eq!(validate_avatar_dims(512, 512), Some(512 * 512 * 4));

        // Never panics or loads steam_api64.dll in headless unit tests
        let extra = resolve_extra_avatar_fns();
        assert!(extra.get_large.is_none());
        assert!(extra.get_medium.is_none());
    }
}
