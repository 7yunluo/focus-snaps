// Windows 原生可视化「设置」窗口：支持快捷键按键录制、冲突检测、目录浏览、线宽与自启设置
#![allow(dead_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect,
    MonitorFromPoint, SetBkColor, SetBkMode, SetTextColor, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    HBRUSH, HDC, HFONT, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, BST_CHECKED, BST_UNCHECKED, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    MOD_WIN, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetCursorPos, GetWindowLongPtrW,
    GetWindowTextW, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowTextW, ShowWindow, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX,
    BS_DEFPUSHBUTTON, BS_GROUPBOX, BS_PUSHBUTTON, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL,
    CB_SETCURSEL, CS_HREDRAW, CS_VREDRAW, DLGC_WANTALLKEYS, ES_AUTOHSCROLL, ES_NUMBER,
    GWLP_USERDATA, HICON, HMENU, IDC_ARROW, IDC_HAND, SW_RESTORE, SW_SHOW, WM_APP, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_GETDLGCODE, WM_KEYDOWN,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_PAINT, WM_SETFONT, WM_SYSKEYDOWN, WNDCLASSEXW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE, WS_VSCROLL,
};

use crate::win::config::{
    format_hotkey, is_auto_start_enabled, is_modifier_vk, normalize_record_fps, parse_hotkey,
    Config, RecordQuality, RecordResolution, RECORD_FPS_OPTIONS,
};
use crate::win::util::{
    create_app_icon, create_ui_font, default_record_dir, default_save_dir, from_wide, wide,
};

pub const WM_SUSPEND_HOTKEYS: u32 = WM_APP + 3;
pub const WM_RESUME_HOTKEYS: u32 = WM_APP + 4;

const ID_CLEAR_SNAP: usize = 201;
const ID_CLEAR_FULL: usize = 202;
const ID_CLEAR_COPY: usize = 203;
const ID_CLEAR_REC_REGION: usize = 215;
const ID_CLEAR_REC_FULL: usize = 216;
const ID_BROWSE_DIR: usize = 204;
const ID_DEFAULT_DIR: usize = 205;
const ID_BROWSE_REC_DIR: usize = 217;
const ID_DEFAULT_REC_DIR: usize = 218;
const ID_WIDTH_MINUS: usize = 206;
const ID_WIDTH_PLUS: usize = 207;
const ID_CHK_CURSOR: usize = 208;
const ID_CHK_NOTIFY: usize = 209;
const ID_CHK_AUTOSTART: usize = 210;
const ID_CHK_REC_CURSOR: usize = 219;
const ID_CHK_REC_HIDE_HUD: usize = 220;
const ID_RESET: usize = 211;
const ID_OK: usize = 212;
const ID_CANCEL: usize = 213;
const ID_APPLY: usize = 214;

const HOTKEY_BOX_CLASS: &str = "FocusSnapSHotkeyBox";
const SETTINGS_CLASS: &str = "FocusSnapSSettingsWin";

/// Ok(None) 完全成功；Ok(Some(warning)) 已保存但存在提醒；Err(msg) 校验失败或冲突回滚
pub type ApplyCallback = Rc<RefCell<Box<dyn FnMut(Config, bool) -> Result<Option<String>, String>>>>;

struct HotkeyBoxState {
    value: String,
    recording: bool,
    tray_hwnd: HWND,
    font: HFONT,
}

struct SettingsState {
    hwnd: HWND,
    tray_hwnd: HWND,
    font: HFONT,
    bold_font: HFONT,
    bg_brush: HBRUSH,
    icon: HICON,
    hk_snap: HWND,
    hk_full: HWND,
    hk_copy: HWND,
    hk_rec_region: HWND,
    hk_rec_full: HWND,
    edit_dir: HWND,
    edit_width: HWND,
    chk_cursor: HWND,
    chk_notify: HWND,
    combo_res: HWND,
    combo_fps: HWND,
    combo_quality: HWND,
    edit_rec_dir: HWND,
    chk_rec_cursor: HWND,
    chk_rec_hide_hud: HWND,
    chk_autostart: HWND,
    status_label: HWND,
    status_is_error: bool,
    status_is_warning: bool,
    on_apply: ApplyCallback,
}

thread_local! {
    static ACTIVE_SETTINGS: RefCell<Option<HWND>> = const { RefCell::new(None) };
    static CLASSES_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

fn ensure_classes(hinstance: HINSTANCE) {
    CLASSES_REGISTERED.with(|reg| {
        if *reg.borrow() {
            return;
        }
        unsafe {
            let icc = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_STANDARD_CLASSES,
            };
            let _ = InitCommonControlsEx(&icc);
        }
        let hand = unsafe { LoadCursorW(None, IDC_HAND).ok() }.unwrap_or_default();
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW).ok() }.unwrap_or_default();

        let hk_cls = wide(HOTKEY_BOX_CLASS);
        let hk_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(hotkey_box_proc),
            hInstance: hinstance,
            hCursor: hand,
            lpszClassName: PCWSTR(hk_cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&hk_wc);
        }

        let win_cls = wide(SETTINGS_CLASS);
        let win_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(settings_proc),
            hInstance: hinstance,
            hCursor: arrow,
            lpszClassName: PCWSTR(win_cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&win_wc);
        }
        *reg.borrow_mut() = true;
    });
}

fn is_vk_down(vk: u16) -> bool {
    unsafe { (GetKeyState(i32::from(vk)) & (0x8000u16 as i16)) != 0 }
}

fn current_mods() -> HOT_KEY_MODIFIERS {
    let mut m = MOD_NOREPEAT;
    if is_vk_down(VK_CONTROL.0) {
        m |= MOD_CONTROL;
    }
    if is_vk_down(VK_MENU.0) {
        m |= MOD_ALT;
    }
    if is_vk_down(VK_SHIFT.0) {
        m |= MOD_SHIFT;
    }
    if is_vk_down(VK_LWIN.0) || is_vk_down(VK_RWIN.0) {
        m |= MOD_WIN;
    }
    m
}

fn set_hotkey_box_value(hwnd: HWND, value: &str) {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut HotkeyBoxState;
    if ptr.is_null() {
        return;
    }
    unsafe {
        let st = &mut *ptr;
        st.value = value.trim().to_string();
        st.recording = false;
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
    }
}

fn get_hotkey_box_value(hwnd: HWND) -> String {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut HotkeyBoxState;
    if ptr.is_null() {
        return String::new();
    }
    unsafe { (*ptr).value.clone() }
}

unsafe extern "system" fn hotkey_box_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut HotkeyBoxState;
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_GETDLGCODE => return LRESULT(DLGC_WANTALLKEYS as isize),
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let st = unsafe { &mut *ptr };
                if !st.recording {
                    st.recording = true;
                    unsafe {
                        let _ = PostMessageW(Some(st.tray_hwnd), WM_SUSPEND_HOTKEYS, WPARAM(0), LPARAM(0));
                        let _ = SetFocus(Some(hwnd));
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_KILLFOCUS => {
            if !ptr.is_null() {
                let st = unsafe { &mut *ptr };
                if st.recording {
                    st.recording = false;
                    unsafe {
                        let _ = PostMessageW(Some(st.tray_hwnd), WM_RESUME_HOTKEYS, WPARAM(0), LPARAM(0));
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if !ptr.is_null() {
                let st = unsafe { &mut *ptr };
                if st.recording {
                    let vk = (wparam.0 & 0xffff) as u32;
                    if vk == u32::from(VK_ESCAPE.0) {
                        st.recording = false;
                        unsafe {
                            let _ = PostMessageW(Some(st.tray_hwnd), WM_RESUME_HOTKEYS, WPARAM(0), LPARAM(0));
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                        }
                        return LRESULT(0);
                    }
                    if vk == u32::from(VK_BACK.0) {
                        st.value.clear();
                        st.recording = false;
                        unsafe {
                            let _ = PostMessageW(Some(st.tray_hwnd), WM_RESUME_HOTKEYS, WPARAM(0), LPARAM(0));
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                        }
                        return LRESULT(0);
                    }
                    if is_modifier_vk(vk) {
                        unsafe {
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                        }
                        return LRESULT(0);
                    }
                    let mods = current_mods();
                    if let Some(formatted) = format_hotkey(mods, vk) {
                        st.value = formatted;
                        st.recording = false;
                        unsafe {
                            let _ = PostMessageW(Some(st.tray_hwnd), WM_RESUME_HOTKEYS, WPARAM(0), LPARAM(0));
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                        }
                    }
                    return LRESULT(0);
                }
            }
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc: HDC = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
            }
            let (text, recording, font) = if !ptr.is_null() {
                let st = unsafe { &*ptr };
                let label = if st.recording {
                    let mods = current_mods();
                    let mut preview = Vec::new();
                    if (mods.0 & MOD_CONTROL.0) != 0 {
                        preview.push("Ctrl");
                    }
                    if (mods.0 & MOD_ALT.0) != 0 {
                        preview.push("Alt");
                    }
                    if (mods.0 & MOD_SHIFT.0) != 0 {
                        preview.push("Shift");
                    }
                    if (mods.0 & MOD_WIN.0) != 0 {
                        preview.push("Win");
                    }
                    if preview.is_empty() {
                        "请按下快捷键... (Esc 取消)".to_string()
                    } else {
                        format!("{}+...", preview.join("+"))
                    }
                } else if st.value.is_empty() {
                    "未设置（点击录制）".to_string()
                } else {
                    st.value.clone()
                };
                (label, st.recording, st.font)
            } else {
                ("未设置".to_string(), false, HFONT::default())
            };

            unsafe {
                let bg_color = if recording {
                    COLORREF(0x00FFF4E5) // 柔和淡蓝背景表示录制中
                } else {
                    COLORREF(0x00FFFFFF)
                };
                let border_color = if recording {
                    COLORREF(0x00D77800) // Windows 蓝边框
                } else {
                    COLORREF(0x00BDBDBD)
                };
                let bg = CreateSolidBrush(bg_color);
                let border = CreateSolidBrush(border_color);
                FillRect(hdc, &rc, bg);
                FrameRect(hdc, &rc, border);
                let _ = DeleteObject(bg.into());
                let _ = DeleteObject(border.into());

                let old_font = windows::Win32::Graphics::Gdi::SelectObject(hdc, font.into());
                SetBkMode(hdc, TRANSPARENT);
                let txt_color = if recording {
                    COLORREF(0x009E5400)
                } else if text.starts_with("未设置") {
                    COLORREF(0x00888888)
                } else {
                    COLORREF(0x00222222)
                };
                SetTextColor(hdc, txt_color);
                let mut wtext = wide(&text);
                // 去掉结尾 NUL 的长度
                let char_len = wtext.len().saturating_sub(1);
                let _ = DrawTextW(
                    hdc,
                    &mut wtext[..char_len],
                    &mut rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                let _ = windows::Win32::Graphics::Gdi::SelectObject(hdc, old_font);
                let _ = EndPaint(hwnd, &ps);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                unsafe {
                    let st = Box::from_raw(ptr);
                    if st.recording {
                        let _ = PostMessageW(Some(st.tray_hwnd), WM_RESUME_HOTKEYS, WPARAM(0), LPARAM(0));
                    }
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn get_window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        String::new()
    } else {
        from_wide(&buf[..n as usize])
    }
}

fn set_window_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 as u32 == BST_CHECKED.0 }
}

fn set_checked(hwnd: HWND, checked: bool) {
    let state = if checked { BST_CHECKED.0 } else { BST_UNCHECKED.0 };
    unsafe {
        let _ = SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(state as usize)), None);
    }
}

fn set_status(st: &mut SettingsState, msg: &str, is_error: bool) {
    st.status_is_error = is_error;
    st.status_is_warning = false;
    set_window_text(st.status_label, msg);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(st.status_label), None, true);
    }
}

fn set_status_warning(st: &mut SettingsState, msg: &str) {
    st.status_is_error = false;
    st.status_is_warning = true;
    set_window_text(st.status_label, msg);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(st.status_label), None, true);
    }
}

fn combo_add(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        let _ = SendMessageW(hwnd, CB_ADDSTRING, None, Some(LPARAM(w.as_ptr() as isize)));
    }
}

fn combo_set_sel(hwnd: HWND, idx: usize) {
    unsafe {
        let _ = SendMessageW(hwnd, CB_SETCURSEL, Some(WPARAM(idx)), None);
    }
}

fn combo_get_sel(hwnd: HWND) -> usize {
    let res = unsafe { SendMessageW(hwnd, CB_GETCURSEL, None, None).0 };
    if res < 0 { 0 } else { res as usize }
}

fn pick_folder(owner: HWND, title_text: &str, initial: &str) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        let title = wide(title_text);
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        let _ = initial;
        if dialog.Show(Some(owner)).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pw.as_ptr() as *const c_void));
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

fn collect_form(st: &SettingsState) -> Result<(Config, bool), String> {
    let hotkey_snap = get_hotkey_box_value(st.hk_snap);
    let hotkey_full = get_hotkey_box_value(st.hk_full);
    let hotkey_copy_full = get_hotkey_box_value(st.hk_copy);
    let hotkey_record_region = get_hotkey_box_value(st.hk_rec_region);
    let hotkey_record_full = get_hotkey_box_value(st.hk_rec_full);

    let entries = [
        ("区域截图", parse_hotkey(&hotkey_snap)?),
        ("整屏保存", parse_hotkey(&hotkey_full)?),
        ("整屏复制", parse_hotkey(&hotkey_copy_full)?),
        ("框选录屏", parse_hotkey(&hotkey_record_region)?),
        ("全屏录屏", parse_hotkey(&hotkey_record_full)?),
    ];
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            if let (Some(a), Some(b)) = (entries[i].1, entries[j].1) {
                if a == b {
                    return Err(format!(
                        "「{}」与「{}」快捷键不能相同",
                        entries[i].0, entries[j].0
                    ));
                }
            }
        }
    }

    let width_str = get_window_text(st.edit_width);
    let width = width_str
        .trim()
        .parse::<u32>()
        .map_err(|_| "默认线宽必须是 1 到 24 之间的整数".to_string())?;
    if !(1..=24).contains(&width) {
        return Err("默认线宽必须在 1 到 24 之间".into());
    }

    let res_idx = combo_get_sel(st.combo_res).min(RecordResolution::ALL.len() - 1);
    let fps_idx = combo_get_sel(st.combo_fps).min(RECORD_FPS_OPTIONS.len() - 1);
    let q_idx = combo_get_sel(st.combo_quality).min(RecordQuality::ALL.len() - 1);

    let cfg = Config {
        hotkey_snap,
        hotkey_full,
        hotkey_copy_full,
        hotkey_record_region,
        hotkey_record_full,
        save_dir: get_window_text(st.edit_dir).trim().to_string(),
        include_cursor: is_checked(st.chk_cursor),
        show_notifications: is_checked(st.chk_notify),
        default_width: width,
        record_save_dir: get_window_text(st.edit_rec_dir).trim().to_string(),
        record_resolution: RecordResolution::ALL[res_idx],
        record_fps: RECORD_FPS_OPTIONS[fps_idx],
        record_quality: RecordQuality::ALL[q_idx],
        record_cursor: is_checked(st.chk_rec_cursor),
        record_hide_hud: is_checked(st.chk_rec_hide_hud),
    };
    let autostart = is_checked(st.chk_autostart);
    Ok((cfg, autostart))
}

fn apply_settings(st: &mut SettingsState) -> bool {
    match collect_form(st) {
        Ok((cfg, autostart)) => {
            let res = (st.on_apply.borrow_mut())(cfg, autostart);
            match res {
                Ok(None) => {
                    set_status(st, "设置已保存并生效", false);
                    true
                }
                Ok(Some(warn)) => {
                    set_status_warning(st, &warn);
                    true
                }
                Err(e) => {
                    set_status(st, &e, true);
                    false
                }
            }
        }
        Err(e) => {
            set_status(st, &e, true);
            false
        }
    }
}

unsafe extern "system" fn settings_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut SettingsState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };

    match msg {
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut _);
            let ctrl = HWND(lparam.0 as *mut _);
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
                SetBkColor(hdc, COLORREF(0x00F3F3F3));
                if ctrl == st.status_label {
                    let color = if st.status_is_error {
                        COLORREF(0x001E1EC8)
                    } else if st.status_is_warning {
                        COLORREF(0x000072B8)
                    } else {
                        COLORREF(0x00247A18)
                    };
                    SetTextColor(hdc, color);
                } else {
                    SetTextColor(hdc, COLORREF(0x001E1E1E));
                }
            }
            return LRESULT(st.bg_brush.0 as isize);
        }
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut _);
            let mut rc = RECT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
                FillRect(hdc, &rc, st.bg_brush);
            }
            return LRESULT(1);
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xffff;
            match id {
                ID_CLEAR_SNAP => set_hotkey_box_value(st.hk_snap, ""),
                ID_CLEAR_FULL => set_hotkey_box_value(st.hk_full, ""),
                ID_CLEAR_COPY => set_hotkey_box_value(st.hk_copy, ""),
                ID_CLEAR_REC_REGION => set_hotkey_box_value(st.hk_rec_region, ""),
                ID_CLEAR_REC_FULL => set_hotkey_box_value(st.hk_rec_full, ""),
                ID_BROWSE_DIR => {
                    let cur = get_window_text(st.edit_dir);
                    if let Some(dir) = pick_folder(hwnd, "选择截图保存目录", &cur) {
                        set_window_text(st.edit_dir, &dir);
                    }
                }
                ID_DEFAULT_DIR => {
                    set_window_text(st.edit_dir, "");
                }
                ID_BROWSE_REC_DIR => {
                    let cur = get_window_text(st.edit_rec_dir);
                    if let Some(dir) = pick_folder(hwnd, "选择录屏保存目录", &cur) {
                        set_window_text(st.edit_rec_dir, &dir);
                    }
                }
                ID_DEFAULT_REC_DIR => {
                    set_window_text(st.edit_rec_dir, "");
                }
                ID_WIDTH_MINUS => {
                    let v = get_window_text(st.edit_width)
                        .trim()
                        .parse::<i32>()
                        .unwrap_or(4)
                        .saturating_sub(1)
                        .clamp(1, 24);
                    set_window_text(st.edit_width, &v.to_string());
                }
                ID_WIDTH_PLUS => {
                    let v = get_window_text(st.edit_width)
                        .trim()
                        .parse::<i32>()
                        .unwrap_or(4)
                        .saturating_add(1)
                        .clamp(1, 24);
                    set_window_text(st.edit_width, &v.to_string());
                }
                ID_RESET => {
                    let def = Config::default();
                    set_hotkey_box_value(st.hk_snap, &def.hotkey_snap);
                    set_hotkey_box_value(st.hk_full, &def.hotkey_full);
                    set_hotkey_box_value(st.hk_copy, &def.hotkey_copy_full);
                    set_hotkey_box_value(st.hk_rec_region, &def.hotkey_record_region);
                    set_hotkey_box_value(st.hk_rec_full, &def.hotkey_record_full);
                    set_window_text(st.edit_dir, &def.save_dir);
                    set_window_text(st.edit_width, &def.default_width.to_string());
                    set_checked(st.chk_cursor, def.include_cursor);
                    set_checked(st.chk_notify, def.show_notifications);
                    if let Some(i) = RecordResolution::ALL
                        .iter()
                        .position(|&r| r == def.record_resolution)
                    {
                        combo_set_sel(st.combo_res, i);
                    }
                    if let Some(i) = RECORD_FPS_OPTIONS.iter().position(|&f| f == def.record_fps) {
                        combo_set_sel(st.combo_fps, i);
                    }
                    if let Some(i) = RecordQuality::ALL
                        .iter()
                        .position(|&q| q == def.record_quality)
                    {
                        combo_set_sel(st.combo_quality, i);
                    }
                    set_window_text(st.edit_rec_dir, &def.record_save_dir);
                    set_checked(st.chk_rec_cursor, def.record_cursor);
                    set_checked(st.chk_rec_hide_hud, def.record_hide_hud);
                    set_checked(st.chk_autostart, false);
                    set_status(st, "已填入默认设置，点击「确定」或「应用」生效", false);
                }
                ID_APPLY => {
                    let _ = apply_settings(st);
                }
                ID_OK => {
                    if apply_settings(st) {
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                }
                ID_CANCEL => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                _ => {}
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            ACTIVE_SETTINGS.with(|slot| *slot.borrow_mut() = None);
            unsafe {
                let _ = PostMessageW(Some(st.tray_hwnd), WM_RESUME_HOTKEYS, WPARAM(0), LPARAM(0));
                let _ = DeleteObject(st.font.into());
                let _ = DeleteObject(st.bold_font.into());
                let _ = DeleteObject(st.bg_brush.into());
                if !st.icon.is_invalid() {
                    let _ = DestroyIcon(st.icon);
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            return LRESULT(0);
        }
        _ => {}
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_child(
    hinst: HINSTANCE,
    parent: HWND,
    cls: &str,
    text: &str,
    style: u32,
    ex_style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: usize,
    font: HFONT,
) -> HWND {
    let wcls = wide(cls);
    let wtxt = wide(text);
    unsafe {
        let hwnd = CreateWindowExW(
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(ex_style),
            PCWSTR(wcls.as_ptr()),
            PCWSTR(wtxt.as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(style),
            x,
            y,
            w,
            h,
            Some(parent),
            Some(HMENU(id as *mut _)),
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        if !hwnd.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        hwnd
    }
}

fn create_hotkey_box(
    hinst: HINSTANCE,
    parent: HWND,
    tray_hwnd: HWND,
    initial: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    font: HFONT,
) -> HWND {
    let cls = wide(HOTKEY_BOX_CLASS);
    let empty = wide("");
    unsafe {
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR(empty.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            x,
            y,
            w,
            h,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        if !hwnd.is_invalid() {
            let box_state = Box::new(HotkeyBoxState {
                value: initial.to_string(),
                recording: false,
                tray_hwnd,
                font,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(box_state) as isize);
        }
        hwnd
    }
}

/// 关闭已打开的设置窗口（退出托盘时调用）
pub fn close_if_open() {
    let hwnd = ACTIVE_SETTINGS.with(|slot| *slot.borrow());
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// 打开设置窗口（若已打开则置前激活）
pub fn open_or_focus(tray_hwnd: HWND, current: &Config, on_apply: ApplyCallback) {
    let existing = ACTIVE_SETTINGS.with(|slot| *slot.borrow());
    if let Some(hwnd) = existing {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default() }.into();
    ensure_classes(hinst);

    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = (f64::from(dpi_x) / 96.0).max(1.0);
    let px = |v: i32| (f64::from(v) * scale).round() as i32;

    let mut mi = windows::Win32::Graphics::Gdi::MONITORINFO {
        cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32,
        ..Default::default()
    };
    let win_w = px(600);
    let win_h = px(648);
    let (wx, wy) = if unsafe { windows::Win32::Graphics::Gdi::GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        let rc = mi.rcWork;
        let x = (rc.left + ((rc.right - rc.left) - win_w) / 2).max(rc.left);
        let y = (rc.top + ((rc.bottom - rc.top) - win_h) / 2).max(rc.top);
        (x, y)
    } else {
        (px(200), px(100))
    };

    let cls = wide(SETTINGS_CLASS);
    let title = wide("FocusSnapS 设置");
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            wx,
            wy,
            win_w,
            win_h,
            None,
            None,
            Some(hinst),
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        return;
    };

    let icon = create_app_icon(32).unwrap_or(HICON::default());
    if !icon.is_invalid() {
        unsafe {
            let _ = SendMessageW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::WM_SETICON,
                Some(WPARAM(1)),
                Some(LPARAM(icon.0 as isize)),
            );
            let _ = SendMessageW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::WM_SETICON,
                Some(WPARAM(0)),
                Some(LPARAM(icon.0 as isize)),
            );
        }
    }

    let font = create_ui_font(scale, false);
    let bold_font = create_ui_font(scale, true);
    let bg_brush = unsafe { CreateSolidBrush(COLORREF(0x00F3F3F3)) };

    let base_static = WS_CHILD.0 | WS_VISIBLE.0;
    let base_btn = WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32;
    let base_def = WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32;
    let base_chk = WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32;
    let base_grp = WS_CHILD.0 | WS_VISIBLE.0 | BS_GROUPBOX as u32;
    let base_edit = WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32;

    let base_combo =
        WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32;

    let pad = px(16);
    let cw = px(580) - pad * 2;

    // 分组 1：全局快捷键（5 行：截图 3 + 录屏 2）
    let _g1 = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "全局快捷键（点击录制框后直接按键，BackSpace 清除）",
        base_grp,
        0,
        pad,
        px(10),
        cw,
        px(184),
        0,
        bold_font,
    );
    let row_y = [px(34), px(64), px(94), px(124), px(154)];
    let labels = [
        "区域截图：",
        "整屏保存：",
        "整屏复制：",
        "框选录屏：",
        "全屏录屏：",
    ];
    for i in 0..5 {
        let _ = create_child(
            hinst,
            hwnd,
            "STATIC",
            labels[i],
            base_static,
            0,
            pad + px(14),
            row_y[i] + px(3),
            px(86),
            px(20),
            0,
            font,
        );
    }
    let hk_w = cw - px(104) - px(88);
    let clear_x = pad + px(104) + hk_w + px(8);
    let hk_snap = create_hotkey_box(
        hinst,
        hwnd,
        tray_hwnd,
        &current.hotkey_snap,
        pad + px(104),
        row_y[0],
        hk_w,
        px(24),
        font,
    );
    let hk_full = create_hotkey_box(
        hinst,
        hwnd,
        tray_hwnd,
        &current.hotkey_full,
        pad + px(104),
        row_y[1],
        hk_w,
        px(24),
        font,
    );
    let hk_copy = create_hotkey_box(
        hinst,
        hwnd,
        tray_hwnd,
        &current.hotkey_copy_full,
        pad + px(104),
        row_y[2],
        hk_w,
        px(24),
        font,
    );
    let hk_rec_region = create_hotkey_box(
        hinst,
        hwnd,
        tray_hwnd,
        &current.hotkey_record_region,
        pad + px(104),
        row_y[3],
        hk_w,
        px(24),
        font,
    );
    let hk_rec_full = create_hotkey_box(
        hinst,
        hwnd,
        tray_hwnd,
        &current.hotkey_record_full,
        pad + px(104),
        row_y[4],
        hk_w,
        px(24),
        font,
    );
    for (i, cid) in [
        ID_CLEAR_SNAP,
        ID_CLEAR_FULL,
        ID_CLEAR_COPY,
        ID_CLEAR_REC_REGION,
        ID_CLEAR_REC_FULL,
    ]
    .iter()
    .enumerate()
    {
        let _ = create_child(
            hinst,
            hwnd,
            "BUTTON",
            "清除",
            base_btn,
            0,
            clear_x,
            row_y[i],
            px(66),
            px(24),
            *cid,
            font,
        );
    }

    // 分组 2：截图与保存
    let _g2 = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "截图与保存",
        base_grp,
        0,
        pad,
        px(202),
        cw,
        px(132),
        0,
        bold_font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        "保存目录：",
        base_static,
        0,
        pad + px(14),
        px(227),
        px(82),
        px(20),
        0,
        font,
    );
    let dir_edit_w = cw - px(100) - px(140);
    let edit_dir = create_child(
        hinst,
        hwnd,
        "EDIT",
        &current.save_dir,
        base_edit,
        WS_EX_CLIENTEDGE.0,
        pad + px(100),
        px(224),
        dir_edit_w,
        px(24),
        0,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "浏览...",
        base_btn,
        0,
        pad + px(100) + dir_edit_w + px(6),
        px(224),
        px(60),
        px(24),
        ID_BROWSE_DIR,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "默认",
        base_btn,
        0,
        pad + px(100) + dir_edit_w + px(72),
        px(224),
        px(54),
        px(24),
        ID_DEFAULT_DIR,
        font,
    );
    let default_hint = format!("留空则保存至：{}", default_save_dir().display());
    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        &default_hint,
        base_static,
        0,
        pad + px(100),
        px(251),
        cw - px(114),
        px(18),
        0,
        font,
    );

    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        "默认线宽：",
        base_static,
        0,
        pad + px(14),
        px(277),
        px(82),
        px(20),
        0,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "-",
        base_btn,
        0,
        pad + px(100),
        px(274),
        px(28),
        px(24),
        ID_WIDTH_MINUS,
        font,
    );
    let edit_width = create_child(
        hinst,
        hwnd,
        "EDIT",
        &current.default_width.to_string(),
        base_edit | ES_NUMBER as u32,
        WS_EX_CLIENTEDGE.0,
        pad + px(134),
        px(274),
        px(46),
        px(24),
        0,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "+",
        base_btn,
        0,
        pad + px(186),
        px(274),
        px(28),
        px(24),
        ID_WIDTH_PLUS,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        "（1 - 24 像素，同时影响文字初始字号）",
        base_static,
        0,
        pad + px(222),
        px(278),
        px(280),
        px(20),
        0,
        font,
    );

    let chk_cursor = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "抓屏时包含鼠标指针",
        base_chk,
        0,
        pad + px(14),
        px(304),
        px(210),
        px(22),
        ID_CHK_CURSOR,
        font,
    );
    set_checked(chk_cursor, current.include_cursor);

    let chk_notify = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "截图 / 录屏完成后显示托盘通知",
        base_chk,
        0,
        pad + px(240),
        px(304),
        px(260),
        px(22),
        ID_CHK_NOTIFY,
        font,
    );
    set_checked(chk_notify, current.show_notifications);

    // 分组 3：快速录屏规格（MP4 / H.264）
    let _g3 = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "快速录屏规格（MP4 / H.264）",
        base_grp,
        0,
        pad,
        px(342),
        cw,
        px(140),
        0,
        bold_font,
    );

    let mut cx = pad + px(14);
    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        "分辨率：",
        base_static,
        0,
        cx,
        px(370),
        px(54),
        px(20),
        0,
        font,
    );
    cx += px(54);
    let combo_res = create_child(
        hinst,
        hwnd,
        "COMBOBOX",
        "",
        base_combo,
        0,
        cx,
        px(366),
        px(152),
        px(220),
        0,
        font,
    );
    for r in RecordResolution::ALL {
        combo_add(combo_res, r.label());
    }
    let res_idx = RecordResolution::ALL
        .iter()
        .position(|&r| r == current.record_resolution)
        .unwrap_or(3);
    combo_set_sel(combo_res, res_idx);
    cx += px(152) + px(12);

    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        "帧率：",
        base_static,
        0,
        cx,
        px(370),
        px(42),
        px(20),
        0,
        font,
    );
    cx += px(42);
    let combo_fps = create_child(
        hinst,
        hwnd,
        "COMBOBOX",
        "",
        base_combo,
        0,
        cx,
        px(366),
        px(78),
        px(180),
        0,
        font,
    );
    for f in RECORD_FPS_OPTIONS {
        combo_add(combo_fps, &format!("{f} FPS"));
    }
    let norm_fps = normalize_record_fps(current.record_fps);
    let fps_idx = RECORD_FPS_OPTIONS
        .iter()
        .position(|&f| f == norm_fps)
        .unwrap_or(2);
    combo_set_sel(combo_fps, fps_idx);
    cx += px(78) + px(12);

    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        "画质：",
        base_static,
        0,
        cx,
        px(370),
        px(42),
        px(20),
        0,
        font,
    );
    cx += px(42);
    let q_w = (pad + cw - px(14) - cx).max(px(110));
    let combo_quality = create_child(
        hinst,
        hwnd,
        "COMBOBOX",
        "",
        base_combo,
        0,
        cx,
        px(366),
        q_w,
        px(180),
        0,
        font,
    );
    for q in RecordQuality::ALL {
        combo_add(combo_quality, q.label());
    }
    let q_idx = RecordQuality::ALL
        .iter()
        .position(|&q| q == current.record_quality)
        .unwrap_or(1);
    combo_set_sel(combo_quality, q_idx);

    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        "录像目录：",
        base_static,
        0,
        pad + px(14),
        px(401),
        px(82),
        px(20),
        0,
        font,
    );
    let edit_rec_dir = create_child(
        hinst,
        hwnd,
        "EDIT",
        &current.record_save_dir,
        base_edit,
        WS_EX_CLIENTEDGE.0,
        pad + px(100),
        px(398),
        dir_edit_w,
        px(24),
        0,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "浏览...",
        base_btn,
        0,
        pad + px(100) + dir_edit_w + px(6),
        px(398),
        px(60),
        px(24),
        ID_BROWSE_REC_DIR,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "默认",
        base_btn,
        0,
        pad + px(100) + dir_edit_w + px(72),
        px(398),
        px(54),
        px(24),
        ID_DEFAULT_REC_DIR,
        font,
    );
    let default_rec_hint = format!("留空则保存至：{}", default_record_dir().display());
    let _ = create_child(
        hinst,
        hwnd,
        "STATIC",
        &default_rec_hint,
        base_static,
        0,
        pad + px(100),
        px(425),
        cw - px(114),
        px(18),
        0,
        font,
    );

    let chk_rec_cursor = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "录屏时包含鼠标指针",
        base_chk,
        0,
        pad + px(14),
        px(450),
        px(200),
        px(22),
        ID_CHK_REC_CURSOR,
        font,
    );
    set_checked(chk_rec_cursor, current.record_cursor);

    let chk_rec_hide_hud = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "从录屏画面隐藏控制条（仅物理屏）",
        base_chk,
        0,
        pad + px(224),
        px(450),
        cw - px(238),
        px(22),
        ID_CHK_REC_HIDE_HUD,
        font,
    );
    set_checked(chk_rec_hide_hud, current.record_hide_hud);

    // 分组 4：系统集成
    let _g4 = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "系统集成",
        base_grp,
        0,
        pad,
        px(490),
        cw,
        px(48),
        0,
        bold_font,
    );
    let chk_autostart = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "登录 Windows 时自动启动并常驻系统托盘",
        base_chk,
        0,
        pad + px(14),
        px(510),
        cw - px(28),
        px(22),
        ID_CHK_AUTOSTART,
        font,
    );
    set_checked(chk_autostart, is_auto_start_enabled());

    // 状态提示与底部按钮
    let status_label = create_child(
        hinst,
        hwnd,
        "STATIC",
        "",
        base_static,
        0,
        pad,
        px(544),
        cw,
        px(20),
        0,
        font,
    );

    let btn_y = px(568);
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "恢复默认",
        base_btn,
        0,
        pad,
        btn_y,
        px(88),
        px(28),
        ID_RESET,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "确定",
        base_def,
        0,
        pad + cw - px(244),
        btn_y,
        px(76),
        px(28),
        ID_OK,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "取消",
        base_btn,
        0,
        pad + cw - px(160),
        btn_y,
        px(76),
        px(28),
        ID_CANCEL,
        font,
    );
    let _ = create_child(
        hinst,
        hwnd,
        "BUTTON",
        "应用",
        base_btn,
        0,
        pad + cw - px(76),
        btn_y,
        px(76),
        px(28),
        ID_APPLY,
        font,
    );

    let state = Box::new(SettingsState {
        hwnd,
        tray_hwnd,
        font,
        bold_font,
        bg_brush,
        icon,
        hk_snap,
        hk_full,
        hk_copy,
        hk_rec_region,
        hk_rec_full,
        edit_dir,
        edit_width,
        chk_cursor,
        chk_notify,
        combo_res,
        combo_fps,
        combo_quality,
        edit_rec_dir,
        chk_rec_cursor,
        chk_rec_hide_hud,
        chk_autostart,
        status_label,
        status_is_error: false,
        status_is_warning: false,
        on_apply,
    });
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    ACTIVE_SETTINGS.with(|slot| *slot.borrow_mut() = Some(hwnd));
}
