//! Transparent 70/70 WinHTTP proxy forwarding to System32 `winhttp.dll`.
//!
//! Uses `global_asm!` zero-frame tail-call trampolines + `OnceLock` loading the real
//! `winhttp.dll` with `LOAD_LIBRARY_SEARCH_SYSTEM32` (with `%SystemRoot%\System32`
//! fallback for non-standard Windows/Wine/Proton environments).

use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use crate::win32::{
    to_wide_null, GetModuleHandleExW, GetProcAddress, GetSystemDirectoryW, LoadLibraryExW,
    LoadLibraryW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, HMODULE, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

pub const WINHTTP_EXPORT_COUNT: usize = 70;

static REAL_WINHTTP: OnceLock<usize> = OnceLock::new();

#[used]
#[no_mangle]
pub static LUTT_WINHTTP_TARGETS: [AtomicUsize; WINHTTP_EXPORT_COUNT] =
    [const { AtomicUsize::new(0) }; WINHTTP_EXPORT_COUNT];

fn current_module_handle() -> usize {
    let mut hmod: HMODULE = core::ptr::null_mut();
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            load_real_winhttp as *const core::ffi::c_void,
            &mut hmod,
        )
    };
    if ok != 0 {
        hmod as usize
    } else {
        0
    }
}

fn load_real_winhttp() -> usize {
    let self_hmod = current_module_handle();

    // Always resolve via full System32 path FIRST: passing a bare `"winhttp.dll"`
    // to LoadLibraryExW returns our own already-loaded proxy module handle because
    // Windows LdrpFindLoadedDllByName matches loaded DLL basenames before searching.
    let mut sys_dir = [0u16; 512];
    let len = unsafe { GetSystemDirectoryW(sys_dir.as_mut_ptr(), sys_dir.len() as u32) } as usize;
    if len > 0 && len < sys_dir.len() {
        let mut full = String::from_utf16_lossy(&sys_dir[..len]);
        if !full.ends_with('\\') {
            full.push('\\');
        }
        full.push_str("winhttp.dll");
        let wide = to_wide_null(&full);
        let h = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                core::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        let addr = h as usize;
        if addr != 0 && addr != self_hmod {
            return addr;
        }
        let h2 = unsafe { LoadLibraryW(wide.as_ptr()) };
        let addr2 = h2 as usize;
        if addr2 != 0 && addr2 != self_hmod {
            return addr2;
        }
    }

    // Last-resort fallback (only valid when our module isn't named winhttp.dll, e.g. unit test exe).
    let dll_name = to_wide_null("winhttp.dll");
    let h3 = unsafe {
        LoadLibraryExW(
            dll_name.as_ptr(),
            core::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    let addr3 = h3 as usize;
    if addr3 != 0 && addr3 != self_hmod {
        return addr3;
    }
    0
}

#[no_mangle]
pub extern "C" fn lutt_resolve_winhttp_slot(slot: usize) -> usize {
    if slot >= WINHTTP_EXPORT_COUNT {
        return 0;
    }
    let cached = LUTT_WINHTTP_TARGETS[slot].load(Ordering::Acquire);
    if cached != 0 {
        return cached;
    }
    let hmod = *REAL_WINHTTP.get_or_init(load_real_winhttp);
    if hmod == 0 {
        return 0;
    }
    let proc_ptr = unsafe {
        GetProcAddress(
            hmod as HMODULE,
            WINHTTP_EXPORT_CNAMES[slot].as_ptr() as *const i8,
        )
    };
    let addr = proc_ptr as usize;
    if addr != 0 {
        LUTT_WINHTTP_TARGETS[slot].store(addr, Ordering::Release);
    }
    addr
}

/// Eagerly resolve all 70 System32 `winhttp.dll` targets (call OUTSIDE loader lock).
pub fn prewarm_winhttp_exports() -> (usize, usize) {
    let mut resolved = 0usize;
    for slot in 0..WINHTTP_EXPORT_COUNT {
        if lutt_resolve_winhttp_slot(slot) != 0 {
            resolved += 1;
        }
    }
    (resolved, WINHTTP_EXPORT_COUNT)
}

macro_rules! define_winhttp_proxies {
    ($(($idx:literal, $name:ident)),* $(,)?) => {
        pub const WINHTTP_EXPORT_NAMES: [&str; WINHTTP_EXPORT_COUNT] = [
            $(stringify!($name),)*
        ];

        const WINHTTP_EXPORT_CNAMES: [&[u8]; WINHTTP_EXPORT_COUNT] = [
            $(concat!(stringify!($name), "\0").as_bytes(),)*
        ];

        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        core::arch::global_asm!(
            ".text",
            ".p2align 4",
            "lutt_proxy_resolve_common:",
            "sub rsp, 0x88",
            "mov [rsp + 0x20], rcx",
            "mov [rsp + 0x28], rdx",
            "mov [rsp + 0x30], r8",
            "mov [rsp + 0x38], r9",
            "movdqu [rsp + 0x40], xmm0",
            "movdqu [rsp + 0x50], xmm1",
            "movdqu [rsp + 0x60], xmm2",
            "movdqu [rsp + 0x70], xmm3",
            "mov rcx, r10",
            "call {resolver}",
            "mov rcx, [rsp + 0x20]",
            "mov rdx, [rsp + 0x28]",
            "mov r8, [rsp + 0x30]",
            "mov r9, [rsp + 0x38]",
            "movdqu xmm0, [rsp + 0x40]",
            "movdqu xmm1, [rsp + 0x50]",
            "movdqu xmm2, [rsp + 0x60]",
            "movdqu xmm3, [rsp + 0x70]",
            "add rsp, 0x88",
            "test rax, rax",
            "jz 3f",
            "jmp rax",
            "3:",
            "xor eax, eax",
            "ret",
            $(
                ".p2align 4",
                concat!(".globl lutt_proxy_", stringify!($name)),
                concat!("lutt_proxy_", stringify!($name), ":"),
                "lea r11, [rip + {targets}]",
                concat!("mov rax, qword ptr [r11 + ", stringify!($idx), " * 8]"),
                "test rax, rax",
                "jz 2f",
                "jmp rax",
                "2:",
                concat!("mov r10d, ", stringify!($idx)),
                "jmp lutt_proxy_resolve_common",
            )*
            targets = sym LUTT_WINHTTP_TARGETS,
            resolver = sym lutt_resolve_winhttp_slot,
        );
    };
}

define_winhttp_proxies!(
    (0, WinHttpPacJsWorkerMain),
    (1, WinHttpSetSecureLegacyServersAppCompat),
    (2, DllCanUnloadNow),
    (3, DllGetClassObject),
    (4, Private1),
    (5, SvchostPushServiceGlobals),
    (6, WinHttpAddRequestHeaders),
    (7, WinHttpAddRequestHeadersEx),
    (8, WinHttpAutoProxySvcMain),
    (9, WinHttpCheckPlatform),
    (10, WinHttpCloseHandle),
    (11, WinHttpConnect),
    (12, WinHttpConnectionDeletePolicyEntries),
    (13, WinHttpConnectionDeleteProxyInfo),
    (14, WinHttpConnectionFreeNameList),
    (15, WinHttpConnectionFreeProxyInfo),
    (16, WinHttpConnectionFreeProxyList),
    (17, WinHttpConnectionGetNameList),
    (18, WinHttpConnectionGetProxyInfo),
    (19, WinHttpConnectionGetProxyList),
    (20, WinHttpConnectionSetPolicyEntries),
    (21, WinHttpConnectionSetProxyInfo),
    (22, WinHttpConnectionUpdateIfIndexTable),
    (23, WinHttpCrackUrl),
    (24, WinHttpCreateProxyResolver),
    (25, WinHttpCreateUrl),
    (26, WinHttpDetectAutoProxyConfigUrl),
    (27, WinHttpFreeProxyResult),
    (28, WinHttpFreeProxyResultEx),
    (29, WinHttpFreeProxySettings),
    (30, WinHttpGetDefaultProxyConfiguration),
    (31, WinHttpGetIEProxyConfigForCurrentUser),
    (32, WinHttpGetProxyForUrl),
    (33, WinHttpGetProxyForUrlEx),
    (34, WinHttpGetProxyForUrlEx2),
    (35, WinHttpGetProxyForUrlHvsi),
    (36, WinHttpGetProxyResult),
    (37, WinHttpGetProxyResultEx),
    (38, WinHttpGetProxySettingsVersion),
    (39, WinHttpGetTunnelSocket),
    (40, WinHttpOpen),
    (41, WinHttpOpenRequest),
    (42, WinHttpProbeConnectivity),
    (43, WinHttpQueryAuthSchemes),
    (44, WinHttpQueryDataAvailable),
    (45, WinHttpQueryHeaders),
    (46, WinHttpQueryOption),
    (47, WinHttpReadData),
    (48, WinHttpReadProxySettings),
    (49, WinHttpReadProxySettingsHvsi),
    (50, WinHttpReceiveResponse),
    (51, WinHttpResetAutoProxy),
    (52, WinHttpSaveProxyCredentials),
    (53, WinHttpSendRequest),
    (54, WinHttpSetCredentials),
    (55, WinHttpSetDefaultProxyConfiguration),
    (56, WinHttpSetOption),
    (57, WinHttpSetProxySettingsPerUser),
    (58, WinHttpSetStatusCallback),
    (59, WinHttpSetTimeouts),
    (60, WinHttpTimeFromSystemTime),
    (61, WinHttpTimeToSystemTime),
    (62, WinHttpWebSocketClose),
    (63, WinHttpWebSocketCompleteUpgrade),
    (64, WinHttpWebSocketQueryCloseStatus),
    (65, WinHttpWebSocketReceive),
    (66, WinHttpWebSocketSend),
    (67, WinHttpWebSocketShutdown),
    (68, WinHttpWriteData),
    (69, WinHttpWriteProxySettings),
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn def_file_matches_70_exports_and_ordinals() {
        let def = include_str!("../winhttp.def");
        let mut parsed: Vec<(String, String, usize)> = Vec::new();
        for raw in def.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with("LIBRARY") || line.starts_with("EXPORTS") {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            assert!(parts.len() >= 4, "malformed .def line: {line}");
            assert_eq!(parts[1], "=");
            let ord: usize = parts[3]
                .strip_prefix('@')
                .expect("ordinal prefix @")
                .parse()
                .expect("numeric ordinal");
            parsed.push((parts[0].to_string(), parts[2].to_string(), ord));
        }

        assert_eq!(parsed.len(), 70);
        let mut seen = HashSet::new();
        for (idx, (export_name, internal_sym, ord)) in parsed.iter().enumerate() {
            assert_eq!(*ord, idx + 1, "ordinal mismatch for {export_name}");
            assert_eq!(export_name, WINHTTP_EXPORT_NAMES[idx]);
            assert_eq!(internal_sym, &format!("lutt_proxy_{export_name}"));
            assert!(seen.insert(export_name.clone()), "duplicate export {export_name}");
        }
    }

    #[test]
    fn prewarm_resolves_all_70_system32_winhttp_exports() {
        let (resolved, total) = prewarm_winhttp_exports();
        assert_eq!(total, 70);
        assert_eq!(resolved, 70, "expected all 70 System32 winhttp exports to resolve");
    }

    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    #[test]
    fn trampoline_cold_and_hot_path_executes_winhttp_check_platform() {
        extern "system" {
            fn lutt_proxy_WinHttpCheckPlatform() -> i32;
        }
        // Reset slot 9 (WinHttpCheckPlatform) to force cold slow-path first.
        LUTT_WINHTTP_TARGETS[9].store(0, Ordering::SeqCst);
        let cold = unsafe { lutt_proxy_WinHttpCheckPlatform() };
        assert_eq!(cold, 1, "cold slow-path WinHttpCheckPlatform must return TRUE (1)");
        assert_ne!(
            LUTT_WINHTTP_TARGETS[9].load(Ordering::Acquire),
            0,
            "cold slow-path must populate LUTT_WINHTTP_TARGETS[9]"
        );
        let hot = unsafe { lutt_proxy_WinHttpCheckPlatform() };
        assert_eq!(hot, 1, "hot fast-path WinHttpCheckPlatform must return TRUE (1)");
    }
}
