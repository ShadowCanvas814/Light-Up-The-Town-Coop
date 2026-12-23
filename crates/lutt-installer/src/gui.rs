//! Cozy 3-button native Win32 GUI for `LUTT-Coop-Setup.exe`:
//! Install/Update, Uninstall, Launch (`steam://rungameid/3419910`), Browse...,
//! `WM_DROPFILES`, legacy cleanup checkbox, and live status banner.

use std::mem;
use std::path::PathBuf;
use std::ptr;

use crate::gui_win32 as g;
use crate::installer::{
    self, InstallRequest, InstallStatus, InstallerError, LiveProcessProbe, ModInstallState,
    MOD_VERSION,
};
use crate::safety;
use crate::steam::{self, STEAM_LAUNCH_URI};
use crate::win32::{self, from_wide_nul, to_wide};

const ID_EDIT_PATH: isize = 101;
const ID_BTN_BROWSE: isize = 102;
const ID_LBL_STATUS: isize = 103;
const ID_CHK_LEGACY: isize = 104;
const ID_CHK_OPEN_SAVES: isize = 105;
const ID_BTN_INSTALL: isize = 106;
const ID_BTN_UNINSTALL: isize = 107;
const ID_BTN_LAUNCH: isize = 108;
const ID_LBL_FOOTER: isize = 109;

const CLR_PARCHMENT: u32 = g::rgb(0xFF, 0xF8, 0xE7);
const CLR_HEADER_BG: u32 = g::rgb(0x1E, 0x2B, 0x40);
const CLR_HEADER_GOLD: u32 = g::rgb(0xFF, 0xE5, 0xA3);
const CLR_HEADER_SUB: u32 = g::rgb(0xC8, 0xDB, 0xEC);
const CLR_CARD_BG: u32 = g::rgb(0xE8, 0xF3, 0xF7);
const CLR_INK: u32 = g::rgb(0x23, 0x30, 0x44);

struct GuiState {
    dpi: i32,
    h_font_ui: isize,
    h_font_bold: isize,
    h_font_title: isize,
    h_brush_bg: isize,
    h_brush_header: isize,
    h_brush_gold: isize,
    h_brush_card: isize,
    hwnd_edit_path: isize,
    hwnd_lbl_status: isize,
    hwnd_chk_legacy: isize,
    hwnd_chk_open_saves: isize,
    hwnd_btn_install: isize,
    hwnd_btn_uninstall: isize,
    hwnd_lbl_footer: isize,
    explicit_path: Option<PathBuf>,
    last_status: Option<InstallStatus>,
}

impl GuiState {
    fn sc(&self, px: i32) -> i32 {
        (px * self.dpi + 48) / 96
    }

    fn set_text(hwnd: isize, text: &str) {
        let w = to_wide(text);
        unsafe {
            g::SetWindowTextW(hwnd, w.as_ptr());
        }
    }

    fn refresh(&mut self, hwnd: isize) {
        let probe = LiveProcessProbe;
        let res = installer::inspect_status(
            self.explicit_path.as_deref(),
            safety::default_save_dir(),
            safety::default_backup_dir(),
            &probe,
        );

        match res {
            Ok(status) => {
                let path_str = status
                    .discovery
                    .as_ref()
                    .map(|d| d.game_dir.display().to_string())
                    .unwrap_or_else(|| "Not detected — click Browse or drop game folder here".into());
                Self::set_text(self.hwnd_edit_path, &path_str);

                let mod_line = match &status.mod_state {
                    ModInstallState::GameNotFound => "Status: Game not detected yet".to_string(),
                    ModInstallState::NotInstalled => format!("Status: Not Installed (Bundled: v{MOD_VERSION})"),
                    ModInstallState::InstalledCurrent { .. } => {
                        format!("Status: v{MOD_VERSION} Installed (Up to Date)")
                    }
                    ModInstallState::UpdateAvailable { .. } => {
                        format!("Status: Update Available (Bundled: v{MOD_VERSION})")
                    }
                };
                let exe_line = if status.discovery.is_none() {
                    "Game EXE: Waiting for folder selection".to_string()
                } else if status.game_exe_verified {
                    "Game EXE: Stock UE 5.4.4 Verified (SHA-256 match)".to_string()
                } else {
                    "Game EXE: Warning — Untested game patch detected".to_string()
                };
                let proc_line = format!(
                    "Steam: {}   |   Game: {}",
                    if status.steam_running { "Running" } else { "Not Running" },
                    if status.game_running { "RUNNING (close before install)" } else { "Closed" }
                );
                let extra_line = if !status.bundled_is_real {
                    "Warning: Placeholder build (LUTT_EMBED_DLL_IS_REAL=0) — install disabled."
                        .to_string()
                } else if !status.legacy_mods.is_empty() {
                    format!(
                        "Legacy Mods: {} legacy UE4SS mod / loader item(s) detected (safe move ready)",
                        status.legacy_mods.len()
                    )
                } else {
                    "Legacy Mods: None detected  |  Solo saves auto-backed up before install".to_string()
                };
                let banner = format!("{mod_line}\r\n{exe_line}\r\n{proc_line}\r\n{extra_line}");
                Self::set_text(self.hwnd_lbl_status, &banner);

                let has_legacy = !status.legacy_mods.is_empty();
                unsafe {
                    g::EnableWindow(self.hwnd_chk_legacy, i32::from(has_legacy));
                    g::SendMessageW(
                        self.hwnd_chk_legacy,
                        g::BM_SETCHECK,
                        if has_legacy { g::BST_CHECKED } else { g::BST_UNCHECKED },
                        0,
                    );
                }

                let install_label = match status.mod_state {
                    ModInstallState::UpdateAvailable { .. } => format!("Update to v{MOD_VERSION}"),
                    ModInstallState::InstalledCurrent { .. } => format!("Reinstall v{MOD_VERSION}"),
                    _ => format!("Install v{MOD_VERSION}"),
                };
                Self::set_text(self.hwnd_btn_install, &install_label);

                let can_install = status.discovery.is_some() && status.bundled_is_real;
                let can_uninstall = matches!(
                    status.mod_state,
                    ModInstallState::InstalledCurrent { .. } | ModInstallState::UpdateAvailable { .. }
                );
                unsafe {
                    g::EnableWindow(self.hwnd_btn_install, i32::from(can_install));
                    g::EnableWindow(self.hwnd_btn_uninstall, i32::from(can_uninstall));
                    g::InvalidateRect(hwnd, ptr::null(), 1);
                }
                self.last_status = Some(status);
            }
            Err(err) => {
                Self::set_text(self.hwnd_lbl_status, &err.to_string());
                unsafe {
                    g::EnableWindow(self.hwnd_btn_install, 0);
                    g::EnableWindow(self.hwnd_btn_uninstall, 0);
                }
                self.last_status = None;
            }
        }
    }

    fn handle_install(&mut self, hwnd: isize) {
        let Some(game_dir) = self
            .last_status
            .as_ref()
            .and_then(|s| s.discovery.as_ref())
            .map(|d| d.game_dir.clone())
        else {
            msg_box(hwnd, "Please select your Light Up The Town folder first.", g::MB_ICONWARNING);
            return;
        };

        let disable_legacy = unsafe {
            g::SendMessageW(self.hwnd_chk_legacy, g::BM_GETCHECK, 0, 0) == g::BST_CHECKED as isize
        };
        let mut req = InstallRequest {
            game_dir,
            save_dir: safety::default_save_dir(),
            backup_dir: safety::default_backup_dir(),
            disable_legacy,
            force_unknown_exe: false,
        };
        let probe = LiveProcessProbe;

        let res = match installer::install_mod(&req, &probe) {
            Err(InstallerError::UntestedGameExe { actual, .. }) => {
                let prompt = format!(
                    "An untested Light Up The Town game patch was detected (SHA-256 {}...).\n\n\
                     LUTT-Coop uses patch-tolerant AOB scanners. Install anyway?",
                    &actual[..16.min(actual.len())]
                );
                if confirm_box(hwnd, &prompt) {
                    req.force_unknown_exe = true;
                    installer::install_mod(&req, &probe)
                } else {
                    Self::set_text(self.hwnd_lbl_footer, "Install cancelled by user.");
                    return;
                }
            }
            other => other,
        };

        match res {
            Ok(ok) => {
                let mut note = format!("Installed LUTT-Coop v{MOD_VERSION}!");
                if let Some(b) = ok.save_backup {
                    note.push_str(&format!(
                        " Backed up {} solo save(s) to Backups/.",
                        b.file_count
                    ));
                } else {
                    note.push_str(" Solo saves stay untouched.");
                }
                if let Some(l) = ok.legacy_moved {
                    note.push_str(&format!(
                        " Safely moved {} legacy item(s) to _disabled_mods/.",
                        l.moved_rel_paths.len()
                    ));
                }
                Self::set_text(self.hwnd_lbl_footer, &note);
                self.refresh(hwnd);
                msg_box(hwnd, &note, g::MB_ICONINFORMATION);
            }
            Err(err) => {
                Self::set_text(self.hwnd_lbl_footer, &err.to_string());
                msg_box(hwnd, &err.to_string(), g::MB_ICONERROR);
                self.refresh(hwnd);
            }
        }
    }

    fn handle_uninstall(&mut self, hwnd: isize) {
        let Some(game_dir) = self
            .last_status
            .as_ref()
            .and_then(|s| s.discovery.as_ref())
            .map(|d| d.game_dir.clone())
        else {
            return;
        };
        let probe = LiveProcessProbe;
        match installer::uninstall_mod(&game_dir, &probe) {
            Ok(res) => {
                let msg = if res.removed {
                    "Uninstalled LUTT-Coop cleanly. Game folder restored to vanilla; solo and co-op saves are safe."
                } else {
                    "LUTT-Coop was not installed."
                };
                Self::set_text(self.hwnd_lbl_footer, msg);
                let open_saves = unsafe {
                    g::SendMessageW(self.hwnd_chk_open_saves, g::BM_GETCHECK, 0, 0)
                        == g::BST_CHECKED as isize
                };
                if open_saves {
                    let saves = safety::default_coop_saves_dir();
                    let _ = std::fs::create_dir_all(&saves);
                    let _ = win32::shell_open(hwnd, &saves.to_string_lossy());
                }
                self.refresh(hwnd);
                msg_box(hwnd, msg, g::MB_ICONINFORMATION);
            }
            Err(err) => {
                Self::set_text(self.hwnd_lbl_footer, &err.to_string());
                msg_box(hwnd, &err.to_string(), g::MB_ICONERROR);
                self.refresh(hwnd);
            }
        }
    }
}

fn msg_box(hwnd: isize, text: &str, icon: u32) {
    let t = to_wide(text);
    let cap = to_wide(&format!("Light Up The Town — Co-op Mod Setup v{MOD_VERSION}"));
    unsafe {
        g::MessageBoxW(hwnd, t.as_ptr(), cap.as_ptr(), g::MB_OK | icon);
    }
}

fn confirm_box(hwnd: isize, text: &str) -> bool {
    let t = to_wide(text);
    let cap = to_wide(&format!("Light Up The Town — Co-op Mod Setup v{MOD_VERSION}"));
    unsafe { g::MessageBoxW(hwnd, t.as_ptr(), cap.as_ptr(), g::MB_YESNO | g::MB_ICONWARNING) == g::IDYES }
}

fn make_font(dpi: i32, pt: i32, weight: i32) -> isize {
    let height = -(pt * dpi + 36) / 72;
    let face = to_wide("Segoe UI");
    unsafe {
        g::CreateFontW(
            height, 0, 0, 0, weight, 0, 0, 0, g::DEFAULT_CHARSET, 0, 0,
            g::CLEARTYPE_QUALITY, 0, face.as_ptr(),
        )
    }
}

fn create_ctrl(
    parent: isize, hinst: isize, class: &str, text: &str,
    ex_style: u32, style: u32, x: i32, y: i32, w: i32, h: i32, id: isize, font: isize,
) -> isize {
    let cls_w = to_wide(class);
    let txt_w = to_wide(text);
    let ctrl = unsafe {
        g::CreateWindowExW(
            ex_style, cls_w.as_ptr(), txt_w.as_ptr(), style, x, y, w, h, parent, id, hinst, ptr::null_mut(),
        )
    };
    unsafe {
        g::SendMessageW(ctrl, g::WM_SETFONT, font as usize, 1);
    }
    ctrl
}

fn catch_wnd_proc_panic<F: FnOnce() -> isize, D: FnOnce() -> isize>(
    msg: u32,
    body: F,
    default_proc: D,
) -> isize {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_or_else(|_| {
        if msg == g::WM_CREATE {
            -1
        } else {
            default_proc()
        }
    })
}

unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize {
    catch_wnd_proc_panic(
        msg,
        || wnd_proc_inner(hwnd, msg, w_param, l_param),
        || g::DefWindowProcW(hwnd, msg, w_param, l_param),
    )
}

unsafe fn wnd_proc_inner(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize {
    if msg == g::WM_CREATE {
        let hdc = g::GetDC(hwnd);
        let dpi = if hdc != 0 {
            let d = g::GetDeviceCaps(hdc, g::LOGPIXELSX).max(96);
            g::ReleaseDC(hwnd, hdc);
            d
        } else {
            96
        };
        let hinst = g::GetModuleHandleW(ptr::null());
        let h_font_ui = make_font(dpi, 9, g::FW_NORMAL);
        let h_font_bold = make_font(dpi, 9, g::FW_SEMIBOLD);
        let h_font_title = make_font(dpi, 14, g::FW_BOLD);

        let mut st = Box::new(GuiState {
            dpi,
            h_font_ui,
            h_font_bold,
            h_font_title,
            h_brush_bg: g::CreateSolidBrush(CLR_PARCHMENT),
            h_brush_header: g::CreateSolidBrush(CLR_HEADER_BG),
            h_brush_gold: g::CreateSolidBrush(CLR_HEADER_GOLD),
            h_brush_card: g::CreateSolidBrush(CLR_CARD_BG),
            hwnd_edit_path: 0,
            hwnd_lbl_status: 0,
            hwnd_chk_legacy: 0,
            hwnd_chk_open_saves: 0,
            hwnd_btn_install: 0,
            hwnd_btn_uninstall: 0,
            hwnd_lbl_footer: 0,
            explicit_path: None,
            last_status: None,
        });

        let sc = |v: i32| (v * dpi + 48) / 96;
        create_ctrl(
            hwnd, hinst, "STATIC", "Game Folder (or drag & drop folder onto this window):",
            0, g::WS_CHILD | g::WS_VISIBLE | g::SS_LEFT, sc(18), sc(82), sc(520), sc(20), 0, h_font_bold,
        );
        st.hwnd_edit_path = create_ctrl(
            hwnd, hinst, "EDIT", "",
            g::WS_EX_CLIENTEDGE, g::WS_CHILD | g::WS_VISIBLE | g::ES_READONLY | g::ES_AUTOHSCROLL,
            sc(18), sc(104), sc(420), sc(26), ID_EDIT_PATH, h_font_ui,
        );
        create_ctrl(
            hwnd, hinst, "BUTTON", "Browse...",
            0, g::WS_CHILD | g::WS_VISIBLE | g::WS_TABSTOP | g::BS_PUSHBUTTON,
            sc(446), sc(103), sc(92), sc(28), ID_BTN_BROWSE, h_font_ui,
        );
        st.hwnd_lbl_status = create_ctrl(
            hwnd, hinst, "STATIC", "Checking Steam library...",
            0, g::WS_CHILD | g::WS_VISIBLE | g::SS_LEFT,
            sc(28), sc(150), sc(500), sc(84), ID_LBL_STATUS, h_font_ui,
        );
        st.hwnd_chk_legacy = create_ctrl(
            hwnd, hinst, "BUTTON", "Disable legacy UE4SS mod / loader files (moves to _disabled_mods/)",
            0, g::WS_CHILD | g::WS_VISIBLE | g::WS_TABSTOP | g::BS_AUTOCHECKBOX,
            sc(18), sc(252), sc(520), sc(22), ID_CHK_LEGACY, h_font_ui,
        );
        st.hwnd_chk_open_saves = create_ctrl(
            hwnd, hinst, "BUTTON", "Open co-op saves folder after uninstall",
            0, g::WS_CHILD | g::WS_VISIBLE | g::WS_TABSTOP | g::BS_AUTOCHECKBOX,
            sc(18), sc(278), sc(520), sc(22), ID_CHK_OPEN_SAVES, h_font_ui,
        );
        st.hwnd_btn_install = create_ctrl(
            hwnd, hinst, "BUTTON", &format!("Install v{MOD_VERSION}"),
            0, g::WS_CHILD | g::WS_VISIBLE | g::WS_TABSTOP | g::BS_DEFPUSHBUTTON,
            sc(18), sc(314), sc(172), sc(36), ID_BTN_INSTALL, h_font_bold,
        );
        st.hwnd_btn_uninstall = create_ctrl(
            hwnd, hinst, "BUTTON", "Uninstall",
            0, g::WS_CHILD | g::WS_VISIBLE | g::WS_TABSTOP | g::BS_PUSHBUTTON,
            sc(198), sc(314), sc(120), sc(36), ID_BTN_UNINSTALL, h_font_ui,
        );
        create_ctrl(
            hwnd, hinst, "BUTTON", "Launch Light Up The Town",
            0, g::WS_CHILD | g::WS_VISIBLE | g::WS_TABSTOP | g::BS_PUSHBUTTON,
            sc(326), sc(314), sc(212), sc(36), ID_BTN_LAUNCH, h_font_bold,
        );
        st.hwnd_lbl_footer = create_ctrl(
            hwnd, hinst, "STATIC", "Ready — 100% offline installer (no admin prompt required).",
            0, g::WS_CHILD | g::WS_VISIBLE | g::SS_LEFT,
            sc(18), sc(362), sc(520), sc(22), ID_LBL_FOOTER, h_font_ui,
        );

        g::DragAcceptFiles(hwnd, 1);
        st.refresh(hwnd);
        g::SetWindowLongPtrW(hwnd, g::GWLP_USERDATA, Box::into_raw(st) as isize);
        return 0;
    }

    let state_ptr = g::GetWindowLongPtrW(hwnd, g::GWLP_USERDATA) as *mut GuiState;
    if state_ptr.is_null() {
        return g::DefWindowProcW(hwnd, msg, w_param, l_param);
    }
    let st = &mut *state_ptr;

    match msg {
        g::WM_PAINT => {
            let mut ps: g::PaintStruct = mem::zeroed();
            let hdc = g::BeginPaint(hwnd, &mut ps);
            let mut rc = g::Rect::default();
            g::GetClientRect(hwnd, &mut rc);
            g::FillRect(hdc, &rc, st.h_brush_bg);

            let hdr_rc = g::Rect { left: 0, top: 0, right: rc.right, bottom: st.sc(68) };
            g::FillRect(hdc, &hdr_rc, st.h_brush_header);
            let rim_rc = g::Rect { left: 0, top: st.sc(66), right: rc.right, bottom: st.sc(68) };
            g::FillRect(hdc, &rim_rc, st.h_brush_gold);

            g::SetBkMode(hdc, g::TRANSPARENT);
            let prev = g::SelectObject(hdc, st.h_font_title);
            g::SetTextColor(hdc, CLR_HEADER_GOLD);
            let mut title_rc = g::Rect { left: st.sc(18), top: st.sc(10), right: rc.right - st.sc(18), bottom: st.sc(40) };
            let title_w = to_wide("Light Up The Town — Co-op Mod");
            g::DrawTextW(hdc, title_w.as_ptr(), -1, &mut title_rc, g::DT_LEFT | g::DT_SINGLELINE | g::DT_VCENTER);

            g::SelectObject(hdc, st.h_font_ui);
            g::SetTextColor(hdc, CLR_HEADER_SUB);
            let mut sub_rc = g::Rect { left: st.sc(18), top: st.sc(39), right: rc.right - st.sc(18), bottom: st.sc(61) };
            let sub_w = to_wide(&format!("v{MOD_VERSION}  •  Standalone 1-Click Installer  •  Solo Saves Protected"));
            g::DrawTextW(hdc, sub_w.as_ptr(), -1, &mut sub_rc, g::DT_LEFT | g::DT_SINGLELINE | g::DT_VCENTER);
            g::SelectObject(hdc, prev);

            let card_rc = g::Rect { left: st.sc(18), top: st.sc(142), right: rc.right - st.sc(18), bottom: st.sc(242) };
            g::FillRect(hdc, &card_rc, st.h_brush_card);
            g::EndPaint(hwnd, &ps);
            0
        }
        g::WM_CTLCOLORSTATIC => {
            if l_param == st.hwnd_edit_path {
                return g::DefWindowProcW(hwnd, msg, w_param, l_param);
            }
            let hdc = w_param as isize;
            g::SetBkMode(hdc, g::TRANSPARENT);
            g::SetTextColor(hdc, CLR_INK);
            if l_param == st.hwnd_lbl_status { st.h_brush_card } else { st.h_brush_bg }
        }
        g::WM_DROPFILES => {
            let mut buf = [0u16; 1024];
            let len = g::DragQueryFileW(w_param, 0, buf.as_mut_ptr(), buf.len() as u32);
            g::DragFinish(w_param);
            if len > 0 {
                let dropped = PathBuf::from(from_wide_nul(&buf));
                if let Some(disc) = steam::resolve_game_root(&dropped) {
                    st.explicit_path = Some(disc.game_dir);
                    GuiState::set_text(st.hwnd_lbl_footer, "Detected game folder from drag & drop.");
                    st.refresh(hwnd);
                } else {
                    msg_box(hwnd, "Dropped folder does not contain LightUpTheTown-Win64-Shipping.exe.", g::MB_ICONWARNING);
                }
            }
            0
        }
        g::WM_COMMAND => {
            let id = (w_param & 0xFFFF) as isize;
            match id {
                ID_BTN_BROWSE => {
                    if let Some(picked) = win32::browse_for_folder(hwnd, "Select your Light Up The Town folder") {
                        if let Some(disc) = steam::resolve_game_root(&picked) {
                            st.explicit_path = Some(disc.game_dir);
                            GuiState::set_text(st.hwnd_lbl_footer, "Game folder updated.");
                            st.refresh(hwnd);
                        } else {
                            msg_box(hwnd, "Selected folder does not contain LightUpTheTown-Win64-Shipping.exe.", g::MB_ICONWARNING);
                        }
                    }
                }
                ID_BTN_INSTALL => st.handle_install(hwnd),
                ID_BTN_UNINSTALL => st.handle_uninstall(hwnd),
                ID_BTN_LAUNCH => {
                    if let Err(err) = win32::shell_open(hwnd, STEAM_LAUNCH_URI) {
                        msg_box(hwnd, &format!("Could not launch Steam: {err}"), g::MB_ICONERROR);
                    } else {
                        GuiState::set_text(st.hwnd_lbl_footer, "Launching Light Up The Town via Steam...");
                    }
                }
                _ => {}
            }
            0
        }
        g::WM_DESTROY => {
            g::PostQuitMessage(0);
            0
        }
        g::WM_NCDESTROY => {
            g::SetWindowLongPtrW(hwnd, g::GWLP_USERDATA, 0);
            let boxed = Box::from_raw(state_ptr);
            g::DeleteObject(boxed.h_font_ui);
            g::DeleteObject(boxed.h_font_bold);
            g::DeleteObject(boxed.h_font_title);
            g::DeleteObject(boxed.h_brush_bg);
            g::DeleteObject(boxed.h_brush_header);
            g::DeleteObject(boxed.h_brush_gold);
            g::DeleteObject(boxed.h_brush_card);
            0
        }
        _ => g::DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

pub fn run_gui() -> i32 {
    unsafe {
        let icc = g::InitCommonControlsEx {
            dw_size: mem::size_of::<g::InitCommonControlsEx>() as u32,
            dw_icc: g::ICC_STANDARD_CLASSES | g::ICC_WIN95_CLASSES,
        };
        g::InitCommonControlsEx(&icc);

        let hinst = g::GetModuleHandleW(ptr::null());
        let cls_name = to_wide("LUTTCoopSetupWindow");
        let wc = g::WndClassExW {
            cb_size: mem::size_of::<g::WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: 0,
            h_cursor: g::LoadCursorW(0, g::IDC_ARROW as *const u16),
            hbr_background: 0,
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: cls_name.as_ptr(),
            h_icon_sm: 0,
        };
        if g::RegisterClassExW(&wc) == 0 {
            return 1;
        }

        let hdc = g::GetDC(0);
        let dpi = if hdc != 0 {
            let d = g::GetDeviceCaps(hdc, g::LOGPIXELSX).max(96);
            g::ReleaseDC(0, hdc);
            d
        } else {
            96
        };
        let win_w = (572 * dpi + 48) / 96;
        let win_h = (432 * dpi + 48) / 96;
        let x = (g::GetSystemMetrics(g::SM_CXSCREEN) - win_w) / 2;
        let y = (g::GetSystemMetrics(g::SM_CYSCREEN) - win_h) / 2;

        let title = to_wide(&format!("Light Up The Town — Co-op Mod Setup (v{MOD_VERSION})"));
        let style = g::WS_OVERLAPPED | g::WS_CAPTION | g::WS_SYSMENU | g::WS_MINIMIZEBOX;
        let hwnd = g::CreateWindowExW(
            0, cls_name.as_ptr(), title.as_ptr(), style, x, y, win_w, win_h, 0, 0, hinst, ptr::null_mut(),
        );
        if hwnd == 0 {
            return 1;
        }
        g::ShowWindow(hwnd, g::SW_SHOW);
        g::UpdateWindow(hwnd);

        let mut msg: g::Msg = mem::zeroed();
        while g::GetMessageW(&mut msg, 0, 0, 0) > 0 {
            g::TranslateMessage(&msg);
            g::DispatchMessageW(&msg);
        }
        msg.w_param as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wnd_proc_panic_containment_returns_safe_fallback_without_unwinding() {
        let on_create = catch_wnd_proc_panic(g::WM_CREATE, || panic!("simulated WM_CREATE panic"), || 99);
        assert_eq!(on_create, -1);
        let on_paint = catch_wnd_proc_panic(g::WM_PAINT, || panic!("simulated WM_PAINT panic"), || 42);
        assert_eq!(on_paint, 42);
        let normal = catch_wnd_proc_panic(g::WM_COMMAND, || 7, || 42);
        assert_eq!(normal, 7);
    }
}
