// Windows Direct2D + DirectWrite 渲染（实时浮层与 WIC 离屏导出共用同一套 draw_stroke）
#![allow(dead_code)]

use windows::core::PCWSTR;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_BITMAP_PROPERTIES,
    D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_CUSTOM, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_HIT_TEST_METRICS,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};

use crate::model::{
    build_mosaic_bgra, handle_points, intersect, text_px, Rect, Rect4, Selection, Stroke, Tool,
    DIM, HANDLE, MOSAIC_BLOCK, PALETTE,
};
use crate::win::ui::{tooltip_for, ToolbarLayout, UiHit};
use crate::win::util::{system_ui_font, wide};

pub struct D2dResources {
    pub factory: ID2D1Factory,
    pub dwrite: IDWriteFactory,
    pub round_stroke: ID2D1StrokeStyle,
    pub dash_text: ID2D1StrokeStyle,
    pub dash_crop: ID2D1StrokeStyle,
    pub font_family: Vec<u16>,
    pub locale: Vec<u16>,
}

impl D2dResources {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| format!("D2D1CreateFactory 失败: {e}"))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory 失败: {e}"))?;

            let round_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: windows::Win32::Graphics::Direct2D::D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round_stroke = factory
                .CreateStrokeStyle(&round_props, None)
                .map_err(|e| format!("CreateStrokeStyle 失败: {e}"))?;

            let dash_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_CUSTOM,
                dashOffset: 0.0,
            };
            let dash_text = factory
                .CreateStrokeStyle(&dash_props, Some(&[4.0f32, 3.0f32]))
                .map_err(|e| format!("CreateStrokeStyle(dash_text) 失败: {e}"))?;
            let dash_crop = factory
                .CreateStrokeStyle(&dash_props, Some(&[6.0f32, 4.0f32]))
                .map_err(|e| format!("CreateStrokeStyle(dash_crop) 失败: {e}"))?;

            let font_family = wide(&system_ui_font());
            let locale = wide("zh-CN");

            Ok(Self {
                factory,
                dwrite,
                round_stroke,
                dash_text,
                dash_crop,
                font_family,
                locale,
            })
        }
    }

    pub fn make_layout(
        &self,
        text: &str,
        font_px: f32,
        bold: bool,
        max_w: f32,
        max_h: f32,
    ) -> Option<IDWriteTextLayout> {
        unsafe {
            let weight = if bold {
                DWRITE_FONT_WEIGHT_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            let fmt = self
                .dwrite
                .CreateTextFormat(
                    PCWSTR(self.font_family.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_px.max(1.0),
                    PCWSTR(self.locale.as_ptr()),
                )
                .ok()?;
            let wtext: Vec<u16> = text.encode_utf16().collect();
            self.dwrite
                .CreateTextLayout(&wtext, &fmt, max_w, max_h)
                .ok()
        }
    }
}

pub fn color_f(c: (f64, f64, f64), a: f64) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.0 as f32,
        g: c.1 as f32,
        b: c.2 as f32,
        a: a as f32,
    }
}

pub fn rect_f(x0: f64, y0: f64, x1: f64, y1: f64) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x0 as f32,
        top: y0 as f32,
        right: x1 as f32,
        bottom: y1 as f32,
    }
}

pub fn make_bitmap(
    rt: &ID2D1RenderTarget,
    w: u32,
    h: u32,
    bgra: &[u8],
) -> Result<ID2D1Bitmap, String> {
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    unsafe {
        rt.CreateBitmap(
            D2D_SIZE_U {
                width: w,
                height: h,
            },
            Some(bgra.as_ptr() as *const _),
            w * 4,
            &props,
        )
        .map_err(|e| format!("CreateBitmap 失败: {e}"))
    }
}

pub fn brush(rt: &ID2D1RenderTarget, c: (f64, f64, f64), a: f64) -> Option<ID2D1SolidColorBrush> {
    unsafe { rt.CreateSolidColorBrush(&color_f(c, a), None).ok() }
}

/// 测量文字排版尺寸（像素）
pub fn measure_text(d2d: &D2dResources, text: &str, px: f64) -> Option<(f64, f64)> {
    if text.is_empty() {
        return Some((0.0, px));
    }
    let layout = d2d.make_layout(text, px as f32, true, 8192.0, 4096.0)?;
    let mut metrics = DWRITE_TEXT_METRICS::default();
    unsafe {
        layout.GetMetrics(&mut metrics).ok()?;
    }
    Some((
        f64::from(metrics.widthIncludingTrailingWhitespace).max(1.0),
        f64::from(metrics.height).max(px),
    ))
}

/// 单个显示器的图层数据（全局虚拟屏物理像素坐标）
pub struct WinOutput {
    pub name: String,
    pub device_name: String,
    pub origin: (f64, f64),
    pub size: (f64, f64),
    pub dpi_scale: f64,
    pub phys_bgra: Vec<u8>,
    pub phys_w: u32,
    pub phys_h: u32,
    pub windows: Vec<Rect>,
    /// 与 windows 索引一一对应的原生 HWND（0 表示未知/占位）
    pub window_hwnds: Vec<isize>,
    /// 懒计算的块平均图 (bgra, cols, rows, grid_origin, block_px)
    pub mosaic_data: Option<(Vec<u8>, u32, u32, (f64, f64), f64)>,
}

impl WinOutput {
    pub fn rect(&self) -> Rect4 {
        (
            self.origin.0,
            self.origin.1,
            self.origin.0 + self.size.0,
            self.origin.1 + self.size.1,
        )
    }

    pub fn ensure_mosaic(&mut self) -> Option<&(Vec<u8>, u32, u32, (f64, f64), f64)> {
        if self.mosaic_data.is_none() {
            let block_px = (MOSAIC_BLOCK * self.dpi_scale).round().max(4.0);
            if let Some((data, cols, rows, grid_origin)) = build_mosaic_bgra(
                &self.phys_bgra,
                self.phys_w,
                self.phys_h,
                self.origin,
                self.size,
                block_px,
            ) {
                self.mosaic_data = Some((data, cols, rows, grid_origin, block_px));
            }
        }
        self.mosaic_data.as_ref()
    }
}

/// 正在就地输入的文字状态
pub struct TextEditState {
    pub win_idx: usize,
    /// 全局坐标锚点
    pub pos: (f64, f64),
    /// 已提交的 UTF-8 文本
    pub text: String,
    /// 光标在 text 中的字节偏移
    pub caret: usize,
    /// IME 组合中的未上屏文本
    pub comp: String,
    /// 高代理字符缓冲（处理 WM_CHAR 拆分代理对）
    pub high_surrogate: Option<u16>,
    /// 闪烁状态
    pub blink_on: bool,
}

impl TextEditState {
    pub fn new(win_idx: usize, pos: (f64, f64)) -> Self {
        Self {
            win_idx,
            pos,
            text: String::new(),
            caret: 0,
            comp: String::new(),
            high_surrogate: None,
            blink_on: true,
        }
    }

    /// 返回 (完整展示串, 组合串起始字符索引, 组合串字符长度, 光标字符索引)
    pub fn display_parts(&self) -> (String, usize, usize, usize) {
        let before = &self.text[..self.caret.min(self.text.len())];
        let after = &self.text[self.caret.min(self.text.len())..];
        let before_utf16 = before.encode_utf16().count();
        let comp_utf16 = self.comp.encode_utf16().count();
        let mut full = String::with_capacity(self.text.len() + self.comp.len());
        full.push_str(before);
        full.push_str(&self.comp);
        full.push_str(after);
        let caret_utf16 = before_utf16 + comp_utf16;
        (full, before_utf16, comp_utf16, caret_utf16)
    }
}

/// 文档模型（Windows 端，全局虚拟屏物理像素坐标）
pub struct WinDoc {
    pub outs: Vec<WinOutput>,
    pub sel: Option<Selection>,
    pub strokes: Vec<Stroke>,
    pub redo: Vec<Stroke>,
    pub tool: Tool,
    pub color: (f64, f64, f64),
    pub width: f64,
    pub next_number: u32,
    pub dir: String,
    pub active: Option<Stroke>,
    pub hover: Option<Rect>,
    pub text_sel: Option<usize>,
    pub accent: (f64, f64, f64),
}

impl WinDoc {
    pub fn new(outs: Vec<WinOutput>, dir: String, accent: (f64, f64, f64)) -> Self {
        Self {
            outs,
            sel: None,
            strokes: Vec::new(),
            redo: Vec::new(),
            tool: Tool::Select,
            color: crate::model::DEFAULT_COLOR,
            width: 4.0,
            next_number: 1,
            dir,
            active: None,
            hover: None,
            text_sel: None,
            accent,
        }
    }

    pub fn out_at(&self, x: f64, y: f64) -> Option<usize> {
        self.outs.iter().position(|o| {
            let r = o.rect();
            x >= r.0 && x <= r.2 && y >= r.1 && y <= r.3
        })
    }

    pub fn bbox(&self) -> Rect4 {
        self.outs
            .iter()
            .map(|o| o.rect())
            .reduce(crate::model::union)
            .unwrap_or((0.0, 0.0, 0.0, 0.0))
    }

    pub fn sel_output(&self) -> Option<usize> {
        let s = self.sel?.normalized();
        self.out_at(s.0, s.1).or_else(|| {
            self.outs
                .iter()
                .position(|o| intersect(s, o.rect()).is_some())
        })
    }

    pub fn window_at(&self, x: f64, y: f64) -> Option<Rect> {
        self.window_with_hwnd_at(x, y).map(|(r, _)| r)
    }

    /// 返回命中点处的窗口矩形与原生 HWND（回退到显示器整屏时 HWND 为 None）
    pub fn window_with_hwnd_at(&self, x: f64, y: f64) -> Option<(Rect, Option<isize>)> {
        for o in &self.outs {
            if let Some(i) = o.windows.iter().position(|r| r.contains(x, y)) {
                let r = o.windows[i];
                let hwnd = o.window_hwnds.get(i).copied().filter(|&h| h != 0);
                return Some((r, hwnd));
            }
        }
        // 指向非窗口区域时，回退到光标所在显示器整屏
        self.out_at(x, y).map(|i| {
            let r = self.outs[i].rect();
            (
                Rect {
                    x0: r.0,
                    y0: r.1,
                    x1: r.2,
                    y1: r.3,
                },
                None,
            )
        })
    }

    /// 根据选区推断可跟随录制的窗口：返回 Some((hwnd, win_rect, full_window))
    pub fn infer_window_track(&self, sel: Rect4) -> Option<(isize, Rect, bool)> {
        let sel_area = (sel.2 - sel.0).max(0.0) * (sel.3 - sel.1).max(0.0);
        if sel_area < 4.0 {
            return None;
        }
        let mut best_inside: Option<(isize, Rect)> = None;
        for o in &self.outs {
            let mon_area = (o.size.0 * o.size.1).max(1.0);
            for (i, w) in o.windows.iter().enumerate() {
                let Some(&hwnd) = o.window_hwnds.get(i) else {
                    continue;
                };
                if hwnd == 0 || crate::win::windows::is_window_maximized(hwnd) {
                    continue;
                }
                let wr = (w.x0, w.y0, w.x1, w.y1);
                let win_area = (w.width() * w.height()).max(1.0);
                let Some(inter) = intersect(sel, wr) else {
                    continue;
                };
                let inter_area = (inter.2 - inter.0) * (inter.3 - inter.1);
                let union_area = sel_area + win_area - inter_area;
                let iou = if union_area > 0.0 {
                    inter_area / union_area
                } else {
                    0.0
                };
                if iou >= 0.85 {
                    return Some((hwnd, *w, true));
                }
                if best_inside.is_none()
                    && win_area < 0.92 * mon_area
                    && inter_area / sel_area >= 0.95
                {
                    best_inside = Some((hwnd, *w));
                }
            }
        }
        best_inside.map(|(hwnd, w)| (hwnd, w, false))
    }

    pub fn text_box(&self, i: usize) -> Option<Rect4> {
        let s = self.strokes.get(i)?;
        let (w, h) = s.text_size?;
        let (x, y) = *s.points.first()?;
        Some((x, y, x + w, y + h))
    }

    pub fn text_at(&self, x: f64, y: f64) -> Option<usize> {
        self.sel?;
        (0..self.strokes.len()).rev().find(|i| {
            self.text_box(*i)
                .map(|(x0, y0, x1, y1)| x >= x0 && x <= x1 && y >= y0 && y <= y1)
                .unwrap_or(false)
        })
    }

    pub fn commit(&mut self, stroke: Stroke) {
        self.strokes.push(stroke);
        self.redo.clear();
    }

    pub fn undo(&mut self) -> bool {
        self.text_sel = None;
        match self.strokes.pop() {
            Some(s) => {
                self.redo.push(s);
                self.recount();
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        self.text_sel = None;
        match self.redo.pop() {
            Some(s) => {
                self.strokes.push(s);
                self.recount();
                true
            }
            None => false,
        }
    }

    fn recount(&mut self) {
        self.next_number = self
            .strokes
            .iter()
            .filter_map(|x| x.number)
            .max()
            .unwrap_or(0)
            + 1;
    }

    pub fn clear_all(&mut self) {
        self.sel = None;
        self.strokes.clear();
        self.redo.clear();
        self.active = None;
        self.hover = None;
        self.text_sel = None;
        self.next_number = 1;
    }
}

/// 每个渲染目标（窗口或 WIC 离屏画布）上的马赛克位图缓存查找
pub type MosaicBitmapLookup<'a> = &'a mut dyn FnMut(usize, &mut WinOutput) -> Option<(ID2D1Bitmap, (f64, f64), f64)>;

/// 用 Direct2D 绘制一笔标注（全局物理像素坐标，实时浮层和 WIC 导出共用）
pub fn draw_stroke(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    outs: &mut [WinOutput],
    s: &Stroke,
    lookup_mosaic: &mut dyn FnMut(usize, &mut WinOutput) -> Option<(ID2D1Bitmap, (f64, f64), f64)>,
) {
    let sc = s.scale.max(0.5);
    let w = (s.width * sc) as f32;
    match s.tool {
        Tool::Brush | Tool::Highlighter => {
            if s.points.is_empty() {
                return;
            }
            let highlighter = s.tool == Tool::Highlighter;
            let stroke_w = if highlighter { w * 3.5 } else { w };
            let alpha = if highlighter { 0.32 } else { 1.0 };
            let Some(b) = brush(rt, s.color, alpha) else {
                return;
            };
            if s.points.len() == 1 {
                let p = s.points[0];
                let ell = D2D1_ELLIPSE {
                    point: Vector2 {
                        X: p.0 as f32,
                        Y: p.1 as f32,
                    },
                    radiusX: stroke_w / 2.0,
                    radiusY: stroke_w / 2.0,
                };
                unsafe { rt.FillEllipse(&ell, &b) };
                return;
            }
            if let Ok(geo) = unsafe { d2d.factory.CreatePathGeometry() } {
                if let Ok(sink) = unsafe { geo.Open() } {
                    unsafe {
                        let p0 = s.points[0];
                        sink.BeginFigure(
                            Vector2 {
                                X: p0.0 as f32,
                                Y: p0.1 as f32,
                            },
                            D2D1_FIGURE_BEGIN_HOLLOW,
                        );
                        for p in &s.points[1..] {
                            sink.AddLine(Vector2 {
                                X: p.0 as f32,
                                Y: p.1 as f32,
                            });
                        }
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        rt.DrawGeometry(&geo, &b, stroke_w, &d2d.round_stroke);
                    }
                }
            }
        }
        Tool::Line | Tool::Arrow | Tool::Rect | Tool::Ellipse | Tool::Mosaic | Tool::Crop => {
            if s.points.len() < 2 {
                return;
            }
            let (x0, y0) = s.points[0];
            let (x1, y1) = s.points[1];
            match s.tool {
                Tool::Mosaic => {
                    let want = (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
                    for (idx, out) in outs.iter_mut().enumerate() {
                        if let Some(r) = intersect(want, out.rect()) {
                            if let Some((bmp, grid_origin, block_px)) = lookup_mosaic(idx, out) {
                                let bmp_sz = unsafe { bmp.GetSize() };
                                let dest_rect = rect_f(r.0, r.1, r.2, r.3);
                                let src_rect = rect_f(
                                    (r.0 - grid_origin.0) / block_px,
                                    (r.1 - grid_origin.1) / block_px,
                                    ((r.2 - grid_origin.0) / block_px).min(f64::from(bmp_sz.width)),
                                    ((r.3 - grid_origin.1) / block_px).min(f64::from(bmp_sz.height)),
                                );
                                unsafe {
                                    rt.DrawBitmap(
                                        &bmp,
                                        Some(&dest_rect),
                                        1.0,
                                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                                        Some(&src_rect),
                                    );
                                }
                            }
                        }
                    }
                }
                Tool::Crop => {
                    if let Some(b) = brush(rt, s.color, 0.9) {
                        let r = rect_f(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
                        unsafe {
                            rt.DrawRectangle(&r, &b, (1.5 * sc) as f32, &d2d.dash_crop);
                        }
                    }
                }
                Tool::Line => {
                    if let Some(b) = brush(rt, s.color, 1.0) {
                        unsafe {
                            rt.DrawLine(
                                Vector2 {
                                    X: x0 as f32,
                                    Y: y0 as f32,
                                },
                                Vector2 {
                                    X: x1 as f32,
                                    Y: y1 as f32,
                                },
                                &b,
                                w,
                                &d2d.round_stroke,
                            );
                        }
                    }
                }
                Tool::Arrow => {
                    if let Some(b) = brush(rt, s.color, 1.0) {
                        let angle = (y1 - y0).atan2(x1 - x0);
                        let head = (s.width * 4.0).max(11.0) * sc;
                        let cut = head * 0.55;
                        let sx = x1 - cut * angle.cos();
                        let sy = y1 - cut * angle.sin();
                        unsafe {
                            rt.DrawLine(
                                Vector2 {
                                    X: x0 as f32,
                                    Y: y0 as f32,
                                },
                                Vector2 {
                                    X: sx as f32,
                                    Y: sy as f32,
                                },
                                &b,
                                w,
                                &d2d.round_stroke,
                            );
                        }
                        let spread = 0.42;
                        if let Ok(geo) = unsafe { d2d.factory.CreatePathGeometry() } {
                            if let Ok(sink) = unsafe { geo.Open() } {
                                unsafe {
                                    sink.BeginFigure(
                                        Vector2 {
                                            X: x1 as f32,
                                            Y: y1 as f32,
                                        },
                                        D2D1_FIGURE_BEGIN_FILLED,
                                    );
                                    sink.AddLine(Vector2 {
                                        X: (x1 - head * (angle - spread).cos()) as f32,
                                        Y: (y1 - head * (angle - spread).sin()) as f32,
                                    });
                                    sink.AddLine(Vector2 {
                                        X: (x1 - head * 0.62 * angle.cos()) as f32,
                                        Y: (y1 - head * 0.62 * angle.sin()) as f32,
                                    });
                                    sink.AddLine(Vector2 {
                                        X: (x1 - head * (angle + spread).cos()) as f32,
                                        Y: (y1 - head * (angle + spread).sin()) as f32,
                                    });
                                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                                    let _ = sink.Close();
                                    rt.FillGeometry(&geo, &b, None);
                                }
                            }
                        }
                    }
                }
                Tool::Rect => {
                    if let Some(b) = brush(rt, s.color, 1.0) {
                        let r = rect_f(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
                        unsafe {
                            rt.DrawRectangle(&r, &b, w, &d2d.round_stroke);
                        }
                    }
                }
                Tool::Ellipse => {
                    if let Some(b) = brush(rt, s.color, 1.0) {
                        let ell = D2D1_ELLIPSE {
                            point: Vector2 {
                                X: ((x0 + x1) / 2.0) as f32,
                                Y: ((y0 + y1) / 2.0) as f32,
                            },
                            radiusX: ((x1 - x0).abs() / 2.0) as f32,
                            radiusY: ((y1 - y0).abs() / 2.0) as f32,
                        };
                        unsafe {
                            rt.DrawEllipse(&ell, &b, w, &d2d.round_stroke);
                        }
                    }
                }
                _ => {}
            }
        }
        Tool::Text => {
            if let (Some(text), Some(&(x, y))) = (s.text.as_ref(), s.points.first()) {
                let px = (text_px(s.width) * sc) as f32;
                if let (Some(layout), Some(b)) = (
                    d2d.make_layout(text, px, true, 8192.0, 4096.0),
                    brush(rt, s.color, 1.0),
                ) {
                    unsafe {
                        rt.DrawTextLayout(
                            Vector2 {
                                X: x as f32,
                                Y: y as f32,
                            },
                            &layout,
                            &b,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        );
                    }
                }
            }
        }
        Tool::Number => {
            let n = s.number.unwrap_or(1);
            let radius = ((s.width * 2.6).max(9.0) * sc) as f32;
            let (x, y) = s.points[0];
            if let (Some(bg), Some(fg)) = (brush(rt, s.color, 1.0), brush(rt, (1.0, 1.0, 1.0), 1.0)) {
                let ell = D2D1_ELLIPSE {
                    point: Vector2 {
                        X: x as f32,
                        Y: y as f32,
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                unsafe { rt.FillEllipse(&ell, &bg) };
                let label = n.to_string();
                if let Some(layout) = d2d.make_layout(&label, radius * 1.35, true, 512.0, 512.0) {
                    let mut m = DWRITE_TEXT_METRICS::default();
                    if unsafe { layout.GetMetrics(&mut m) }.is_ok() {
                        unsafe {
                            rt.DrawTextLayout(
                                Vector2 {
                                    X: x as f32 - m.width / 2.0,
                                    Y: y as f32 - m.height / 2.0,
                                },
                                &layout,
                                &fg,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                            );
                        }
                    }
                }
            }
        }
        Tool::Select => {}
    }
}

/// 在给定矩形内绘制工具图标（复刻 src/icons.rs 全部 11 个矢量图标）
pub fn draw_tool_icon(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    tool: Tool,
    rect: Rect4,
    fg_color: (f64, f64, f64),
) {
    let w = rect.2 - rect.0;
    let h = rect.3 - rect.1;
    let s = w.min(h) * 0.72;
    let ox = rect.0 + (w - s) / 2.0;
    let oy = rect.1 + (h - s) / 2.0;
    let u = s / 16.0;
    let px = |vx: f64, vy: f64| Vector2 {
        X: (ox + vx * u) as f32,
        Y: (oy + vy * u) as f32,
    };
    let lw = (1.6 * u) as f32;
    let Some(fg) = brush(rt, fg_color, 1.0) else {
        return;
    };

    match tool {
        Tool::Select => {
            fill_poly(
                rt,
                d2d,
                &fg,
                &[
                    px(4.6, 2.4),
                    px(4.6, 13.0),
                    px(7.4, 9.9),
                    px(9.2, 13.8),
                    px(11.1, 12.9),
                    px(9.3, 9.2),
                    px(12.8, 8.8),
                ],
            );
        }
        Tool::Brush => {
            unsafe {
                rt.DrawLine(px(12.6, 3.4), px(7.0, 9.0), &fg, (2.4 * u) as f32, &d2d.round_stroke);
            }
            fill_poly(rt, d2d, &fg, &[px(7.4, 9.4), px(2.8, 13.4), px(6.6, 11.0)]);
        }
        Tool::Highlighter => {
            if let Some(dim) = brush(rt, fg_color, 0.32) {
                unsafe {
                    rt.DrawLine(px(4.6, 11.4), px(10.6, 5.4), &dim, (5.0 * u) as f32, &d2d.round_stroke);
                }
            }
            unsafe {
                rt.DrawLine(px(12.8, 3.2), px(10.6, 5.4), &fg, (1.8 * u) as f32, &d2d.round_stroke);
            }
        }
        Tool::Line => unsafe {
            rt.DrawLine(px(3.6, 12.4), px(12.4, 3.6), &fg, lw, &d2d.round_stroke);
        },
        Tool::Arrow => {
            unsafe {
                rt.DrawLine(px(3.6, 12.4), px(12.4, 3.6), &fg, lw, &d2d.round_stroke);
            }
            fill_poly(rt, d2d, &fg, &[px(13.0, 3.0), px(7.4, 4.6), px(11.4, 8.6)]);
        }
        Tool::Rect => unsafe {
            let r = rect_f(ox + 2.8 * u, oy + 4.6 * u, ox + 13.2 * u, oy + 11.4 * u);
            rt.DrawRectangle(&r, &fg, lw, &d2d.round_stroke);
        },
        Tool::Ellipse => unsafe {
            let ell = D2D1_ELLIPSE {
                point: px(8.0, 8.0),
                radiusX: (5.2 * u) as f32,
                radiusY: (3.5 * u) as f32,
            };
            rt.DrawEllipse(&ell, &fg, lw, &d2d.round_stroke);
        },
        Tool::Text => unsafe {
            let sw = (1.8 * u) as f32;
            rt.DrawLine(px(3.4, 4.0), px(12.6, 4.0), &fg, sw, &d2d.round_stroke);
            rt.DrawLine(px(8.0, 4.0), px(8.0, 12.8), &fg, sw, &d2d.round_stroke);
        },
        Tool::Number => unsafe {
            let ell = D2D1_ELLIPSE {
                point: px(8.0, 8.0),
                radiusX: (5.6 * u) as f32,
                radiusY: (5.6 * u) as f32,
            };
            rt.DrawEllipse(&ell, &fg, (1.5 * u) as f32, &d2d.round_stroke);
            let sw = (1.7 * u) as f32;
            rt.DrawLine(px(6.6, 6.6), px(8.2, 5.4), &fg, sw, &d2d.round_stroke);
            rt.DrawLine(px(8.2, 5.4), px(8.2, 11.2), &fg, sw, &d2d.round_stroke);
        },
        Tool::Mosaic => unsafe {
            for (x, y) in [(2.4, 2.4), (9.2, 2.4), (5.8, 5.8), (2.4, 9.2), (9.2, 9.2)] {
                let r = rect_f(ox + x * u, oy + y * u, ox + (x + 4.0) * u, oy + (y + 4.0) * u);
                rt.FillRectangle(&r, &fg);
            }
        },
        Tool::Crop => unsafe {
            let sw = (1.5 * u) as f32;
            rt.DrawLine(px(5.8, 2.4), px(5.8, 10.2), &fg, sw, &d2d.round_stroke);
            rt.DrawLine(px(5.8, 10.2), px(13.6, 10.2), &fg, sw, &d2d.round_stroke);
            rt.DrawLine(px(2.4, 5.8), px(10.2, 5.8), &fg, sw, &d2d.round_stroke);
            rt.DrawLine(px(10.2, 5.8), px(10.2, 13.6), &fg, sw, &d2d.round_stroke);
        },
    }
}

fn fill_poly(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    brush: &ID2D1SolidColorBrush,
    pts: &[Vector2],
) {
    if pts.len() < 3 {
        return;
    }
    if let Ok(geo) = unsafe { d2d.factory.CreatePathGeometry() } {
        if let Ok(sink) = unsafe { geo.Open() } {
            unsafe {
                sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
                for p in &pts[1..] {
                    sink.AddLine(*p);
                }
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                let _ = sink.Close();
                rt.FillGeometry(&geo, brush, None);
            }
        }
    }
}

/// 录屏选区模式的工具条附加信息
#[derive(Clone, Copy)]
pub struct RecordUiOverlay<'a> {
    pub spec: &'a str,
    /// Some(true)=跟随窗口开启，Some(false)=固定区域，None=无绑定窗口
    pub follow_window: Option<bool>,
}

/// 绘制整块显示器浮层（屏幕底图 + 压暗/亮洞 + 悬停窗口 + 标注 + 就地文字 + 选区边框/手柄/尺寸徽标 + 工具条/调色板）
#[allow(clippy::too_many_arguments)]
pub fn paint_monitor(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    screen_bmp: &ID2D1Bitmap,
    doc: &mut WinDoc,
    out_idx: usize,
    text_edit: Option<&TextEditState>,
    toolbar: Option<&ToolbarLayout>,
    hovered_ui: Option<UiHit>,
    show_hint: bool,
    record_ui: Option<RecordUiOverlay<'_>>,
    lookup_mosaic: &mut dyn FnMut(usize, &mut WinOutput) -> Option<(ID2D1Bitmap, (f64, f64), f64)>,
) {
    let (origin, size, scale, out_rect) = {
        let o = &doc.outs[out_idx];
        (o.origin, o.size, o.dpi_scale, o.rect())
    };
    let sel = doc.sel.map(|s| s.normalized());
    let hover = doc.hover.map(|r| (r.x0, r.y0, r.x1, r.y1));
    let owner = doc.sel_output() == Some(out_idx);
    let accent = doc.accent;

    unsafe {
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        rt.SetTransform(&Matrix3x2::identity());
        // 1. 屏幕原图（1:1 物理像素）
        let full_local = rect_f(0.0, 0.0, size.0, size.1);
        rt.DrawBitmap(
            screen_bmp,
            Some(&full_local),
            1.0,
            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            None,
        );

        // 2. 选区外压暗（悬停窗口时亮洞跟随悬停窗口，选区时亮洞跟随选区）
        let live = sel.or(hover);
        if let Some(dim_b) = brush(rt, (0.0, 0.0, 0.0), DIM) {
            match live.and_then(|r| intersect(r, out_rect)) {
                Some(h) => {
                    let hx0 = h.0 - origin.0;
                    let hy0 = h.1 - origin.1;
                    let hx1 = h.2 - origin.0;
                    let hy1 = h.3 - origin.1;
                    if hy0 > 0.0 {
                        rt.FillRectangle(&rect_f(0.0, 0.0, size.0, hy0), &dim_b);
                    }
                    if hy1 < size.1 {
                        rt.FillRectangle(&rect_f(0.0, hy1, size.0, size.1), &dim_b);
                    }
                    if hx0 > 0.0 {
                        rt.FillRectangle(&rect_f(0.0, hy0, hx0, hy1), &dim_b);
                    }
                    if hx1 < size.0 {
                        rt.FillRectangle(&rect_f(hx1, hy0, size.0, hy1), &dim_b);
                    }
                }
                None => {
                    rt.FillRectangle(&full_local, &dim_b);
                }
            }
        }
    }

    // 切到全局物理像素坐标系
    unsafe {
        rt.SetTransform(&Matrix3x2::translation(
            (-origin.0) as f32,
            (-origin.1) as f32,
        ));
    }

    if let Some((x0, y0, x1, y1)) = sel {
        // 3. 选区内部标注
        let clip_rect = rect_f(x0, y0, x1, y1);
        unsafe {
            rt.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        let strokes_len = doc.strokes.len();
        for i in 0..strokes_len {
            let s = doc.strokes[i].clone();
            draw_stroke(rt, d2d, &mut doc.outs, &s, lookup_mosaic);
        }
        if let Some(active) = doc.active.clone() {
            draw_stroke(rt, d2d, &mut doc.outs, &active, lookup_mosaic);
        }
        if let Some(te) = text_edit.filter(|t| t.win_idx == out_idx) {
            draw_inline_text_edit(rt, d2d, te, doc.color, doc.width, scale, accent);
        }
        unsafe {
            rt.PopAxisAlignedClip();
        }

        // 4. 选区边框 + 8 手柄 + 选中文字虚线框
        draw_sel_border_and_handles(
            rt,
            (x0, y0, x1, y1),
            doc.tool == Tool::Select,
            scale,
            accent,
        );
        if let Some(ts) = doc.text_sel.and_then(|i| doc.text_box(i)) {
            draw_dashed_frame(rt, d2d, ts, scale, accent);
        }
    } else if let Some(h) = hover.filter(|h| intersect(*h, out_rect).is_some()) {
        // 悬停窗口/整屏高亮框（向内缩半个线宽，贴屏边缘时四边完整可见）
        if let Some(b) = brush(rt, accent, 0.95) {
            let lw = 2.0 * scale;
            let half = lw / 2.0;
            let r = if h.2 - h.0 > lw && h.3 - h.1 > lw {
                rect_f(h.0 + half, h.1 + half, h.2 - half, h.3 - half)
            } else {
                rect_f(h.0, h.1, h.2, h.3)
            };
            unsafe {
                rt.DrawRectangle(&r, &b, lw as f32, &d2d.round_stroke);
            }
        }
    }

    // 切回本屏局部坐标系绘制 HUD（尺寸徽标、提示、工具条、调色板）
    unsafe {
        rt.SetTransform(&Matrix3x2::identity());
    }

    if let (Some(s), true) = (sel, owner) {
        let local_sel = (
            s.0 - origin.0,
            s.1 - origin.1,
            s.2 - origin.0,
            s.3 - origin.1,
        );
        draw_badge(rt, d2d, local_sel, size, scale);
    }

    if sel.is_none() && show_hint {
        draw_hint(rt, d2d, size, scale, record_ui.is_some());
    }

    if let Some(tb) = toolbar {
        draw_toolbar(rt, d2d, tb, doc, hovered_ui, accent, record_ui);
    }
}

fn draw_inline_text_edit(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    te: &TextEditState,
    color: (f64, f64, f64),
    width: f64,
    scale: f64,
    accent: (f64, f64, f64),
) {
    let px = (text_px(width) * scale) as f32;
    let (full, comp_start, comp_len, caret_pos) = te.display_parts();
    let (x, y) = te.pos;
    let sample = if full.is_empty() { " " } else { full.as_str() };
    let Some(layout) = d2d.make_layout(sample, px, true, 8192.0, 4096.0) else {
        return;
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_err() {
        return;
    }
    let tw = if full.is_empty() {
        f64::from(px) * 0.6
    } else {
        f64::from(m.widthIncludingTrailingWhitespace).max(f64::from(px) * 0.5)
    };
    let th = f64::from(m.height).max(f64::from(px));

    if !full.is_empty() {
        if comp_len > 0 {
            unsafe {
                let _ = layout.SetUnderline(
                    true,
                    DWRITE_TEXT_RANGE {
                        startPosition: comp_start as u32,
                        length: comp_len as u32,
                    },
                );
            }
        }
        if let Some(b) = brush(rt, color, 1.0) {
            unsafe {
                rt.DrawTextLayout(
                    Vector2 {
                        X: x as f32,
                        Y: y as f32,
                    },
                    &layout,
                    &b,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
    }

    draw_dashed_frame(rt, d2d, (x, y, x + tw, y + th), scale, accent);

    if te.blink_on {
        let mut cx = 0.0f32;
        let mut cy = 0.0f32;
        let mut htm = DWRITE_HIT_TEST_METRICS::default();
        if !full.is_empty()
            && unsafe { layout.HitTestTextPosition(caret_pos as u32, false, &mut cx, &mut cy, &mut htm) }
                .is_ok()
        {
            let ch = htm.height.max(px);
            if let Some(b) = brush(rt, accent, 1.0) {
                unsafe {
                    rt.DrawLine(
                        Vector2 {
                            X: x as f32 + cx,
                            Y: y as f32 + cy,
                        },
                        Vector2 {
                            X: x as f32 + cx,
                            Y: y as f32 + cy + ch,
                        },
                        &b,
                        (1.8 * scale) as f32,
                        None,
                    );
                }
            }
        } else if let Some(b) = brush(rt, accent, 1.0) {
            unsafe {
                rt.DrawLine(
                    Vector2 {
                        X: x as f32,
                        Y: y as f32,
                    },
                    Vector2 {
                        X: x as f32,
                        Y: y as f32 + px,
                    },
                    &b,
                    (1.8 * scale) as f32,
                    None,
                );
            }
        }
    }
}

fn draw_dashed_frame(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    r: Rect4,
    scale: f64,
    accent: (f64, f64, f64),
) {
    let pad = 3.0 * scale;
    if let Some(b) = brush(rt, accent, 0.9) {
        unsafe {
            rt.DrawRectangle(
                &rect_f(r.0 - pad, r.1 - pad, r.2 + pad, r.3 + pad),
                &b,
                (1.0 * scale) as f32,
                &d2d.dash_text,
            );
        }
    }
}

fn draw_sel_border_and_handles(
    rt: &ID2D1RenderTarget,
    r: Rect4,
    handles: bool,
    scale: f64,
    accent: (f64, f64, f64),
) {
    let (x0, y0, x1, y1) = r;
    let lw = (1.2 * scale).max(1.0) as f32;
    if let Some(b) = brush(rt, (0.0, 0.0, 0.0), 0.55) {
        unsafe {
            rt.DrawRectangle(&rect_f(x0 - 0.5, y0 - 0.5, x1 + 0.5, y1 + 0.5), &b, lw, None);
        }
    }
    if let Some(b) = brush(rt, accent, 1.0) {
        unsafe {
            rt.DrawRectangle(&rect_f(x0 + 0.5, y0 + 0.5, x1 - 0.5, y1 - 0.5), &b, lw, None);
        }
        if handles {
            let hs = HANDLE * scale;
            let border = brush(rt, (0.1, 0.08, 0.07), 1.0);
            for (hx, hy) in handle_points(r) {
                let hr = rect_f(hx - hs / 2.0, hy - hs / 2.0, hx + hs / 2.0, hy + hs / 2.0);
                unsafe {
                    rt.FillRectangle(&hr, &b);
                    if let Some(ref bb) = border {
                        rt.DrawRectangle(&hr, bb, (1.0 * scale).max(1.0) as f32, None);
                    }
                }
            }
        }
    }
}

fn draw_badge(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    r: Rect4,
    size: (f64, f64),
    scale: f64,
) {
    let (x0, y0, x1, y1) = r;
    let wpx = (x1 - x0).round() as i64;
    let hpx = (y1 - y0).round() as i64;
    let label = format!("{wpx} × {hpx}");
    let Some(layout) = d2d.make_layout(&label, (13.0 * scale) as f32, false, 1024.0, 256.0) else {
        return;
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_err() {
        return;
    }
    let pad_x = 6.0 * scale;
    let pad_y = 3.0 * scale;
    let bw = f64::from(m.width) + pad_x * 2.0;
    let bh = f64::from(m.height) + pad_y * 2.0;
    let margin = 2.0 * scale;
    let gap = 6.0 * scale;
    let bx = x0.clamp(margin, (size.0 - bw - margin).max(margin));
    let by = if y0 - bh - gap >= margin {
        y0 - bh - gap
    } else if y1 + gap + bh <= size.1 - margin {
        y1 + gap
    } else {
        (y0 + gap).clamp(margin, (size.1 - bh - margin).max(margin))
    };

    if let (Some(bg), Some(fg)) = (
        brush(rt, (0.08, 0.06, 0.05), 0.82),
        brush(rt, (0.96, 0.93, 0.91), 1.0),
    ) {
        let rr = D2D1_ROUNDED_RECT {
            rect: rect_f(bx, by, bx + bw, by + bh),
            radiusX: (5.0 * scale) as f32,
            radiusY: (5.0 * scale) as f32,
        };
        unsafe {
            rt.FillRoundedRectangle(&rr, &bg);
            rt.DrawTextLayout(
                Vector2 {
                    X: (bx + pad_x) as f32,
                    Y: (by + pad_y) as f32,
                },
                &layout,
                &fg,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    }
}

fn draw_hint(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    size: (f64, f64),
    scale: f64,
    record_mode: bool,
) {
    let text = if record_mode {
        "拖动框选录制区域 · 单击窗口或桌面选区 · Enter 全屏录制 · Esc 取消"
    } else {
        "拖动框选或点选窗口 · 回车/双击复制 · Ctrl+S 保存 · Esc 退出"
    };
    let Some(layout) = d2d.make_layout(text, (13.0 * scale) as f32, false, size.0 as f32, 200.0) else {
        return;
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_err() {
        return;
    }
    let px = 14.0 * scale;
    let py = 6.0 * scale;
    let w = f64::from(m.width) + px * 2.0;
    let h = f64::from(m.height) + py * 2.0;
    let x = (size.0 - w) / 2.0;
    let y = if record_mode {
        (36.0 * scale).max(8.0 * scale)
    } else {
        (size.1 - 48.0 * scale - h).max(8.0 * scale)
    };
    if let (Some(bg), Some(fg)) = (
        brush(rt, (0.094, 0.075, 0.063), 0.84),
        brush(rt, (0.933, 0.886, 0.863), 1.0),
    ) {
        let rr = D2D1_ROUNDED_RECT {
            rect: rect_f(x, y, x + w, y + h),
            radiusX: (10.0 * scale) as f32,
            radiusY: (10.0 * scale) as f32,
        };
        unsafe {
            rt.FillRoundedRectangle(&rr, &bg);
            rt.DrawTextLayout(
                Vector2 {
                    X: (x + px) as f32,
                    Y: (y + py) as f32,
                },
                &layout,
                &fg,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    }
}

fn lighten(c: (f64, f64, f64)) -> (f64, f64, f64) {
    (
        (c.0 + (1.0 - c.0) * 0.35).min(1.0),
        (c.1 + (1.0 - c.1) * 0.35).min(1.0),
        (c.2 + (1.0 - c.2) * 0.35).min(1.0),
    )
}

fn draw_toolbar(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    tb: &ToolbarLayout,
    doc: &WinDoc,
    hovered: Option<UiHit>,
    accent: (f64, f64, f64),
    record_ui: Option<RecordUiOverlay<'_>>,
) {
    let s = tb.scale;
    let bg_color = (24.0 / 255.0, 19.0 / 255.0, 16.0 / 255.0);
    let fg_color = (0.933, 0.886, 0.863);
    let light_accent = lighten(accent);

    // 阴影 + 主背景
    if let (Some(shadow), Some(bg), Some(border)) = (
        brush(rt, (0.0, 0.0, 0.0), 0.36),
        brush(rt, bg_color, 0.94),
        brush(rt, accent, 0.32),
    ) {
        let sh_rr = D2D1_ROUNDED_RECT {
            rect: rect_f(
                tb.bar_rect.0,
                tb.bar_rect.1 + 4.0 * s,
                tb.bar_rect.2,
                tb.bar_rect.3 + 6.0 * s,
            ),
            radiusX: (13.0 * s) as f32,
            radiusY: (13.0 * s) as f32,
        };
        let rr = D2D1_ROUNDED_RECT {
            rect: rect_f(tb.bar_rect.0, tb.bar_rect.1, tb.bar_rect.2, tb.bar_rect.3),
            radiusX: (13.0 * s) as f32,
            radiusY: (13.0 * s) as f32,
        };
        unsafe {
            rt.FillRoundedRectangle(&sh_rr, &shadow);
            rt.FillRoundedRectangle(&rr, &bg);
            rt.DrawRoundedRectangle(&rr, &border, (1.0 * s).max(1.0) as f32, None);
        }
    }

    // 工具条按钮
    for item in &tb.items {
        let r = item.rect;
        let is_hover = hovered == Some(item.hit);
        let is_checked = matches!(item.hit, UiHit::Tool(t) if t == doc.tool);
        if is_checked {
            if let Some(b) = brush(rt, accent, 0.30) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: rect_f(r.0, r.1, r.2, r.3),
                    radiusX: (7.0 * s) as f32,
                    radiusY: (7.0 * s) as f32,
                };
                unsafe { rt.FillRoundedRectangle(&rr, &b) };
            }
        } else if is_hover
            && !matches!(
                item.hit,
                UiHit::WidthValue | UiHit::RecordSpec | UiHit::RecordStart | UiHit::RecordFollow
            )
        {
            if let Some(b) = brush(rt, accent, 0.16) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: rect_f(r.0, r.1, r.2, r.3),
                    radiusX: (7.0 * s) as f32,
                    radiusY: (7.0 * s) as f32,
                };
                unsafe { rt.FillRoundedRectangle(&rr, &b) };
            }
        }

        match item.hit {
            UiHit::Grip => {
                if let Some(b) = brush(rt, light_accent, 0.55) {
                    let cx = (r.0 + r.2) / 2.0;
                    let cy = (r.1 + r.3) / 2.0;
                    for dy in [-5.0 * s, 0.0, 5.0 * s] {
                        for dx in [-2.5 * s, 2.5 * s] {
                            let ell = D2D1_ELLIPSE {
                                point: Vector2 {
                                    X: (cx + dx) as f32,
                                    Y: (cy + dy) as f32,
                                },
                                radiusX: (1.2 * s) as f32,
                                radiusY: (1.2 * s) as f32,
                            };
                            unsafe { rt.FillEllipse(&ell, &b) };
                        }
                    }
                }
            }
            UiHit::Tool(tool) => {
                let icon_color = if is_checked { light_accent } else { fg_color };
                draw_tool_icon(rt, d2d, tool, r, icon_color);
            }
            UiHit::ColorDot => {
                if let Some(b) = brush(rt, doc.color, 1.0) {
                    let ell = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: ((r.0 + r.2) / 2.0) as f32,
                            Y: ((r.1 + r.3) / 2.0) as f32,
                        },
                        radiusX: (7.0 * s) as f32,
                        radiusY: (7.0 * s) as f32,
                    };
                    unsafe { rt.FillEllipse(&ell, &b) };
                    if let Some(ring) = brush(rt, (1.0, 1.0, 1.0), 0.28) {
                        unsafe { rt.DrawEllipse(&ell, &ring, (1.0 * s) as f32, None) };
                    }
                }
            }
            UiHit::WidthMinus => draw_centered_text(rt, d2d, "−", r, 13.0 * s, fg_color),
            UiHit::WidthValue => {
                let txt = format!("{}", doc.width.round() as i32);
                draw_centered_text(rt, d2d, &txt, r, 12.0 * s, fg_color);
            }
            UiHit::WidthPlus => draw_centered_text(rt, d2d, "+", r, 13.0 * s, fg_color),
            UiHit::Undo => draw_centered_text(rt, d2d, "撤销", r, 12.0 * s, fg_color),
            UiHit::Redo => draw_centered_text(rt, d2d, "重做", r, 12.0 * s, fg_color),
            UiHit::Copy => draw_centered_text(rt, d2d, "复制", r, 12.0 * s, light_accent),
            UiHit::Save => draw_centered_text(rt, d2d, "保存", r, 12.0 * s, fg_color),
            UiHit::Cancel => draw_centered_text(rt, d2d, "取消", r, 12.0 * s, fg_color),
            UiHit::RecordSpec => {
                if let Some(rec) = record_ui {
                    let muted = (0.76, 0.72, 0.70);
                    draw_centered_text(rt, d2d, rec.spec, r, 11.5 * s, muted);
                }
            }
            UiHit::RecordFollow => {
                let on = record_ui.and_then(|u| u.follow_window).unwrap_or(false);
                let fill_alpha = if on {
                    if is_hover { 0.42 } else { 0.30 }
                } else if is_hover {
                    0.20
                } else {
                    0.08
                };
                let fill_col = if on { accent } else { (1.0, 1.0, 1.0) };
                if let Some(fb) = brush(rt, fill_col, fill_alpha) {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: rect_f(r.0, r.1, r.2, r.3),
                        radiusX: (7.0 * s) as f32,
                        radiusY: (7.0 * s) as f32,
                    };
                    unsafe { rt.FillRoundedRectangle(&rr, &fb) };
                }
                let text = if on { "跟随窗口" } else { "固定区域" };
                let tcol = if on { light_accent } else { fg_color };
                draw_centered_text(rt, d2d, text, r, 11.5 * s, tcol);
            }
            UiHit::RecordStart => {
                let rec_col = if is_hover {
                    (0.94, 0.30, 0.28)
                } else {
                    (0.89, 0.22, 0.21)
                };
                if let Some(rb) = brush(rt, rec_col, 1.0) {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: rect_f(r.0, r.1, r.2, r.3),
                        radiusX: (7.0 * s) as f32,
                        radiusY: (7.0 * s) as f32,
                    };
                    unsafe { rt.FillRoundedRectangle(&rr, &rb) };
                }
                if let Some(wb) = brush(rt, (1.0, 1.0, 1.0), 1.0) {
                    let dot = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: (r.0 + 13.0 * s) as f32,
                            Y: ((r.1 + r.3) / 2.0) as f32,
                        },
                        radiusX: (3.8 * s) as f32,
                        radiusY: (3.8 * s) as f32,
                    };
                    unsafe { rt.FillEllipse(&dot, &wb) };
                }
                let text_r = (r.0 + 18.0 * s, r.1, r.2 - 4.0 * s, r.3);
                draw_centered_text(rt, d2d, "开始录制", text_r, 12.0 * s, (1.0, 1.0, 1.0));
            }
            UiHit::RecordFull => draw_centered_text(rt, d2d, "全屏录制", r, 12.0 * s, fg_color),
            _ => {}
        }
    }

    // 第二行分隔线
    if let (Some(c), Some(w), Some(r), Some(sep)) = (
        tb.items.iter().find(|i| i.hit == UiHit::ColorDot),
        tb.items.iter().find(|i| i.hit == UiHit::WidthPlus),
        tb.items.iter().find(|i| i.hit == UiHit::Redo),
        brush(rt, (1.0, 1.0, 1.0), 0.14),
    ) {
        for x in [c.rect.2 + 3.0 * s, w.rect.2 + 3.0 * s, r.rect.2 + 3.0 * s] {
            unsafe {
                rt.DrawLine(
                    Vector2 {
                        X: x as f32,
                        Y: (c.rect.1 + 4.0 * s) as f32,
                    },
                    Vector2 {
                        X: x as f32,
                        Y: (c.rect.3 - 4.0 * s) as f32,
                    },
                    &sep,
                    (1.0 * s).max(1.0) as f32,
                    None,
                );
            }
        }
    }

    // 24 色调色板
    if let Some(pr) = tb.palette_rect {
        if let (Some(bg), Some(border)) = (brush(rt, bg_color, 0.96), brush(rt, accent, 0.32)) {
            let rr = D2D1_ROUNDED_RECT {
                rect: rect_f(pr.0, pr.1, pr.2, pr.3),
                radiusX: (11.0 * s) as f32,
                radiusY: (11.0 * s) as f32,
            };
            unsafe {
                rt.FillRoundedRectangle(&rr, &bg);
                rt.DrawRoundedRectangle(&rr, &border, (1.0 * s).max(1.0) as f32, None);
            }
        }
        for (sr, idx) in &tb.swatches {
            let c = PALETTE[*idx].0;
            let active = (c.0 - doc.color.0).abs() < 0.01
                && (c.1 - doc.color.1).abs() < 0.01
                && (c.2 - doc.color.2).abs() < 0.01;
            let is_hover = hovered == Some(UiHit::Swatch(*idx));
            if active || is_hover {
                if let Some(hb) = brush(rt, accent, if active { 0.35 } else { 0.2 }) {
                    let ell = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: ((sr.0 + sr.2) / 2.0) as f32,
                            Y: ((sr.1 + sr.3) / 2.0) as f32,
                        },
                        radiusX: ((sr.2 - sr.0) / 2.0) as f32,
                        radiusY: ((sr.3 - sr.1) / 2.0) as f32,
                    };
                    unsafe { rt.FillEllipse(&ell, &hb) };
                }
            }
            if let Some(sb) = brush(rt, c, 1.0) {
                let ell = D2D1_ELLIPSE {
                    point: Vector2 {
                        X: ((sr.0 + sr.2) / 2.0) as f32,
                        Y: ((sr.1 + sr.3) / 2.0) as f32,
                    },
                    radiusX: (6.5 * s) as f32,
                    radiusY: (6.5 * s) as f32,
                };
                unsafe { rt.FillEllipse(&ell, &sb) };
            }
            if active {
                if let Some(ring) = brush(rt, accent, 1.0) {
                    let ell = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: ((sr.0 + sr.2) / 2.0) as f32,
                            Y: ((sr.1 + sr.3) / 2.0) as f32,
                        },
                        radiusX: ((sr.2 - sr.0) / 2.0 - 1.0 * s) as f32,
                        radiusY: ((sr.3 - sr.1) / 2.0 - 1.0 * s) as f32,
                    };
                    unsafe { rt.DrawEllipse(&ell, &ring, (1.5 * s) as f32, None) };
                }
            }
        }
    }

    // 悬停 Tooltip
    if let Some(hit) = hovered {
        if let Some(tip) = tooltip_for(hit) {
            if let Some(anchor) = tb
                .items
                .iter()
                .find(|i| i.hit == hit)
                .map(|i| i.rect)
                .or_else(|| match hit {
                    UiHit::Swatch(idx) => tb.swatches.get(idx).map(|(r, _)| *r),
                    _ => None,
                })
            {
                draw_tooltip(rt, d2d, &tip, anchor, tb.bar_rect, s);
            }
        }
    }
}

fn draw_centered_text(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    text: &str,
    rect: Rect4,
    font_px: f64,
    color: (f64, f64, f64),
) {
    let Some(layout) = d2d.make_layout(text, font_px as f32, false, 256.0, 64.0) else {
        return;
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_err() {
        return;
    }
    let Some(fg) = brush(rt, color, 1.0) else {
        return;
    };
    let x = rect.0 + (rect.2 - rect.0 - f64::from(m.width)) / 2.0;
    let y = rect.1 + (rect.3 - rect.1 - f64::from(m.height)) / 2.0;
    unsafe {
        rt.DrawTextLayout(
            Vector2 {
                X: x as f32,
                Y: y as f32,
            },
            &layout,
            &fg,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
    }
}

fn draw_tooltip(
    rt: &ID2D1RenderTarget,
    d2d: &D2dResources,
    tip: &str,
    anchor: Rect4,
    bar_rect: Rect4,
    s: f64,
) {
    let Some(layout) = d2d.make_layout(tip, (11.5 * s) as f32, false, 320.0 * s as f32, 120.0 * s as f32) else {
        return;
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_err() {
        return;
    }
    let px = 8.0 * s;
    let py = 4.0 * s;
    let w = f64::from(m.width) + px * 2.0;
    let h = f64::from(m.height) + py * 2.0;
    let tx = anchor.0.max(4.0 * s);
    let ty = if bar_rect.1 - h - 6.0 * s >= 4.0 * s {
        anchor.1 - h - 6.0 * s
    } else {
        anchor.3 + 6.0 * s
    };
    if let (Some(bg), Some(fg), Some(border)) = (
        brush(rt, (0.11, 0.09, 0.08), 0.94),
        brush(rt, (0.95, 0.91, 0.88), 1.0),
        brush(rt, (1.0, 1.0, 1.0), 0.16),
    ) {
        let rr = D2D1_ROUNDED_RECT {
            rect: rect_f(tx, ty, tx + w, ty + h),
            radiusX: (6.0 * s) as f32,
            radiusY: (6.0 * s) as f32,
        };
        unsafe {
            rt.FillRoundedRectangle(&rr, &bg);
            rt.DrawRoundedRectangle(&rr, &border, (1.0 * s).max(1.0) as f32, None);
            rt.DrawTextLayout(
                Vector2 {
                    X: (tx + px) as f32,
                    Y: (ty + py) as f32,
                },
                &layout,
                &fg,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_doc(windows: Vec<(Rect, isize)>) -> WinDoc {
        let out = WinOutput {
            name: "DISPLAY1".into(),
            device_name: "\\\\.\\DISPLAY1".into(),
            origin: (0.0, 0.0),
            size: (1920.0, 1080.0),
            dpi_scale: 1.0,
            phys_bgra: Vec::new(),
            phys_w: 1920,
            phys_h: 1080,
            window_hwnds: windows.iter().map(|(_, h)| *h).collect(),
            windows: windows.into_iter().map(|(r, _)| r).collect(),
            mosaic_data: None,
        };
        WinDoc::new(vec![out], String::new(), (1.0, 0.72, 0.55))
    }

    #[test]
    fn infer_window_track_matches_full_and_sub_region() {
        let win = Rect {
            x0: 100.0,
            y0: 100.0,
            x1: 900.0,
            y1: 700.0,
        };
        let doc = make_doc(vec![(win, 0x1234)]);

        // 几乎贴合窗口 -> 整窗口跟随
        assert_eq!(
            doc.infer_window_track((102.0, 98.0, 898.0, 702.0)),
            Some((0x1234, win, true))
        );

        // 落在窗口内部 -> 子区域偏移跟随
        assert_eq!(
            doc.infer_window_track((200.0, 200.0, 500.0, 450.0)),
            Some((0x1234, win, false))
        );

        // 横跨窗口外 -> 固定区域
        assert_eq!(doc.infer_window_track((50.0, 200.0, 500.0, 450.0)), None);
    }

    #[test]
    fn infer_window_track_ignores_near_fullscreen_window_for_sub_region() {
        let full_win = Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 1920.0,
            y1: 1050.0,
        };
        let doc = make_doc(vec![(full_win, 0x5678)]);
        assert_eq!(doc.infer_window_track((200.0, 200.0, 600.0, 500.0)), None);
    }
}
