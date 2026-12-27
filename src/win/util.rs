// Windows 基础工具：DPI 感知、COM、控制台分离、路径、日志、单实例锁、系统字体与图标
#![allow(dead_code)]

use std::ffi::c_void;
use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, FF_DONTCARE, HFONT, OUT_DEFAULT_PRECIS,
};
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Console::{
    AttachConsole, FreeConsole, GetConsoleProcessList, GetStdHandle, ATTACH_PARENT_PROCESS,
    STD_OUTPUT_HANDLE,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Pictures, FOLDERID_RoamingAppData, FOLDERID_Videos, SHGetKnownFolderPath,
    KF_FLAG_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, SystemParametersInfoW, HICON, ICONINFO, NONCLIENTMETRICSW,
    SPI_GETNONCLIENTMETRICS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

static ICON_PNG: &[u8] = include_bytes!("../../packaging/focus-snaps-256.png");

/// 启用 Per-Monitor V2 DPI 感知
pub fn init_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// 初始化 STA COM（用于 WIC、已知文件夹等）
pub fn init_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

/// 若由资源管理器/快捷方式直接双击启动（独占新控制台），则隐藏控制台黑框
pub fn detach_own_console_if_standalone() {
    unsafe {
        let mut pids = [0u32; 4];
        let count = GetConsoleProcessList(&mut pids);
        if count == 1 {
            let _ = FreeConsole();
        }
    }
}

/// CLI 子命令在 GUI 子系统下输出前附加父控制台（已被管道/文件重定向则不动 stdout）
pub fn attach_parent_console_if_needed() {
    unsafe {
        let need_attach = match GetStdHandle(STD_OUTPUT_HANDLE) {
            Ok(h) if !h.is_invalid() => GetFileType(h) == FILE_TYPE_UNKNOWN,
            _ => true,
        };
        if need_attach {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// 获取漫游应用数据目录（%APPDATA%）
pub fn roaming_app_data_dir() -> PathBuf {
    let dir = unsafe {
        SHGetKnownFolderPath(&FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, None)
            .ok()
            .map(|pw| {
                let s = pw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pw.as_ptr() as *const c_void));
                s
            })
            .filter(|s| !s.is_empty())
    };
    dir.map(PathBuf::from).unwrap_or_else(|| {
        std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir())
    })
}

/// 创建按 DPI 缩放的系统 UI 字体
pub fn create_ui_font(dpi_scale: f64, bold: bool) -> HFONT {
    let face = wide(&system_ui_font());
    let height = -(15.0 * dpi_scale).round() as i32;
    let weight = if bold { 600 } else { 400 };
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32),
            PCWSTR(face.as_ptr()),
        )
    }
}

/// UTF-8 转 null 结尾 UTF-16
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// null 结尾 UTF-16 转 String
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// 默认截图保存目录（优先 FOCUSSNAPS_DIR，否则 Pictures\Screenshots）
pub fn default_save_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("FOCUSSNAPS_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let pictures = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None)
            .ok()
            .map(|pw| {
                let s = pw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pw.as_ptr() as *const c_void));
                s
            })
            .filter(|s| !s.is_empty())
    }
    .map(PathBuf::from)
    .unwrap_or_else(|| {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join("Pictures")
    });
    pictures.join("Screenshots")
}

/// 默认录屏保存目录（优先 FOCUSSNAPS_VIDEO_DIR，否则 Videos\Recordings）
pub fn default_record_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("FOCUSSNAPS_VIDEO_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let videos = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None)
            .ok()
            .map(|pw| {
                let s = pw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pw.as_ptr() as *const c_void));
                s
            })
            .filter(|s| !s.is_empty())
    }
    .map(PathBuf::from)
    .unwrap_or_else(|| {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join("Videos")
    });
    videos.join("Recordings")
}

pub fn log_path() -> PathBuf {
    if let Ok(p) = std::env::var("FOCUSSNAPS_LOG") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    std::env::temp_dir().join("focus-snaps.log")
}

pub fn install_panic_hook() {
    let path = log_path();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let msg = format!("[panic] {info}\n");
        eprint!("{msg}");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = f.write_all(msg.as_bytes());
        }
    }));
}

pub fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FOCUSSNAPS_TRACE").is_some())
}

pub fn trace(msg: &str) {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let t = START.get_or_init(std::time::Instant::now);
    if trace_on() {
        eprintln!("[trace] +{:>4} ms  {msg}", t.elapsed().as_millis());
    }
}

pub fn log_export(msg: &str) {
    use std::io::Write;
    if !trace_on() && std::env::var_os("FOCUSSNAPS_LOG").is_none() {
        return;
    }
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let ms = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis();
    let line = format!("[+{ms:>5} ms] {msg}\n");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// YYYY-MM-DD_HH-MM-SS 本地时间戳
pub fn timestamp() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

/// 系统界面字体名称（取不到回退 Segoe UI）
pub fn system_ui_font() -> String {
    unsafe {
        let mut ncm: NONCLIENTMETRICSW = std::mem::zeroed();
        ncm.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        if SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            let name = from_wide(&ncm.lfMessageFont.lfFaceName);
            if !name.is_empty() {
                return name;
            }
        }
    }
    "Segoe UI".to_string()
}

/// 进程单实例互斥锁
pub struct SingleLock {
    handle: HANDLE,
}

impl SingleLock {
    pub fn overlay() -> Option<Self> {
        Self::acquire("Local\\FocusSnapS_Overlay")
    }

    pub fn tray() -> Option<Self> {
        Self::acquire("Local\\FocusSnapS_Tray")
    }

    pub fn recorder() -> Option<Self> {
        Self::acquire("Local\\FocusSnapS_Recorder")
    }

    fn acquire(name: &str) -> Option<Self> {
        let wname = wide(name);
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(wname.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
    }
}

impl Drop for SingleLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// 从内嵌 PNG 生成 32x32 原生 HICON（调用方退出时应 DestroyIcon）
pub fn create_app_icon(size: u32) -> Option<HICON> {
    let img = image::load_from_memory(ICON_PNG).ok()?;
    let resized = img
        .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (w, h) = (size as i32, size as i32);

    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut c_void = std::ptr::null_mut();
        let color_bmp = CreateDIBSection(
            Some(mem_dc),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .ok();
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        let color_bmp = color_bmp?;
        if !bits.is_null() {
            let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
            for (s, d) in resized.as_raw().chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
        }
        let mask_bmp = CreateBitmap(w, h, 1, 1, None);
        let ii = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&ii).ok();
        let _ = DeleteObject(color_bmp.into());
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(mask_bmp.into());
        }
        icon
    }
}
