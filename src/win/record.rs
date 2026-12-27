// Windows 原生录屏引擎：GDI 虚拟桌面抓帧 + BGRA→NV12 + Media Foundation H.264 MP4
#![allow(dead_code)]

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HALFTONE, HDC, SRCCOPY,
};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFSinkWriter, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Video, MFShutdown, MFStartup,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFSTARTUP_NOSOCKET,
    MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_VERSION, eAVEncH264VProfile_Main,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, PostMessageW, CURSORINFO,
    CURSOR_SHOWING, DI_NORMAL, ICONINFO, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::model::unique_path_with_ext;
use crate::win::config::{normalize_record_fps, RecordQuality, RecordResolution};
use crate::win::util::{timestamp, wide};
use crate::win::windows::{query_window_live_state, WindowLiveState};

/// 窗口跟随录制绑定信息
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowTrack {
    pub hwnd: isize,
    /// 非整窗口跟随时的相对窗口左上角偏移（物理像素）
    pub offset_x: i32,
    pub offset_y: i32,
    /// true = 跟随并录制整个窗口（随窗口缩放动态等比适配）
    pub full_window: bool,
}

/// 虚拟桌面物理像素坐标系下的录制区域
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecordRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub track: Option<WindowTrack>,
}

/// 录制规格参数
#[derive(Clone, Debug)]
pub struct RecordSpec {
    pub resolution: RecordResolution,
    pub fps: u32,
    pub quality: RecordQuality,
    pub include_cursor: bool,
    pub save_dir: PathBuf,
    pub output_path: Option<PathBuf>,
}

/// 录制结束结果
#[derive(Clone, Debug)]
pub enum RecordOutcome {
    Saved {
        path: PathBuf,
        duration_ms: u64,
        frames: u64,
        width: u32,
        height: u32,
    },
    Cancelled,
    Error(String),
}

struct RecordControl {
    paused: AtomicBool,
    stop: AtomicBool,
    cancel: AtomicBool,
    started: AtomicBool,
    finished: AtomicBool,
    elapsed_ms: AtomicU64,
    live_x: AtomicI32,
    live_y: AtomicI32,
    live_w: AtomicU32,
    live_h: AtomicU32,
    target_minimized: AtomicBool,
    tracking_window: bool,
    out_w: u32,
    out_h: u32,
    wake_lock: Mutex<u64>,
    wake_cv: Condvar,
}

impl RecordControl {
    fn wake(&self) {
        if let Ok(mut g) = self.wake_lock.lock() {
            *g = g.wrapping_add(1);
            self.wake_cv.notify_all();
        }
    }

    fn wait_timeout(&self, dur: Duration) {
        if let Ok(g) = self.wake_lock.lock() {
            let _ = self.wake_cv.wait_timeout(g, dur);
        }
    }

    fn wait_until_started(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        if let Ok(mut g) = self.wake_lock.lock() {
            while !self.started.load(Ordering::Acquire)
                && !self.finished.load(Ordering::Acquire)
                && !self.stop.load(Ordering::Acquire)
                && !self.cancel.load(Ordering::Acquire)
            {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                match self.wake_cv.wait_timeout(g, rem) {
                    Ok((next, _)) => g = next,
                    Err(_) => break,
                }
            }
        }
    }

    fn wait_while_paused(&self) {
        if let Ok(mut g) = self.wake_lock.lock() {
            while self.paused.load(Ordering::Acquire)
                && !self.stop.load(Ordering::Acquire)
                && !self.cancel.load(Ordering::Acquire)
            {
                match self.wake_cv.wait(g) {
                    Ok(next) => g = next,
                    Err(_) => break,
                }
            }
        }
    }
}

/// 正在进行的后台录屏会话句柄
pub struct RecorderHandle {
    ctrl: Arc<RecordControl>,
    join: Option<JoinHandle<RecordOutcome>>,
}

impl RecorderHandle {
    pub fn pause(&self) {
        self.ctrl.paused.store(true, Ordering::Release);
        self.ctrl.wake();
    }

    pub fn resume(&self) {
        self.ctrl.paused.store(false, Ordering::Release);
        self.ctrl.wake();
    }

    pub fn toggle_pause(&self) -> bool {
        let prev = self.ctrl.paused.load(Ordering::Acquire);
        let next = !prev;
        self.ctrl.paused.store(next, Ordering::Release);
        self.ctrl.wake();
        next
    }

    pub fn is_paused(&self) -> bool {
        self.ctrl.paused.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.ctrl.stop.store(true, Ordering::Release);
        self.ctrl.paused.store(false, Ordering::Release);
        self.ctrl.wake();
    }

    pub fn cancel(&self) {
        self.ctrl.cancel.store(true, Ordering::Release);
        self.ctrl.stop.store(true, Ordering::Release);
        self.ctrl.paused.store(false, Ordering::Release);
        self.ctrl.wake();
    }

    pub fn is_stopping(&self) -> bool {
        self.ctrl.stop.load(Ordering::Acquire) || self.ctrl.cancel.load(Ordering::Acquire)
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.ctrl.elapsed_ms.load(Ordering::Relaxed)
    }

    pub fn output_size(&self) -> (u32, u32) {
        (self.ctrl.out_w, self.ctrl.out_h)
    }

    pub fn live_rect(&self) -> (i32, i32, u32, u32) {
        (
            self.ctrl.live_x.load(Ordering::Relaxed),
            self.ctrl.live_y.load(Ordering::Relaxed),
            self.ctrl.live_w.load(Ordering::Relaxed),
            self.ctrl.live_h.load(Ordering::Relaxed),
        )
    }

    pub fn is_target_minimized(&self) -> bool {
        self.ctrl.target_minimized.load(Ordering::Relaxed)
    }

    pub fn is_tracking_window(&self) -> bool {
        self.ctrl.tracking_window
    }

    pub fn join(mut self) -> RecordOutcome {
        match self.join.take() {
            Some(h) => h
                .join()
                .unwrap_or_else(|_| RecordOutcome::Error("录屏线程异常退出".into())),
            None => RecordOutcome::Error("录屏句柄已回收".into()),
        }
    }
}

/// 将 top-down 紧密排列的 BGRA8888 转换为 BT.601 limited-range NV12（宽高须为偶数）
pub fn bgra_to_nv12(bgra: &[u8], w: u32, h: u32, nv12_out: &mut Vec<u8>) {
    let w = (w & !1) as usize;
    let h = (h & !1) as usize;
    let y_size = w * h;
    let uv_size = y_size / 2;
    let total = y_size + uv_size;
    if nv12_out.len() != total {
        nv12_out.resize(total, 0);
    }
    let stride = w * 4;
    if bgra.len() < stride * h || w == 0 || h == 0 {
        return;
    }

    let (y_plane, uv_plane) = nv12_out.split_at_mut(y_size);
    for by in (0..h).step_by(2) {
        let src_r0 = &bgra[by * stride..(by + 1) * stride];
        let src_r1 = &bgra[(by + 1) * stride..(by + 2) * stride];
        let (y_r0, y_r1) = y_plane[by * w..(by + 2) * w].split_at_mut(w);
        let uv_r = &mut uv_plane[(by / 2) * w..(by / 2 + 1) * w];

        for ((((s0, s1), yr0), yr1), uvr) in src_r0
            .chunks_exact(8)
            .zip(src_r1.chunks_exact(8))
            .zip(y_r0.chunks_exact_mut(2))
            .zip(y_r1.chunks_exact_mut(2))
            .zip(uv_r.chunks_exact_mut(2))
        {
            let b00 = i32::from(s0[0]);
            let g00 = i32::from(s0[1]);
            let r00 = i32::from(s0[2]);
            let b01 = i32::from(s0[4]);
            let g01 = i32::from(s0[5]);
            let r01 = i32::from(s0[6]);
            let b10 = i32::from(s1[0]);
            let g10 = i32::from(s1[1]);
            let r10 = i32::from(s1[2]);
            let b11 = i32::from(s1[4]);
            let g11 = i32::from(s1[5]);
            let r11 = i32::from(s1[6]);

            yr0[0] = (((66 * r00 + 129 * g00 + 25 * b00 + 128) >> 8) + 16).clamp(16, 235) as u8;
            yr0[1] = (((66 * r01 + 129 * g01 + 25 * b01 + 128) >> 8) + 16).clamp(16, 235) as u8;
            yr1[0] = (((66 * r10 + 129 * g10 + 25 * b10 + 128) >> 8) + 16).clamp(16, 235) as u8;
            yr1[1] = (((66 * r11 + 129 * g11 + 25 * b11 + 128) >> 8) + 16).clamp(16, 235) as u8;

            let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
            let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
            let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

            uvr[0] =
                (((-38 * r_avg - 74 * g_avg + 112 * b_avg + 128) >> 8) + 128).clamp(16, 240) as u8;
            uvr[1] =
                (((112 * r_avg - 94 * g_avg - 18 * b_avg + 128) >> 8) + 128).clamp(16, 240) as u8;
        }
    }
}

/// 计算源尺寸在目标画布内保持宽高比的居中矩形 (dx, dy, dw, dh)
pub fn compute_fit_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (i32, i32, i32, i32) {
    let sw = f64::from(src_w.max(1));
    let sh = f64::from(src_h.max(1));
    let dw_f = f64::from(dst_w.max(1));
    let dh_f = f64::from(dst_h.max(1));
    let scale = (dw_f / sw).min(dh_f / sh);
    let fit_w = ((sw * scale).round() as i32).clamp(1, dst_w.max(1) as i32);
    let fit_h = ((sh * scale).round() as i32).clamp(1, dst_h.max(1) as i32);
    let dx = (dst_w as i32 - fit_w) / 2;
    let dy = (dst_h as i32 - fit_h) / 2;
    (dx, dy, fit_w, fit_h)
}

#[inline]
fn pack_u64(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn resolve_output_path(spec: &RecordSpec) -> Result<PathBuf, String> {
    if let Some(ref p) = spec.output_path {
        let mut path = p.clone();
        if path.extension().is_none() {
            path.set_extension("mp4");
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| format!("创建录屏目录失败: {e}"))?;
            }
        }
        Ok(path)
    } else {
        std::fs::create_dir_all(&spec.save_dir).map_err(|e| format!("创建录屏目录失败: {e}"))?;
        let stem = format!("rec_{}", timestamp());
        Ok(unique_path_with_ext(&spec.save_dir, &stem, "mp4"))
    }
}

fn create_sink_writer(
    path: &Path,
    out_w: u32,
    out_h: u32,
    fps: u32,
    bitrate: u32,
    enable_hw: bool,
) -> Result<(IMFSinkWriter, u32), String> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2).map_err(|e| format!("MFCreateAttributes 失败: {e}"))?;
        let attrs = attrs.ok_or_else(|| "MFCreateAttributes 返回空对象".to_string())?;
        let _ = attrs.SetUINT32(
            &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
            if enable_hw { 1 } else { 0 },
        );
        let _ = attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);

        let wpath = wide(&path.to_string_lossy());
        let writer = MFCreateSinkWriterFromURL(PCWSTR(wpath.as_ptr()), None, &attrs)
            .map_err(|e| format!("创建 MP4 写入器失败: {e}"))?;

        // 输出流：H.264
        let out_type =
            MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(out) 失败: {e}"))?;
        out_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("设置输出主类型失败: {e}"))?;
        out_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
            .map_err(|e| format!("设置 H.264 编码格式失败: {e}"))?;
        out_type
            .SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
            .map_err(|e| format!("设置码率失败: {e}"))?;
        out_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| format!("设置逐行扫描失败: {e}"))?;
        out_type
            .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(out_w, out_h))
            .map_err(|e| format!("设置输出分辨率失败: {e}"))?;
        out_type
            .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))
            .map_err(|e| format!("设置输出帧率失败: {e}"))?;
        out_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
            .map_err(|e| format!("设置像素宽高比失败: {e}"))?;
        let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32);

        let stream_index = writer
            .AddStream(&out_type)
            .map_err(|e| format!("添加 H.264 视频流失败: {e}"))?;

        // 输入流：NV12（top-down，跨硬件与软件编码器兼容性最佳）
        let in_type =
            MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(in) 失败: {e}"))?;
        in_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("设置输入主类型失败: {e}"))?;
        in_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|e| format!("设置 NV12 输入格式失败: {e}"))?;
        in_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| format!("设置输入逐行扫描失败: {e}"))?;
        in_type
            .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(out_w, out_h))
            .map_err(|e| format!("设置输入分辨率失败: {e}"))?;
        in_type
            .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))
            .map_err(|e| format!("设置输入帧率失败: {e}"))?;
        in_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
            .map_err(|e| format!("设置输入像素宽高比失败: {e}"))?;
        let _ = in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, out_w);

        writer
            .SetInputMediaType(stream_index, &in_type, None)
            .map_err(|e| format!("设置 NV12 输入类型失败: {e}"))?;
        writer
            .BeginWriting()
            .map_err(|e| format!("BeginWriting 失败: {e}"))?;

        Ok((writer, stream_index))
    }
}

struct ComGuard(bool);
impl ComGuard {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(hr.is_ok())
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct MfGuard;
impl MfGuard {
    fn new() -> Result<Self, String> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .map_err(|e| format!("MFStartup 失败: {e}"))?;
        }
        Ok(Self)
    }
}
impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

struct TimerPeriodGuard;
impl TimerPeriodGuard {
    fn new() -> Self {
        unsafe {
            let _ = timeBeginPeriod(1);
        }
        Self
    }
}
impl Drop for TimerPeriodGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = timeEndPeriod(1);
        }
    }
}

struct DibSurface {
    dc: HDC,
    bmp: windows::Win32::Graphics::Gdi::HBITMAP,
    old_obj: windows::Win32::Graphics::Gdi::HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
}

impl DibSurface {
    fn new(screen_dc: HDC, width: u32, height: u32, halftone: bool) -> Result<Self, String> {
        unsafe {
            let dc = CreateCompatibleDC(Some(screen_dc));
            if dc.is_invalid() {
                return Err("CreateCompatibleDC 失败".into());
            }
            if halftone {
                let _ = SetStretchBltMode(dc, HALFTONE);
                let _ = SetBrushOrgEx(dc, 0, 0, None);
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = width as i32;
            bmi.bmiHeader.biHeight = -(height as i32); // top-down
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;

            let mut raw_bits: *mut c_void = std::ptr::null_mut();
            let bmp = match CreateDIBSection(
                Some(dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut raw_bits,
                None,
                0,
            ) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(dc);
                    return Err(format!("CreateDIBSection 失败: {e}"));
                }
            };
            if raw_bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                return Err("CreateDIBSection 返回空像素指针".into());
            }
            let old_obj = SelectObject(dc, bmp.into());
            Ok(Self {
                dc,
                bmp,
                old_obj,
                bits: raw_bits as *mut u8,
                width,
                height,
            })
        }
    }

    fn as_slice(&self) -> &[u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe { std::slice::from_raw_parts(self.bits, len) }
    }

    fn clear_black(&self) {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe {
            std::ptr::write_bytes(self.bits, 0, len);
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.dc, self.old_obj);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct ScreenDcGuard(HDC);
impl ScreenDcGuard {
    fn new() -> Result<Self, String> {
        let dc = unsafe { GetDC(None) };
        if dc.is_invalid() {
            return Err("GetDC(NULL) 失败".into());
        }
        Ok(Self(dc))
    }
}
impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseDC(None, self.0);
        }
    }
}

fn draw_cursor_on_dc(dc: HDC, origin_x: i32, origin_y: i32, width: i32, height: i32) {
    unsafe {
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
            let cx = ci.ptScreenPos.x - origin_x - hx;
            let cy = ci.ptScreenPos.y - origin_y - hy;
            if cx >= -64 && cy >= -64 && cx < width + 64 && cy < height + 64 {
                let _ = DrawIconEx(dc, cx, cy, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
            }
        }
    }
}

fn write_nv12_sample(
    writer: &IMFSinkWriter,
    stream_index: u32,
    nv12: &[u8],
    sample_time_100ns: i64,
    sample_duration_100ns: i64,
) -> Result<(), String> {
    unsafe {
        let buf = MFCreateMemoryBuffer(nv12.len() as u32)
            .map_err(|e| format!("MFCreateMemoryBuffer 失败: {e}"))?;
        let mut dst_ptr: *mut u8 = std::ptr::null_mut();
        buf.Lock(&mut dst_ptr, None, None)
            .map_err(|e| format!("锁定视频缓冲失败: {e}"))?;
        if !dst_ptr.is_null() {
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), dst_ptr, nv12.len());
        }
        let _ = buf.Unlock();
        buf.SetCurrentLength(nv12.len() as u32)
            .map_err(|e| format!("SetCurrentLength 失败: {e}"))?;

        let sample = MFCreateSample().map_err(|e| format!("MFCreateSample 失败: {e}"))?;
        sample
            .AddBuffer(&buf)
            .map_err(|e| format!("AddBuffer 失败: {e}"))?;
        sample
            .SetSampleTime(sample_time_100ns)
            .map_err(|e| format!("SetSampleTime 失败: {e}"))?;
        sample
            .SetSampleDuration(sample_duration_100ns)
            .map_err(|e| format!("SetSampleDuration 失败: {e}"))?;

        writer
            .WriteSample(stream_index, &sample)
            .map_err(|e| format!("写入视频帧失败: {e}"))?;
        Ok(())
    }
}

fn run_record_loop(
    ctrl: &RecordControl,
    region: RecordRegion,
    spec: &RecordSpec,
    path: &Path,
) -> RecordOutcome {
    let _com = ComGuard::new();
    let _mf = match MfGuard::new() {
        Ok(g) => g,
        Err(e) => return RecordOutcome::Error(e),
    };
    let _timer = TimerPeriodGuard::new();

    let fps = normalize_record_fps(spec.fps);
    let out_w = ctrl.out_w;
    let out_h = ctrl.out_h;
    let bitrate = spec.quality.compute_bitrate(out_w, out_h, fps);
    let frame_dur_100ns = (10_000_000i64 / i64::from(fps)).max(1);
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps));

    let (writer, stream_index) =
        match create_sink_writer(path, out_w, out_h, fps, bitrate, true)
            .or_else(|_| create_sink_writer(path, out_w, out_h, fps, bitrate, false))
        {
            Ok(w) => w,
            Err(e) => {
                let _ = std::fs::remove_file(path);
                return RecordOutcome::Error(e);
            }
        };

    let screen_dc = match ScreenDcGuard::new() {
        Ok(dc) => dc,
        Err(e) => {
            drop(writer);
            let _ = std::fs::remove_file(path);
            return RecordOutcome::Error(e);
        }
    };

    let init_src_w = region.width.max(2);
    let init_src_h = region.height.max(2);
    let init_need_scale = init_src_w.abs_diff(out_w) > 1 || init_src_h.abs_diff(out_h) > 1;
    let mut src_surface = match DibSurface::new(
        screen_dc.0,
        if init_need_scale { init_src_w } else { out_w },
        if init_need_scale { init_src_h } else { out_h },
        false,
    ) {
        Ok(s) => s,
        Err(e) => {
            drop(writer);
            let _ = std::fs::remove_file(path);
            return RecordOutcome::Error(e);
        }
    };
    let mut dst_surface: Option<DibSurface> = if init_need_scale {
        match DibSurface::new(screen_dc.0, out_w, out_h, true) {
            Ok(s) => Some(s),
            Err(e) => {
                drop(writer);
                let _ = std::fs::remove_file(path);
                return RecordOutcome::Error(e);
            }
        }
    } else {
        None
    };

    let mut nv12 = vec![0u8; (out_w as usize) * (out_h as usize) * 3 / 2];
    let mut frames = 0u64;
    let mut active_elapsed = Duration::ZERO;
    let mut segment_start = Instant::now();
    let mut last_sample_time_100ns = -frame_dur_100ns;
    let mut next_frame_elapsed = Duration::ZERO;
    let mut write_err: Option<String> = None;
    let mut was_minimized = false;

    loop {
        if ctrl.cancel.load(Ordering::Acquire) || ctrl.stop.load(Ordering::Acquire) {
            break;
        }

        if ctrl.paused.load(Ordering::Acquire) {
            if !was_minimized {
                active_elapsed += segment_start.elapsed();
            }
            ctrl.elapsed_ms
                .store(active_elapsed.as_millis() as u64, Ordering::Relaxed);
            ctrl.wait_while_paused();
            if ctrl.cancel.load(Ordering::Acquire) || ctrl.stop.load(Ordering::Acquire) {
                break;
            }
            segment_start = Instant::now();
            next_frame_elapsed = active_elapsed;
            was_minimized = false;
        }

        // 实时解析采集矩形（绑定窗口时跟随移动/缩放；窗口关闭则自动停止并保存）
        let (cap_x, cap_y, cap_w, cap_h) = if let Some(tr) = region.track {
            match query_window_live_state(tr.hwnd) {
                WindowLiveState::Closed => {
                    ctrl.target_minimized.store(false, Ordering::Relaxed);
                    break;
                }
                WindowLiveState::Minimized => {
                    if !was_minimized {
                        active_elapsed += segment_start.elapsed();
                        ctrl.elapsed_ms
                            .store(active_elapsed.as_millis() as u64, Ordering::Relaxed);
                        was_minimized = true;
                    }
                    ctrl.target_minimized.store(true, Ordering::Relaxed);
                    ctrl.wait_timeout(frame_interval);
                    continue;
                }
                WindowLiveState::Visible {
                    x,
                    y,
                    width,
                    height,
                } => {
                    if was_minimized {
                        was_minimized = false;
                        segment_start = Instant::now();
                        next_frame_elapsed = active_elapsed;
                    }
                    ctrl.target_minimized.store(false, Ordering::Relaxed);
                    let (cx, cy, cw, ch) = if tr.full_window {
                        (x, y, width.max(2), height.max(2))
                    } else {
                        (
                            x + tr.offset_x,
                            y + tr.offset_y,
                            region.width.max(2),
                            region.height.max(2),
                        )
                    };
                    ctrl.live_x.store(cx, Ordering::Relaxed);
                    ctrl.live_y.store(cy, Ordering::Relaxed);
                    ctrl.live_w.store(cw, Ordering::Relaxed);
                    ctrl.live_h.store(ch, Ordering::Relaxed);
                    (cx, cy, cw, ch)
                }
            }
        } else {
            (region.x, region.y, region.width.max(2), region.height.max(2))
        };

        let need_scale = cap_w.abs_diff(out_w) > 1 || cap_h.abs_diff(out_h) > 1;
        let want_src_w = if need_scale { cap_w } else { out_w };
        let want_src_h = if need_scale { cap_h } else { out_h };
        if src_surface.width != want_src_w || src_surface.height != want_src_h {
            match DibSurface::new(screen_dc.0, want_src_w, want_src_h, false) {
                Ok(s) => src_surface = s,
                Err(e) => {
                    write_err = Some(e);
                    break;
                }
            }
        }
        if need_scale && dst_surface.is_none() {
            match DibSurface::new(screen_dc.0, out_w, out_h, true) {
                Ok(s) => dst_surface = Some(s),
                Err(e) => {
                    write_err = Some(e);
                    break;
                }
            }
        }

        let cap_start = active_elapsed + segment_start.elapsed();
        let (vx0, vy0, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let sw = src_surface.width as i32;
        let sh = src_surface.height as i32;
        let ix0 = cap_x.max(vx0);
        let iy0 = cap_y.max(vy0);
        let ix1 = (cap_x + sw).min(vx0 + vw);
        let iy1 = (cap_y + sh).min(vy0 + vh);

        let full_inside = ix0 == cap_x && iy0 == cap_y && ix1 == cap_x + sw && iy1 == cap_y + sh;
        let blt_ok = if ix1 > ix0 && iy1 > iy0 {
            if !full_inside {
                src_surface.clear_black();
            }
            unsafe {
                // 不带 CAPTUREBLT，避免 4K/5K 下触发 DWM 慢路径大幅拖慢帧率
                BitBlt(
                    src_surface.dc,
                    ix0 - cap_x,
                    iy0 - cap_y,
                    ix1 - ix0,
                    iy1 - iy0,
                    Some(screen_dc.0),
                    ix0,
                    iy0,
                    SRCCOPY,
                )
                .is_ok()
            }
        } else {
            src_surface.clear_black();
            true
        };
        if !blt_ok {
            write_err = Some("BitBlt 采集画面失败".into());
            break;
        }

        if spec.include_cursor {
            draw_cursor_on_dc(src_surface.dc, cap_x, cap_y, sw, sh);
        }

        let frame_bgra = if need_scale {
            let Some(ref dst) = dst_surface else {
                write_err = Some("缩放缓冲未就绪".into());
                break;
            };
            let (dx, dy, dw, dh) = compute_fit_rect(src_surface.width, src_surface.height, out_w, out_h);
            if dx > 0 || dy > 0 || dw < out_w as i32 || dh < out_h as i32 {
                dst.clear_black();
            }
            let ok = unsafe {
                StretchBlt(
                    dst.dc,
                    dx,
                    dy,
                    dw,
                    dh,
                    Some(src_surface.dc),
                    0,
                    0,
                    src_surface.width as i32,
                    src_surface.height as i32,
                    SRCCOPY,
                )
                .as_bool()
            };
            if !ok {
                write_err = Some("StretchBlt 缩放画面失败".into());
                break;
            }
            dst.as_slice()
        } else {
            src_surface.as_slice()
        };

        bgra_to_nv12(frame_bgra, out_w, out_h, &mut nv12);

        let sample_time_100ns = if frames == 0 {
            0
        } else {
            let raw_100ns = (cap_start.as_nanos() / 100) as i64;
            raw_100ns.max(last_sample_time_100ns + 10_000)
        };

        if let Err(e) = write_nv12_sample(
            &writer,
            stream_index,
            &nv12,
            sample_time_100ns,
            frame_dur_100ns,
        ) {
            write_err = Some(e);
            break;
        }

        last_sample_time_100ns = sample_time_100ns;
        frames += 1;
        if frames == 1 {
            ctrl.started.store(true, Ordering::Release);
            ctrl.wake();
        }

        let now_active = active_elapsed + segment_start.elapsed();
        ctrl.elapsed_ms
            .store(now_active.as_millis() as u64, Ordering::Relaxed);

        next_frame_elapsed += frame_interval;
        if next_frame_elapsed < now_active {
            // 若编码或抓帧落后超过两帧，重置节奏避免连续追帧
            if now_active - next_frame_elapsed > frame_interval * 2 {
                next_frame_elapsed = now_active + frame_interval;
            }
        } else {
            ctrl.wait_timeout(next_frame_elapsed - now_active);
        }
    }

    if !ctrl.paused.load(Ordering::Acquire) && !was_minimized {
        active_elapsed += segment_start.elapsed();
    }
    let duration_ms = active_elapsed.as_millis() as u64;
    ctrl.elapsed_ms.store(duration_ms, Ordering::Relaxed);

    if let Some(e) = write_err {
        drop(writer);
        let _ = std::fs::remove_file(path);
        return RecordOutcome::Error(e);
    }

    if ctrl.cancel.load(Ordering::Acquire) || frames == 0 {
        drop(writer);
        let _ = std::fs::remove_file(path);
        return RecordOutcome::Cancelled;
    }

    let fin = unsafe { writer.Finalize() };
    drop(writer);
    match fin {
        Ok(()) => RecordOutcome::Saved {
            path: path.to_path_buf(),
            duration_ms,
            frames,
            width: out_w,
            height: out_h,
        },
        Err(e) => {
            let _ = std::fs::remove_file(path);
            RecordOutcome::Error(format!("封装 MP4 文件失败: {e}"))
        }
    }
}

/// 启动后台录屏线程；若传入 notify_target = Some((hwnd, msg))，结束时会将 Box<RecordOutcome> 指针投递到该窗口的 wparam
pub fn start_recording(
    region: RecordRegion,
    spec: RecordSpec,
    notify_target: Option<(isize, u32)>,
) -> Result<RecorderHandle, String> {
    if region.width < 2 || region.height < 2 {
        return Err("录制区域太小（至少 2×2 像素）".into());
    }
    let path = resolve_output_path(&spec)?;
    let (out_w, out_h) = spec.resolution.compute_output_size(region.width, region.height);
    let ctrl = Arc::new(RecordControl {
        paused: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        cancel: AtomicBool::new(false),
        started: AtomicBool::new(false),
        finished: AtomicBool::new(false),
        elapsed_ms: AtomicU64::new(0),
        live_x: AtomicI32::new(region.x),
        live_y: AtomicI32::new(region.y),
        live_w: AtomicU32::new(region.width),
        live_h: AtomicU32::new(region.height),
        target_minimized: AtomicBool::new(false),
        tracking_window: region.track.is_some(),
        out_w,
        out_h,
        wake_lock: Mutex::new(0),
        wake_cv: Condvar::new(),
    });
    let ctrl_thread = ctrl.clone();
    let join = std::thread::Builder::new()
        .name("focus-snaps-recorder".into())
        .spawn(move || {
            let outcome = run_record_loop(&ctrl_thread, region, &spec, &path);
            ctrl_thread.finished.store(true, Ordering::Release);
            ctrl_thread.wake();
            if let Some((raw_hwnd, msg)) = notify_target {
                if raw_hwnd != 0 {
                    let payload = Box::into_raw(Box::new(outcome.clone()));
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(raw_hwnd as *mut _)),
                            msg,
                            WPARAM(payload as usize),
                            LPARAM(0),
                        );
                    }
                }
            }
            outcome
        })
        .map_err(|e| format!("启动录屏线程失败: {e}"))?;

    Ok(RecorderHandle {
        ctrl,
        join: Some(join),
    })
}

/// 同步录制指定时长（供 CLI 与自动化测试使用，等待编码器首帧就绪后再计录制时长）
pub fn record_for_duration(
    region: RecordRegion,
    spec: RecordSpec,
    duration_secs: f64,
) -> Result<RecordOutcome, String> {
    let dur = Duration::from_secs_f64(duration_secs.max(0.1));
    let handle = start_recording(region, spec, None)?;
    handle.ctrl.wait_until_started(Duration::from_secs(10));
    if !handle.ctrl.finished.load(Ordering::Acquire) {
        std::thread::sleep(dur);
        handle.stop();
    }
    Ok(handle.join())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_nv12_produces_expected_luma_and_chroma() {
        // 4x2：纯白（BGRA: 255,255,255,255）和纯红（BGRA: 0,0,255,255）各占 2x2
        let mut bgra = Vec::new();
        for _y in 0..2 {
            for x in 0..4 {
                if x < 2 {
                    bgra.extend_from_slice(&[255, 255, 255, 255]); // 白
                } else {
                    bgra.extend_from_slice(&[0, 0, 255, 255]); // 红
                }
            }
        }
        let mut nv12 = Vec::new();
        bgra_to_nv12(&bgra, 4, 2, &mut nv12);
        assert_eq!(nv12.len(), 4 * 2 * 3 / 2);

        // 白色 Y=235, U=128, V=128
        assert_eq!(nv12[0], 235);
        assert_eq!(nv12[8], 128);
        assert_eq!(nv12[9], 128);

        // 红色 Y=81, U=90, V=240
        assert!((i32::from(nv12[2]) - 81).abs() <= 2);
        assert!((i32::from(nv12[10]) - 90).abs() <= 2);
        assert!((i32::from(nv12[11]) - 240).abs() <= 2);
    }

    #[test]
    fn records_valid_mp4_via_media_foundation() {
        let dir = std::env::temp_dir().join(format!("fs-rec-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let out_path = dir.join("smoke.mp4");
        let region = RecordRegion {
            x: 0,
            y: 0,
            width: 160,
            height: 120,
            scale: 1.0,
            track: None,
        };
        let spec = RecordSpec {
            resolution: RecordResolution::Original,
            fps: 15,
            quality: RecordQuality::Low,
            include_cursor: false,
            save_dir: dir.clone(),
            output_path: Some(out_path.clone()),
        };

        let outcome = record_for_duration(region, spec, 0.35).expect("record_for_duration");
        let saved = match outcome {
            RecordOutcome::Saved { path, frames, width, height, .. } => {
                assert!(frames >= 1, "expected at least 1 frame");
                assert_eq!((width, height), (160, 120));
                path
            }
            other => panic!("unexpected outcome: {other:?}"),
        };

        let bytes = std::fs::read(&saved).expect("read recorded mp4");
        assert!(bytes.len() > 1024, "mp4 too small: {} bytes", bytes.len());
        assert_eq!(&bytes[4..8], b"ftyp", "missing MP4 ftyp box header");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compute_fit_rect_preserves_aspect_and_centers() {
        // 同比例铺满
        assert_eq!(compute_fit_rect(1920, 1080, 1280, 720), (0, 0, 1280, 720));
        // 竖屏窗放入横屏画布：左右黑边居中
        let (dx, dy, dw, dh) = compute_fit_rect(600, 1200, 1200, 800);
        assert_eq!(dh, 800);
        assert_eq!(dw, 400);
        assert_eq!(dx, 400);
        assert_eq!(dy, 0);
        // 超宽窗放入标准画布：上下黑边居中
        let (dx, dy, dw, dh) = compute_fit_rect(2000, 500, 1000, 1000);
        assert_eq!(dw, 1000);
        assert_eq!(dh, 250);
        assert_eq!(dx, 0);
        assert_eq!(dy, 375);
    }
}
