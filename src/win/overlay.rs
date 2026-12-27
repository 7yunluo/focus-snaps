// Windows 多显示器浮层窗口、跨屏框选与标注交互、IME 就地文字输入
#![allow(dead_code)]

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    D2DERR_RECREATE_TARGET, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1HwndRenderTarget, ID2D1RenderTarget, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, ValidateRect, HBRUSH, PAINTSTRUCT,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, OpenClipboard,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_A, VK_B, VK_BACK, VK_C, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_E, VK_END, VK_ESCAPE, VK_H, VK_HOME, VK_L, VK_LEFT, VK_M, VK_N,
    VK_R, VK_RETURN, VK_RIGHT, VK_S, VK_SHIFT, VK_SPACE, VK_T, VK_UP, VK_V, VK_Y, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    TranslateMessage, UnregisterClassW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HICON,
    HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, MSG, SWP_SHOWWINDOW, WM_APP, WM_CHAR, WM_CLOSE,
    WM_DESTROY, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ERASEBKGND, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMER,
    WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::model::{
    contains, covers_most, handle_at, parse_rect, text_px, Selection, Stroke, Tool,
    HANDLE_HIT, PALETTE,
};
use crate::win::capture::{self, MonitorInfo};
use crate::win::export;
use crate::win::paint::{
    make_bitmap, measure_text, paint_monitor, D2dResources, RecordUiOverlay, TextEditState,
    WinDoc, WinOutput,
};
use crate::win::record::{RecordRegion, WindowTrack};
use crate::win::ui::{compute_layout, compute_record_layout, ToolbarLayout, UiHit};
use crate::win::util::{
    create_app_icon, default_save_dir, detach_own_console_if_standalone, log_export, trace, wide,
    SingleLock,
};
use crate::win::{theme, windows as win_detect};

pub struct Options {
    pub only: Option<String>,
    pub cursor: bool,
    pub notify_hwnd: Option<isize>,
    pub save_dir: Option<PathBuf>,
    pub show_notifications: bool,
    pub default_width: f64,
}

pub struct RecordPickOptions {
    pub only: Option<String>,
    pub cursor: bool,
    pub spec_summary: String,
}

const TIMER_BLINK: usize = 1;
const TIMER_TEST_ACTION: usize = 2;
const WM_TEST_START: u32 = WM_APP + 101;
const WM_DELAYED_QUIT: u32 = WM_APP + 102;

#[derive(Clone, Copy, PartialEq, Debug)]
enum DragKind {
    None,
    PendingNewSel,
    NewSel,
    Resize(usize),
    Move,
    MoveText,
    Draw,
    Toolbar,
}

struct DragState {
    kind: DragKind,
    anchor: (f64, f64),
    scale: f64,
    saved_sel: Option<Selection>,
    saved_strokes: usize,
    saved_number: u32,
    text_from: (f64, f64),
    bar_start: (f64, f64),
    bar_win: usize,
    moved: bool,
    mouse_down_on_canvas: bool,
}

impl Default for DragState {
    fn default() -> Self {
        Self {
            kind: DragKind::None,
            anchor: (0.0, 0.0),
            scale: 1.0,
            saved_sel: None,
            saved_strokes: 0,
            saved_number: 1,
            text_from: (0.0, 0.0),
            bar_start: (0.0, 0.0),
            bar_win: 0,
            moved: false,
            mouse_down_on_canvas: false,
        }
    }
}

struct WinSurface {
    idx: usize,
    hwnd: HWND,
    rt: Option<ID2D1HwndRenderTarget>,
    screen_bmp: Option<ID2D1Bitmap>,
    mosaic_bmps: Vec<Option<(ID2D1Bitmap, (f64, f64), f64)>>,
    manual_bar: Option<(f64, f64)>,
}

struct Session {
    d2d: D2dResources,
    doc: WinDoc,
    wins: Vec<WinSurface>,
    drag: DragState,
    text_edit: Option<TextEditState>,
    palette_open: bool,
    hovered_ui: Option<UiHit>,
    pointer_at: Option<(usize, f64, f64)>,
    last_click: Option<(std::time::Instant, (f64, f64))>,
    notify_hwnd: Option<isize>,
    show_notifications: bool,
    quitting: bool,
    exit_code: i32,
    test_save_path: Option<String>,
    test_copy: bool,
    record_mode: bool,
    record_spec: String,
    record_window: Option<(isize, crate::model::Rect, bool)>,
    record_follow_enabled: bool,
    picked_region: Option<RecordRegion>,
}

struct WindowUserData {
    idx: usize,
    sess: Rc<RefCell<Session>>,
}

fn unpack_lparam_xy(lp: LPARAM) -> (i32, i32) {
    let raw = lp.0 as usize;
    let x = (raw & 0xffff) as u16 as i16 as i32;
    let y = ((raw >> 16) & 0xffff) as u16 as i16 as i32;
    (x, y)
}

fn is_key_down(vk: u16) -> bool {
    unsafe { (GetKeyState(i32::from(vk)) & (0x8000u16 as i16)) != 0 }
}

fn active_toolbar_for(s: &Session, idx: usize) -> Option<ToolbarLayout> {
    let sel = s.doc.sel?;
    if matches!(
        s.drag.kind,
        DragKind::NewSel | DragKind::Resize(_) | DragKind::Move
    ) {
        return None;
    }
    if s.doc.sel_output() != Some(idx) {
        return None;
    }
    let out = &s.doc.outs[idx];
    let r = sel.normalized();
    let local_sel = (
        r.0 - out.origin.0,
        r.1 - out.origin.1,
        r.2 - out.origin.0,
        r.3 - out.origin.1,
    );
    let manual = s.wins.get(idx).and_then(|w| w.manual_bar);
    if s.record_mode {
        Some(compute_record_layout(
            local_sel,
            out.size,
            out.dpi_scale,
            manual,
            &s.record_spec,
            s.record_window.is_some(),
        ))
    } else {
        Some(compute_layout(
            local_sel,
            out.size,
            out.dpi_scale,
            manual,
            s.palette_open,
        ))
    }
}

fn invalidate_all(s: &Session) {
    for w in &s.wins {
        unsafe {
            let _ = InvalidateRect(Some(w.hwnd), None, false);
        }
    }
}

fn close_all(s: &mut Session, code: i32) {
    if s.quitting {
        return;
    }
    s.quitting = true;
    s.exit_code = code;
    for w in &s.wins {
        unsafe {
            let _ = KillTimer(Some(w.hwnd), TIMER_BLINK);
            let _ = DestroyWindow(w.hwnd);
        }
    }
    unsafe {
        PostQuitMessage(code);
    }
}

fn ensure_rt(s: &mut Session, idx: usize) -> bool {
    let Some(w) = s.wins.get_mut(idx) else {
        return false;
    };
    if w.rt.is_some() && w.screen_bmp.is_some() {
        return true;
    }
    let Some(out) = s.doc.outs.get(idx) else {
        return false;
    };
    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    };
    let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd: w.hwnd,
        pixelSize: D2D_SIZE_U {
            width: out.phys_w,
            height: out.phys_h,
        },
        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
    };
    let rt = match unsafe { s.d2d.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props) } {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("CreateHwndRenderTarget 失败: {e}");
            return false;
        }
    };
    unsafe {
        rt.SetDpi(96.0, 96.0);
    }
    let base_rt: ID2D1RenderTarget = rt.clone().into();
    let bmp = match make_bitmap(&base_rt, out.phys_w, out.phys_h, &out.phys_bgra) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("上传屏幕位图失败: {e}");
            return false;
        }
    };
    w.rt = Some(rt);
    w.screen_bmp = Some(bmp);
    w.mosaic_bmps = vec![None; s.doc.outs.len()];
    true
}

fn commit_text(s: &mut Session) {
    let Some(mut te) = s.text_edit.take() else {
        return;
    };
    if !te.comp.is_empty() {
        let caret = te.caret.min(te.text.len());
        te.text.insert_str(caret, &te.comp);
        te.comp.clear();
    }
    if let Some(w) = s.wins.get(te.win_idx) {
        unsafe {
            let _ = KillTimer(Some(w.hwnd), TIMER_BLINK);
        }
    }
    if te.text.is_empty() {
        s.doc.text_sel = None;
        return;
    }
    let scale = s
        .doc
        .outs
        .get(te.win_idx)
        .map(|o| o.dpi_scale)
        .unwrap_or(1.0);
    let px = text_px(s.doc.width) * scale;
    let size = measure_text(&s.d2d, &te.text, px);
    s.doc.commit(Stroke {
        tool: Tool::Text,
        color: s.doc.color,
        width: s.doc.width,
        scale,
        points: vec![te.pos],
        text: Some(te.text),
        number: None,
        text_size: size,
    });
    s.doc.text_sel = Some(s.doc.strokes.len() - 1);
}

fn cancel_text(s: &mut Session) {
    if let Some(te) = s.text_edit.take() {
        if let Some(w) = s.wins.get(te.win_idx) {
            unsafe {
                let _ = KillTimer(Some(w.hwnd), TIMER_BLINK);
            }
        }
    }
}

fn ensure_selection(s: &mut Session, idx: usize) {
    if s.doc.sel.is_some() {
        return;
    }
    if let Some(o) = s.doc.outs.get(idx) {
        let r = o.rect();
        s.doc.sel = Some(Selection {
            x0: r.0,
            y0: r.1,
            x1: r.2,
            y1: r.3,
        });
    }
}

fn hwnd_for_rect(doc: &WinDoc, target: crate::model::Rect) -> Option<isize> {
    for o in &doc.outs {
        for (i, w) in o.windows.iter().enumerate() {
            if (w.x0 - target.x0).abs() < 0.5
                && (w.y0 - target.y0).abs() < 0.5
                && (w.x1 - target.x1).abs() < 0.5
                && (w.y1 - target.y1).abs() < 0.5
            {
                if let Some(&h) = o.window_hwnds.get(i) {
                    if h != 0 {
                        return Some(h);
                    }
                }
            }
        }
    }
    None
}

fn refresh_record_window_from_sel(s: &mut Session) {
    if !s.record_mode {
        return;
    }
    s.record_window = s
        .doc
        .sel
        .and_then(|sel| s.doc.infer_window_track(sel.normalized()));
}

fn region_from_selection(s: &Session, sel: Selection, fallback_idx: usize) -> Option<RecordRegion> {
    let (x0, y0, x1, y1) = sel.normalized();
    let w = (x1 - x0).round();
    let h = (y1 - y0).round();
    if w < 2.0 || h < 2.0 {
        return None;
    }
    let scale = s
        .doc
        .out_at((x0 + x1) / 2.0, (y0 + y1) / 2.0)
        .or_else(|| s.doc.sel_output())
        .or(Some(fallback_idx))
        .and_then(|i| s.doc.outs.get(i))
        .map(|o| o.dpi_scale)
        .unwrap_or(1.0);
    let track = if s.record_follow_enabled {
        s.record_window.map(|(hwnd, win_rect, full_window)| {
            if full_window {
                WindowTrack {
                    hwnd,
                    offset_x: 0,
                    offset_y: 0,
                    full_window: true,
                }
            } else {
                WindowTrack {
                    hwnd,
                    offset_x: (x0 - win_rect.x0).round() as i32,
                    offset_y: (y0 - win_rect.y0).round() as i32,
                    full_window: false,
                }
            }
        })
    } else {
        None
    };
    Some(RecordRegion {
        x: x0.round() as i32,
        y: y0.round() as i32,
        width: w as u32,
        height: h as u32,
        scale,
        track,
    })
}

fn region_from_monitor(s: &Session, idx: usize) -> Option<RecordRegion> {
    let o = s.doc.outs.get(idx)?;
    Some(RecordRegion {
        x: o.origin.0.round() as i32,
        y: o.origin.1.round() as i32,
        width: o.phys_w,
        height: o.phys_h,
        scale: o.dpi_scale,
        track: None,
    })
}

fn confirm_record_selection(s: &mut Session, idx: usize) {
    let target_idx = s.pointer_at.map(|(i, ..)| i).unwrap_or(idx);
    s.picked_region = match s.doc.sel {
        Some(sel) => region_from_selection(s, sel, target_idx),
        None => region_from_monitor(s, target_idx),
    };
    close_all(s, 0);
}

fn confirm_record_full(s: &mut Session, idx: usize) {
    let target_idx = s
        .doc
        .sel_output()
        .or_else(|| s.pointer_at.map(|(i, ..)| i))
        .unwrap_or(idx);
    s.picked_region = region_from_monitor(s, target_idx);
    close_all(s, 0);
}

fn do_copy(s: &mut Session, idx: usize) {
    commit_text(s);
    ensure_selection(s, idx);
    for w in &s.wins {
        unsafe {
            let _ = SetWindowPos(
                w.hwnd,
                None,
                0,
                0,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::SWP_HIDEWINDOW
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }
    match export::render_selection(&s.d2d, &mut s.doc) {
        Ok((rgba, w, h)) => {
            if let Err(e) = export::copy_rgba_to_clipboard(&rgba, w, h) {
                eprintln!("复制失败: {e}");
                close_all(s, 1);
                return;
            }
            log_export(&format!("复制成功 {w}x{h}"));
            if s.show_notifications {
                export::notify(s.notify_hwnd, "FocusSnapS", "已复制到剪贴板");
            }
            close_all(s, 0);
        }
        Err(e) => {
            eprintln!("复制失败: {e}");
            close_all(s, 1);
        }
    }
}

fn do_save(s: &mut Session, idx: usize, custom_path: Option<&str>) {
    commit_text(s);
    ensure_selection(s, idx);
    for w in &s.wins {
        unsafe {
            let _ = SetWindowPos(
                w.hwnd,
                None,
                0,
                0,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::SWP_HIDEWINDOW
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }
    match export::render_selection(&s.d2d, &mut s.doc) {
        Ok((rgba, w, h)) => {
            let res = match custom_path {
                Some(p) => crate::model::save_rgba_to_path(&rgba, w, h, std::path::Path::new(p)),
                None => export::save_rgba_to_dir(&rgba, w, h, std::path::Path::new(&s.doc.dir)),
            };
            match res {
                Ok(path) => {
                    println!("{}", path.display());
                    log_export(&format!("保存成功 {}", path.display()));
                    if s.show_notifications {
                        export::notify(s.notify_hwnd, "截图已保存", &path.display().to_string());
                    }
                    close_all(s, 0);
                }
                Err(e) => {
                    eprintln!("保存失败: {e}");
                    close_all(s, 1);
                }
            }
        }
        Err(e) => {
            eprintln!("保存失败: {e}");
            close_all(s, 1);
        }
    }
}

fn cursor_name_at(s: &Session, idx: usize, gx: f64, gy: f64, lx: f64, ly: f64) -> PCWSTR {
    if let Some(tb) = active_toolbar_for(s, idx) {
        if let Some(hit) = tb.hit_test(lx, ly) {
            return match hit {
                UiHit::Grip => IDC_SIZEALL,
                UiHit::BarBg | UiHit::PaletteBg | UiHit::WidthValue => IDC_ARROW,
                _ => IDC_HAND,
            };
        }
    }
    match s.drag.kind {
        DragKind::Resize(h) => return handle_cursor(h),
        DragKind::Move | DragKind::MoveText | DragKind::Toolbar => return IDC_SIZEALL,
        DragKind::PendingNewSel | DragKind::NewSel | DragKind::Draw => return IDC_CROSS,
        DragKind::None => {}
    }
    match s.doc.tool {
        Tool::Text => return IDC_IBEAM,
        Tool::Select => {}
        _ => return IDC_CROSS,
    }
    let Some(sel) = s.doc.sel.map(|sel| sel.normalized()) else {
        return IDC_CROSS;
    };
    let scale = s.doc.outs.get(idx).map(|o| o.dpi_scale).unwrap_or(1.0);
    if let Some(h) = handle_at(sel, gx, gy, HANDLE_HIT * scale) {
        return handle_cursor(h);
    }
    let out_size = s.doc.outs.get(idx).map(|o| o.size).unwrap_or((0.0, 0.0));
    if contains(sel, gx, gy) && !covers_most(sel, out_size) {
        IDC_SIZEALL
    } else {
        IDC_CROSS
    }
}

fn handle_cursor(h: usize) -> PCWSTR {
    match h {
        0 | 4 => IDC_SIZENWSE,
        2 | 6 => IDC_SIZENESW,
        1 | 5 => IDC_SIZENS,
        _ => IDC_SIZEWE,
    }
}

fn on_drag_begin(s: &mut Session, idx: usize, gx: f64, gy: f64) {
    trace(&format!("按下 ({gx:.0}, {gy:.0})"));
    s.palette_open = false;
    commit_text(s);

    let (tool, sel, out_size, scale) = (
        s.doc.tool,
        s.doc.sel,
        s.doc.outs.get(idx).map(|o| o.size).unwrap_or((0.0, 0.0)),
        s.doc.outs.get(idx).map(|o| o.dpi_scale).unwrap_or(1.0),
    );

    s.drag = DragState {
        kind: DragKind::None,
        anchor: (gx, gy),
        scale,
        saved_sel: sel,
        saved_strokes: s.doc.strokes.len(),
        saved_number: s.doc.next_number,
        text_from: (0.0, 0.0),
        bar_start: (0.0, 0.0),
        bar_win: idx,
        moved: false,
        mouse_down_on_canvas: false,
    };

    let cur = sel.map(|v| v.normalized());
    if tool == Tool::Select {
        if let Some(i) = s.doc.text_at(gx, gy) {
            let from = s.doc.strokes[i].points[0];
            s.doc.text_sel = Some(i);
            s.drag.kind = DragKind::MoveText;
            s.drag.text_from = from;
            return;
        }
        s.doc.text_sel = None;
    }

    match tool {
        Tool::Text | Tool::Number => {}
        Tool::Select => match cur {
            Some(r) => {
                if let Some(h) = handle_at(r, gx, gy, HANDLE_HIT * scale) {
                    s.drag.kind = DragKind::Resize(h);
                } else if contains(r, gx, gy) && !covers_most(r, out_size) {
                    s.drag.kind = DragKind::Move;
                } else {
                    // 等指针真正拖开再建新选区，避免单击时先闪出一个 0×0 选框
                    s.drag.kind = DragKind::PendingNewSel;
                }
            }
            None => {
                s.drag.kind = DragKind::PendingNewSel;
            }
        },
        _ => {
            if cur.filter(|r| contains(*r, gx, gy)).is_some() {
                s.drag.kind = DragKind::Draw;
                s.doc.active = Some(Stroke {
                    tool,
                    color: s.doc.color,
                    width: s.doc.width,
                    scale,
                    points: vec![(gx, gy)],
                    text: None,
                    number: None,
                    text_size: None,
                });
            } else {
                s.drag.kind = DragKind::PendingNewSel;
            }
        }
    }
}

fn on_drag_update(s: &mut Session, gx: f64, gy: f64) {
    if s.drag.kind == DragKind::Toolbar {
        let idx = s.drag.bar_win;
        let dx = gx - s.drag.anchor.0;
        let dy = gy - s.drag.anchor.1;
        if let (Some(w), Some(out)) = (s.wins.get_mut(idx), s.doc.outs.get(idx)) {
            let nx = (s.drag.bar_start.0 + dx).clamp(0.0, (out.size.0 - 80.0).max(0.0));
            let ny = (s.drag.bar_start.1 + dy).clamp(0.0, (out.size.1 - 40.0).max(0.0));
            w.manual_bar = Some((nx, ny));
        }
        return;
    }

    let bbox = s.doc.bbox();
    let (x, y) = (gx.clamp(bbox.0, bbox.2), gy.clamp(bbox.1, bbox.3));
    let dx = (x - s.drag.anchor.0).abs();
    let dy = (y - s.drag.anchor.1).abs();
    if s.drag.kind != DragKind::PendingNewSel && (dx > 2.0 || dy > 2.0) {
        s.drag.moved = true;
    }

    match s.drag.kind {
        DragKind::PendingNewSel => {
            let threshold = 4.0 * s.drag.scale.max(1.0);
            if dx > threshold || dy > threshold {
                s.drag.moved = true;
                s.drag.kind = DragKind::NewSel;
                s.doc.sel = Some(Selection {
                    x0: s.drag.anchor.0,
                    y0: s.drag.anchor.1,
                    x1: x,
                    y1: y,
                });
                s.doc.active = None;
            }
        }
        DragKind::NewSel => {
            if let Some(sel) = s.doc.sel.as_mut() {
                sel.x1 = x;
                sel.y1 = y;
            }
        }
        DragKind::Move => {
            let Some(orig) = s.drag.saved_sel else { return };
            let (x0, y0, x1, y1) = orig.normalized();
            let (dx, dy) = (x - s.drag.anchor.0, y - s.drag.anchor.1);
            let rw = x1 - x0;
            let rh = y1 - y0;
            let nx0 = (x0 + dx).clamp(bbox.0, (bbox.2 - rw).max(bbox.0));
            let ny0 = (y0 + dy).clamp(bbox.1, (bbox.3 - rh).max(bbox.1));
            s.doc.sel = Some(Selection {
                x0: nx0,
                y0: ny0,
                x1: nx0 + rw,
                y1: ny0 + rh,
            });
        }
        DragKind::MoveText => {
            let Some(i) = s.doc.text_sel else { return };
            let (dx, dy) = (x - s.drag.anchor.0, y - s.drag.anchor.1);
            let (fx, fy) = s.drag.text_from;
            let (bw, bh) = s
                .doc
                .strokes
                .get(i)
                .and_then(|st| st.text_size)
                .unwrap_or((0.0, 0.0));
            let area = s.doc.sel.map(|sel| sel.normalized()).unwrap_or(bbox);
            let nx = (fx + dx).clamp(area.0, (area.2 - bw).max(area.0));
            let ny = (fy + dy).clamp(area.1, (area.3 - bh).max(area.1));
            if let Some(st) = s.doc.strokes.get_mut(i) {
                if let Some(p) = st.points.first_mut() {
                    *p = (nx, ny);
                }
            }
        }
        DragKind::Resize(handle) => {
            let Some(orig) = s.drag.saved_sel else { return };
            let (mut x0, mut y0, mut x1, mut y1) = orig.normalized();
            match handle {
                0 => {
                    x0 = x;
                    y0 = y;
                }
                1 => y0 = y,
                2 => {
                    x1 = x;
                    y0 = y;
                }
                3 => x1 = x,
                4 => {
                    x1 = x;
                    y1 = y;
                }
                5 => y1 = y,
                6 => {
                    x0 = x;
                    y1 = y;
                }
                7 => x0 = x,
                _ => {}
            }
            s.doc.sel = Some(Selection { x0, y0, x1, y1 });
        }
        DragKind::Draw => {
            if let Some(a) = s.doc.active.as_mut() {
                if a.tool.is_freehand() {
                    let far = a
                        .points
                        .last()
                        .map(|p| (p.0 - x).abs() >= 1.5 || (p.1 - y).abs() >= 1.5)
                        .unwrap_or(true);
                    if far {
                        a.points.push((x, y));
                    }
                } else {
                    a.points.truncate(1);
                    a.points.push((x, y));
                }
            }
        }
        DragKind::None | DragKind::Toolbar => {}
    }
}

fn on_drag_end(s: &mut Session, idx: usize, gx: f64, gy: f64) {
    if s.drag.kind == DragKind::Toolbar {
        s.drag.kind = DragKind::None;
        s.drag.moved = false;
        return;
    }
    if s.drag.kind != DragKind::None {
        on_drag_update(s, gx, gy);
    }
    // on_drag_update 可能把 PendingNewSel 推进成 NewSel，这里再读取最终 kind
    let kind = s.drag.kind;
    s.drag.kind = DragKind::None;

    match kind {
        DragKind::PendingNewSel => {
            if s.drag.saved_sel.is_none() {
                let hover_pair = s
                    .doc
                    .hover
                    .filter(|r| r.contains(gx, gy))
                    .map(|r| {
                        let hwnd = hwnd_for_rect(&s.doc, r);
                        (r, hwnd)
                    })
                    .or_else(|| s.doc.window_with_hwnd_at(gx, gy));
                if let Some((r, hwnd)) = hover_pair {
                    s.doc.sel = Some(Selection {
                        x0: r.x0,
                        y0: r.y0,
                        x1: r.x1,
                        y1: r.y1,
                    });
                    s.doc.strokes.clear();
                    s.doc.redo.clear();
                    s.doc.next_number = 1;
                    s.doc.hover = None;
                    if s.record_mode {
                        s.record_window = hwnd.map(|h| (h, r, true));
                        s.record_follow_enabled = true;
                    }
                }
            }
        }
        DragKind::NewSel => {
            let keep = s
                .doc
                .sel
                .map(|r| r.width() > 4.0 && r.height() > 4.0)
                .unwrap_or(false);
            if keep {
                s.doc.strokes.clear();
                s.doc.redo.clear();
                s.doc.next_number = 1;
                s.doc.active = None;
                s.doc.hover = None;
                if s.record_mode {
                    s.record_follow_enabled = true;
                    refresh_record_window_from_sel(s);
                }
            } else {
                let hover_pair = s
                    .doc
                    .hover
                    .filter(|r| r.contains(gx, gy))
                    .map(|r| {
                        let hwnd = hwnd_for_rect(&s.doc, r);
                        (r, hwnd)
                    })
                    .or_else(|| s.doc.window_with_hwnd_at(gx, gy));
                s.doc.sel = s.drag.saved_sel;
                s.doc.strokes.truncate(s.drag.saved_strokes);
                s.doc.next_number = s.drag.saved_number;
                if s.drag.saved_sel.is_none() {
                    if let Some((r, hwnd)) = hover_pair {
                        s.doc.sel = Some(Selection {
                            x0: r.x0,
                            y0: r.y0,
                            x1: r.x1,
                            y1: r.y1,
                        });
                        s.doc.strokes.clear();
                        s.doc.redo.clear();
                        s.doc.next_number = 1;
                        s.doc.hover = None;
                        if s.record_mode {
                            s.record_window = hwnd.map(|h| (h, r, true));
                            s.record_follow_enabled = true;
                        }
                    }
                }
            }
        }
        DragKind::Resize(_) => {
            if let Some(sel) = s.doc.sel {
                let (x0, y0, x1, y1) = sel.normalized();
                if x1 - x0 <= 4.0 || y1 - y0 <= 4.0 {
                    s.doc.sel = s.drag.saved_sel;
                } else {
                    s.doc.sel = Some(Selection { x0, y0, x1, y1 });
                }
            }
            refresh_record_window_from_sel(s);
        }
        DragKind::Move => {
            refresh_record_window_from_sel(s);
        }
        DragKind::MoveText => {}
        DragKind::Draw => {
            if let Some(mut a) = s.doc.active.take() {
                let moved = if a.tool.is_freehand() {
                    !a.points.is_empty()
                } else {
                    a.points.len() > 1
                        && a.points.iter().any(|p| {
                            (p.0 - a.points[0].0).abs() > 1.0 || (p.1 - a.points[0].1).abs() > 1.0
                        })
                };
                match a.tool {
                    Tool::Crop => {
                        if moved {
                            if let Some(sel) = s.doc.sel {
                                let (sx0, sy0, sx1, sy1) = sel.normalized();
                                let p0 = a.points[0];
                                let p1 = *a.points.last().unwrap();
                                let nx0 = sx0.max(p0.0.min(p1.0));
                                let ny0 = sy0.max(p0.1.min(p1.1));
                                let nx1 = sx1.min(p0.0.max(p1.0));
                                let ny1 = sy1.min(p0.1.max(p1.1));
                                if nx1 - nx0 > 8.0 && ny1 - ny0 > 8.0 {
                                    s.doc.sel = Some(Selection {
                                        x0: nx0,
                                        y0: ny0,
                                        x1: nx1,
                                        y1: ny1,
                                    });
                                }
                            }
                        }
                    }
                    _ if moved => {
                        if !a.tool.is_freehand() {
                            a.points.truncate(2);
                        }
                        s.doc.commit(a);
                    }
                    _ => {}
                }
            }
        }
        DragKind::None => {
            if !s.drag.moved && matches!(s.doc.tool, Tool::Text | Tool::Number) {
                on_click(s, idx, s.drag.anchor.0, s.drag.anchor.1);
            }
        }
        DragKind::Toolbar => {}
    }

    if !s.drag.moved {
        let now = std::time::Instant::now();
        let close = s
            .last_click
            .map(|(t, p)| {
                let dt = now.duration_since(t).as_millis();
                let dist = (p.0 - gx).abs().max((p.1 - gy).abs());
                dt < 450 && dist < 8.0
            })
            .unwrap_or(false);
        s.last_click = Some((now, (gx, gy)));
        if close && s.doc.sel.is_some() && !matches!(s.doc.tool, Tool::Text | Tool::Number) {
            s.drag.moved = false;
            if s.record_mode {
                confirm_record_selection(s, idx);
            } else {
                do_copy(s, idx);
            }
            return;
        }
    }
    s.drag.moved = false;
}

fn on_click(s: &mut Session, idx: usize, gx: f64, gy: f64) {
    let Some(sel) = s.doc.sel else { return };
    let r = sel.normalized();
    if !contains(r, gx, gy) {
        return;
    }
    let scale = s.doc.outs.get(idx).map(|o| o.dpi_scale).unwrap_or(1.0);
    match s.doc.tool {
        Tool::Number => {
            s.doc.text_sel = None;
            let n = s.doc.next_number;
            s.doc.next_number += 1;
            s.doc.commit(Stroke {
                tool: Tool::Number,
                color: s.doc.color,
                width: s.doc.width,
                scale,
                points: vec![(gx, gy)],
                text: None,
                number: Some(n),
                text_size: None,
            });
        }
        Tool::Text => {
            s.doc.active = None;
            s.doc.text_sel = None;
            let out = &s.doc.outs[idx];
            let ax = gx.clamp(out.origin.0, (out.origin.0 + out.size.0 - 40.0).max(out.origin.0));
            let ay = gy.clamp(out.origin.1, (out.origin.1 + out.size.1 - 30.0).max(out.origin.1));
            s.text_edit = Some(TextEditState::new(idx, (ax, ay)));
            if let Some(w) = s.wins.get(idx) {
                unsafe {
                    let _ = SetTimer(Some(w.hwnd), TIMER_BLINK, 530, None);
                }
            }
        }
        _ => {}
    }
}

fn handle_ui_hit(s: &mut Session, idx: usize, hit: UiHit, tb: &ToolbarLayout, gx: f64, gy: f64) -> bool {
    match hit {
        UiHit::Grip => {
            s.palette_open = false;
            s.drag = DragState {
                kind: DragKind::Toolbar,
                anchor: (gx, gy),
                bar_start: (tb.bar_rect.0, tb.bar_rect.1),
                bar_win: idx,
                ..Default::default()
            };
            if let Some(w) = s.wins.get(idx) {
                unsafe {
                    SetCapture(w.hwnd);
                }
            }
            true
        }
        UiHit::Tool(t) => {
            commit_text(s);
            s.doc.tool = t;
            s.doc.text_sel = None;
            s.palette_open = false;
            true
        }
        UiHit::ColorDot => {
            s.palette_open = !s.palette_open;
            true
        }
        UiHit::Swatch(i) => {
            if let Some((c, _)) = PALETTE.get(i) {
                s.doc.color = *c;
            }
            s.palette_open = false;
            true
        }
        UiHit::WidthMinus => {
            s.doc.width = (s.doc.width - 1.0).clamp(1.0, 24.0);
            true
        }
        UiHit::WidthPlus => {
            s.doc.width = (s.doc.width + 1.0).clamp(1.0, 24.0);
            true
        }
        UiHit::Undo => {
            s.doc.undo();
            true
        }
        UiHit::Redo => {
            s.doc.redo();
            true
        }
        UiHit::Copy => {
            do_copy(s, idx);
            false
        }
        UiHit::Save => {
            do_save(s, idx, None);
            false
        }
        UiHit::Cancel => {
            s.picked_region = None;
            close_all(s, 0);
            false
        }
        UiHit::RecordFollow => {
            if s.record_window.is_some() {
                s.record_follow_enabled = !s.record_follow_enabled;
            }
            true
        }
        UiHit::RecordStart => {
            confirm_record_selection(s, idx);
            false
        }
        UiHit::RecordFull => {
            confirm_record_full(s, idx);
            false
        }
        UiHit::RecordSpec | UiHit::BarBg | UiHit::PaletteBg | UiHit::WidthValue => true,
    }
}

fn update_ime_window(hwnd: HWND, s: &Session) {
    let Some(ref te) = s.text_edit else { return };
    let Some(out) = s.doc.outs.get(te.win_idx) else {
        return;
    };
    let lx = (te.pos.0 - out.origin.0).round() as i32;
    let ly = (te.pos.1 - out.origin.1 + text_px(s.doc.width) * out.dpi_scale).round() as i32;
    unsafe {
        let himc = ImmGetContext(hwnd);
        if !himc.0.is_null() {
            let cf = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT { x: lx, y: ly },
                rcArea: RECT::default(),
            };
            let _ = ImmSetCompositionWindow(himc, &cf);
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }
}

fn read_ime_string(hwnd: HWND, kind: windows::Win32::UI::Input::Ime::IME_COMPOSITION_STRING) -> Option<String> {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return None;
        }
        let byte_len = ImmGetCompositionStringW(himc, kind, None, 0);
        let out = if byte_len > 0 {
            let mut buf = vec![0u16; (byte_len as usize) / 2];
            let read = ImmGetCompositionStringW(
                himc,
                kind,
                Some(buf.as_mut_ptr() as *mut _),
                byte_len as u32,
            );
            if read > 0 {
                let u16_len = (read as usize) / 2;
                Some(String::from_utf16_lossy(&buf[..u16_len.min(buf.len())]))
            } else {
                None
            }
        } else if byte_len == 0 {
            Some(String::new())
        } else {
            None
        };
        let _ = ImmReleaseContext(hwnd, himc);
        out
    }
}

fn read_clipboard_text() -> Option<String> {
    const CF_UNICODETEXT_FMT: u32 = 13;
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let res = (|| -> Option<String> {
            let h = GetClipboardData(CF_UNICODETEXT_FMT).ok()?;
            let ptr = GlobalLock(windows::Win32::Foundation::HGLOBAL(h.0));
            if ptr.is_null() {
                return None;
            }
            let wptr = ptr as *const u16;
            let mut len = 0usize;
            while *wptr.add(len) != 0 && len < 65536 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(wptr, len);
            let s = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(windows::Win32::Foundation::HGLOBAL(h.0));
            Some(s)
        })();
        let _ = CloseClipboard();
        res
    }
}

fn insert_text_at_caret(te: &mut TextEditState, s: &str) {
    let caret = te.caret.min(te.text.len());
    te.text.insert_str(caret, s);
    te.caret = caret + s.len();
    te.blink_on = true;
}

fn handle_text_edit_keydown(s: &mut Session, vk: u16) -> bool {
    let ctrl = is_key_down(VK_CONTROL.0);
    let Some(ref mut te) = s.text_edit else {
        return false;
    };
    match vk {
        x if x == VK_RETURN.0 => {
            commit_text(s);
            return true;
        }
        x if x == VK_ESCAPE.0 => {
            cancel_text(s);
            return true;
        }
        x if x == VK_BACK.0 => {
            if te.caret > 0 {
                if let Some((prev_idx, _)) = te.text[..te.caret].char_indices().next_back() {
                    te.text.drain(prev_idx..te.caret);
                    te.caret = prev_idx;
                }
            }
            te.blink_on = true;
            return true;
        }
        x if x == VK_DELETE.0 => {
            if te.caret < te.text.len() {
                if let Some(ch) = te.text[te.caret..].chars().next() {
                    te.text.drain(te.caret..te.caret + ch.len_utf8());
                }
            }
            te.blink_on = true;
            return true;
        }
        x if x == VK_LEFT.0 => {
            if te.caret > 0 {
                if let Some((prev_idx, _)) = te.text[..te.caret].char_indices().next_back() {
                    te.caret = prev_idx;
                }
            }
            te.blink_on = true;
            return true;
        }
        x if x == VK_RIGHT.0 => {
            if te.caret < te.text.len() {
                if let Some(ch) = te.text[te.caret..].chars().next() {
                    te.caret += ch.len_utf8();
                }
            }
            te.blink_on = true;
            return true;
        }
        x if x == VK_HOME.0 => {
            te.caret = 0;
            te.blink_on = true;
            return true;
        }
        x if x == VK_END.0 => {
            te.caret = te.text.len();
            te.blink_on = true;
            return true;
        }
        x if ctrl && x == VK_V.0 => {
            if let Some(pasted) = read_clipboard_text() {
                let clean: String = pasted
                    .chars()
                    .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
                    .collect();
                insert_text_at_caret(te, &clean);
            }
            return true;
        }
        _ => {}
    }
    false
}

fn handle_keydown(s: &mut Session, idx: usize, vk: u16) -> bool {
    if s.text_edit.is_some() {
        return handle_text_edit_keydown(s, vk);
    }

    let ctrl = is_key_down(VK_CONTROL.0);
    let shift = is_key_down(VK_SHIFT.0);
    let target = s.doc.sel_output().unwrap_or(idx);

    if ctrl {
        match vk {
            x if x == VK_C.0 && !s.record_mode => {
                do_copy(s, target);
                return false;
            }
            x if x == VK_S.0 && !s.record_mode => {
                do_save(s, target, None);
                return false;
            }
            x if x == VK_A.0 => {
                if let Some(o) = s.doc.outs.get(idx) {
                    let r = o.rect();
                    s.doc.sel = Some(Selection {
                        x0: r.0,
                        y0: r.1,
                        x1: r.2,
                        y1: r.3,
                    });
                    s.record_window = None;
                }
                return true;
            }
            x if x == VK_Z.0 && !s.record_mode => {
                if shift {
                    s.doc.redo();
                } else {
                    s.doc.undo();
                }
                return true;
            }
            x if x == VK_Y.0 && !s.record_mode => {
                s.doc.redo();
                return true;
            }
            _ => return false,
        }
    }

    match vk {
        x if x == VK_ESCAPE.0 => {
            s.picked_region = None;
            close_all(s, 0);
            false
        }
        x if x == VK_RETURN.0 || x == VK_SPACE.0 => {
            if s.record_mode {
                confirm_record_selection(s, target);
            } else {
                do_copy(s, target);
            }
            false
        }
        x if x == VK_DELETE.0 || x == VK_BACK.0 => {
            s.doc.clear_all();
            s.record_window = None;
            if let Some((_, gx, gy)) = s.pointer_at {
                s.doc.hover = s.doc.window_at(gx, gy);
            }
            true
        }
        x if x == VK_LEFT.0 || x == VK_RIGHT.0 || x == VK_UP.0 || x == VK_DOWN.0 => {
            let scale = s.doc.outs.get(target).map(|o| o.dpi_scale).unwrap_or(1.0);
            let step = (if shift { 10.0 } else { 1.0 }) * scale;
            let (dx, dy) = if vk == VK_LEFT.0 {
                (-step, 0.0)
            } else if vk == VK_RIGHT.0 {
                (step, 0.0)
            } else if vk == VK_UP.0 {
                (0.0, -step)
            } else {
                (0.0, step)
            };
            let bbox = s.doc.bbox();
            if let Some(sel) = s.doc.sel {
                let (x0, y0, x1, y1) = sel.normalized();
                let nx0 = (x0 + dx).clamp(bbox.0, (bbox.2 - (x1 - x0)).max(bbox.0));
                let ny0 = (y0 + dy).clamp(bbox.1, (bbox.3 - (y1 - y0)).max(bbox.1));
                s.doc.sel = Some(Selection {
                    x0: nx0,
                    y0: ny0,
                    x1: nx0 + (x1 - x0),
                    y1: ny0 + (y1 - y0),
                });
                refresh_record_window_from_sel(s);
                return true;
            }
            false
        }
        _ => {
            if s.record_mode {
                return false;
            }
            let tool = match vk {
                x if x == VK_V.0 => Some(Tool::Select),
                x if x == VK_B.0 => Some(Tool::Brush),
                x if x == VK_H.0 => Some(Tool::Highlighter),
                x if x == VK_L.0 => Some(Tool::Line),
                x if x == VK_A.0 => Some(Tool::Arrow),
                x if x == VK_R.0 => Some(Tool::Rect),
                x if x == VK_E.0 => Some(Tool::Ellipse),
                x if x == VK_T.0 => Some(Tool::Text),
                x if x == VK_N.0 => Some(Tool::Number),
                x if x == VK_M.0 => Some(Tool::Mosaic),
                x if x == VK_C.0 => Some(Tool::Crop),
                _ => None,
            };
            if let Some(t) = tool {
                cancel_text(s);
                s.palette_open = false;
                s.doc.tool = t;
                s.doc.text_sel = None;
                return true;
            }
            false
        }
    }
}

fn run_test_automation(s: &mut Session) {
    if let Ok(spec) = std::env::var("FOCUSSNAPS_TEST_SELECT") {
        if let Some(rect) = parse_rect(&spec) {
            let origin = s.doc.outs.first().map(|o| o.origin).unwrap_or((0.0, 0.0));
            let scale = s.doc.outs.first().map(|o| o.dpi_scale).unwrap_or(1.0);
            let x0 = origin.0 + rect.0;
            let y0 = origin.1 + rect.1;
            let x1 = x0 + rect.2;
            let y1 = y0 + rect.3;
            s.doc.sel = Some(Selection { x0, y0, x1, y1 });

            if std::env::var_os("FOCUSSNAPS_TEST_ANNOTATE").is_some() {
                let color = s.doc.color;
                let width = s.doc.width;
                s.doc.commit(Stroke {
                    tool: Tool::Rect,
                    color,
                    width,
                    scale,
                    points: vec![(x0 + 20.0, y0 + 20.0), (x0 + 160.0, y0 + 120.0)],
                    text: None,
                    number: None,
                    text_size: None,
                });
                s.doc.commit(Stroke {
                    tool: Tool::Number,
                    color,
                    width,
                    scale,
                    points: vec![(x0 + 60.0, y0 + 60.0)],
                    text: None,
                    number: Some(7),
                    text_size: None,
                });
                let sample = "FocusSnapS 测试文字";
                let size = measure_text(&s.d2d, sample, text_px(width) * scale);
                s.doc.commit(Stroke {
                    tool: Tool::Text,
                    color,
                    width,
                    scale,
                    points: vec![(x0 + 30.0, y0 + 150.0)],
                    text: Some(sample.into()),
                    number: None,
                    text_size: size,
                });
            }
            invalidate_all(s);
        }
    }

    if let Some(path) = s.test_save_path.take() {
        let p = if path == "@" { None } else { Some(path) };
        do_save(s, 0, p.as_deref());
    } else if s.test_copy {
        s.test_copy = false;
        do_copy(s, 0);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ud_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowUserData;
    if ud_ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ud = unsafe { &*ud_ptr };
    let idx = ud.idx;
    let sess_rc = ud.sess.clone();

    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                if ensure_rt(&mut s, idx) {
                    let tb = active_toolbar_for(&s, idx);
                    let hovered = if tb.is_some() { s.hovered_ui } else { None };
                    let show_hint = s.pointer_at.map(|(pi, ..)| pi == idx).unwrap_or(idx == 0);
                    let rt_opt = s.wins[idx].rt.clone();
                    let bmp_opt = s.wins[idx].screen_bmp.clone();
                    if let (Some(rt), Some(bmp)) = (rt_opt, bmp_opt) {
                        let base_rt: ID2D1RenderTarget = rt.clone().into();
                        let Session {
                            d2d,
                            doc,
                            wins,
                            text_edit,
                            record_mode,
                            record_spec,
                            record_window,
                            record_follow_enabled,
                            ..
                        } = &mut *s;
                        let rec_ui_opt = if *record_mode {
                            Some(RecordUiOverlay {
                                spec: record_spec.as_str(),
                                follow_window: if record_window.is_some() {
                                    Some(*record_follow_enabled)
                                } else {
                                    None
                                },
                            })
                        } else {
                            None
                        };
                        let cache = &mut wins[idx].mosaic_bmps;
                        unsafe {
                            base_rt.BeginDraw();
                        }
                        paint_monitor(
                            &base_rt,
                            d2d,
                            &bmp,
                            doc,
                            idx,
                            text_edit.as_ref(),
                            tb.as_ref(),
                            hovered,
                            show_hint,
                            rec_ui_opt,
                            &mut |oidx, out| {
                                if let Some(ref entry) = cache[oidx] {
                                    return Some(entry.clone());
                                }
                                let (data, cols, rows, grid_origin, block_px) =
                                    out.ensure_mosaic()?.clone();
                                let mbmp = make_bitmap(&base_rt, cols, rows, &data).ok()?;
                                let entry = (mbmp, grid_origin, block_px);
                                cache[oidx] = Some(entry.clone());
                                Some(entry)
                            },
                        );
                        let end_res = unsafe { base_rt.EndDraw(None, None) };
                        if let Err(e) = end_res {
                            if e.code() == D2DERR_RECREATE_TARGET {
                                wins[idx].rt = None;
                                wins[idx].screen_bmp = None;
                                wins[idx].mosaic_bmps.iter_mut().for_each(|x| *x = None);
                                unsafe {
                                    let _ = InvalidateRect(Some(hwnd), None, false);
                                }
                            }
                        }
                    }
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
                let _ = ValidateRect(Some(hwnd), None);
            }
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            if let Ok(s) = sess_rc.try_borrow() {
                if let Some(out) = s.doc.outs.get(idx) {
                    let mut pt = POINT::default();
                    let (lx, ly) = if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                        (
                            f64::from(pt.x) - out.origin.0,
                            f64::from(pt.y) - out.origin.1,
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    let gx = out.origin.0 + lx;
                    let gy = out.origin.1 + ly;
                    let cur_id = cursor_name_at(&s, idx, gx, gy, lx, ly);
                    if let Ok(cur) = unsafe { LoadCursorW(None, cur_id) } {
                        unsafe {
                            SetCursor(Some(cur));
                        }
                        return LRESULT(1);
                    }
                }
            }
        }
        WM_LBUTTONDOWN => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                let (lx, ly) = unpack_lparam_xy(lparam);
                let (lx, ly) = (f64::from(lx), f64::from(ly));
                let origin = s.doc.outs[idx].origin;
                let (gx, gy) = (origin.0 + lx, origin.1 + ly);
                s.pointer_at = Some((idx, gx, gy));

                if let Some(tb) = active_toolbar_for(&s, idx) {
                    if let Some(hit) = tb.hit_test(lx, ly) {
                        if handle_ui_hit(&mut s, idx, hit, &tb, gx, gy) {
                            invalidate_all(&s);
                        }
                        return LRESULT(0);
                    }
                }
                unsafe {
                    SetCapture(hwnd);
                }
                on_drag_begin(&mut s, idx, gx, gy);
                s.drag.mouse_down_on_canvas = true;
                invalidate_all(&s);
            }
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                let (lx, ly) = unpack_lparam_xy(lparam);
                let (lx, ly) = (f64::from(lx), f64::from(ly));
                let origin = s.doc.outs[idx].origin;
                let (gx, gy) = (origin.0 + lx, origin.1 + ly);
                s.pointer_at = Some((idx, gx, gy));

                let mut need_redraw = false;
                if s.drag.kind != DragKind::None {
                    let prev = s.drag.kind;
                    on_drag_update(&mut s, gx, gy);
                    if !(prev == DragKind::PendingNewSel && s.drag.kind == DragKind::PendingNewSel) {
                        need_redraw = true;
                    }
                } else {
                    let new_hover_ui =
                        active_toolbar_for(&s, idx).and_then(|tb| tb.hit_test(lx, ly));
                    if s.hovered_ui != new_hover_ui {
                        s.hovered_ui = new_hover_ui;
                        need_redraw = true;
                    }
                    let next_win = if s.doc.sel.is_none() && new_hover_ui.is_none() {
                        s.doc.window_at(gx, gy)
                    } else {
                        None
                    };
                    if s.doc.hover != next_win {
                        s.doc.hover = next_win;
                        need_redraw = true;
                    }
                }
                if need_redraw {
                    invalidate_all(&s);
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                let (lx, ly) = unpack_lparam_xy(lparam);
                let origin = s.doc.outs[idx].origin;
                let (gx, gy) = (origin.0 + f64::from(lx), origin.1 + f64::from(ly));
                if s.drag.kind == DragKind::Toolbar || s.drag.mouse_down_on_canvas {
                    s.drag.mouse_down_on_canvas = false;
                    on_drag_end(&mut s, idx, gx, gy);
                    if !s.quitting {
                        invalidate_all(&s);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                if s.doc.sel.is_some() {
                    cancel_text(&mut s);
                    s.palette_open = false;
                    s.doc.clear_all();
                    s.record_window = None;
                    if let Some((_, gx, gy)) = s.pointer_at {
                        s.doc.hover = s.doc.window_at(gx, gy);
                    }
                    invalidate_all(&s);
                } else {
                    close_all(&mut s, 0);
                }
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                let delta = ((wparam.0 >> 16) as u16) as i16;
                let step = if delta > 0 { 1.0 } else { -1.0 };
                let hover_width = matches!(
                    s.hovered_ui,
                    Some(UiHit::WidthValue | UiHit::WidthMinus | UiHit::WidthPlus)
                );
                if s.text_edit.is_some() || hover_width {
                    s.doc.width = (s.doc.width + step).clamp(1.0, 24.0);
                    invalidate_all(&s);
                    return LRESULT(0);
                }
            }
        }
        WM_KEYDOWN => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                if handle_keydown(&mut s, idx, wparam.0 as u16) {
                    invalidate_all(&s);
                }
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                if let Some(ref mut te) = s.text_edit {
                    let code = (wparam.0 & 0xffff) as u16;
                    if (0xD800..=0xDBFF).contains(&code) {
                        te.high_surrogate = Some(code);
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        if let Some(hi) = te.high_surrogate.take() {
                            if let Some(Ok(ch)) = char::decode_utf16([hi, code]).next().map(|r| r) {
                                let mut buf = [0u8; 4];
                                insert_text_at_caret(te, ch.encode_utf8(&mut buf));
                            }
                        }
                    } else {
                        te.high_surrogate = None;
                        if code >= 0x20 && code != 0x7f {
                            if let Some(ch) = char::from_u32(u32::from(code)) {
                                let mut buf = [0u8; 4];
                                insert_text_at_caret(te, ch.encode_utf8(&mut buf));
                            }
                        }
                    }
                    invalidate_all(&s);
                    return LRESULT(0);
                }
            }
        }
        WM_IME_STARTCOMPOSITION => {
            if let Ok(s) = sess_rc.try_borrow() {
                update_ime_window(hwnd, &s);
            }
        }
        WM_IME_COMPOSITION => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                if s.text_edit.is_some() {
                    update_ime_window(hwnd, &s);
                    let flags = lparam.0 as u32;
                    let mut consumed = false;
                    if (flags & GCS_RESULTSTR.0) != 0 {
                        if let Some(res) = read_ime_string(hwnd, GCS_RESULTSTR) {
                            if let Some(ref mut te) = s.text_edit {
                                te.comp.clear();
                                insert_text_at_caret(te, &res);
                            }
                            consumed = true;
                        }
                    }
                    if (flags & GCS_COMPSTR.0) != 0 {
                        if let Some(comp) = read_ime_string(hwnd, GCS_COMPSTR) {
                            if let Some(ref mut te) = s.text_edit {
                                te.comp = comp;
                                te.blink_on = true;
                            }
                            consumed = true;
                        }
                    }
                    if consumed {
                        invalidate_all(&s);
                        // 返回 0 阻止 DefWindowProcW 把结果再经 WM_CHAR 重复塞一次
                        return LRESULT(0);
                    }
                }
            }
        }
        WM_IME_ENDCOMPOSITION => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                if let Some(ref mut te) = s.text_edit {
                    te.comp.clear();
                    invalidate_all(&s);
                }
            }
        }
        WM_TIMER => {
            if wparam.0 == TIMER_BLINK {
                if let Ok(mut s) = sess_rc.try_borrow_mut() {
                    if let Some(ref mut te) = s.text_edit {
                        te.blink_on = !te.blink_on;
                        invalidate_all(&s);
                    }
                }
                return LRESULT(0);
            } else if wparam.0 == TIMER_TEST_ACTION {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_TEST_ACTION);
                }
                if let Ok(mut s) = sess_rc.try_borrow_mut() {
                    run_test_automation(&mut s);
                }
                return LRESULT(0);
            }
        }
        WM_TEST_START => {
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_TEST_ACTION, 120, None);
            }
            return LRESULT(0);
        }
        WM_DELAYED_QUIT => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                let code = s.exit_code;
                close_all(&mut s, code);
            }
            return LRESULT(0);
        }
        WM_DWMCOLORIZATIONCOLORCHANGED | WM_SETTINGCHANGE => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                s.doc.accent = theme::accent();
                invalidate_all(&s);
            }
        }
        WM_CLOSE => {
            if let Ok(mut s) = sess_rc.try_borrow_mut() {
                close_all(&mut s, 0);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ud_ptr));
            }
            return LRESULT(0);
        }
        _ => {}
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 打开多显示器截图浮层并进入消息循环
pub fn run(opts: Options) -> i32 {
    run_session(opts, false, String::new()).0
}

/// 打开多显示器录屏框选浮层，返回用户确认的虚拟桌面物理像素区域
pub fn pick_record_region(opts: RecordPickOptions) -> Option<RecordRegion> {
    let (_code, region) = run_session(
        Options {
            only: opts.only,
            cursor: opts.cursor,
            notify_hwnd: None,
            save_dir: None,
            show_notifications: false,
            default_width: 4.0,
        },
        true,
        opts.spec_summary,
    );
    region
}

fn run_session(opts: Options, record_mode: bool, record_spec: String) -> (i32, Option<RecordRegion>) {
    detach_own_console_if_standalone();
    let Some(_lock) = SingleLock::overlay() else {
        eprintln!("已经有一个截图/录屏浮层开着");
        export::notify(opts.notify_hwnd, "FocusSnapS", "已经有一个浮层开着");
        return (1, None);
    };

    trace("overlay 启动");
    let all_monitors = match capture::probe() {
        Ok(m) if !m.is_empty() => m,
        Ok(_) => {
            eprintln!("没有找到任何显示器");
            return (1, None);
        }
        Err(e) => {
            eprintln!("探测显示器失败: {e}");
            return (1, None);
        }
    };

    let targets: Vec<MonitorInfo> = if let Some(only) = opts.only.as_deref() {
        match capture::find_monitor(&all_monitors, only) {
            Some(m) => vec![m.clone()],
            None => {
                let names: Vec<_> = all_monitors.iter().map(|m| m.name.as_str()).collect();
                eprintln!("找不到显示器 {only}（可用: {}）", names.join(", "));
                return (1, None);
            }
        }
    } else {
        all_monitors
    };

    // 显示任何窗口前先抓屏和枚举窗口，避免把自己抓进去
    let captures = capture::capture_monitors_parallel(&targets, opts.cursor);
    let my_pid = unsafe { GetCurrentProcessId() };

    let mut outs = Vec::new();
    for (mon, cap_res) in targets.iter().zip(captures.into_iter()) {
        match cap_res {
            Ok(cap) => {
                let detected = win_detect::detect_windows_for_monitor(mon, my_pid);
                let windows: Vec<_> = detected.iter().map(|d| d.rect).collect();
                let window_hwnds: Vec<_> = detected.iter().map(|d| d.hwnd).collect();
                outs.push(WinOutput {
                    name: mon.name.clone(),
                    device_name: mon.device_name.clone(),
                    origin: mon.origin(),
                    size: mon.size_f64(),
                    dpi_scale: mon.scale,
                    phys_bgra: cap.pixels,
                    phys_w: cap.width,
                    phys_h: cap.height,
                    windows,
                    window_hwnds,
                    mosaic_data: None,
                });
            }
            Err(e) => eprintln!("抓取显示器 {} 失败: {e}", mon.name),
        }
    }
    if outs.is_empty() {
        eprintln!("没有一个显示器能抓取画面");
        return (1, None);
    }

    let d2d = match D2dResources::new() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return (1, None);
        }
    };

    let save_dir = opts
        .save_dir
        .clone()
        .unwrap_or_else(default_save_dir)
        .to_string_lossy()
        .into_owned();
    let accent = theme::accent();
    let mut doc = WinDoc::new(outs, save_dir, accent);
    doc.width = opts.default_width.clamp(1.0, 24.0);

    let test_save_path = if record_mode {
        None
    } else {
        std::env::var("FOCUSSNAPS_TEST_SAVE").ok()
    };
    let test_copy = !record_mode && std::env::var_os("FOCUSSNAPS_TEST_COPY").is_some();
    let has_test_hook = !record_mode
        && (std::env::var_os("FOCUSSNAPS_TEST_SELECT").is_some()
            || test_save_path.is_some()
            || test_copy);

    let sess = Rc::new(RefCell::new(Session {
        d2d,
        doc,
        wins: Vec::new(),
        drag: DragState::default(),
        text_edit: None,
        palette_open: false,
        hovered_ui: None,
        pointer_at: None,
        last_click: None,
        notify_hwnd: opts.notify_hwnd,
        show_notifications: opts.show_notifications,
        quitting: false,
        exit_code: 0,
        test_save_path,
        test_copy,
        record_mode,
        record_spec,
        record_window: None,
        record_follow_enabled: true,
        picked_region: None,
    }));

    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let cls_name = wide("FocusSnapSOverlay");
    let app_icon = create_app_icon(32).unwrap_or(HICON::default());
    let cursor = unsafe { LoadCursorW(None, IDC_CROSS).ok() }.unwrap_or_default();

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        hIcon: app_icon,
        hCursor: cursor,
        hbrBackground: HBRUSH::default(),
        lpszClassName: PCWSTR(cls_name.as_ptr()),
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&wc) };

    let mut focus_idx = 0usize;
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        let (gx, gy) = (f64::from(pt.x), f64::from(pt.y));
        let mut s = sess.borrow_mut();
        if let Some(idx) = s.doc.out_at(gx, gy) {
            focus_idx = idx;
            s.pointer_at = Some((idx, gx, gy));
            s.doc.hover = s.doc.window_at(gx, gy);
        }
    }

    let title = wide("FocusSnapS");
    let out_count = sess.borrow().doc.outs.len();
    for idx in 0..out_count {
        let (x, y, w, h) = {
            let s = sess.borrow();
            let o = &s.doc.outs[idx];
            (
                o.origin.0.round() as i32,
                o.origin.1.round() as i32,
                o.phys_w as i32,
                o.phys_h as i32,
            )
        };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(cls_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP | WS_CLIPCHILDREN,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        };
        let Ok(hwnd) = hwnd else {
            eprintln!("创建浮层窗口失败");
            continue;
        };
        let ud = Box::new(WindowUserData {
            idx,
            sess: sess.clone(),
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(ud) as isize);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
        }
        sess.borrow_mut().wins.push(WinSurface {
            idx,
            hwnd,
            rt: None,
            screen_bmp: None,
            mosaic_bmps: vec![None; out_count],
            manual_bar: None,
        });
    }

    if sess.borrow().wins.is_empty() {
        if atom != 0 {
            unsafe {
                let _ = UnregisterClassW(PCWSTR(cls_name.as_ptr()), Some(hinstance.into()));
            }
        }
        if !app_icon.is_invalid() {
            unsafe {
                let _ = DestroyIcon(app_icon);
            }
        }
        return (1, None);
    }

    if let Some(w) = sess.borrow().wins.get(focus_idx) {
        unsafe {
            let _ = SetForegroundWindow(w.hwnd);
            let _ = SetFocus(Some(w.hwnd));
        }
    }

    if has_test_hook {
        if let Some(w) = sess.borrow().wins.first() {
            unsafe {
                let _ = PostMessageW(Some(w.hwnd), WM_TEST_START, WPARAM(0), LPARAM(0));
            }
        }
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    let (code, picked) = {
        let s = sess.borrow();
        (s.exit_code, s.picked_region)
    };
    if atom != 0 {
        unsafe {
            let _ = UnregisterClassW(PCWSTR(cls_name.as_ptr()), Some(hinstance.into()));
        }
    }
    if !app_icon.is_invalid() {
        unsafe {
            let _ = DestroyIcon(app_icon);
        }
    }
    (code, picked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rect;

    fn make_session(scale: f64, windows: Vec<Rect>) -> Session {
        let out = WinOutput {
            name: "DISPLAY1".into(),
            device_name: "\\\\.\\DISPLAY1".into(),
            origin: (0.0, 0.0),
            size: (1920.0, 1080.0),
            dpi_scale: scale,
            phys_bgra: Vec::new(),
            phys_w: 1920,
            phys_h: 1080,
            windows,
            window_hwnds: Vec::new(),
            mosaic_data: None,
        };
        let doc = WinDoc::new(vec![out], String::new(), (1.0, 0.72, 0.55));
        Session {
            d2d: D2dResources::new().expect("d2d init"),
            doc,
            wins: Vec::new(),
            drag: DragState::default(),
            text_edit: None,
            palette_open: false,
            hovered_ui: None,
            pointer_at: None,
            last_click: None,
            notify_hwnd: None,
            show_notifications: false,
            quitting: false,
            exit_code: 0,
            test_save_path: None,
            test_copy: false,
            record_mode: false,
            record_spec: String::new(),
            record_window: None,
            record_follow_enabled: true,
            picked_region: None,
        }
    }

    #[test]
    fn click_window_has_no_zero_selection_phase() {
        let win = Rect {
            x0: 100.0,
            y0: 80.0,
            x1: 900.0,
            y1: 700.0,
        };
        let mut s = make_session(1.5, vec![win]);
        s.doc.hover = Some(win);

        // 按下时不创建 0x0 选区，悬停窗口保持高亮
        on_drag_begin(&mut s, 0, 300.0, 300.0);
        assert_eq!(s.drag.kind, DragKind::PendingNewSel);
        assert_eq!(s.doc.sel, None);
        assert_eq!(s.doc.hover, Some(win));

        // 轻微抖动（<= 4 * 1.5 = 6px）仍停留在单击状态，不闪烁 0x0 / 微小选框
        on_drag_update(&mut s, 304.0, 302.0);
        assert_eq!(s.drag.kind, DragKind::PendingNewSel);
        assert_eq!(s.doc.sel, None);
        assert!(!s.drag.moved);

        // 松手直接选中整个窗口
        on_drag_end(&mut s, 0, 304.0, 302.0);
        assert_eq!(
            s.doc.sel,
            Some(Selection {
                x0: win.x0,
                y0: win.y0,
                x1: win.x1,
                y1: win.y1,
            })
        );
        assert_eq!(s.doc.hover, None);
    }

    #[test]
    fn drag_inside_hovered_window_creates_custom_selection() {
        let win = Rect {
            x0: 100.0,
            y0: 80.0,
            x1: 900.0,
            y1: 700.0,
        };
        let mut s = make_session(1.0, vec![win]);
        s.doc.hover = Some(win);

        on_drag_begin(&mut s, 0, 200.0, 200.0);
        assert_eq!(s.doc.sel, None);

        on_drag_update(&mut s, 450.0, 360.0);
        assert_eq!(s.drag.kind, DragKind::NewSel);
        assert_eq!(
            s.doc.sel,
            Some(Selection {
                x0: 200.0,
                y0: 200.0,
                x1: 450.0,
                y1: 360.0,
            })
        );

        on_drag_end(&mut s, 0, 450.0, 360.0);
        assert_eq!(
            s.doc.sel,
            Some(Selection {
                x0: 200.0,
                y0: 200.0,
                x1: 450.0,
                y1: 360.0,
            })
        );
    }

    #[test]
    fn fast_drag_without_mousemove_still_selects_box() {
        let mut s = make_session(1.0, Vec::new());
        on_drag_begin(&mut s, 0, 100.0, 100.0);
        on_drag_end(&mut s, 0, 320.0, 260.0);
        assert_eq!(
            s.doc.sel,
            Some(Selection {
                x0: 100.0,
                y0: 100.0,
                x1: 320.0,
                y1: 260.0,
            })
        );
    }

    #[test]
    fn click_outside_existing_selection_keeps_it_without_flicker() {
        let existing = Selection {
            x0: 100.0,
            y0: 100.0,
            x1: 400.0,
            y1: 300.0,
        };
        let mut s = make_session(1.0, Vec::new());
        s.doc.sel = Some(existing);

        on_drag_begin(&mut s, 0, 600.0, 600.0);
        assert_eq!(s.drag.kind, DragKind::PendingNewSel);
        assert_eq!(s.doc.sel, Some(existing));

        on_drag_end(&mut s, 0, 601.0, 601.0);
        assert_eq!(s.doc.sel, Some(existing));
    }

    #[test]
    fn hover_and_click_non_window_selects_full_monitor() {
        let win = Rect {
            x0: 100.0,
            y0: 80.0,
            x1: 900.0,
            y1: 700.0,
        };
        let mut s = make_session(1.0, vec![win]);
        s.doc.outs.push(WinOutput {
            name: "DISPLAY2".into(),
            device_name: "\\\\.\\DISPLAY2".into(),
            origin: (1920.0, 0.0),
            size: (2560.0, 1440.0),
            dpi_scale: 1.5,
            phys_bgra: Vec::new(),
            phys_w: 2560,
            phys_h: 1440,
            windows: Vec::new(),
            window_hwnds: Vec::new(),
            mosaic_data: None,
        });

        // 指向窗口时仍返回该窗口
        assert_eq!(s.doc.window_at(300.0, 300.0), Some(win));

        // 指向第一块屏的非窗口区域时返回第一块屏整屏
        let mon1 = Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 1920.0,
            y1: 1080.0,
        };
        assert_eq!(s.doc.window_at(1500.0, 500.0), Some(mon1));

        // 指向第二块屏的非窗口区域时返回第二块屏整屏
        let mon2 = Rect {
            x0: 1920.0,
            y0: 0.0,
            x1: 4480.0,
            y1: 1440.0,
        };
        assert_eq!(s.doc.window_at(2500.0, 600.0), Some(mon2));

        // 单击非窗口区域直接选中整屏，且不经过 0x0
        s.doc.hover = s.doc.window_at(1500.0, 500.0);
        on_drag_begin(&mut s, 0, 1500.0, 500.0);
        assert_eq!(s.doc.sel, None);
        on_drag_end(&mut s, 0, 1500.0, 500.0);
        assert_eq!(
            s.doc.sel,
            Some(Selection {
                x0: 0.0,
                y0: 0.0,
                x1: 1920.0,
                y1: 1080.0,
            })
        );
    }
}
