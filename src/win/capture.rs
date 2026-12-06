// Windows 多显示器枚举与 GDI 抓屏
#![allow(dead_code)]

use std::ffi::c_void;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    EnumDisplaySettingsW, GetDC, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DEVMODEW, DIB_RGB_COLORS,
    ENUM_CURRENT_SETTINGS, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY,
    SRCCOPY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetCursorPos, GetForegroundWindow, GetIconInfo, CURSORINFO,
    CURSOR_SHOWING, DI_NORMAL, ICONINFO, MONITORINFOF_PRIMARY,
};

use crate::win::util::{from_wide, wide};

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    /// 短名称，如 DISPLAY1
    pub name: String,
    /// 系统设备名，如 \\.\DISPLAY1
    pub device_name: String,
    pub hmonitor: isize,
    /// 虚拟桌面物理像素矩形 (left, top, right, bottom)
    pub rect: (i32, i32, i32, i32),
    pub width: u32,
    pub height: u32,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub scale: f64,
    /// 旋转角度（0 / 90 / 180 / 270）
    pub orientation: u32,
    pub primary: bool,
}

impl MonitorInfo {
    pub fn rect_f64(&self) -> (f64, f64, f64, f64) {
        (
            f64::from(self.rect.0),
            f64::from(self.rect.1),
            f64::from(self.rect.2),
            f64::from(self.rect.3),
        )
    }

    pub fn origin(&self) -> (f64, f64) {
        (f64::from(self.rect.0), f64::from(self.rect.1))
    }

    pub fn size_f64(&self) -> (f64, f64) {
        (f64::from(self.width), f64::from(self.height))
    }

    pub fn logical_size(&self) -> (f64, f64) {
        (
            f64::from(self.width) / self.scale,
            f64::from(self.height) / self.scale,
        )
    }
}

pub struct Capture {
    pub width: u32,
    pub height: u32,
    /// 紧密排列 top-down BGRA8888，alpha=255
    pub pixels: Vec<u8>,
}

unsafe extern "system" fn enum_monitor_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _lprc: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let list = unsafe { &mut *(data.0 as *mut Vec<MonitorInfo>) };
    let mut mi: MONITORINFOEXW = unsafe { std::mem::zeroed() };
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if !unsafe { GetMonitorInfoW(hmon, &mut mi as *mut _ as *mut MONITORINFO) }.as_bool() {
        return BOOL(1);
    }
    let rc = mi.monitorInfo.rcMonitor;
    let width = (rc.right - rc.left).max(0) as u32;
    let height = (rc.bottom - rc.top).max(0) as u32;
    if width == 0 || height == 0 {
        return BOOL(1);
    }

    let device_name = from_wide(&mi.szDevice);
    let name = device_name
        .strip_prefix("\\\\.\\")
        .unwrap_or(&device_name)
        .to_string();

    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = (f64::from(dpi_x) / 96.0).max(0.5);

    let mut orientation = 0u32;
    let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
    dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    let wdev = wide(&device_name);
    if unsafe { EnumDisplaySettingsW(PCWSTR(wdev.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }
        .as_bool()
    {
        let orient = unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
        orientation = match orient {
            1 => 90,
            2 => 180,
            3 => 270,
            _ => 0,
        };
    }

    list.push(MonitorInfo {
        name,
        device_name,
        hmonitor: hmon.0 as isize,
        rect: (rc.left, rc.top, rc.right, rc.bottom),
        width,
        height,
        dpi_x,
        dpi_y,
        scale,
        orientation,
        primary: (mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
    });
    BOOL(1)
}

/// 枚举所有连接的显示器
pub fn probe() -> Result<Vec<MonitorInfo>, String> {
    let mut list: Vec<MonitorInfo> = Vec::new();
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_cb),
            LPARAM(&mut list as *mut Vec<MonitorInfo> as isize),
        )
    };
    if !ok.as_bool() && list.is_empty() {
        return Err("枚举显示器失败".into());
    }
    list.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then_with(|| a.rect.0.cmp(&b.rect.0))
            .then_with(|| a.rect.1.cmp(&b.rect.1))
    });
    Ok(list)
}

/// 不区分大小写匹配显示器短名或设备名
pub fn find_monitor<'a>(monitors: &'a [MonitorInfo], query: &str) -> Option<&'a MonitorInfo> {
    let q = query.trim();
    monitors.iter().find(|m| {
        m.name.eq_ignore_ascii_case(q) || m.device_name.eq_ignore_ascii_case(q)
    })
}

/// 取当前光标或前台窗口所在显示器名
pub fn focused_output(monitors: &[MonitorInfo]) -> Option<String> {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
            if let Some(m) = monitors.iter().find(|m| m.hmonitor == hmon.0 as isize) {
                return Some(m.name.clone());
            }
        }
        let fg = GetForegroundWindow();
        if !fg.is_invalid() {
            let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
            if let Some(m) = monitors.iter().find(|m| m.hmonitor == hmon.0 as isize) {
                return Some(m.name.clone());
            }
        }
    }
    monitors.first().map(|m| m.name.clone())
}

/// 抓取指定显示器的一帧画面（虚拟屏 GDI BitBlt）
pub fn capture_monitor(mon: &MonitorInfo, with_cursor: bool) -> Result<Capture, String> {
    let w = mon.width as i32;
    let h = mon.height as i32;
    if w <= 0 || h <= 0 {
        return Err(format!("显示器 {} 尺寸无效", mon.name));
    }

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err("GetDC(NULL) 失败".into());
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err("CreateCompatibleDC 失败".into());
        }

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(
            Some(mem_dc),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        ) {
            Ok(b) => b,
            Err(e) => {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return Err(format!("CreateDIBSection 失败: {e}"));
            }
        };

        let old_obj = SelectObject(mem_dc, dib.into());
        let blt_res = BitBlt(
            mem_dc,
            0,
            0,
            w,
            h,
            Some(screen_dc),
            mon.rect.0,
            mon.rect.1,
            SRCCOPY | CAPTUREBLT,
        );

        if blt_res.is_ok() && with_cursor {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_ok() && (ci.flags.0 & CURSOR_SHOWING.0) != 0 {
                let mut ii = ICONINFO::default();
                let (hx, hy) = if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
                    if !ii.hbmMask.is_invalid() {
                        let _ = DeleteObject(ii.hbmMask.into());
                    }
                    if !ii.hbmColor.is_invalid() {
                        let _ = DeleteObject(ii.hbmColor.into());
                    }
                    (ii.xHotspot as i32, ii.yHotspot as i32)
                } else {
                    (0, 0)
                };
                let cx = ci.ptScreenPos.x - mon.rect.0 - hx;
                let cy = ci.ptScreenPos.y - mon.rect.1 - hy;
                if cx >= -64 && cy >= -64 && cx < w + 64 && cy < h + 64 {
                    let _ = DrawIconEx(mem_dc, cx, cy, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
                }
            }
        }

        let len = (mon.width as usize) * (mon.height as usize) * 4;
        let mut pixels = Vec::new();
        if blt_res.is_ok() && !bits.is_null() {
            let src = std::slice::from_raw_parts(bits as *const u8, len);
            pixels = src.to_vec();
            for px in pixels.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }

        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        blt_res.map_err(|e| format!("BitBlt 抓屏失败: {e}"))?;
        if pixels.len() != len {
            return Err("DIB 像素指针无效".into());
        }

        Ok(Capture {
            width: mon.width,
            height: mon.height,
            pixels,
        })
    }
}

/// 并行抓取多块显示器画面
pub fn capture_monitors_parallel(
    monitors: &[MonitorInfo],
    with_cursor: bool,
) -> Vec<Result<Capture, String>> {
    std::thread::scope(|s| {
        let handles: Vec<_> = monitors
            .iter()
            .map(|m| s.spawn(move || capture_monitor(m, with_cursor)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("抓屏线程异常退出".into())))
            .collect()
    })
}
