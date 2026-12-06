// Windows 导出：WIC + Direct2D 离屏渲染、PNG 编码、剪贴板（PNG + CF_DIB）、落盘与通知
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapCacheOnDemand, WICBitmapLockRead, WICRect,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_INFO, NIIF_NONE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::model::{
    bgra_to_rgba, encode_png_rgba, intersect, save_rgba_png_with_stamp, save_rgba_to_path, Rect,
};
use crate::win::paint::{brush, draw_stroke, make_bitmap, rect_f, D2dResources, WinDoc};
use crate::win::util::{timestamp, wide};

/// 离屏渲染选区为 RGBA8888 像素（跨屏 1:1 物理像素拼接）
pub fn render_selection(d2d: &D2dResources, doc: &mut WinDoc) -> Result<(Vec<u8>, u32, u32), String> {
    let sel = doc.sel.ok_or("还没有选区")?.normalized();
    let mut hits = Vec::new();
    for (i, o) in doc.outs.iter().enumerate() {
        if let Some(r) = intersect(sel, o.rect()) {
            hits.push((i, r));
        }
    }
    if hits.is_empty() {
        return Err("选区不在任何显示器上".into());
    }

    let pw = (sel.2 - sel.0).round().max(1.0) as u32;
    let ph = (sel.3 - sel.1).round().max(1.0) as u32;

    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("创建 WIC 工厂失败: {e}"))?;
        let bmp = wic
            .CreateBitmap(pw, ph, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnDemand)
            .map_err(|e| format!("创建 WIC 位图失败: {e}"))?;

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            ..Default::default()
        };
        let rt = d2d
            .factory
            .CreateWicBitmapRenderTarget(&bmp, &rt_props)
            .map_err(|e| format!("创建 WIC Direct2D 渲染目标失败: {e}"))?;

        rt.BeginDraw();
        rt.SetTransform(&Matrix3x2::identity());
        // 错开屏幕空隙铺不透明黑底
        rt.Clear(Some(&crate::win::paint::color_f((0.0, 0.0, 0.0), 1.0)));

        for (i, r) in &hits {
            let o = &doc.outs[*i];
            if let Ok(screen_bmp) = make_bitmap(&rt, o.phys_w, o.phys_h, &o.phys_bgra) {
                let dst = rect_f(r.0 - sel.0, r.1 - sel.1, r.2 - sel.0, r.3 - sel.1);
                let src = rect_f(
                    r.0 - o.origin.0,
                    r.1 - o.origin.1,
                    r.2 - o.origin.0,
                    r.3 - o.origin.1,
                );
                rt.DrawBitmap(
                    &screen_bmp,
                    Some(&dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    Some(&src),
                );
            }
        }

        // 绘制标注
        rt.SetTransform(&Matrix3x2::translation(
            (-sel.0) as f32,
            (-sel.1) as f32,
        ));
        let clip_rect = rect_f(sel.0, sel.1, sel.2, sel.3);
        rt.PushAxisAlignedClip(
            &clip_rect,
            windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        );
        let mut mosaic_cache: Vec<Option<(ID2D1Bitmap, (f64, f64), f64)>> =
            vec![None; doc.outs.len()];
        let strokes = doc.strokes.clone();
        for s in &strokes {
            draw_stroke(&rt, d2d, &mut doc.outs, s, &mut |idx, out| {
                if let Some(ref entry) = mosaic_cache[idx] {
                    return Some(entry.clone());
                }
                let (data, cols, rows, grid_origin, block_px) = out.ensure_mosaic()?.clone();
                let mbmp = make_bitmap(&rt, cols, rows, &data).ok()?;
                let entry = (mbmp, grid_origin, block_px);
                mosaic_cache[idx] = Some(entry.clone());
                Some(entry)
            });
        }
        rt.PopAxisAlignedClip();
        rt.EndDraw(None, None)
            .map_err(|e| format!("离屏渲染 EndDraw 失败: {e}"))?;

        let lock_rc = WICRect {
            X: 0,
            Y: 0,
            Width: pw as i32,
            Height: ph as i32,
        };
        let lock = bmp
            .Lock(&lock_rc, WICBitmapLockRead.0 as u32)
            .map_err(|e| format!("锁定 WIC 位图失败: {e}"))?;
        let stride = lock.GetStride().map_err(|e| format!("获取 stride 失败: {e}"))? as usize;
        let mut buf_size = 0u32;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        lock.GetDataPointer(&mut buf_size, &mut ptr)
            .map_err(|e| format!("读取 WIC 像素指针失败: {e}"))?;
        if ptr.is_null() {
            return Err("WIC 像素指针为空".into());
        }

        let row = pw as usize * 4;
        let slice = std::slice::from_raw_parts(ptr, buf_size as usize);
        let mut rgba = Vec::with_capacity(row * ph as usize);
        for y in 0..ph as usize {
            let line = &slice[y * stride..y * stride + row];
            for px in line.chunks_exact(4) {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        }
        Ok((rgba, pw, ph))
    }
}

/// 生成 32bpp bottom-up CF_DIB 内存块
pub fn build_dib_from_rgba(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let hdr_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let row = w as usize * 4;
    let mut out = vec![0u8; hdr_size + row * h as usize];
    let hdr = BITMAPINFOHEADER {
        biSize: hdr_size as u32,
        biWidth: w as i32,
        biHeight: h as i32, // 正值 = bottom-up
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: (row * h as usize) as u32,
        ..Default::default()
    };
    unsafe {
        std::ptr::copy_nonoverlapping(
            &hdr as *const BITMAPINFOHEADER as *const u8,
            out.as_mut_ptr(),
            hdr_size,
        );
    }
    for y in 0..h as usize {
        let src_y = (h as usize - 1) - y;
        let src = &rgba[src_y * row..(src_y + 1) * row];
        let dst = &mut out[hdr_size + y * row..hdr_size + (y + 1) * row];
        for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }
    out
}

fn alloc_global(bytes: &[u8]) -> Result<HGLOBAL, String> {
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
            .map_err(|e| format!("GlobalAlloc 失败: {e}"))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err("GlobalLock 失败".into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        let _ = GlobalUnlock(hmem);
        Ok(hmem)
    }
}

/// 写入剪贴板（同时写入注册格式 PNG 与 CF_DIB）
pub fn copy_to_clipboard(rgba: &[u8], w: u32, h: u32, png: &[u8]) -> Result<(), String> {
    const CF_DIB_FORMAT: u32 = 8;
    let dib = build_dib_from_rgba(rgba, w, h);
    let png_name = wide("PNG");

    unsafe {
        let png_fmt = RegisterClipboardFormatW(PCWSTR(png_name.as_ptr()));
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return Err("无法打开剪贴板（被其它进程占用）".into());
        }

        let res = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("清空剪贴板失败: {e}"))?;
            if png_fmt != 0 {
                let h_png = alloc_global(png)?;
                if let Err(e) = SetClipboardData(png_fmt, Some(HANDLE(h_png.0))) {
                    let _ = GlobalFree(Some(h_png));
                    return Err(format!("写入 PNG 剪贴板失败: {e}"));
                }
            }
            let h_dib = alloc_global(&dib)?;
            if let Err(e) = SetClipboardData(CF_DIB_FORMAT, Some(HANDLE(h_dib.0))) {
                let _ = GlobalFree(Some(h_dib));
                return Err(format!("写入 CF_DIB 剪贴板失败: {e}"));
            }
            Ok(())
        })();

        let _ = CloseClipboard();
        res
    }
}

pub fn save_bgra_to_path(bgra: &[u8], w: u32, h: u32, path: &Path) -> Result<PathBuf, String> {
    let rgba = bgra_to_rgba(bgra);
    save_rgba_to_path(&rgba, w, h, path)
}

pub fn save_bgra_to_dir(bgra: &[u8], w: u32, h: u32, dir: &Path) -> Result<PathBuf, String> {
    let rgba = bgra_to_rgba(bgra);
    save_rgba_png_with_stamp(&rgba, w, h, dir, &timestamp())
}

pub fn save_rgba_to_dir(rgba: &[u8], w: u32, h: u32, dir: &Path) -> Result<PathBuf, String> {
    save_rgba_png_with_stamp(rgba, w, h, dir, &timestamp())
}

pub fn copy_rgba_to_clipboard(rgba: &[u8], w: u32, h: u32) -> Result<(), String> {
    let png = encode_png_rgba(rgba, w as i32 as u32, h as i32 as u32)?;
    copy_to_clipboard(rgba, w, h, &png)
}

/// 在图上绘制检测到的窗口边框与序号并保存 PNG（供 detect --png 使用）
pub fn draw_detect_overlay_png(
    bgra: &[u8],
    w: u32,
    h: u32,
    rects: &[Rect],
    origin: (f64, f64),
    path: &Path,
) -> Result<PathBuf, String> {
    let d2d = D2dResources::new()?;
    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("创建 WIC 工厂失败: {e}"))?;
        let bmp = wic
            .CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnDemand)
            .map_err(|e| format!("创建 WIC 位图失败: {e}"))?;
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            ..Default::default()
        };
        let rt = d2d
            .factory
            .CreateWicBitmapRenderTarget(&bmp, &rt_props)
            .map_err(|e| format!("创建 WIC Direct2D 渲染目标失败: {e}"))?;

        rt.BeginDraw();
        rt.SetTransform(&Matrix3x2::identity());
        if let Ok(src_bmp) = make_bitmap(&rt, w, h, bgra) {
            rt.DrawBitmap(
                &src_bmp,
                Some(&rect_f(0.0, 0.0, f64::from(w), f64::from(h))),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
            );
        }
        if let Some(red) = brush(&rt, (1.0, 0.3, 0.2), 0.95) {
            for (i, r) in rects.iter().enumerate() {
                let lr = rect_f(
                    r.x0 - origin.0,
                    r.y0 - origin.1,
                    r.x1 - origin.0,
                    r.y1 - origin.1,
                );
                rt.DrawRectangle(&lr, &red, 2.0, None);
                if let Some(layout) = d2d.make_layout(&format!("#{i}"), 24.0, true, 512.0, 128.0) {
                    let mut _m = DWRITE_TEXT_METRICS::default();
                    let _ = layout.GetMetrics(&mut _m);
                    rt.DrawTextLayout(
                        Vector2 {
                            X: lr.left + 8.0,
                            Y: lr.top + 8.0,
                        },
                        &layout,
                        &red,
                        windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
            }
        }
        rt.EndDraw(None, None)
            .map_err(|e| format!("EndDraw 失败: {e}"))?;

        let lock_rc = WICRect {
            X: 0,
            Y: 0,
            Width: w as i32,
            Height: h as i32,
        };
        let lock = bmp
            .Lock(&lock_rc, WICBitmapLockRead.0 as u32)
            .map_err(|e| format!("锁定 WIC 位图失败: {e}"))?;
        let stride = lock.GetStride().map_err(|e| format!("GetStride 失败: {e}"))? as usize;
        let mut buf_size = 0u32;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        lock.GetDataPointer(&mut buf_size, &mut ptr)
            .map_err(|e| format!("GetDataPointer 失败: {e}"))?;
        let row = w as usize * 4;
        let slice = std::slice::from_raw_parts(ptr, buf_size as usize);
        let mut rgba = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            let line = &slice[y * stride..y * stride + row];
            for px in line.chunks_exact(4) {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        }
        save_rgba_to_path(&rgba, w, h, path)
    }
}

/// 若运行在托盘窗口上下文下，通过托盘气泡发出通知
pub fn notify(tray_hwnd: Option<isize>, summary: &str, body: &str) {
    let Some(raw) = tray_hwnd else {
        return;
    };
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_NONE;

    for (dst, src) in nid.szInfoTitle.iter_mut().zip(summary.encode_utf16().take(63)) {
        *dst = src;
    }
    for (dst, src) in nid.szInfo.iter_mut().zip(body.encode_utf16().take(255)) {
        *dst = src;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_header_and_bottom_up_layout_are_valid() {
        // 2x2：第 0 行蓝，第 1 行红
        let rgba = vec![
            0, 0, 255, 255, 0, 0, 255, 255,
            255, 0, 0, 255, 255, 0, 0, 255,
        ];
        let dib = build_dib_from_rgba(&rgba, 2, 2);
        let hdr_size = std::mem::size_of::<BITMAPINFOHEADER>();
        assert_eq!(dib.len(), hdr_size + 16);
        // bottom-up: dib 的第一行应是原第 1 行（红 -> BGRA: 0,0,255,255）
        assert_eq!(&dib[hdr_size..hdr_size + 4], &[0, 0, 255, 255]);
        // dib 的第二行应是原第 0 行（蓝 -> BGRA: 255,0,0,255）
        assert_eq!(&dib[hdr_size + 8..hdr_size + 12], &[255, 0, 0, 255]);
    }
}
