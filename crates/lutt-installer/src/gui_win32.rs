//! Win32 User32 / Gdi32 / ComCtl32 / Shell32-Drag FFI bindings for the native GUI.
//! Only invoked when the installer starts in GUI mode (0 CLI arguments).

use std::ffi::c_void;

pub type WndProc = unsafe extern "system" fn(isize, u32, usize, isize) -> isize;

pub const WS_OVERLAPPED: u32 = 0x0000_0000;
pub const WS_CAPTION: u32 = 0x00C0_0000;
pub const WS_SYSMENU: u32 = 0x0008_0000;
pub const WS_MINIMIZEBOX: u32 = 0x0002_0000;
pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_VISIBLE: u32 = 0x1000_0000;
pub const WS_TABSTOP: u32 = 0x0001_0000;
pub const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;

pub const ES_READONLY: u32 = 0x0800;
pub const ES_AUTOHSCROLL: u32 = 0x0080;
pub const BS_PUSHBUTTON: u32 = 0x0000;
pub const BS_DEFPUSHBUTTON: u32 = 0x0001;
pub const BS_AUTOCHECKBOX: u32 = 0x0003;
pub const SS_LEFT: u32 = 0x0000;

pub const WM_CREATE: u32 = 0x0001;
pub const WM_DESTROY: u32 = 0x0002;
pub const WM_PAINT: u32 = 0x000F;
pub const WM_SETFONT: u32 = 0x0030;
pub const WM_NCDESTROY: u32 = 0x0082;
pub const WM_COMMAND: u32 = 0x0111;
pub const WM_CTLCOLORSTATIC: u32 = 0x0138;
pub const WM_DROPFILES: u32 = 0x0233;

pub const BM_GETCHECK: u32 = 0x00F0;
pub const BM_SETCHECK: u32 = 0x00F1;
pub const BST_UNCHECKED: usize = 0;
pub const BST_CHECKED: usize = 1;

pub const SW_SHOW: i32 = 5;
pub const SM_CXSCREEN: i32 = 0;
pub const SM_CYSCREEN: i32 = 1;
pub const IDC_ARROW: usize = 32512;
pub const GWLP_USERDATA: i32 = -21;
pub const LOGPIXELSX: i32 = 88;
pub const TRANSPARENT: i32 = 1;
pub const DT_LEFT: u32 = 0x0000;
pub const DT_SINGLELINE: u32 = 0x0020;
pub const DT_VCENTER: u32 = 0x0004;
pub const FW_NORMAL: i32 = 400;
pub const FW_SEMIBOLD: i32 = 600;
pub const FW_BOLD: i32 = 700;
pub const CLEARTYPE_QUALITY: u32 = 5;
pub const DEFAULT_CHARSET: u32 = 1;

pub const ICC_STANDARD_CLASSES: u32 = 0x0000_4000;
pub const ICC_WIN95_CLASSES: u32 = 0x0000_00FF;

pub const MB_OK: u32 = 0x0000_0000;
pub const MB_YESNO: u32 = 0x0000_0004;
pub const MB_ICONERROR: u32 = 0x0000_0010;
pub const MB_ICONWARNING: u32 = 0x0000_0030;
pub const MB_ICONINFORMATION: u32 = 0x0000_0040;
pub const IDYES: i32 = 6;

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[repr(C)]
pub struct InitCommonControlsEx {
    pub dw_size: u32,
    pub dw_icc: u32,
}

#[repr(C)]
pub struct WndClassExW {
    pub cb_size: u32,
    pub style: u32,
    pub lpfn_wnd_proc: WndProc,
    pub cb_cls_extra: i32,
    pub cb_wnd_extra: i32,
    pub h_instance: isize,
    pub h_icon: isize,
    pub h_cursor: isize,
    pub hbr_background: isize,
    pub lpsz_menu_name: *const u16,
    pub lpsz_class_name: *const u16,
    pub h_icon_sm: isize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct Msg {
    pub hwnd: isize,
    pub message: u32,
    pub w_param: usize,
    pub l_param: isize,
    pub time: u32,
    pub pt_x: i32,
    pub pt_y: i32,
}

#[repr(C)]
pub struct PaintStruct {
    pub hdc: isize,
    pub f_erase: i32,
    pub rc_paint: Rect,
    pub f_restore: i32,
    pub f_inc_update: i32,
    pub rgb_reserved: [u8; 32],
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
}

#[link(name = "comctl32")]
extern "system" {
    pub fn InitCommonControlsEx(picce: *const InitCommonControlsEx) -> i32;
}

#[link(name = "user32")]
extern "system" {
    pub fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
    pub fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        h_wnd_parent: isize,
        h_menu: isize,
        h_instance: isize,
        lp_param: *mut c_void,
    ) -> isize;
    pub fn DefWindowProcW(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize;
    pub fn ShowWindow(hwnd: isize, n_cmd_show: i32) -> i32;
    pub fn UpdateWindow(hwnd: isize) -> i32;
    pub fn GetMessageW(lp_msg: *mut Msg, hwnd: isize, w_msg_filter_min: u32, w_msg_filter_max: u32) -> i32;
    pub fn TranslateMessage(lp_msg: *const Msg) -> i32;
    pub fn DispatchMessageW(lp_msg: *const Msg) -> isize;
    pub fn PostQuitMessage(n_exit_code: i32);
    pub fn SendMessageW(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize;
    pub fn SetWindowTextW(hwnd: isize, lp_string: *const u16) -> i32;
    pub fn EnableWindow(hwnd: isize, b_enable: i32) -> i32;
    pub fn InvalidateRect(hwnd: isize, lp_rect: *const Rect, b_erase: i32) -> i32;
    pub fn BeginPaint(hwnd: isize, lp_paint: *mut PaintStruct) -> isize;
    pub fn EndPaint(hwnd: isize, lp_paint: *const PaintStruct) -> i32;
    pub fn FillRect(hdc: isize, lprc: *const Rect, hbr: isize) -> i32;
    pub fn DrawTextW(hdc: isize, lpch_text: *const u16, cch_text: i32, lprc: *mut Rect, format: u32) -> i32;
    pub fn MessageBoxW(hwnd: isize, lp_text: *const u16, lp_caption: *const u16, u_type: u32) -> i32;
    pub fn GetSystemMetrics(n_index: i32) -> i32;
    pub fn LoadCursorW(h_instance: isize, lp_cursor_name: *const u16) -> isize;
    pub fn SetWindowLongPtrW(hwnd: isize, n_index: i32, dw_new_long: isize) -> isize;
    pub fn GetWindowLongPtrW(hwnd: isize, n_index: i32) -> isize;
    pub fn GetClientRect(hwnd: isize, lp_rect: *mut Rect) -> i32;
    pub fn GetDC(hwnd: isize) -> isize;
    pub fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    pub fn CreateFontW(
        c_height: i32, c_width: i32, c_escapement: i32, c_orientation: i32, c_weight: i32,
        b_italic: u32, b_underline: u32, b_strike_out: u32, i_char_set: u32,
        i_out_precision: u32, i_clip_precision: u32, i_quality: u32, i_pitch_and_family: u32,
        psz_face_name: *const u16,
    ) -> isize;
    pub fn CreateSolidBrush(color: u32) -> isize;
    pub fn DeleteObject(ho: isize) -> i32;
    pub fn SetBkMode(hdc: isize, mode: i32) -> i32;
    pub fn SetTextColor(hdc: isize, color: u32) -> u32;
    pub fn SelectObject(hdc: isize, h: isize) -> isize;
    pub fn GetDeviceCaps(hdc: isize, index: i32) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    pub fn DragAcceptFiles(hwnd: isize, f_accept: i32);
    pub fn DragQueryFileW(h_drop: usize, i_file: u32, lpsz_file: *mut u16, cch: u32) -> u32;
    pub fn DragFinish(h_drop: usize);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem;

    #[test]
    fn win64_gui_struct_sizes_match_abi() {
        assert_eq!(mem::size_of::<InitCommonControlsEx>(), 8);
        assert_eq!(mem::size_of::<WndClassExW>(), 80);
        assert_eq!(mem::size_of::<Rect>(), 16);
        assert_eq!(mem::size_of::<Msg>(), 48);
        assert_eq!(mem::size_of::<PaintStruct>(), 72);
    }
}
