//! Minimal Win32 FFI bindings for `lutt-coop-dll`.
//!
//! Strictly avoids any static dependency on `steam_api64.dll` and NEVER binds
//! foreground-stealing or minimize APIs (`SetForegroundWindow`, `BringWindowToTop`,
//! `AllowSetForegroundWindow`, `ShowWindow(SW_MINIMIZE)`).

#![allow(non_snake_case, non_camel_case_types, dead_code)]

use core::ffi::c_void;

pub type HMODULE = *mut c_void;
pub type HANDLE = *mut c_void;
pub type HWND = *mut c_void;
pub type BOOL = i32;
pub type DWORD = u32;
pub type WORD = u16;
pub type UINT = u32;
pub type LPCWSTR = *const u16;
pub type LPWSTR = *mut u16;
pub type LPCSTR = *const i8;
pub type LPTHREAD_START_ROUTINE = Option<unsafe extern "system" fn(*mut c_void) -> DWORD>;

pub const DLL_PROCESS_DETACH: DWORD = 0;
pub const DLL_PROCESS_ATTACH: DWORD = 1;

pub const LOAD_LIBRARY_SEARCH_SYSTEM32: DWORD = 0x0000_0800;
pub const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: DWORD = 0x0000_0004;
pub const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: DWORD = 0x0000_0002;

pub const ES_SYSTEM_REQUIRED: DWORD = 0x0000_0001;
pub const ES_CONTINUOUS: DWORD = 0x8000_0000;

pub const PROCESS_POWER_THROTTLING_CURRENT_VERSION: DWORD = 1;
pub const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: DWORD = 0x0000_0001;
pub const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: DWORD = 0x0000_0004;
pub const PROCESS_INFORMATION_CLASS_POWER_THROTTLING: i32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SYSTEMTIME {
    pub wYear: WORD,
    pub wMonth: WORD,
    pub wDayOfWeek: WORD,
    pub wDay: WORD,
    pub wHour: WORD,
    pub wMinute: WORD,
    pub wSecond: WORD,
    pub wMilliseconds: WORD,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PROCESS_POWER_THROTTLING_STATE {
    pub Version: DWORD,
    pub ControlMask: DWORD,
    pub StateMask: DWORD,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PROCESS_MEMORY_COUNTERS {
    pub cb: DWORD,
    pub PageFaultCount: DWORD,
    pub PeakWorkingSetSize: usize,
    pub WorkingSetSize: usize,
    pub QuotaPeakPagedPoolUsage: usize,
    pub QuotaPagedPoolUsage: usize,
    pub QuotaPeakNonPagedPoolUsage: usize,
    pub QuotaNonPagedPoolUsage: usize,
    pub PagefileUsage: usize,
    pub PeakPagefileUsage: usize,
}

#[link(name = "kernel32")]
extern "system" {
    pub fn DisableThreadLibraryCalls(hLibModule: HMODULE) -> BOOL;
    pub fn CreateThread(
        lpThreadAttributes: *const c_void,
        dwStackSize: usize,
        lpStartAddress: LPTHREAD_START_ROUTINE,
        lpParameter: *mut c_void,
        dwCreationFlags: DWORD,
        lpThreadId: *mut DWORD,
    ) -> HANDLE;
    pub fn CloseHandle(hObject: HANDLE) -> BOOL;
    pub fn GetModuleFileNameW(hModule: HMODULE, lpFilename: LPWSTR, nSize: DWORD) -> DWORD;
    pub fn GetModuleHandleW(lpModuleName: LPCWSTR) -> HMODULE;
    pub fn GetModuleHandleExW(
        dwFlags: DWORD,
        lpModuleName: *const c_void,
        phModule: *mut HMODULE,
    ) -> BOOL;
    pub fn LoadLibraryExW(lpLibFileName: LPCWSTR, hFile: HANDLE, dwFlags: DWORD) -> HMODULE;
    pub fn LoadLibraryW(lpLibFileName: LPCWSTR) -> HMODULE;
    pub fn GetSystemDirectoryW(lpBuffer: LPWSTR, uSize: UINT) -> UINT;
    pub fn GetProcAddress(hModule: HMODULE, lpProcName: LPCSTR) -> *const c_void;
    pub fn GetCurrentProcessId() -> DWORD;
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn GetLocalTime(lpSystemTime: *mut SYSTEMTIME);
    pub fn SetThreadExecutionState(esFlags: DWORD) -> DWORD;
    pub fn SetProcessInformation(
        hProcess: HANDLE,
        ProcessInformationClass: i32,
        ProcessInformation: *const c_void,
        ProcessInformationSize: DWORD,
    ) -> BOOL;
    pub fn OutputDebugStringA(lpOutputString: LPCSTR);
    pub fn K32GetProcessMemoryInfo(
        Process: HANDLE,
        ppsmemCounters: *mut PROCESS_MEMORY_COUNTERS,
        cb: DWORD,
    ) -> BOOL;
}

#[link(name = "user32")]
extern "system" {
    /// Read-only observation of the current foreground HWND (never mutates focus).
    pub fn GetForegroundWindow() -> HWND;
    /// Read-only query for the owning process ID of a window handle.
    pub fn GetWindowThreadProcessId(hWnd: HWND, lpdwProcessId: *mut DWORD) -> DWORD;
}

/// Returns `true` iff the desktop foreground window belongs to the current process (read-only).
pub fn is_current_process_foreground() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let mut fg_pid: DWORD = 0;
        let _ = GetWindowThreadProcessId(fg, &mut fg_pid);
        fg_pid != 0 && fg_pid == GetCurrentProcessId()
    }
}

/// Read-only query of the current process working set in bytes (`0` on failure).
pub fn current_working_set_bytes() -> u64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: core::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as DWORD,
        ..PROCESS_MEMORY_COUNTERS::default()
    };
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            core::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as DWORD,
        )
    };
    if ok != 0 {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

/// Encode a UTF-8 string into a null-terminated UTF-16 buffer for Win32 `*W` APIs.
pub fn to_wide_null(s: &str) -> Vec<u16> {
    let mut out: Vec<u16> = s.encode_utf16().collect();
    out.push(0);
    out
}

/// Read the current process executable full path (loader-lock safe).
pub fn current_exe_path_string() -> String {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(core::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 {
        return String::new();
    }
    let len = (len as usize).min(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Extract the ASCII-lowercased filename portion of a Windows path.
pub fn basename_from_path(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Return true iff the current host process is `LightUpTheTown-Win64-Shipping.exe`.
/// Safe to invoke under the Windows DLL loader lock (uses stack buffer only).
pub fn is_target_shipping_exe() -> bool {
    const TARGET: &[u8] = b"lightupthetown-win64-shipping.exe";
    let mut buf = [0u16; 512];
    let len = unsafe { GetModuleFileNameW(core::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len > buf.len() {
        return false;
    }
    let mut start = 0usize;
    for (i, &ch) in buf[..len].iter().enumerate() {
        if ch == b'\\' as u16 || ch == b'/' as u16 {
            start = i + 1;
        }
    }
    let name = &buf[start..len];
    if name.len() != TARGET.len() {
        return false;
    }
    for (&w, &expected) in name.iter().zip(TARGET.iter()) {
        if w > 0x7F {
            return false;
        }
        let lower = (w as u8).to_ascii_lowercase();
        if lower != expected {
            return false;
        }
    }
    true
}

/// Check if a DLL module is already loaded in the current process without loading it.
pub fn is_module_loaded(name: &str) -> bool {
    let wide = to_wide_null(name);
    unsafe { !GetModuleHandleW(wide.as_ptr()).is_null() }
}

/// Format current local wall-clock timestamp as `YYYY-MM-DD HH:MM:SS.mmm`.
pub fn local_timestamp_string() -> String {
    let mut st = SYSTEMTIME::default();
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}
