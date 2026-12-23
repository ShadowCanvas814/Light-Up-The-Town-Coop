//! MSVC x64 `CCallbackBase` trampolines and global lock-guarded event queues for Steamworks v157.
//!
//! Callbacks only copy plain POD structs into `Mutex<VecDeque<_>>` and never invoke nested
//! Steam API functions from inside Steam's `SteamAPI_RunCallbacks()` stack frame.

use crate::steam_ffi::types::*;
use crate::steam_ffi::{RegisteredCallback, SteamApi};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Raw Steam push-callback payloads queued safely from `SteamAPI_RunCallbacks()`.
#[derive(Debug, Clone)]
pub enum RawSteamCallback {
    GameLobbyJoinRequested(GameLobbyJoinRequestedT),
    GameRichPresenceJoinRequested(GameRichPresenceJoinRequestedT),
    LobbyDataUpdate(LobbyDataUpdateT),
    LobbyChatUpdate(LobbyChatUpdateT),
    LobbyChatMsg(LobbyChatMsgT),
    RelayNetworkStatus(SteamRelayNetworkStatusT),
}

static BRIDGE_QUEUE: OnceLock<Mutex<VecDeque<RawSteamCallback>>> = OnceLock::new();
static CONN_STATUS_QUEUE: OnceLock<Mutex<VecDeque<SteamNetConnectionStatusChangedCallbackT>>> =
    OnceLock::new();
static CALLBACK_PANIC_COUNT: AtomicU64 = AtomicU64::new(0);

/// Total number of panics caught across Steam `extern "C"` callback boundaries.
pub fn callback_panic_count() -> u64 {
    CALLBACK_PANIC_COUNT.load(Ordering::Relaxed)
}

fn bridge_queue() -> &'static Mutex<VecDeque<RawSteamCallback>> {
    BRIDGE_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn conn_status_queue() -> &'static Mutex<VecDeque<SteamNetConnectionStatusChangedCallbackT>> {
    CONN_STATUS_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

pub fn drain_bridge_callbacks() -> Vec<RawSteamCallback> {
    let mut guard = bridge_queue().lock().unwrap_or_else(|e| e.into_inner());
    guard.drain(..).collect()
}

pub fn drain_conn_status_callbacks() -> Vec<SteamNetConnectionStatusChangedCallbackT> {
    let mut guard = conn_status_queue().lock().unwrap_or_else(|e| e.into_inner());
    guard.drain(..).collect()
}

/// Plain C callback passed to `ISteamNetworkingUtils::SetGlobalCallback_SteamNetConnectionStatusChanged`.
pub unsafe extern "C" fn on_conn_status_changed(
    info: *mut SteamNetConnectionStatusChangedCallbackT,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if info.is_null() {
            return;
        }
        let snapshot = *info;
        let mut q = conn_status_queue()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if q.len() < 512 {
            q.push_back(snapshot);
        }
    }));
    if res.is_err() {
        CALLBACK_PANIC_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

/// Plain C callback passed to `ISteamNetworkingUtils::SetGlobalCallback_SteamRelayNetworkStatusChanged`.
pub unsafe extern "C" fn on_relay_status_changed(info: *mut SteamRelayNetworkStatusT) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if info.is_null() {
            return;
        }
        let snapshot = *info;
        let mut q = bridge_queue().lock().unwrap_or_else(|e| e.into_inner());
        if q.len() < 512 {
            q.push_back(RawSteamCallback::RelayNetworkStatus(snapshot));
        }
    }));
    if res.is_err() {
        CALLBACK_PANIC_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

macro_rules! define_callback_vtable {
    ($vtable_name:ident, $payload_ty:ty, $variant:ident) => {
        unsafe extern "C" fn run_1arg(_this: *mut CCallbackBase, pv_param: *mut c_void) {
            let res = catch_unwind(AssertUnwindSafe(|| {
                if pv_param.is_null() {
                    return;
                }
                let val = *(pv_param as *const $payload_ty);
                let mut q = bridge_queue().lock().unwrap_or_else(|e| e.into_inner());
                if q.len() < 512 {
                    q.push_back(RawSteamCallback::$variant(val));
                }
            }));
            if res.is_err() {
                CALLBACK_PANIC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        }

        unsafe extern "C" fn run_3arg(
            this: *mut CCallbackBase,
            pv_param: *mut c_void,
            io_failure: bool,
            _api_call: u64,
        ) {
            let res = catch_unwind(AssertUnwindSafe(|| {
                if !io_failure {
                    run_1arg(this, pv_param);
                }
            }));
            if res.is_err() {
                CALLBACK_PANIC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        }

        unsafe extern "C" fn get_size(_this: *mut CCallbackBase) -> i32 {
            match catch_unwind(AssertUnwindSafe(|| size_of::<$payload_ty>() as i32)) {
                Ok(sz) => sz,
                Err(_) => {
                    CALLBACK_PANIC_COUNT.fetch_add(1, Ordering::Relaxed);
                    0
                }
            }
        }

        static $vtable_name: CCallbackVtable = CCallbackVtable {
            // Slot 0: 3-arg Run (MSVC x64 reversed overload slot order)
            run_with_io_failure: run_3arg,
            // Slot 1: 1-arg Run
            run: run_1arg,
            // Slot 2: GetCallbackSizeBytes
            get_callback_size_bytes: get_size,
        };
    };
}

mod vtables {
    use super::*;

    mod lobby_join_req {
        use super::*;
        define_callback_vtable!(VTABLE, GameLobbyJoinRequestedT, GameLobbyJoinRequested);
        pub static REF: &CCallbackVtable = &VTABLE;
    }

    mod rp_join_req {
        use super::*;
        define_callback_vtable!(
            VTABLE,
            GameRichPresenceJoinRequestedT,
            GameRichPresenceJoinRequested
        );
        pub static REF: &CCallbackVtable = &VTABLE;
    }

    mod lobby_data_upd {
        use super::*;
        define_callback_vtable!(VTABLE, LobbyDataUpdateT, LobbyDataUpdate);
        pub static REF: &CCallbackVtable = &VTABLE;
    }

    mod lobby_chat_upd {
        use super::*;
        define_callback_vtable!(VTABLE, LobbyChatUpdateT, LobbyChatUpdate);
        pub static REF: &CCallbackVtable = &VTABLE;
    }

    mod lobby_chat_msg {
        use super::*;
        define_callback_vtable!(VTABLE, LobbyChatMsgT, LobbyChatMsg);
        pub static REF: &CCallbackVtable = &VTABLE;
    }

    pub fn register_all(api: &Arc<SteamApi>) -> Vec<RegisteredCallback> {
        vec![
            RegisteredCallback::register(
                Arc::clone(api),
                lobby_join_req::REF,
                callback_id::GAME_LOBBY_JOIN_REQUESTED,
            ),
            RegisteredCallback::register(
                Arc::clone(api),
                rp_join_req::REF,
                callback_id::GAME_RICH_PRESENCE_JOIN_REQUESTED,
            ),
            RegisteredCallback::register(
                Arc::clone(api),
                lobby_data_upd::REF,
                callback_id::LOBBY_DATA_UPDATE,
            ),
            RegisteredCallback::register(
                Arc::clone(api),
                lobby_chat_upd::REF,
                callback_id::LOBBY_CHAT_UPDATE,
            ),
            RegisteredCallback::register(
                Arc::clone(api),
                lobby_chat_msg::REF,
                callback_id::LOBBY_CHAT_MSG,
            ),
        ]
    }
}

/// Registers all 5 Steam push callbacks (333, 337, 505, 506, 507) with RAII cleanup.
pub fn register_bridge_callbacks(api: &Arc<SteamApi>) -> Vec<RegisteredCallback> {
    vtables::register_all(api)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn steam_extern_c_callbacks_null_safe_and_vtable_roundtrip() {
        let before_panics = callback_panic_count();
        unsafe {
            // Null pointers must return cleanly with zero panics / UB.
            on_conn_status_changed(ptr::null_mut());
            on_relay_status_changed(ptr::null_mut());

            let mut relay = SteamRelayNetworkStatusT::default();
            relay.m_e_avail = 100;
            on_relay_status_changed(&mut relay);

            let mut req = GameLobbyJoinRequestedT {
                m_steam_id_lobby: 123456789,
                m_steam_id_friend: 987654321,
            };
            // Exercise all 3 MSVC vtable slots (get_size, run_1arg, run_3arg with io_failure=false/true).
            let mut base = CCallbackBase {
                vtable: ptr::null(),
                m_n_callback_flags: 0,
                _pad: [0; 3],
                m_i_callback: callback_id::GAME_LOBBY_JOIN_REQUESTED,
            };
            // Null pv_param through vtable slots must not panic.
            let _ = drain_bridge_callbacks();
            define_callback_vtable!(TEST_VT, GameLobbyJoinRequestedT, GameLobbyJoinRequested);
            assert_eq!(
                (TEST_VT.get_callback_size_bytes)(&mut base),
                size_of::<GameLobbyJoinRequestedT>() as i32
            );
            (TEST_VT.run)(&mut base, ptr::null_mut());
            (TEST_VT.run_with_io_failure)(&mut base, &mut req as *mut _ as *mut c_void, true, 1);
            assert!(drain_bridge_callbacks().is_empty());

            (TEST_VT.run_with_io_failure)(&mut base, &mut req as *mut _ as *mut c_void, false, 2);
            let drained = drain_bridge_callbacks();
            assert_eq!(drained.len(), 1);
            match &drained[0] {
                RawSteamCallback::GameLobbyJoinRequested(got) => {
                    assert_eq!(got.m_steam_id_lobby, 123456789);
                    assert_eq!(got.m_steam_id_friend, 987654321);
                }
                other => panic!("unexpected callback variant: {other:?}"),
            }
        }
        assert_eq!(callback_panic_count(), before_panics);
    }
}
