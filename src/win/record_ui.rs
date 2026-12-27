// Windows 录屏指示边框与悬浮控制条 HUD（均启用 WDA_EXCLUDEFROMCAPTURE 避免录进成片）
#![allow(dead_code)]

use std::cell::RefCell;
use std::rc::Rc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRoundRectRgn,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
    GetMonitorInfoW, MonitorFromPoint, RoundRect, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, UpdateWindow, DT_CENTER, DT_SINGLELINE, DT_VCENTER, HDC, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, KillTimer, LoadCursorW, PostQuitMessage,
    RegisterClassExW, SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    GWLP_USERDATA, HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, LWA_ALPHA, MA_NOACTIVATE,
    MSG, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_TIMER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::win::record::{start_recording, RecordOutcome, RecordRegion, RecordSpec, RecorderHandle};
use crate::win::util::{create_ui_font, wide};

const BORDER_CLASS: &str = "FocusSnapSRecordBorder";
const BAR_CLASS: &str = "FocusSnapSRecordBar";
const STANDALONE_CLASS: &str = "FocusSnapSRecordHost";

const TIMER_REFRESH: usize = 1;
const WM_STANDALONE_DONE: u32 = WM_APP + 20;

const COLOR_BORDER_REC: u32 = 0x003539E5; // #E53935 (COLORREF 0x00BBGGRR)
const COLOR_BORDER_PAUSE: u32 = 0x00008CFB; // #FB8C00

const COLOR_BAR_BG: u32 = 0x001E1918; // 深暖炭色
const COLOR_BAR_BORDER: u32 = 0x007A706A; // 高对比度描边
const COLOR_TEXT: u32 = 0x00F2ECE8;
const COLOR_MUTED: u32 = 0x00B8AFA9;
const COLOR_BTN_BG: u32 = 0x003A322F;
const COLOR_BTN_HOVER: u32 = 0x00524743;
const COLOR_STOP_BG: u32 = 0x003539E5;
const COLOR_STOP_HOVER: u32 = 0x00464CEF;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BarButton {
    Pause,
    Stop,
    Cancel,
}

struct BarLayout {
    w: i32,
    h: i32,
    dot_cx: i32,
    dot_cy: i32,
    dot_r: i32,
    time_rc: RECT,
    res_rc: RECT,
    pause_rc: RECT,
    stop_rc: RECT,
    cancel_rc: RECT,
}

fn compute_bar_layout(scale: f64, tracking: bool) -> BarLayout {
    let px = |v: f64| (v * scale).round() as i32;
    let h = px(36.0);
    let pad_x = px(12.0);
    let dot_r = px(5.0).max(4);
    let dot_cx = pad_x + dot_r;
    let dot_cy = h / 2;

    let mut x = dot_cx + dot_r + px(8.0);
    let time_rc = RECT {
        left: x,
        top: 0,
        right: x + px(58.0),
        bottom: h,
    };
    x = time_rc.right + px(6.0);

    let res_w = if tracking { px(114.0) } else { px(84.0) };
    let res_rc = RECT {
        left: x,
        top: 0,
        right: x + res_w,
        bottom: h,
    };
    x = res_rc.right + px(8.0);

    let btn_y0 = px(5.0);
    let btn_y1 = h - px(5.0);
    let pause_rc = RECT {
        left: x,
        top: btn_y0,
        right: x + px(56.0),
        bottom: btn_y1,
    };
    x = pause_rc.right + px(6.0);

    let stop_rc = RECT {
        left: x,
        top: btn_y0,
        right: x + px(68.0),
        bottom: btn_y1,
    };
    x = stop_rc.right + px(6.0);

    let cancel_rc = RECT {
        left: x,
        top: btn_y0,
        right: x + px(28.0),
        bottom: btn_y1,
    };
    let w = cancel_rc.right + pad_x;

    BarLayout {
        w,
        h,
        dot_cx,
        dot_cy,
        dot_r,
        time_rc,
        res_rc,
        pause_rc,
        stop_rc,
        cancel_rc,
    }
}

/// 始终优先放在录屏框外正下方（允许落在任务栏区域内以避免遮挡/录进贴底窗口）；仅全屏录制时贴齐屏幕底边居中
fn compute_bar_pos(
    rx0: i32,
    ry0: i32,
    rx1: i32,
    ry1: i32,
    mon_rc: RECT,
    layout_w: i32,
    layout_h: i32,
    scale: f64,
) -> (i32, i32) {
    let gap = (8.0 * scale).round() as i32;
    let margin = (4.0 * scale).round() as i32;
    let _ = ry0;
    let cx = rx0 + ((rx1 - rx0) - layout_w) / 2;
    let bx = cx.clamp(
        mon_rc.left + margin,
        (mon_rc.right - layout_w - margin).max(mon_rc.left + margin),
    );
    let by = if ry1 + gap + layout_h <= mon_rc.bottom - margin {
        ry1 + gap
    } else if ry1 + layout_h <= mon_rc.bottom {
        // 空间刚好能紧贴录制框下沿时仍放在录制框外部，绝不重叠进画面
        mon_rc.bottom - layout_h
    } else {
        // 全屏或贴到屏幕最底边：贴齐屏幕底边居中
        (mon_rc.bottom - layout_h - margin).max(mon_rc.top + margin)
    };
    (bx, by)
}

fn compute_border_rects(
    rx0: i32,
    ry0: i32,
    rx1: i32,
    ry1: i32,
    mon_rc: RECT,
    t: i32,
    allow_outside: bool,
) -> [(i32, i32, i32, i32); 4] {
    let (left_x, right_x, top_y, bot_y) = if allow_outside {
        // 未启用 WDA_EXCLUDEFROMCAPTURE 时严格置于录制矩形外侧，避免红框进入录屏画面
        (rx0 - t, rx1, ry0 - t, ry1)
    } else {
        let lx = if rx0 - t >= mon_rc.left { rx0 - t } else { rx0 };
        let rx = if rx1 + t <= mon_rc.right { rx1 } else { rx1 - t };
        let ty = if ry0 - t >= mon_rc.top { ry0 - t } else { ry0 };
        let by = if ry1 + t <= mon_rc.bottom { ry1 } else { ry1 - t };
        (lx, rx, ty, by)
    };

    [
        (left_x, top_y, (right_x + t - left_x).max(t), t), // 上
        (left_x, bot_y, (right_x + t - left_x).max(t), t), // 下
        (left_x, top_y, t, (bot_y + t - top_y).max(t)),    // 左
        (right_x, top_y, t, (bot_y + t - top_y).max(t)),   // 右
    ]
}

fn monitor_work_and_bounds(rx0: i32, ry0: i32, rx1: i32, ry1: i32) -> (RECT, RECT) {
    let center = POINT {
        x: (rx0 + rx1) / 2,
        y: (ry0 + ry1) / 2,
    };
    let hmon = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        (mi.rcMonitor, mi.rcWork)
    } else {
        let fallback = RECT {
            left: rx0,
            top: ry0,
            right: rx1,
            bottom: ry1,
        };
        (fallback, fallback)
    }
}

fn pt_in_rect(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

fn hit_test_bar(layout: &BarLayout, x: i32, y: i32) -> Option<BarButton> {
    if pt_in_rect(&layout.pause_rc, x, y) {
        Some(BarButton::Pause)
    } else if pt_in_rect(&layout.stop_rc, x, y) {
        Some(BarButton::Stop)
    } else if pt_in_rect(&layout.cancel_rc, x, y) {
        Some(BarButton::Cancel)
    } else {
        None
    }
}

struct SharedRecState {
    handle: Option<RecorderHandle>,
    borders: [HWND; 4],
    bar_hwnd: HWND,
    font: HFONT,
    bold_font: HFONT,
    scale: f64,
    layout: BarLayout,
    out_w: u32,
    out_h: u32,
    tracking_window: bool,
    hide_from_capture: bool,
    last_rect: (i32, i32, u32, u32),
    borders_hidden: bool,
    bar_user_moved: bool,
    hovered: Option<BarButton>,
    tick: u32,
    stopping: bool,
    dragging: bool,
    drag_cursor_start: POINT,
    drag_win_start: POINT,
    destroyed: bool,
}

thread_local! {
    static REC_CLASSES_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

fn ensure_classes(hinst: HINSTANCE) {
    REC_CLASSES_REGISTERED.with(|flag| {
        if *flag.borrow() {
            return;
        }
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW).ok() }.unwrap_or_default();

        let b_cls = wide(BORDER_CLASS);
        let b_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(border_wnd_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(b_cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&b_wc);
        }

        let bar_cls = wide(BAR_CLASS);
        let bar_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(bar_wnd_proc),
            hInstance: hinst,
            hCursor: arrow,
            lpszClassName: PCWSTR(bar_cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&bar_wc);
        }

        *flag.borrow_mut() = true;
    });
}

fn exclude_from_capture(hwnd: HWND) {
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
}

fn invalidate_borders(st: &SharedRecState) {
    for h in st.borders {
        if !h.is_invalid() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false);
            }
        }
    }
}

fn format_elapsed(ms: u64) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins >= 60 {
        let hrs = mins / 60;
        let m = mins % 60;
        format!("{hrs}:{m:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

unsafe extern "system" fn border_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let paused = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } != 0;
            let color = if paused {
                COLOR_BORDER_PAUSE
            } else {
                COLOR_BORDER_REC
            };
            unsafe {
                let br = CreateSolidBrush(COLORREF(color));
                FillRect(hdc, &rc, br);
                let _ = DeleteObject(br.into());
                let _ = EndPaint(hwnd, &mut ps);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn update_border_paused(st: &SharedRecState, paused: bool) {
    let flag = if paused { 1isize } else { 0isize };
    for h in st.borders {
        if !h.is_invalid() {
            unsafe {
                SetWindowLongPtrW(h, GWLP_USERDATA, flag);
            }
        }
    }
    invalidate_borders(st);
}

fn draw_round_box(hdc: HDC, rc: &RECT, radius: i32, fill: u32, stroke: Option<u32>, stroke_w: i32) {
    unsafe {
        let br = CreateSolidBrush(COLORREF(fill));
        let pen = match stroke {
            Some(c) => CreatePen(PS_SOLID, stroke_w.max(1), COLORREF(c)),
            None => CreatePen(PS_SOLID, 1, COLORREF(fill)),
        };
        let old_br = SelectObject(hdc, br.into());
        let old_pen = SelectObject(hdc, pen.into());
        let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
        let _ = SelectObject(hdc, old_br);
        let _ = SelectObject(hdc, old_pen);
        let _ = DeleteObject(br.into());
        let _ = DeleteObject(pen.into());
    }
}

fn draw_label(hdc: HDC, rc: &RECT, text: &str, color: u32, font: HFONT) {
    let mut r = *rc;
    let mut w = wide(text);
    let len = w.len().saturating_sub(1);
    unsafe {
        let old_font = SelectObject(hdc, font.into());
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(color));
        let _ = DrawTextW(
            hdc,
            &mut w[..len],
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        let _ = SelectObject(hdc, old_font);
    }
}

fn paint_bar(hdc: HDC, st: &SharedRecState) {
    let w = st.layout.w;
    let h = st.layout.h;
    let s = st.scale;
    let px = |v: f64| (v * s).round() as i32;

    unsafe {
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem_dc, bmp.into());

        // 背景胶囊（加粗 2px 描边确保暗底/亮底都清晰可见）
        let bg_rc = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        draw_round_box(
            mem_dc,
            &bg_rc,
            px(20.0),
            COLOR_BAR_BG,
            Some(COLOR_BAR_BORDER),
            px(2.0).max(2),
        );

        let paused = st.handle.as_ref().map(|r| r.is_paused()).unwrap_or(false);
        let target_min = st
            .handle
            .as_ref()
            .map(|r| r.is_target_minimized())
            .unwrap_or(false);
        let elapsed_ms = st.handle.as_ref().map(|r| r.elapsed_ms()).unwrap_or(0);

        // 状态指示灯：录制中闪烁红点，暂停/最小化时琥珀色双竖线
        if paused || target_min {
            let bw = px(2.5).max(2);
            let bh = px(10.0).max(8);
            let gap = px(2.0).max(2);
            let br = CreateSolidBrush(COLORREF(COLOR_BORDER_PAUSE));
            let r1 = RECT {
                left: st.layout.dot_cx - gap / 2 - bw,
                top: st.layout.dot_cy - bh / 2,
                right: st.layout.dot_cx - gap / 2,
                bottom: st.layout.dot_cy + bh / 2,
            };
            let r2 = RECT {
                left: st.layout.dot_cx + gap / 2,
                top: st.layout.dot_cy - bh / 2,
                right: st.layout.dot_cx + gap / 2 + bw,
                bottom: st.layout.dot_cy + bh / 2,
            };
            FillRect(mem_dc, &r1, br);
            FillRect(mem_dc, &r2, br);
            let _ = DeleteObject(br.into());
        } else {
            let blink_on = st.stopping || ((st.tick / 15) % 2 == 0);
            let dot_color = if st.stopping {
                COLOR_MUTED
            } else if blink_on {
                COLOR_BORDER_REC
            } else {
                0x00262468
            };
            let br = CreateSolidBrush(COLORREF(dot_color));
            let pen = CreatePen(PS_SOLID, 1, COLORREF(dot_color));
            let old_br = SelectObject(mem_dc, br.into());
            let old_pen = SelectObject(mem_dc, pen.into());
            let _ = Ellipse(
                mem_dc,
                st.layout.dot_cx - st.layout.dot_r,
                st.layout.dot_cy - st.layout.dot_r,
                st.layout.dot_cx + st.layout.dot_r,
                st.layout.dot_cy + st.layout.dot_r,
            );
            let _ = SelectObject(mem_dc, old_br);
            let _ = SelectObject(mem_dc, old_pen);
            let _ = DeleteObject(br.into());
            let _ = DeleteObject(pen.into());
        }

        // 计时文字
        let time_text = if st.stopping {
            "保存中".to_string()
        } else if target_min {
            "最小化".to_string()
        } else {
            format_elapsed(elapsed_ms)
        };
        draw_label(mem_dc, &st.layout.time_rc, &time_text, COLOR_TEXT, st.bold_font);

        // 分辨率标签（窗口跟随模式下附带“跟随”标记）
        let res_text = if st.tracking_window {
            format!("跟随 {}×{}", st.out_w, st.out_h)
        } else {
            format!("{}×{}", st.out_w, st.out_h)
        };
        draw_label(mem_dc, &st.layout.res_rc, &res_text, COLOR_MUTED, st.font);

        // 暂停 / 继续
        let p_fill = if st.stopping {
            COLOR_BTN_BG
        } else if st.hovered == Some(BarButton::Pause) {
            COLOR_BTN_HOVER
        } else {
            COLOR_BTN_BG
        };
        draw_round_box(mem_dc, &st.layout.pause_rc, px(8.0), p_fill, None, 1);
        let p_label = if paused { "继续" } else { "暂停" };
        let p_color = if st.stopping { COLOR_MUTED } else { COLOR_TEXT };
        draw_label(mem_dc, &st.layout.pause_rc, p_label, p_color, st.font);

        // 结束（醒目红色）
        let s_fill = if st.stopping {
            COLOR_BTN_BG
        } else if st.hovered == Some(BarButton::Stop) {
            COLOR_STOP_HOVER
        } else {
            COLOR_STOP_BG
        };
        draw_round_box(mem_dc, &st.layout.stop_rc, px(8.0), s_fill, None, 1);
        let s_label = if st.stopping { "保存..." } else { "■ 结束" };
        draw_label(mem_dc, &st.layout.stop_rc, s_label, 0x00FFFFFF, st.bold_font);

        // 取消（✕）
        let c_fill = if st.stopping {
            COLOR_BTN_BG
        } else if st.hovered == Some(BarButton::Cancel) {
            COLOR_BTN_HOVER
        } else {
            COLOR_BTN_BG
        };
        draw_round_box(mem_dc, &st.layout.cancel_rc, px(8.0), c_fill, None, 1);
        let c_color = if st.stopping { COLOR_MUTED } else { COLOR_TEXT };
        draw_label(mem_dc, &st.layout.cancel_rc, "✕", c_color, st.font);

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
        let _ = SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
    }
}

fn unpack_xy(lp: LPARAM) -> (i32, i32) {
    let raw = lp.0 as usize;
    (
        (raw & 0xffff) as u16 as i16 as i32,
        ((raw >> 16) & 0xffff) as u16 as i16 as i32,
    )
}

fn sync_tracking_ui(st: &mut SharedRecState) {
    if !st.tracking_window {
        return;
    }
    let Some((lx, ly, lw, lh, is_min)) = st
        .handle
        .as_ref()
        .map(|h| {
            let r = h.live_rect();
            (r.0, r.1, r.2, r.3, h.is_target_minimized())
        })
    else {
        return;
    };

    if is_min {
        if !st.borders_hidden {
            st.borders_hidden = true;
            for h in st.borders {
                if !h.is_invalid() {
                    unsafe {
                        let _ = SetWindowPos(
                            h,
                            None,
                            0,
                            0,
                            0,
                            0,
                            SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
            }
        }
        return;
    }

    let rect_changed = (lx, ly, lw, lh) != st.last_rect;
    if st.borders_hidden || rect_changed {
        st.last_rect = (lx, ly, lw, lh);
        st.borders_hidden = false;
        let rx0 = lx;
        let ry0 = ly;
        let rx1 = lx + lw as i32;
        let ry1 = ly + lh as i32;
        let (mon_rc, _work_rc) = monitor_work_and_bounds(rx0, ry0, rx1, ry1);
        let t = (2.0 * st.scale).round().max(2.0) as i32;
        let border_rects =
            compute_border_rects(rx0, ry0, rx1, ry1, mon_rc, t, !st.hide_from_capture);
        for (h, (bx, by, bw, bh)) in st.borders.iter().zip(border_rects.iter()) {
            if !h.is_invalid() {
                unsafe {
                    let _ = SetWindowPos(
                        *h,
                        Some(HWND_TOPMOST),
                        *bx,
                        *by,
                        *bw,
                        *bh,
                        SWP_SHOWWINDOW | SWP_NOACTIVATE,
                    );
                }
            }
        }
        if !st.bar_user_moved && !st.dragging && !st.bar_hwnd.is_invalid() {
            let (bar_x, bar_y) = compute_bar_pos(
                rx0,
                ry0,
                rx1,
                ry1,
                mon_rc,
                st.layout.w,
                st.layout.h,
                st.scale,
            );
            unsafe {
                let _ = SetWindowPos(
                    st.bar_hwnd,
                    Some(HWND_TOPMOST),
                    bar_x,
                    bar_y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    }
}

unsafe extern "system" fn bar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Rc<RefCell<SharedRecState>>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let shared = unsafe { &*ptr }.clone();

    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => return LRESULT(1),
        WM_SETCURSOR => {
            if let Ok(st) = shared.try_borrow() {
                let cur_id = if st.hovered.is_some() && !st.stopping {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(cur) = unsafe { LoadCursorW(None, cur_id) } {
                    unsafe {
                        windows::Win32::UI::WindowsAndMessaging::SetCursor(Some(cur));
                    }
                    return LRESULT(1);
                }
            }
        }
        WM_TIMER => {
            if wparam.0 == TIMER_REFRESH {
                if let Ok(mut st) = shared.try_borrow_mut() {
                    st.tick = st.tick.wrapping_add(1);
                    sync_tracking_ui(&mut st);
                }
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if let Ok(st) = shared.try_borrow() {
                paint_bar(hdc, &st);
            }
            unsafe {
                let _ = EndPaint(hwnd, &mut ps);
            }
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let (x, y) = unpack_xy(lparam);
            if let Ok(mut st) = shared.try_borrow_mut() {
                if st.dragging {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                        let nx = st.drag_win_start.x + (pt.x - st.drag_cursor_start.x);
                        let ny = st.drag_win_start.y + (pt.y - st.drag_cursor_start.y);
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                nx,
                                ny,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                    }
                    return LRESULT(0);
                }
                let hit = hit_test_bar(&st.layout, x, y);
                if hit != st.hovered {
                    st.hovered = hit;
                    unsafe {
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                }
                let cur_id = if hit.is_some() && !st.stopping {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(cur) = unsafe { LoadCursorW(None, cur_id) } {
                    unsafe {
                        windows::Win32::UI::WindowsAndMessaging::SetCursor(Some(cur));
                    }
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let (x, y) = unpack_xy(lparam);
            let mut action: Option<BarButton> = None;
            if let Ok(mut st) = shared.try_borrow_mut() {
                if let Some(btn) = hit_test_bar(&st.layout, x, y) {
                    if !st.stopping {
                        action = Some(btn);
                    }
                } else {
                    let mut pt = POINT::default();
                    let mut wr = RECT::default();
                    if unsafe { GetCursorPos(&mut pt) }.is_ok()
                        && unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok()
                    {
                        st.dragging = true;
                        st.bar_user_moved = true;
                        st.drag_cursor_start = pt;
                        st.drag_win_start = POINT {
                            x: wr.left,
                            y: wr.top,
                        };
                        unsafe {
                            SetCapture(hwnd);
                        }
                    }
                }
            }
            if let Some(btn) = action {
                if let Ok(mut st) = shared.try_borrow_mut() {
                    match btn {
                        BarButton::Pause => {
                            if let Some(ref h) = st.handle {
                                let paused = h.toggle_pause();
                                update_border_paused(&st, paused);
                            }
                        }
                        BarButton::Stop => {
                            st.stopping = true;
                            if let Some(ref h) = st.handle {
                                h.stop();
                            }
                        }
                        BarButton::Cancel => {
                            st.stopping = true;
                            if let Some(ref h) = st.handle {
                                h.cancel();
                            }
                        }
                    }
                }
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            if let Ok(mut st) = shared.try_borrow_mut() {
                if st.dragging {
                    st.dragging = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_REFRESH);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr as *mut Rc<RefCell<SharedRecState>>));
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 录制期间的红框与悬浮控制条控制器
pub struct RecordingSessionUi {
    state: Rc<RefCell<SharedRecState>>,
}

impl RecordingSessionUi {
    /// 启动后台录屏并展示边框与悬浮控制条（仅 hide_from_capture=true 时启用 WDA_EXCLUDEFROMCAPTURE）
    pub fn start(
        region: RecordRegion,
        spec: RecordSpec,
        notify_target: Option<(isize, u32)>,
        hide_from_capture: bool,
    ) -> Result<Self, String> {
        let handle = start_recording(region, spec, notify_target)?;
        let (out_w, out_h) = handle.output_size();
        let tracking_window = handle.is_tracking_window();

        let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default() }.into();
        ensure_classes(hinst);

        let rx0 = region.x;
        let ry0 = region.y;
        let rx1 = region.x + region.width as i32;
        let ry1 = region.y + region.height as i32;

        // 根据录制区域中心所在显示器计算 DPI 与工作区
        let center = POINT {
            x: (rx0 + rx1) / 2,
            y: (ry0 + ry1) / 2,
        };
        let hmon = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST) };
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let scale = (f64::from(dpi_x) / 96.0).max(1.0);

        let (mon_rc, _work_rc) = monitor_work_and_bounds(rx0, ry0, rx1, ry1);

        let t = (2.0 * scale).round().max(2.0) as i32;
        let border_rects =
            compute_border_rects(rx0, ry0, rx1, ry1, mon_rc, t, !hide_from_capture);

        let border_cls = wide(BORDER_CLASS);
        let empty = wide("");
        let mut borders = [HWND::default(); 4];
        for (i, (bx, by, bw, bh)) in border_rects.iter().enumerate() {
            if let Ok(hwnd) = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_NOACTIVATE,
                    PCWSTR(border_cls.as_ptr()),
                    PCWSTR(empty.as_ptr()),
                    WS_POPUP,
                    *bx,
                    *by,
                    *bw,
                    *bh,
                    None,
                    None,
                    Some(hinst),
                    None,
                )
            } {
                unsafe {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                if hide_from_capture {
                    exclude_from_capture(hwnd);
                }
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        *bx,
                        *by,
                        *bw,
                        *bh,
                        SWP_SHOWWINDOW | SWP_NOACTIVATE,
                    );
                    let _ = UpdateWindow(hwnd);
                }
                if hide_from_capture {
                    exclude_from_capture(hwnd);
                }
                borders[i] = hwnd;
            }
        }

        let layout = compute_bar_layout(scale, tracking_window);
        let (bar_x, bar_y) = compute_bar_pos(
            rx0,
            ry0,
            rx1,
            ry1,
            mon_rc,
            layout.w,
            layout.h,
            scale,
        );

        let font = create_ui_font(scale * 0.86, false);
        let bold_font = create_ui_font(scale * 0.86, true);

        let bar_cls = wide(BAR_CLASS);
        let bar_title = wide("FocusSnapS 录屏控制");
        let bar_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(bar_cls.as_ptr()),
                PCWSTR(bar_title.as_ptr()),
                WS_POPUP,
                bar_x,
                bar_y,
                layout.w,
                layout.h,
                None,
                None,
                Some(hinst),
                None,
            )
        }
        .unwrap_or_default();

        let state = Rc::new(RefCell::new(SharedRecState {
            handle: Some(handle),
            borders,
            bar_hwnd,
            font,
            bold_font,
            scale,
            layout,
            out_w,
            out_h,
            tracking_window,
            hide_from_capture,
            last_rect: (region.x, region.y, region.width, region.height),
            borders_hidden: false,
            bar_user_moved: false,
            hovered: None,
            tick: 0,
            stopping: false,
            dragging: false,
            drag_cursor_start: POINT::default(),
            drag_win_start: POINT::default(),
            destroyed: false,
        }));

        if !bar_hwnd.is_invalid() {
            if hide_from_capture {
                exclude_from_capture(bar_hwnd);
            }
            let r = (18.0 * scale).round() as i32;
            let (lw, lh) = {
                let st = state.borrow();
                (st.layout.w, st.layout.h)
            };
            unsafe {
                let rgn = CreateRoundRectRgn(0, 0, lw + 1, lh + 1, r, r);
                let _ = SetWindowRgn(bar_hwnd, Some(rgn), true);
                SetWindowLongPtrW(
                    bar_hwnd,
                    GWLP_USERDATA,
                    Box::into_raw(Box::new(state.clone())) as isize,
                );
                let _ = SetTimer(Some(bar_hwnd), TIMER_REFRESH, 33, None);
                let _ = ShowWindow(bar_hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    bar_hwnd,
                    Some(HWND_TOPMOST),
                    bar_x,
                    bar_y,
                    lw,
                    lh,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
                let _ = UpdateWindow(bar_hwnd);
            }
            if hide_from_capture {
                exclude_from_capture(bar_hwnd);
            }
        }

        Ok(Self { state })
    }

    pub fn toggle_pause(&mut self) -> bool {
        let st = self.state.borrow_mut();
        if st.stopping {
            return false;
        }
        let paused = st
            .handle
            .as_ref()
            .map(|h| h.toggle_pause())
            .unwrap_or(false);
        update_border_paused(&st, paused);
        if !st.bar_hwnd.is_invalid() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(st.bar_hwnd), None, false);
            }
        }
        paused
    }

    pub fn is_paused(&self) -> bool {
        self.state
            .borrow()
            .handle
            .as_ref()
            .map(|h| h.is_paused())
            .unwrap_or(false)
    }

    pub fn request_stop(&mut self) {
        let mut st = self.state.borrow_mut();
        st.stopping = true;
        if let Some(ref h) = st.handle {
            h.stop();
        }
        if !st.bar_hwnd.is_invalid() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(st.bar_hwnd), None, false);
            }
        }
    }

    pub fn request_cancel(&mut self) {
        let mut st = self.state.borrow_mut();
        st.stopping = true;
        if let Some(ref h) = st.handle {
            h.cancel();
        }
        if !st.bar_hwnd.is_invalid() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(st.bar_hwnd), None, false);
            }
        }
    }

    pub fn focus_bar(&self) {
        let st = self.state.borrow();
        if !st.bar_hwnd.is_invalid() {
            unsafe {
                let _ = SetWindowPos(
                    st.bar_hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    }

    pub fn take_handle(&mut self) -> Option<RecorderHandle> {
        self.state.borrow_mut().handle.take()
    }

    pub fn destroy(&mut self) {
        let (borders, bar_hwnd, font, bold_font) = {
            let mut st = self.state.borrow_mut();
            if st.destroyed {
                return;
            }
            st.destroyed = true;
            let b = st.borders;
            st.borders = [HWND::default(); 4];
            let bh = st.bar_hwnd;
            st.bar_hwnd = HWND::default();
            let f = st.font;
            st.font = HFONT::default();
            let bf = st.bold_font;
            st.bold_font = HFONT::default();
            (b, bh, f, bf)
        };
        for h in borders {
            if !h.is_invalid() {
                unsafe {
                    let _ = DestroyWindow(h);
                }
            }
        }
        if !bar_hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(bar_hwnd), TIMER_REFRESH);
                let _ = DestroyWindow(bar_hwnd);
            }
        }
        if !font.is_invalid() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        if !bold_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(bold_font.into());
            }
        }
    }
}

impl Drop for RecordingSessionUi {
    fn drop(&mut self) {
        self.destroy();
    }
}

struct StandaloneResult {
    outcome: Option<RecordOutcome>,
}

unsafe extern "system" fn standalone_host_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_STANDALONE_DONE {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut StandaloneResult;
        let payload = wparam.0 as *mut RecordOutcome;
        if !payload.is_null() {
            let outcome = unsafe { *Box::from_raw(payload) };
            if !ptr.is_null() {
                unsafe {
                    (*ptr).outcome = Some(outcome);
                }
            }
        }
        unsafe {
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 独立运行带悬浮控制条与红框指示的录屏会话（供 CLI `FocusSnapS record` 使用）
pub fn run_standalone_session(
    region: RecordRegion,
    spec: RecordSpec,
    hide_from_capture: bool,
) -> RecordOutcome {
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default() }.into();
    let cls = wide(STANDALONE_CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(standalone_host_proc),
        hInstance: hinst,
        lpszClassName: PCWSTR(cls.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }
    let title = wide("FocusSnapS Record Host");
    let Ok(host) = (unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )
    }) else {
        return RecordOutcome::Error("创建录屏宿主窗口失败".into());
    };

    let mut result_box = Box::new(StandaloneResult { outcome: None });
    unsafe {
        SetWindowLongPtrW(host, GWLP_USERDATA, &mut *result_box as *mut StandaloneResult as isize);
    }

    let mut ui = match RecordingSessionUi::start(
        region,
        spec,
        Some((host.0 as isize, WM_STANDALONE_DONE)),
        hide_from_capture,
    ) {
        Ok(u) => u,
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(host);
            }
            return RecordOutcome::Error(e);
        }
    };

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    ui.destroy();
    let _ = ui.take_handle().map(|h| h.join());
    unsafe {
        SetWindowLongPtrW(host, GWLP_USERDATA, 0);
        let _ = DestroyWindow(host);
    }
    result_box
        .outcome
        .take()
        .unwrap_or(RecordOutcome::Error("录屏会话意外结束".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_pos_always_prefers_below_and_never_jumps_to_top() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 5120,
            bottom: 2160,
        };
        // 普通居中选区：紧贴正下方
        let (x1, y1) = compute_bar_pos(500, 300, 1900, 1200, mon, 600, 81, 2.25);
        assert!(y1 > 1200, "expected bar below region, got y={y1}");
        assert!(x1 > 500 && x1 < 1900);

        // 贴到任务栏上沿的高窗口（2052）：控制条完整落在任务栏区（2070..2151），完全不与窗口重叠！
        let (_x2, y2) = compute_bar_pos(100, 50, 3964, 2052, mon, 600, 81, 2.25);
        assert!(y2 >= 2052 && y2 + 81 <= mon.bottom, "expected bar outside below tall window, got y={y2}");

        // 全屏：贴齐屏幕底边居中，绝不跳到顶部！
        let (_x3, y3) = compute_bar_pos(0, 0, 5120, 2160, mon, 600, 81, 2.25);
        assert!(y3 > 2000 && y3 + 81 <= mon.bottom, "expected fullscreen bar near bottom, got y={y3}");
    }
}
