//! Zero-hook dynamic `steam_api64.dll` v157 symbol resolver (`GetModuleHandleA` + `GetProcAddress`).
//!
//! NEVER links statically against `steam_api64.lib`, NEVER calls `LoadLibrary`,
//! and NEVER touches `SteamAPI_ManualDispatch_*` so UE5's `OnlineSubsystemSteam`
//! keeps pumping `SteamAPI_RunCallbacks()` without interference.

pub mod types;

use crate::steam_ffi::types::*;
use std::ffi::{c_char, c_void, CStr};
use std::pin::Pin;
use std::sync::Arc;

/// Resolved flat C function pointers from an already-loaded `steam_api64.dll` v157 module.
#[allow(non_snake_case)]
pub struct SteamApi {
    // Core
    pub GetHSteamUser: unsafe extern "C" fn() -> HSteamUser,
    pub RegisterCallback: unsafe extern "C" fn(*mut CCallbackBase, i32),
    pub UnregisterCallback: unsafe extern "C" fn(*mut CCallbackBase),

    // Interface accessors
    pub SteamMatchmaking_v009: unsafe extern "C" fn() -> *mut c_void,
    pub SteamFriends_v017: unsafe extern "C" fn() -> *mut c_void,
    pub SteamNetworkingSockets_v012: unsafe extern "C" fn() -> *mut c_void,
    pub SteamNetworkingUtils_v004: unsafe extern "C" fn() -> *mut c_void,
    pub SteamUser_v021: unsafe extern "C" fn() -> *mut c_void,
    pub SteamUtils_v010: unsafe extern "C" fn() -> *mut c_void,
    pub SteamApps_v008: unsafe extern "C" fn() -> *mut c_void,

    // ISteamMatchmaking
    pub Matchmaking_CreateLobby: unsafe extern "C" fn(*mut c_void, i32, i32) -> SteamAPICallT,
    pub Matchmaking_JoinLobby: unsafe extern "C" fn(*mut c_void, u64) -> SteamAPICallT,
    pub Matchmaking_LeaveLobby: unsafe extern "C" fn(*mut c_void, u64),
    pub Matchmaking_SetLobbyData:
        unsafe extern "C" fn(*mut c_void, u64, *const c_char, *const c_char) -> bool,
    pub Matchmaking_GetLobbyData:
        unsafe extern "C" fn(*mut c_void, u64, *const c_char) -> *const c_char,
    pub Matchmaking_SetLobbyMemberData:
        unsafe extern "C" fn(*mut c_void, u64, *const c_char, *const c_char),
    pub Matchmaking_GetLobbyMemberData:
        unsafe extern "C" fn(*mut c_void, u64, u64, *const c_char) -> *const c_char,
    pub Matchmaking_SetLobbyType: unsafe extern "C" fn(*mut c_void, u64, i32) -> bool,
    pub Matchmaking_SetLobbyJoinable: unsafe extern "C" fn(*mut c_void, u64, bool) -> bool,
    pub Matchmaking_SetLobbyMemberLimit: unsafe extern "C" fn(*mut c_void, u64, i32) -> bool,
    pub Matchmaking_GetLobbyMemberLimit: unsafe extern "C" fn(*mut c_void, u64) -> i32,
    pub Matchmaking_GetNumLobbyMembers: unsafe extern "C" fn(*mut c_void, u64) -> i32,
    pub Matchmaking_GetLobbyMemberByIndex: unsafe extern "C" fn(*mut c_void, u64, i32) -> u64,
    pub Matchmaking_GetLobbyOwner: unsafe extern "C" fn(*mut c_void, u64) -> u64,
    pub Matchmaking_RequestLobbyList: unsafe extern "C" fn(*mut c_void) -> SteamAPICallT,
    pub Matchmaking_AddRequestLobbyListStringFilter:
        unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, i32),
    pub Matchmaking_AddRequestLobbyListDistanceFilter: unsafe extern "C" fn(*mut c_void, i32),
    pub Matchmaking_AddRequestLobbyListResultCountFilter: unsafe extern "C" fn(*mut c_void, i32),
    pub Matchmaking_GetLobbyByIndex: unsafe extern "C" fn(*mut c_void, i32) -> u64,
    pub Matchmaking_SendLobbyChatMsg:
        unsafe extern "C" fn(*mut c_void, u64, *const c_void, i32) -> bool,
    pub Matchmaking_GetLobbyChatEntry: unsafe extern "C" fn(
        *mut c_void,
        u64,
        i32,
        *mut u64,
        *mut c_void,
        i32,
        *mut i32,
    ) -> i32,

    // ISteamFriends
    pub Friends_GetPersonaName: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    pub Friends_GetFriendPersonaName: unsafe extern "C" fn(*mut c_void, u64) -> *const c_char,
    pub Friends_ActivateGameOverlayInviteDialog: unsafe extern "C" fn(*mut c_void, u64),
    pub Friends_SetRichPresence:
        unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> bool,
    pub Friends_ClearRichPresence: unsafe extern "C" fn(*mut c_void),
    pub Friends_GetSmallFriendAvatar: unsafe extern "C" fn(*mut c_void, u64) -> i32,

    // ISteamNetworkingSockets
    pub NetSockets_CreateListenSocketP2P:
        unsafe extern "C" fn(*mut c_void, i32, i32, *const SteamNetworkingConfigValueT) -> HSteamListenSocket,
    pub NetSockets_ConnectP2P: unsafe extern "C" fn(
        *mut c_void,
        *const SteamNetworkingIdentity,
        i32,
        i32,
        *const SteamNetworkingConfigValueT,
    ) -> HSteamNetConnection,
    pub NetSockets_CreateListenSocketIP: unsafe extern "C" fn(
        *mut c_void,
        *const SteamNetworkingIPAddr,
        i32,
        *const SteamNetworkingConfigValueT,
    ) -> HSteamListenSocket,
    pub NetSockets_ConnectByIPAddress: unsafe extern "C" fn(
        *mut c_void,
        *const SteamNetworkingIPAddr,
        i32,
        *const SteamNetworkingConfigValueT,
    ) -> HSteamNetConnection,
    pub NetSockets_AcceptConnection: unsafe extern "C" fn(*mut c_void, HSteamNetConnection) -> i32,
    pub NetSockets_CloseConnection:
        unsafe extern "C" fn(*mut c_void, HSteamNetConnection, i32, *const c_char, bool) -> bool,
    pub NetSockets_CloseListenSocket: unsafe extern "C" fn(*mut c_void, HSteamListenSocket) -> bool,
    pub NetSockets_CreatePollGroup: unsafe extern "C" fn(*mut c_void) -> HSteamNetPollGroup,
    pub NetSockets_DestroyPollGroup: unsafe extern "C" fn(*mut c_void, HSteamNetPollGroup) -> bool,
    pub NetSockets_SetConnectionPollGroup:
        unsafe extern "C" fn(*mut c_void, HSteamNetConnection, HSteamNetPollGroup) -> bool,
    pub NetSockets_SendMessageToConnection: unsafe extern "C" fn(
        *mut c_void,
        HSteamNetConnection,
        *const c_void,
        u32,
        i32,
        *mut i64,
    ) -> i32,
    pub NetSockets_ReceiveMessagesOnConnection: unsafe extern "C" fn(
        *mut c_void,
        HSteamNetConnection,
        *mut *mut SteamNetworkingMessageT,
        i32,
    ) -> i32,
    pub NetSockets_ReceiveMessagesOnPollGroup: unsafe extern "C" fn(
        *mut c_void,
        HSteamNetPollGroup,
        *mut *mut SteamNetworkingMessageT,
        i32,
    ) -> i32,
    pub NetSockets_GetConnectionRealTimeStatus: unsafe extern "C" fn(
        *mut c_void,
        HSteamNetConnection,
        *mut SteamNetConnectionRealTimeStatusT,
        i32,
        *mut c_void,
    ) -> i32,
    pub NetSockets_GetConnectionInfo:
        unsafe extern "C" fn(*mut c_void, HSteamNetConnection, *mut SteamNetConnectionInfoT) -> bool,
    pub NetSockets_RunCallbacks: unsafe extern "C" fn(*mut c_void),
    pub NetSockets_FlushMessagesOnConnection:
        unsafe extern "C" fn(*mut c_void, HSteamNetConnection) -> i32,

    // ISteamNetworkingUtils
    pub NetUtils_InitRelayNetworkAccess: unsafe extern "C" fn(*mut c_void),
    pub NetUtils_GetRelayNetworkStatus:
        unsafe extern "C" fn(*mut c_void, *mut SteamRelayNetworkStatusT) -> i32,
    pub NetUtils_SetGlobalConfigValueInt32: unsafe extern "C" fn(*mut c_void, i32, i32) -> bool,
    pub NetUtils_SetGlobalCallback_ConnStatusChanged: unsafe extern "C" fn(
        *mut c_void,
        Option<unsafe extern "C" fn(*mut SteamNetConnectionStatusChangedCallbackT)>,
    ) -> bool,
    pub NetUtils_SetGlobalCallback_RelayStatusChanged: unsafe extern "C" fn(
        *mut c_void,
        Option<unsafe extern "C" fn(*mut SteamRelayNetworkStatusT)>,
    ) -> bool,

    // ISteamUser
    pub User_GetSteamID: unsafe extern "C" fn(*mut c_void) -> u64,
    pub User_BLoggedOn: unsafe extern "C" fn(*mut c_void) -> bool,

    // ISteamUtils
    pub Utils_GetAppID: unsafe extern "C" fn(*mut c_void) -> u32,
    pub Utils_IsAPICallCompleted:
        unsafe extern "C" fn(*mut c_void, SteamAPICallT, *mut bool) -> bool,
    pub Utils_GetAPICallResult: unsafe extern "C" fn(
        *mut c_void,
        SteamAPICallT,
        *mut c_void,
        i32,
        i32,
        *mut bool,
    ) -> bool,
    pub Utils_GetImageSize: unsafe extern "C" fn(*mut c_void, i32, *mut u32, *mut u32) -> bool,
    pub Utils_GetImageRGBA: unsafe extern "C" fn(*mut c_void, i32, *mut u8, i32) -> bool,

    // ISteamApps
    pub Apps_GetLaunchQueryParam: unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char,

    // Struct helpers
    pub Identity_Clear: unsafe extern "C" fn(*mut SteamNetworkingIdentity),
    pub Identity_SetSteamID64: unsafe extern "C" fn(*mut SteamNetworkingIdentity, u64),
    pub Identity_GetSteamID64: unsafe extern "C" fn(*const SteamNetworkingIdentity) -> u64,
    pub IPAddr_Clear: unsafe extern "C" fn(*mut SteamNetworkingIPAddr),
    pub IPAddr_SetIPv4: unsafe extern "C" fn(*mut SteamNetworkingIPAddr, u32, u16),
    pub Message_Release: unsafe extern "C" fn(*mut SteamNetworkingMessageT),
}

// SAFETY: Function pointers from a loaded process module are thread-safe to share by Arc.
unsafe impl Send for SteamApi {}
unsafe impl Sync for SteamApi {}

impl SteamApi {
    /// Dynamically resolves all required v157 symbols from an already-loaded `steam_api64.dll`.
    /// Returns `None` if `steam_api64.dll` is not loaded or `SteamAPI_GetHSteamUser() == 0`.
    #[cfg(windows)]
    pub fn try_load_loaded_module() -> Option<Arc<Self>> {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

        let hmod = unsafe { GetModuleHandleA(b"steam_api64.dll\0".as_ptr()) };
        if hmod.is_null() {
            return None;
        }

        macro_rules! resolve {
            ($name:literal, $ty:ty) => {{
                let proc = unsafe { GetProcAddress(hmod, concat!($name, "\0").as_ptr()) }?;
                unsafe { std::mem::transmute::<_, $ty>(proc) }
            }};
        }

        let api = Self {
            GetHSteamUser: resolve!("SteamAPI_GetHSteamUser", _),
            RegisterCallback: resolve!("SteamAPI_RegisterCallback", _),
            UnregisterCallback: resolve!("SteamAPI_UnregisterCallback", _),

            SteamMatchmaking_v009: resolve!("SteamAPI_SteamMatchmaking_v009", _),
            SteamFriends_v017: resolve!("SteamAPI_SteamFriends_v017", _),
            SteamNetworkingSockets_v012: resolve!(
                "SteamAPI_SteamNetworkingSockets_SteamAPI_v012",
                _
            ),
            SteamNetworkingUtils_v004: resolve!("SteamAPI_SteamNetworkingUtils_SteamAPI_v004", _),
            SteamUser_v021: resolve!("SteamAPI_SteamUser_v021", _),
            SteamUtils_v010: resolve!("SteamAPI_SteamUtils_v010", _),
            SteamApps_v008: resolve!("SteamAPI_SteamApps_v008", _),

            Matchmaking_CreateLobby: resolve!("SteamAPI_ISteamMatchmaking_CreateLobby", _),
            Matchmaking_JoinLobby: resolve!("SteamAPI_ISteamMatchmaking_JoinLobby", _),
            Matchmaking_LeaveLobby: resolve!("SteamAPI_ISteamMatchmaking_LeaveLobby", _),
            Matchmaking_SetLobbyData: resolve!("SteamAPI_ISteamMatchmaking_SetLobbyData", _),
            Matchmaking_GetLobbyData: resolve!("SteamAPI_ISteamMatchmaking_GetLobbyData", _),
            Matchmaking_SetLobbyMemberData: resolve!(
                "SteamAPI_ISteamMatchmaking_SetLobbyMemberData",
                _
            ),
            Matchmaking_GetLobbyMemberData: resolve!(
                "SteamAPI_ISteamMatchmaking_GetLobbyMemberData",
                _
            ),
            Matchmaking_SetLobbyType: resolve!("SteamAPI_ISteamMatchmaking_SetLobbyType", _),
            Matchmaking_SetLobbyJoinable: resolve!(
                "SteamAPI_ISteamMatchmaking_SetLobbyJoinable",
                _
            ),
            Matchmaking_SetLobbyMemberLimit: resolve!(
                "SteamAPI_ISteamMatchmaking_SetLobbyMemberLimit",
                _
            ),
            Matchmaking_GetLobbyMemberLimit: resolve!(
                "SteamAPI_ISteamMatchmaking_GetLobbyMemberLimit",
                _
            ),
            Matchmaking_GetNumLobbyMembers: resolve!(
                "SteamAPI_ISteamMatchmaking_GetNumLobbyMembers",
                _
            ),
            Matchmaking_GetLobbyMemberByIndex: resolve!(
                "SteamAPI_ISteamMatchmaking_GetLobbyMemberByIndex",
                _
            ),
            Matchmaking_GetLobbyOwner: resolve!("SteamAPI_ISteamMatchmaking_GetLobbyOwner", _),
            Matchmaking_RequestLobbyList: resolve!(
                "SteamAPI_ISteamMatchmaking_RequestLobbyList",
                _
            ),
            Matchmaking_AddRequestLobbyListStringFilter: resolve!(
                "SteamAPI_ISteamMatchmaking_AddRequestLobbyListStringFilter",
                _
            ),
            Matchmaking_AddRequestLobbyListDistanceFilter: resolve!(
                "SteamAPI_ISteamMatchmaking_AddRequestLobbyListDistanceFilter",
                _
            ),
            Matchmaking_AddRequestLobbyListResultCountFilter: resolve!(
                "SteamAPI_ISteamMatchmaking_AddRequestLobbyListResultCountFilter",
                _
            ),
            Matchmaking_GetLobbyByIndex: resolve!("SteamAPI_ISteamMatchmaking_GetLobbyByIndex", _),
            Matchmaking_SendLobbyChatMsg: resolve!(
                "SteamAPI_ISteamMatchmaking_SendLobbyChatMsg",
                _
            ),
            Matchmaking_GetLobbyChatEntry: resolve!(
                "SteamAPI_ISteamMatchmaking_GetLobbyChatEntry",
                _
            ),

            Friends_GetPersonaName: resolve!("SteamAPI_ISteamFriends_GetPersonaName", _),
            Friends_GetFriendPersonaName: resolve!(
                "SteamAPI_ISteamFriends_GetFriendPersonaName",
                _
            ),
            Friends_ActivateGameOverlayInviteDialog: resolve!(
                "SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialog",
                _
            ),
            Friends_SetRichPresence: resolve!("SteamAPI_ISteamFriends_SetRichPresence", _),
            Friends_ClearRichPresence: resolve!("SteamAPI_ISteamFriends_ClearRichPresence", _),
            Friends_GetSmallFriendAvatar: resolve!(
                "SteamAPI_ISteamFriends_GetSmallFriendAvatar",
                _
            ),

            NetSockets_CreateListenSocketP2P: resolve!(
                "SteamAPI_ISteamNetworkingSockets_CreateListenSocketP2P",
                _
            ),
            NetSockets_ConnectP2P: resolve!("SteamAPI_ISteamNetworkingSockets_ConnectP2P", _),
            NetSockets_CreateListenSocketIP: resolve!(
                "SteamAPI_ISteamNetworkingSockets_CreateListenSocketIP",
                _
            ),
            NetSockets_ConnectByIPAddress: resolve!(
                "SteamAPI_ISteamNetworkingSockets_ConnectByIPAddress",
                _
            ),
            NetSockets_AcceptConnection: resolve!(
                "SteamAPI_ISteamNetworkingSockets_AcceptConnection",
                _
            ),
            NetSockets_CloseConnection: resolve!(
                "SteamAPI_ISteamNetworkingSockets_CloseConnection",
                _
            ),
            NetSockets_CloseListenSocket: resolve!(
                "SteamAPI_ISteamNetworkingSockets_CloseListenSocket",
                _
            ),
            NetSockets_CreatePollGroup: resolve!(
                "SteamAPI_ISteamNetworkingSockets_CreatePollGroup",
                _
            ),
            NetSockets_DestroyPollGroup: resolve!(
                "SteamAPI_ISteamNetworkingSockets_DestroyPollGroup",
                _
            ),
            NetSockets_SetConnectionPollGroup: resolve!(
                "SteamAPI_ISteamNetworkingSockets_SetConnectionPollGroup",
                _
            ),
            NetSockets_SendMessageToConnection: resolve!(
                "SteamAPI_ISteamNetworkingSockets_SendMessageToConnection",
                _
            ),
            NetSockets_ReceiveMessagesOnConnection: resolve!(
                "SteamAPI_ISteamNetworkingSockets_ReceiveMessagesOnConnection",
                _
            ),
            NetSockets_ReceiveMessagesOnPollGroup: resolve!(
                "SteamAPI_ISteamNetworkingSockets_ReceiveMessagesOnPollGroup",
                _
            ),
            NetSockets_GetConnectionRealTimeStatus: resolve!(
                "SteamAPI_ISteamNetworkingSockets_GetConnectionRealTimeStatus",
                _
            ),
            NetSockets_GetConnectionInfo: resolve!(
                "SteamAPI_ISteamNetworkingSockets_GetConnectionInfo",
                _
            ),
            NetSockets_RunCallbacks: resolve!("SteamAPI_ISteamNetworkingSockets_RunCallbacks", _),
            NetSockets_FlushMessagesOnConnection: resolve!(
                "SteamAPI_ISteamNetworkingSockets_FlushMessagesOnConnection",
                _
            ),

            NetUtils_InitRelayNetworkAccess: resolve!(
                "SteamAPI_ISteamNetworkingUtils_InitRelayNetworkAccess",
                _
            ),
            NetUtils_GetRelayNetworkStatus: resolve!(
                "SteamAPI_ISteamNetworkingUtils_GetRelayNetworkStatus",
                _
            ),
            NetUtils_SetGlobalConfigValueInt32: resolve!(
                "SteamAPI_ISteamNetworkingUtils_SetGlobalConfigValueInt32",
                _
            ),
            NetUtils_SetGlobalCallback_ConnStatusChanged: resolve!(
                "SteamAPI_ISteamNetworkingUtils_SetGlobalCallback_SteamNetConnectionStatusChanged",
                _
            ),
            NetUtils_SetGlobalCallback_RelayStatusChanged: resolve!(
                "SteamAPI_ISteamNetworkingUtils_SetGlobalCallback_SteamRelayNetworkStatusChanged",
                _
            ),

            User_GetSteamID: resolve!("SteamAPI_ISteamUser_GetSteamID", _),
            User_BLoggedOn: resolve!("SteamAPI_ISteamUser_BLoggedOn", _),

            Utils_GetAppID: resolve!("SteamAPI_ISteamUtils_GetAppID", _),
            Utils_IsAPICallCompleted: resolve!("SteamAPI_ISteamUtils_IsAPICallCompleted", _),
            Utils_GetAPICallResult: resolve!("SteamAPI_ISteamUtils_GetAPICallResult", _),
            Utils_GetImageSize: resolve!("SteamAPI_ISteamUtils_GetImageSize", _),
            Utils_GetImageRGBA: resolve!("SteamAPI_ISteamUtils_GetImageRGBA", _),

            Apps_GetLaunchQueryParam: resolve!("SteamAPI_ISteamApps_GetLaunchQueryParam", _),

            Identity_Clear: resolve!("SteamAPI_SteamNetworkingIdentity_Clear", _),
            Identity_SetSteamID64: resolve!("SteamAPI_SteamNetworkingIdentity_SetSteamID64", _),
            Identity_GetSteamID64: resolve!("SteamAPI_SteamNetworkingIdentity_GetSteamID64", _),
            IPAddr_Clear: resolve!("SteamAPI_SteamNetworkingIPAddr_Clear", _),
            IPAddr_SetIPv4: resolve!("SteamAPI_SteamNetworkingIPAddr_SetIPv4", _),
            Message_Release: resolve!("SteamAPI_SteamNetworkingMessage_t_Release", _),
        };

        if unsafe { (api.GetHSteamUser)() } == 0 {
            return None;
        }
        Some(Arc::new(api))
    }

    #[cfg(not(windows))]
    pub fn try_load_loaded_module() -> Option<Arc<Self>> {
        None
    }

    /// Reads a C string pointer returned by Steamworks safely into an owned `String`.
    pub unsafe fn cstr_to_string(ptr: *const c_char) -> String {
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

/// Pinned RAII wrapper registering a `CCallbackBase` with `SteamAPI_RegisterCallback`
/// and automatically unregistering it on `Drop`.
pub struct RegisteredCallback {
    api: Arc<SteamApi>,
    inner: Pin<Box<CCallbackBase>>,
}

// SAFETY: `CCallbackBase` is pinned on the heap and only mutated by SteamAPI register/unregister.
unsafe impl Send for RegisteredCallback {}

impl RegisteredCallback {
    pub fn register(api: Arc<SteamApi>, vtable: &'static CCallbackVtable, callback_id: i32) -> Self {
        let mut inner = Box::pin(CCallbackBase {
            vtable: vtable as *const CCallbackVtable,
            m_n_callback_flags: 0,
            _pad: [0; 3],
            m_i_callback: 0,
        });
        unsafe {
            let ptr = Pin::as_mut(&mut inner).get_unchecked_mut() as *mut CCallbackBase;
            (api.RegisterCallback)(ptr, callback_id);
        }
        Self { api, inner }
    }
}

impl Drop for RegisteredCallback {
    fn drop(&mut self) {
        unsafe {
            let ptr = Pin::as_mut(&mut self.inner).get_unchecked_mut() as *mut CCallbackBase;
            (self.api.UnregisterCallback)(ptr);
        }
    }
}
