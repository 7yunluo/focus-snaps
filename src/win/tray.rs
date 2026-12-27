// Windows 系统托盘常驻、完整右键菜单、多组全局热键与 TaskbarCreated 恢复
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SetForegroundWindow, SetMenuDefaultItem, SetTimer, SetWindowLongPtrW, TrackPopupMenu,
    TranslateMessage, UnregisterClassW, GWLP_USERDATA, HICON, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MSG, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP,
    WM_COMMAND, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSEXW, WS_OVERLAPPED,
};

use crate::win::capture;
use crate::win::config::{
    is_auto_start_enabled, parse_hotkey, set_auto_start, Config,
};
use crate::win::export;
use crate::win::overlay;
use crate::win::record::{RecordOutcome, RecordRegion, RecordSpec};
use crate::win::record_ui::RecordingSessionUi;
use crate::win::settings::{self, WM_RESUME_HOTKEYS, WM_SUSPEND_HOTKEYS};
use crate::win::util::{
    create_app_icon, detach_own_console_if_standalone, wide, SingleLock,
};

const TRAY_CLASS: &str = "FocusSnapSTray";

const WM_TRAY: u32 = WM_APP + 1;
pub const WM_OPEN_SETTINGS: u32 = WM_APP + 2;
const WM_RECORD_DONE: u32 = WM_APP + 5;

const HOTKEY_SNAP: i32 = 1;
const HOTKEY_FULL: i32 = 2;
const HOTKEY_COPY_FULL: i32 = 3;
const HOTKEY_RECORD_REGION: i32 = 4;
const HOTKEY_RECORD_FULL: i32 = 5;

const TIMER_DELAY_SNAP: usize = 10;

const CMD_SNAP: usize = 1001;
const CMD_DELAY_SNAP: usize = 1002;
const CMD_FULL_SAVE: usize = 1003;
const CMD_FULL_COPY: usize = 1004;
const CMD_TOGGLE_CURSOR: usize = 1005;
const CMD_TOGGLE_AUTOSTART: usize = 1006;
const CMD_OPEN_DIR: usize = 1007;
const CMD_SETTINGS: usize = 1008;
const CMD_QUIT: usize = 1009;
const CMD_RECORD_REGION: usize = 1010;
const CMD_RECORD_FULL: usize = 1011;
const CMD_OPEN_RECORD_DIR: usize = 1012;
const CMD_RECORD_STOP: usize = 1013;
const CMD_RECORD_PAUSE: usize = 1014;
const CMD_RECORD_CANCEL: usize = 1015;

struct TrayState {
    hwnd: HWND,
    icon: HICON,
    taskbar_created_msg: u32,
    config: Config,
    capturing: bool,
    hotkeys_suspended: bool,
    bound_hotkeys: HashSet<i32>,
    recording: Option<RecordingSessionUi>,
}

type SharedTray = Rc<RefCell<TrayState>>;

/// 如果已有托盘实例在运行，唤起它的「设置」窗口并返回 true
pub fn focus_existing_settings() -> bool {
    let cls = wide(TRAY_CLASS);
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()) {
            if !hwnd.is_invalid() {
                let _ = PostMessageW(Some(hwnd), WM_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
                return true;
            }
        }
    }
    false
}

fn unregister_all_hotkeys(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_SNAP);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_FULL);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_COPY_FULL);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_RECORD_REGION);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_RECORD_FULL);
    }
}

fn hotkey_entries<'a>(cfg: &'a Config) -> [(i32, &'static str, &'a str); 5] {
    [
        (HOTKEY_SNAP, "区域截图", cfg.hotkey_snap.as_str()),
        (HOTKEY_FULL, "整屏保存", cfg.hotkey_full.as_str()),
        (HOTKEY_COPY_FULL, "整屏复制", cfg.hotkey_copy_full.as_str()),
        (HOTKEY_RECORD_REGION, "框选录屏", cfg.hotkey_record_region.as_str()),
        (HOTKEY_RECORD_FULL, "全屏录屏", cfg.hotkey_record_full.as_str()),
    ]
}

/// 逐个独立注册热键，单个热键冲突（例如被系统 Game Bar 占用的 Win+Alt+R）不影响其他热键
fn bind_hotkeys_partial(
    hwnd: HWND,
    cfg: &Config,
) -> (HashSet<i32>, Vec<(i32, &'static str, String)>) {
    unregister_all_hotkeys(hwnd);
    let mut bound = HashSet::new();
    let mut failed = Vec::new();
    for (id, label, spec) in hotkey_entries(cfg) {
        match parse_hotkey(spec) {
            Ok(Some((mods, vk))) => {
                if unsafe { RegisterHotKey(Some(hwnd), id, mods, vk) }.is_ok() {
                    bound.insert(id);
                } else {
                    failed.push((id, label, spec.trim().to_string()));
                }
            }
            Ok(None) => {}
            Err(_) => {
                failed.push((id, label, spec.trim().to_string()));
            }
        }
    }
    (bound, failed)
}

fn build_nid(hwnd: HWND, icon: HICON, cfg: &Config, is_recording: bool) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = icon;
    let tip = if is_recording {
        "FocusSnapS - 正在录屏（右键托盘或按热键停止）".to_string()
    } else {
        let hk_text = if cfg.hotkey_snap.trim().is_empty() {
            "未设置热键".to_string()
        } else {
            cfg.hotkey_snap.clone()
        };
        format!("FocusSnapS ({hk_text})")
    };
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *dst = src;
    }
    nid
}

fn add_tray_icon(st: &TrayState) {
    let nid = build_nid(st.hwnd, st.icon, &st.config, st.recording.is_some());
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn update_tray_tip(st: &TrayState) {
    let nid = build_nid(st.hwnd, st.icon, &st.config, st.recording.is_some());
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn trigger_overlay(shared: &SharedTray) {
    let (hwnd, cursor, save_dir, show_notifications, default_width) = {
        let mut st = shared.borrow_mut();
        if st.capturing {
            return;
        }
        st.capturing = true;
        (
            st.hwnd,
            st.config.include_cursor,
            st.config.effective_save_dir(),
            st.config.show_notifications,
            f64::from(st.config.default_width),
        )
    };
    let _ = overlay::run(overlay::Options {
        only: None,
        cursor,
        notify_hwnd: Some(hwnd.0 as isize),
        save_dir: Some(save_dir),
        show_notifications,
        default_width,
    });
    shared.borrow_mut().capturing = false;
}

fn take_fullscreen(st: &TrayState, copy_only: bool) {
    let hwnd = st.hwnd;
    let notify = |title: &str, body: &str| {
        if st.config.show_notifications {
            export::notify(Some(hwnd.0 as isize), title, body);
        }
    };
    let Ok(monitors) = capture::probe() else {
        notify("FocusSnapS", "没有找到显示器");
        return;
    };
    let Some(name) = capture::focused_output(&monitors) else {
        notify("FocusSnapS", "没有找到显示器");
        return;
    };
    let Some(mon) = capture::find_monitor(&monitors, &name) else {
        return;
    };
    match capture::capture_monitor(mon, st.config.include_cursor) {
        Ok(cap) => {
            if copy_only {
                let rgba = crate::model::bgra_to_rgba(&cap.pixels);
                match export::copy_rgba_to_clipboard(&rgba, cap.width, cap.height) {
                    Ok(()) => notify("FocusSnapS", "整屏已复制到剪贴板"),
                    Err(e) => notify("复制失败", &e),
                }
            } else {
                let dir = st.config.effective_save_dir();
                match export::save_bgra_to_dir(&cap.pixels, cap.width, cap.height, &dir) {
                    Ok(path) => notify("截图已保存", &path.display().to_string()),
                    Err(e) => notify("保存失败", &e),
                }
            }
        }
        Err(e) => notify("抓屏失败", &e),
    }
}

fn hotkey_suffix(spec: &str) -> String {
    let t = spec.trim();
    if t.is_empty() {
        String::new()
    } else {
        format!("\t{t}")
    }
}

fn start_recording_session(shared: &SharedTray, region: RecordRegion) {
    let (hwnd, spec, show_notifications, hide_from_capture) = {
        let st = shared.borrow();
        if st.recording.is_some() {
            return;
        }
        let spec = RecordSpec {
            resolution: st.config.record_resolution,
            fps: st.config.record_fps,
            quality: st.config.record_quality,
            include_cursor: st.config.record_cursor,
            save_dir: st.config.effective_record_dir(),
            output_path: None,
        };
        (
            st.hwnd,
            spec,
            st.config.show_notifications,
            st.config.record_hide_hud,
        )
    };
    match RecordingSessionUi::start(
        region,
        spec,
        Some((hwnd.0 as isize, WM_RECORD_DONE)),
        hide_from_capture,
    ) {
        Ok(ui) => {
            let mut st = shared.borrow_mut();
            st.recording = Some(ui);
            update_tray_tip(&st);
        }
        Err(e) => {
            let _ = show_notifications;
            export::notify(Some(hwnd.0 as isize), "启动录屏失败", &e);
        }
    }
}

fn trigger_record_region(shared: &SharedTray) {
    let already_recording = {
        let mut st = shared.borrow_mut();
        if let Some(ref mut rec) = st.recording {
            rec.request_stop();
            true
        } else {
            false
        }
    };
    if already_recording {
        return;
    }

    let (cursor, spec_summary) = {
        let mut st = shared.borrow_mut();
        if st.capturing {
            return;
        }
        st.capturing = true;
        (st.config.record_cursor, st.config.record_spec_summary())
    };
    let picked = overlay::pick_record_region(overlay::RecordPickOptions {
        only: None,
        cursor,
        spec_summary,
    });
    shared.borrow_mut().capturing = false;

    if let Some(region) = picked {
        // 留一小段 DWM 合成刷新时间，避免录到刚关闭的浮层残影
        std::thread::sleep(std::time::Duration::from_millis(70));
        start_recording_session(shared, region);
    }
}

fn trigger_record_full(shared: &SharedTray) {
    let (hwnd, already_recording) = {
        let mut st = shared.borrow_mut();
        if let Some(ref mut rec) = st.recording {
            rec.request_stop();
            (st.hwnd, true)
        } else {
            (st.hwnd, false)
        }
    };
    if already_recording {
        return;
    }

    let Ok(monitors) = capture::probe() else {
        export::notify(Some(hwnd.0 as isize), "FocusSnapS", "没有找到显示器");
        return;
    };
    let Some(name) = capture::focused_output(&monitors) else {
        export::notify(Some(hwnd.0 as isize), "FocusSnapS", "没有找到显示器");
        return;
    };
    let Some(mon) = capture::find_monitor(&monitors, &name) else {
        return;
    };
    let region = RecordRegion {
        x: mon.rect.0,
        y: mon.rect.1,
        width: mon.width,
        height: mon.height,
        scale: mon.scale,
        track: None,
    };
    start_recording_session(shared, region);
}

fn open_dir(hwnd: HWND, dir: &std::path::Path) {
    let _ = std::fs::create_dir_all(dir);
    let wdir = wide(&dir.to_string_lossy());
    let wopen = wide("open");
    unsafe {
        let _ = ShellExecuteW(
            Some(hwnd),
            PCWSTR(wopen.as_ptr()),
            PCWSTR(wdir.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn show_context_menu(st: &TrayState) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        if let Some(ref rec) = st.recording {
            let stop_label = wide("停止录屏并保存");
            let pause_label = wide(if rec.is_paused() {
                "继续录屏"
            } else {
                "暂停录屏"
            });
            let cancel_label = wide("取消录屏（不保存）");
            let open_rec_label = wide("打开录屏目录");
            let quit_label = wide("退出 FocusSnapS");

            let _ = AppendMenuW(menu, MF_STRING, CMD_RECORD_STOP, PCWSTR(stop_label.as_ptr()));
            let _ = SetMenuDefaultItem(menu, 0, 1);
            let _ = AppendMenuW(menu, MF_STRING, CMD_RECORD_PAUSE, PCWSTR(pause_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, CMD_RECORD_CANCEL, PCWSTR(cancel_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_RECORD_DIR, PCWSTR(open_rec_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, PCWSTR(quit_label.as_ptr()));
        } else {
            let snap_label = wide(&format!("区域截图{}", hotkey_suffix(&st.config.hotkey_snap)));
            let delay_label = wide("延迟 3 秒截图");
            let full_label = wide(&format!("整屏保存{}", hotkey_suffix(&st.config.hotkey_full)));
            let copy_label = wide(&format!(
                "整屏复制{}",
                hotkey_suffix(&st.config.hotkey_copy_full)
            ));
            let rec_region_label = wide(&format!(
                "框选录屏{}",
                hotkey_suffix(&st.config.hotkey_record_region)
            ));
            let rec_full_label = wide(&format!(
                "全屏录屏{}",
                hotkey_suffix(&st.config.hotkey_record_full)
            ));
            let cursor_label = wide("抓屏包含鼠标指针");
            let autostart_label = wide("开机自启动");
            let open_label = wide("打开截图目录");
            let open_rec_label = wide("打开录屏目录");
            let settings_label = wide("设置...");
            let quit_label = wide("退出 FocusSnapS");

            let _ = AppendMenuW(menu, MF_STRING, CMD_SNAP, PCWSTR(snap_label.as_ptr()));
            let _ = SetMenuDefaultItem(menu, 0, 1);
            let _ = AppendMenuW(menu, MF_STRING, CMD_DELAY_SNAP, PCWSTR(delay_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, CMD_FULL_SAVE, PCWSTR(full_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, CMD_FULL_COPY, PCWSTR(copy_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_RECORD_REGION,
                PCWSTR(rec_region_label.as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_RECORD_FULL,
                PCWSTR(rec_full_label.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let cursor_flag = if st.config.include_cursor {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING | MF_UNCHECKED
            };
            let _ = AppendMenuW(menu, cursor_flag, CMD_TOGGLE_CURSOR, PCWSTR(cursor_label.as_ptr()));

            let auto_flag = if is_auto_start_enabled() {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING | MF_UNCHECKED
            };
            let _ = AppendMenuW(
                menu,
                auto_flag,
                CMD_TOGGLE_AUTOSTART,
                PCWSTR(autostart_label.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_DIR, PCWSTR(open_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_RECORD_DIR, PCWSTR(open_rec_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, PCWSTR(settings_label.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, PCWSTR(quit_label.as_ptr()));
        }

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(st.hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            None,
            st.hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}

fn open_settings_dialog(shared: &SharedTray) {
    let (hwnd, current_cfg) = {
        let st = shared.borrow();
        (st.hwnd, st.config.clone())
    };
    let shared_cb = shared.clone();
    let cb: settings::ApplyCallback = Rc::new(RefCell::new(Box::new(move |new_cfg, autostart| {
        let mut st = shared_cb.borrow_mut();
        let old_cfg = st.config.clone();
        let old_bound = st.bound_hotkeys.clone();
        let old_map: [(i32, Option<_>); 5] = [
            (HOTKEY_SNAP, parse_hotkey(&old_cfg.hotkey_snap).ok().flatten()),
            (HOTKEY_FULL, parse_hotkey(&old_cfg.hotkey_full).ok().flatten()),
            (HOTKEY_COPY_FULL, parse_hotkey(&old_cfg.hotkey_copy_full).ok().flatten()),
            (HOTKEY_RECORD_REGION, parse_hotkey(&old_cfg.hotkey_record_region).ok().flatten()),
            (HOTKEY_RECORD_FULL, parse_hotkey(&old_cfg.hotkey_record_full).ok().flatten()),
        ];

        let (new_bound, failed) = bind_hotkeys_partial(st.hwnd, &new_cfg);
        let mut unchanged_warnings = Vec::new();
        for (id, label, spec) in &failed {
            let new_parsed = parse_hotkey(spec).ok().flatten();
            let old_parsed = old_map.iter().find(|(oid, _)| oid == id).and_then(|(_, p)| *p);
            let is_unchanged_unregistered = new_parsed == old_parsed && !old_bound.contains(id);
            if !is_unchanged_unregistered {
                let (restored, _) = bind_hotkeys_partial(st.hwnd, &old_cfg);
                st.bound_hotkeys = restored;
                return Err(format!(
                    "全局热键「{label}」({spec}) 已被其他程序占用，请更换快捷键"
                ));
            }
            unchanged_warnings.push(format!("「{label}」({spec})"));
        }

        set_auto_start(autostart)?;
        new_cfg.save()?;
        st.config = new_cfg;
        st.bound_hotkeys = new_bound;
        st.hotkeys_suspended = false;
        update_tray_tip(&st);
        if unchanged_warnings.is_empty() {
            Ok(None)
        } else {
            Ok(Some(format!(
                "已保存，但热键 {} 仍被其他程序占用",
                unchanged_warnings.join("、")
            )))
        }
    })));
    settings::open_or_focus(hwnd, &current_cfg, cb);
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const SharedTray;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let shared = unsafe { &*ptr }.clone();

    let taskbar_msg = shared.borrow().taskbar_created_msg;
    if taskbar_msg != 0 && msg == taskbar_msg {
        let st = shared.borrow();
        add_tray_icon(&st);
        return LRESULT(0);
    }

    match msg {
        WM_HOTKEY => {
            if shared.borrow().hotkeys_suspended {
                return LRESULT(0);
            }
            match wparam.0 as i32 {
                HOTKEY_SNAP => trigger_overlay(&shared),
                HOTKEY_FULL => take_fullscreen(&shared.borrow(), false),
                HOTKEY_COPY_FULL => take_fullscreen(&shared.borrow(), true),
                HOTKEY_RECORD_REGION => trigger_record_region(&shared),
                HOTKEY_RECORD_FULL => trigger_record_full(&shared),
                _ => {}
            }
            return LRESULT(0);
        }
        WM_RECORD_DONE => {
            let payload = wparam.0 as *mut RecordOutcome;
            let outcome = if !payload.is_null() {
                Some(unsafe { *Box::from_raw(payload) })
            } else {
                None
            };
            let (hwnd, show_notifications) = {
                let mut st = shared.borrow_mut();
                if let Some(mut rec) = st.recording.take() {
                    rec.destroy();
                    let _ = rec.take_handle().map(|h| h.join());
                }
                update_tray_tip(&st);
                (st.hwnd, st.config.show_notifications)
            };
            if let Some(outcome) = outcome {
                match outcome {
                    RecordOutcome::Saved {
                        path,
                        duration_ms,
                        width,
                        height,
                        ..
                    } => {
                        if show_notifications {
                            let secs = (duration_ms as f64 / 1000.0).max(0.1);
                            export::notify(
                                Some(hwnd.0 as isize),
                                "录屏已保存",
                                &format!("{width}×{height} · {secs:.1}s\n{}", path.display()),
                            );
                        }
                    }
                    RecordOutcome::Cancelled => {
                        if show_notifications {
                            export::notify(Some(hwnd.0 as isize), "FocusSnapS", "录屏已取消");
                        }
                    }
                    RecordOutcome::Error(e) => {
                        export::notify(Some(hwnd.0 as isize), "录屏失败", &e);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_TRAY => {
            let ev = (lparam.0 as u32) & 0xffff;
            if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                let is_rec = {
                    let st = shared.borrow();
                    if let Some(ref rec) = st.recording {
                        rec.focus_bar();
                        true
                    } else {
                        false
                    }
                };
                if !is_rec {
                    trigger_overlay(&shared);
                }
            } else if ev == WM_RBUTTONUP {
                let st = shared.borrow();
                show_context_menu(&st);
            }
            return LRESULT(0);
        }
        WM_OPEN_SETTINGS => {
            open_settings_dialog(&shared);
            return LRESULT(0);
        }
        WM_SUSPEND_HOTKEYS => {
            let mut st = shared.borrow_mut();
            st.hotkeys_suspended = true;
            unregister_all_hotkeys(hwnd);
            return LRESULT(0);
        }
        WM_RESUME_HOTKEYS => {
            let mut st = shared.borrow_mut();
            if st.hotkeys_suspended {
                st.hotkeys_suspended = false;
                let (bound, _) = bind_hotkeys_partial(st.hwnd, &st.config);
                st.bound_hotkeys = bound;
            }
            return LRESULT(0);
        }
        WM_TIMER => {
            if wparam.0 == TIMER_DELAY_SNAP {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DELAY_SNAP);
                }
                trigger_overlay(&shared);
                return LRESULT(0);
            }
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xffff;
            match cmd {
                CMD_SNAP => trigger_overlay(&shared),
                CMD_DELAY_SNAP => {
                    {
                        let st = shared.borrow();
                        if st.config.show_notifications {
                            export::notify(
                                Some(hwnd.0 as isize),
                                "FocusSnapS",
                                "3 秒后开始区域截图...",
                            );
                        }
                    }
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_DELAY_SNAP, 3000, None);
                    }
                }
                CMD_FULL_SAVE => take_fullscreen(&shared.borrow(), false),
                CMD_FULL_COPY => take_fullscreen(&shared.borrow(), true),
                CMD_RECORD_REGION => trigger_record_region(&shared),
                CMD_RECORD_FULL => trigger_record_full(&shared),
                CMD_RECORD_STOP => {
                    if let Some(ref mut rec) = shared.borrow_mut().recording {
                        rec.request_stop();
                    }
                }
                CMD_RECORD_PAUSE => {
                    if let Some(ref mut rec) = shared.borrow_mut().recording {
                        rec.toggle_pause();
                    }
                }
                CMD_RECORD_CANCEL => {
                    if let Some(ref mut rec) = shared.borrow_mut().recording {
                        rec.request_cancel();
                    }
                }
                CMD_TOGGLE_CURSOR => {
                    let mut st = shared.borrow_mut();
                    st.config.include_cursor = !st.config.include_cursor;
                    let _ = st.config.save();
                }
                CMD_TOGGLE_AUTOSTART => {
                    let next = !is_auto_start_enabled();
                    if let Err(e) = set_auto_start(next) {
                        let st = shared.borrow();
                        export::notify(Some(st.hwnd.0 as isize), "设置开机自启失败", &e);
                    }
                }
                CMD_OPEN_DIR => {
                    let dir = shared.borrow().config.effective_save_dir();
                    open_dir(hwnd, &dir);
                }
                CMD_OPEN_RECORD_DIR => {
                    let dir = shared.borrow().config.effective_record_dir();
                    open_dir(hwnd, &dir);
                }
                CMD_SETTINGS => open_settings_dialog(&shared),
                CMD_QUIT => {
                    settings::close_if_open();
                    // 退出前确保录屏已安全停止并完成 MP4 封装
                    let active_rec = shared.borrow_mut().recording.take();
                    if let Some(mut rec) = active_rec {
                        rec.request_stop();
                        rec.destroy();
                        let _ = rec.take_handle().map(|h| h.join());
                    }
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unregister_all_hotkeys(hwnd);
            unsafe {
                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = 1;
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr as *mut SharedTray));
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 启动 Windows 托盘与全局热键常驻服务
pub fn run(hotkey_override: Option<&str>, cursor_override: Option<bool>, open_settings_on_start: bool) -> i32 {
    detach_own_console_if_standalone();
    let Some(_lock) = SingleLock::tray() else {
        if open_settings_on_start {
            let _ = focus_existing_settings();
            return 0;
        }
        let _ = focus_existing_settings();
        return 0;
    };

    let mut cfg = Config::load();
    if let Some(hk) = hotkey_override {
        cfg.hotkey_snap = hk.to_string();
    }
    if let Some(c) = cursor_override {
        cfg.include_cursor = c;
    }

    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let cls_name = wide(TRAY_CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: PCWSTR(cls_name.as_ptr()),
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&wc) };

    let title = wide("FocusSnapS Tray");
    // 使用不可见普通顶层窗口（而非 HWND_MESSAGE），以便接收 TaskbarCreated 广播和 FindWindowW
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        eprintln!("创建托盘窗口失败");
        if atom != 0 {
            unsafe {
                let _ = UnregisterClassW(PCWSTR(cls_name.as_ptr()), Some(hinstance.into()));
            }
        }
        return 1;
    };

    let tray_icon = create_app_icon(32).unwrap_or(HICON::default());
    let taskbar_msg_name = wide("TaskbarCreated");
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr())) };

    let shared: SharedTray = Rc::new(RefCell::new(TrayState {
        hwnd,
        icon: tray_icon,
        taskbar_created_msg,
        config: cfg.clone(),
        capturing: false,
        hotkeys_suspended: false,
        bound_hotkeys: HashSet::new(),
        recording: None,
    }));
    unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            Box::into_raw(Box::new(shared.clone())) as isize,
        );
    }

    add_tray_icon(&shared.borrow());

    let (bound, failed) = bind_hotkeys_partial(hwnd, &cfg);
    shared.borrow_mut().bound_hotkeys = bound;
    if failed.is_empty() {
        if cfg.show_notifications && !open_settings_on_start {
            let hk = if cfg.hotkey_snap.trim().is_empty() {
                "点击托盘图标".to_string()
            } else {
                format!("按 {}", cfg.hotkey_snap)
            };
            let rec_hk = if cfg.hotkey_record_region.trim().is_empty() {
                "右键托盘录屏".to_string()
            } else {
                format!("{} 录屏", cfg.hotkey_record_region)
            };
            export::notify(
                Some(hwnd.0 as isize),
                "FocusSnapS 已常驻后台",
                &format!("{hk}截图 · {rec_hk}"),
            );
        }
    } else {
        let desc: Vec<String> = failed
            .iter()
            .map(|(_, label, spec)| format!("「{label}」({spec})"))
            .collect();
        let msg = format!(
            "{} 已被其他程序占用，其他功能不受影响，可在托盘「设置...」中更换",
            desc.join("、")
        );
        eprintln!("{msg}");
        export::notify(Some(hwnd.0 as isize), "FocusSnapS 部分热键冲突", &msg);
    }

    if open_settings_on_start {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
        }
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if !tray_icon.is_invalid() {
        unsafe {
            let _ = DestroyIcon(tray_icon);
        }
    }
    if atom != 0 {
        unsafe {
            let _ = UnregisterClassW(PCWSTR(cls_name.as_ptr()), Some(hinstance.into()));
        }
    }
    0
}
