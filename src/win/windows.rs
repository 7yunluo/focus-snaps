// Windows 原生窗口枚举与识别（按 Z-order + DWM 精确视觉外框）
#![allow(dead_code)]

use std::ffi::c_void;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, GWL_EXSTYLE, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

use crate::model::{intersect, Rect};
use crate::win::capture::MonitorInfo;
use crate::win::util::from_wide;

struct EnumCtx {
    mon_rect: (f64, f64, f64, f64),
    min_size: f64,
    exclude_pid: u32,
    out: Vec<Rect>,
}

fn is_ignored_class(cls: &str) -> bool {
    matches!(
        cls,
        "Progman"
            | "WorkerW"
            | "EdgeUiInputTopWndClass"
            | "Shell_InputSwitchTopLevelWindow"
            | "Windows.UI.Core.CoreWindow"
    )
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };

    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return BOOL(1);
    }

    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if ctx.exclude_pid != 0 && pid == ctx.exclude_pid {
        return BOOL(1);
    }

    let mut cloaked = 0u32;
    if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }

    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TRANSPARENT.0) != 0 && (ex_style & WS_EX_NOACTIVATE.0) != 0 {
        return BOOL(1);
    }

    let mut cls_buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
    if len > 0 {
        let cls = from_wide(&cls_buf[..len as usize]);
        if is_ignored_class(&cls) {
            return BOOL(1);
        }
    }

    let mut rc = RECT::default();
    let got_dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !got_dwm && unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return BOOL(1);
    }

    let r = (
        f64::from(rc.left),
        f64::from(rc.top),
        f64::from(rc.right),
        f64::from(rc.bottom),
    );
    if let Some(c) = intersect(r, ctx.mon_rect) {
        if c.2 - c.0 >= ctx.min_size && c.3 - c.1 >= ctx.min_size {
            ctx.out.push(Rect {
                x0: c.0,
                y0: c.1,
                x1: c.2,
                y1: c.3,
            });
        }
    }
    BOOL(1)
}

/// 枚举并裁切落在某块显示器内的可见顶层窗口（保持从顶到底的 Z-order，全局物理像素坐标）
pub fn detect_for_monitor(mon: &MonitorInfo, exclude_pid: u32) -> Vec<Rect> {
    let mut ctx = EnumCtx {
        mon_rect: mon.rect_f64(),
        min_size: 40.0 * mon.scale,
        exclude_pid,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_window_cb),
            LPARAM(&mut ctx as *mut EnumCtx as isize),
        );
    }
    ctx.out
}
