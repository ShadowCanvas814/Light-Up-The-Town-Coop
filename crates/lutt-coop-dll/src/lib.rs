//! `winhttp.dll` transparent proxy & native LUTT-Coop runtime entry point.
//!
//! Safety guarantees:
//! - Exports exact 70/70 System32 `winhttp.dll` named symbols via `.def` + `global_asm!`.
//! - Zero static import of `steam_api64.dll`.
//! - Pure passthrough on every executable other than `LightUpTheTown-Win64-Shipping.exe`.
//! - `DllMain` only calls `DisableThreadLibraryCalls` + spawns the async bootstrap thread.

pub mod bg_playtest;
pub mod boot;
pub mod input;
pub mod logger;
pub mod proxy;
pub mod rpc;
pub mod sync;
pub mod ui;
pub mod win32;

#[cfg(not(test))]
mod dll_entry {
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::boot;
    use crate::win32::{
        is_target_shipping_exe, CloseHandle, CreateThread, DisableThreadLibraryCalls, BOOL,
        DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH, DWORD, HMODULE,
    };

    static SELF_HMODULE: AtomicUsize = AtomicUsize::new(0);
    static ACTIVE_IN_GAME: AtomicBool = AtomicBool::new(false);

    #[no_mangle]
    pub unsafe extern "system" fn DllMain(
        hinst: HMODULE,
        reason: DWORD,
        reserved: *mut c_void,
    ) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match reason {
            DLL_PROCESS_ATTACH => {
                SELF_HMODULE.store(hinst as usize, Ordering::Relaxed);
                DisableThreadLibraryCalls(hinst);

                // Guard: only bootstrap inside the UE 5.4.4 Shipping game binary.
                // Launcher (`LightUpTheTown.exe`), CrashReportClient, and other hosts
                // stay 100% pure WinHTTP passthrough with zero threads or file I/O.
                if is_target_shipping_exe() {
                    ACTIVE_IN_GAME.store(true, Ordering::Release);
                    let thread = CreateThread(
                        core::ptr::null(),
                        0,
                        Some(boot::bootstrap_thread_entry),
                        core::ptr::null_mut(),
                        0,
                        core::ptr::null_mut(),
                    );
                    if !thread.is_null() {
                        CloseHandle(thread);
                    }
                }
                1
            }
            DLL_PROCESS_DETACH => {
                // Only perform lock-acquiring teardown on dynamic FreeLibrary (`reserved == null`).
                if reserved.is_null() && ACTIVE_IN_GAME.load(Ordering::Acquire) {
                    boot::shutdown_clean();
                }
                1
            }
            _ => 1,
        }))
        .unwrap_or(1)
    }
}
