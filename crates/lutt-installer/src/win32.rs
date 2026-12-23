//! Zero-dependency Win32 FFI helpers for Registry, Toolhelp32 process checks,
//! atomic `MoveFileExW`, console detachment, Shell launch, folder browse, and timestamps.

use std::ffi::{c_void, OsStr, OsString};
use std::io;
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;

pub const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
pub const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;

const KEY_READ: u32 = 0x0002_0019;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const INVALID_HANDLE_VALUE: isize = -1;

const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;

const SW_SHOWNORMAL: i32 = 1;
const COINIT_APARTMENTTHREADED: u32 = 0x2;
const BIF_RETURNONLYFSDIRS: u32 = 0x0000_0001;
const BIF_NEWDIALOGSTYLE: u32 = 0x0000_0040;
const BIF_NONEWFOLDERBUTTON: u32 = 0x0000_0200;

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SystemTime {
    pub year: u16,
    pub month: u16,
    pub day_of_week: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub milliseconds: u16,
}

#[repr(C)]
struct BrowseInfoW {
    hwnd_owner: isize,
    pidl_root: *const c_void,
    psz_display_name: *mut u16,
    lpsz_title: *const u16,
    ul_flags: u32,
    lpfn: *const c_void,
    l_param: isize,
    i_image: i32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
    fn Process32FirstW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
    fn CloseHandle(h_object: isize) -> i32;
    fn MoveFileExW(lp_existing_file_name: *const u16, lp_new_file_name: *const u16, dw_flags: u32) -> i32;
    fn GetConsoleProcessList(lpdw_process_list: *mut u32, dw_process_count: u32) -> u32;
    fn FreeConsole() -> i32;
    fn GetLocalTime(lp_system_time: *mut SystemTime);
}

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        h_key: isize,
        lp_sub_key: *const u16,
        ul_options: u32,
        sam_desired: u32,
        phk_result: *mut isize,
    ) -> i32;
    fn RegQueryValueExW(
        h_key: isize,
        lp_value_name: *const u16,
        lp_reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegCloseKey(h_key: isize) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: isize,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
    fn SHBrowseForFolderW(lpbi: *mut BrowseInfoW) -> *mut c_void;
    fn SHGetPathFromIDListW(pidl: *const c_void, psz_path: *mut u16) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_coinit: u32) -> i32;
    fn CoUninitialize();
    fn CoTaskMemFree(pv: *mut c_void);
}

/// Encode a Rust `&OsStr` as NUL-terminated UTF-16 for Win32 `*W` APIs.
pub fn to_wide_os(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Encode a Rust `&str` as NUL-terminated UTF-16.
pub fn to_wide(s: &str) -> Vec<u16> {
    to_wide_os(OsStr::new(s))
}

/// Decode a NUL-terminated UTF-16 slice into a `String` (lossy).
pub fn from_wide_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).to_string_lossy().into_owned()
}

/// Read a `REG_SZ` or `REG_EXPAND_SZ` string value from the Windows Registry.
pub fn reg_query_string(root: isize, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w = to_wide(subkey);
    let value_w = to_wide(value_name);
    let mut hkey: isize = 0;
    let status = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != 0 {
        return None;
    }

    let result = (|| {
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        if q1 != 0 || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ) || byte_len == 0 {
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2) + 1];
        let mut actual_bytes = (buf.len() * 2) as u32;
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr() as *mut u8,
                &mut actual_bytes,
            )
        };
        if q2 != 0 {
            return None;
        }
        let s = from_wide_nul(&buf);
        if s.is_empty() { None } else { Some(s) }
    })();

    unsafe {
        RegCloseKey(hkey);
    }
    result
}

/// Enumerate executable names of all running processes via `CreateToolhelp32Snapshot`.
pub fn running_process_names() -> io::Result<Vec<String>> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap == 0 {
        return Err(io::Error::last_os_error());
    }

    let mut names = Vec::new();
    let mut entry: ProcessEntry32W = unsafe { mem::zeroed() };
    entry.dw_size = mem::size_of::<ProcessEntry32W>() as u32;

    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            names.push(from_wide_nul(&entry.sz_exe_file));
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    unsafe {
        CloseHandle(snap);
    }
    Ok(names)
}

/// Check if any process with the given executable name (case-insensitive) is running.
pub fn is_process_running(exe_name: &str) -> bool {
    running_process_names()
        .map(|list| list.iter().any(|n| n.eq_ignore_ascii_case(exe_name)))
        .unwrap_or(false)
}

/// Atomically replace `dst` with `src` using `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)`.
pub fn atomic_replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    let src_w = to_wide_os(src.as_os_str());
    let dst_w = to_wide_os(dst.as_os_str());
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Safely move a file or directory to `dst` via `MoveFileExW` (never overwrites existing).
pub fn move_path(src: &Path, dst: &Path) -> io::Result<()> {
    let src_w = to_wide_os(src.as_os_str());
    let dst_w = to_wide_os(dst.as_os_str());
    let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// If this process is the sole owner of its console (e.g., launched by double-click in Explorer),
/// detach the console before creating the native Win32 GUI window.
pub fn detach_standalone_console() {
    let mut pids = [0u32; 2];
    let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), 2) };
    if count == 1 {
        unsafe {
            FreeConsole();
        }
    }
}

/// Invoke `ShellExecuteW` with `"open"` on a URL (e.g., `steam://rungameid/3419910`) or folder.
pub fn shell_open(hwnd: isize, target: &str) -> io::Result<()> {
    let op = to_wide("open");
    let file = to_wide(target);
    let rc = unsafe {
        ShellExecuteW(
            hwnd,
            op.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if rc > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!("ShellExecuteW failed with code {rc}")))
    }
}

/// Open the native Windows folder picker dialog (`SHBrowseForFolderW`).
pub fn browse_for_folder(owner: isize, title: &str) -> Option<PathBuf> {
    let hr = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED) };
    let need_uninit = hr == 0 || hr == 1; // S_OK or S_FALSE

    let title_w = to_wide(title);
    let mut display_buf = [0u16; 260];
    let mut bi = BrowseInfoW {
        hwnd_owner: owner,
        pidl_root: ptr::null(),
        psz_display_name: display_buf.as_mut_ptr(),
        lpsz_title: title_w.as_ptr(),
        ul_flags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON,
        lpfn: ptr::null(),
        l_param: 0,
        i_image: 0,
    };

    let pidl = unsafe { SHBrowseForFolderW(&mut bi) };
    let result = if !pidl.is_null() {
        let mut path_buf = [0u16; 1024];
        let ok = unsafe { SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr()) };
        unsafe {
            CoTaskMemFree(pidl);
        }
        if ok != 0 {
            let s = from_wide_nul(&path_buf);
            if s.is_empty() { None } else { Some(PathBuf::from(s)) }
        } else {
            None
        }
    } else {
        None
    };

    if need_uninit {
        unsafe {
            CoUninitialize();
        }
    }
    result
}

/// Get current local system time from Win32 `GetLocalTime`.
pub fn local_time() -> SystemTime {
    let mut st: SystemTime = unsafe { mem::zeroed() };
    unsafe {
        GetLocalTime(&mut st);
    }
    st
}

/// Format current local time as `YYYYMMDD_HHMMSS` for backup and disabled-mod directories.
pub fn local_timestamp() -> String {
    let t = local_time();
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win64_struct_sizes_match_abi() {
        assert_eq!(mem::size_of::<ProcessEntry32W>(), 568);
        assert_eq!(mem::size_of::<SystemTime>(), 16);
        assert_eq!(mem::size_of::<BrowseInfoW>(), 64);
    }

    #[test]
    fn toolhelp_finds_current_process() {
        let cur = std::env::current_exe().unwrap();
        let exe_name = cur.file_name().unwrap().to_str().unwrap();
        assert!(is_process_running(exe_name));
        assert!(!is_process_running("__definitely_not_a_real_lutt_process_9999.exe"));
    }

    #[test]
    fn registry_reads_windows_current_version() {
        let product = reg_query_string(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "ProductName",
        );
        assert!(product.is_some(), "expected HKLM ProductName to be readable");
    }

    #[test]
    fn timestamp_format_is_valid() {
        let ts = local_timestamp();
        assert_eq!(ts.len(), 15);
        assert_eq!(&ts[8..9], "_");
    }
}
