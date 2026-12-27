// 跨平台共用纯逻辑：工具、几何、调色板、颜色换算、PNG 编码、马赛克块平均与离线边缘检测
#![allow(dead_code)]

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Select,
    Brush,
    Highlighter,
    Line,
    Arrow,
    Rect,
    Ellipse,
    Text,
    Number,
    Mosaic,
    Crop,
}

impl Tool {
    pub const ALL: [Tool; 11] = [
        Tool::Select,
        Tool::Brush,
        Tool::Highlighter,
        Tool::Line,
        Tool::Arrow,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Text,
        Tool::Number,
        Tool::Mosaic,
        Tool::Crop,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tool::Select => "选择",
            Tool::Brush => "画笔",
            Tool::Highlighter => "高亮",
            Tool::Line => "直线",
            Tool::Arrow => "箭头",
            Tool::Rect => "矩形",
            Tool::Ellipse => "椭圆",
            Tool::Text => "文字",
            Tool::Number => "序号",
            Tool::Mosaic => "马赛克",
            Tool::Crop => "裁剪",
        }
    }

    pub fn tip(self) -> &'static str {
        match self {
            Tool::Select => "拖动选区边缘可缩放，拖动内部可移动",
            Tool::Brush => "自由绘制",
            Tool::Highlighter => "半透明粗笔",
            Tool::Line => "拖出一条直线",
            Tool::Arrow => "拖出一个箭头",
            Tool::Rect => "拖出一个矩形框",
            Tool::Ellipse => "拖出一个椭圆框",
            Tool::Text => "点击后输入文字",
            Tool::Number => "点击放置递增序号",
            Tool::Mosaic => "拖出区域并打码",
            Tool::Crop => "把选区裁剪成框出的范围",
        }
    }

    /// 边拖边记录轨迹的自由笔
    pub fn is_freehand(self) -> bool {
        matches!(self, Tool::Brush | Tool::Highlighter)
    }

    pub fn shortcut(self) -> char {
        match self {
            Tool::Select => 'v',
            Tool::Brush => 'b',
            Tool::Highlighter => 'h',
            Tool::Line => 'l',
            Tool::Arrow => 'a',
            Tool::Rect => 'r',
            Tool::Ellipse => 'e',
            Tool::Text => 't',
            Tool::Number => 'n',
            Tool::Mosaic => 'm',
            Tool::Crop => 'c',
        }
    }
}

#[derive(Clone, Debug)]
pub struct Stroke {
    pub tool: Tool,
    pub color: (f64, f64, f64),
    pub width: f64,
    /// 落笔所在显示器的 DPI 缩放比（Linux 逻辑坐标系为 1.0，Windows 物理像素坐标系为 dpi_scale）
    pub scale: f64,
    pub points: Vec<(f64, f64)>,
    pub text: Option<String>,
    pub number: Option<u32>,
    /// 文字排版后的尺寸
    pub text_size: Option<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Rect {
    pub fn width(&self) -> f64 {
        self.x1 - self.x0
    }
    pub fn height(&self) -> f64 {
        self.y1 - self.y0
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

/// 全局坐标下的矩形：左、上、右、下
pub type Rect4 = (f64, f64, f64, f64);

/// 两个矩形的交集，没有交集（或只贴边）时返回 None
pub fn intersect(a: Rect4, b: Rect4) -> Option<Rect4> {
    let r = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
    if r.2 > r.0 && r.3 > r.1 {
        Some(r)
    } else {
        None
    }
}

/// 两个矩形的并集
pub fn union(a: Rect4, b: Rect4) -> Rect4 {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

pub fn contains(r: Rect4, x: f64, y: f64) -> bool {
    x >= r.0 && x <= r.2 && y >= r.1 && y <= r.3
}

/// 选区几乎铺满整块屏幕
pub fn covers_most(r: Rect4, size: (f64, f64)) -> bool {
    let area = (r.2 - r.0) * (r.3 - r.1);
    area >= 0.98 * size.0 * size.1
}

/// 解析 "x,y,w,h"
pub fn parse_rect(spec: &str) -> Option<(f64, f64, f64, f64)> {
    let v: Vec<f64> = spec
        .split(',')
        .filter_map(|s| s.trim().parse::<f64>().ok())
        .collect();
    if v.len() != 4 {
        return None;
    }
    Some((v[0], v[1], v[2], v[3]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Selection {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Selection {
    pub fn normalized(&self) -> Rect4 {
        (
            self.x0.min(self.x1),
            self.y0.min(self.y1),
            self.x0.max(self.x1),
            self.y0.max(self.y1),
        )
    }
    pub fn width(&self) -> f64 {
        (self.x1 - self.x0).abs()
    }
    pub fn height(&self) -> f64 {
        (self.y1 - self.y0).abs()
    }
}

/// 默认标注颜色
pub const DEFAULT_COLOR: (f64, f64, f64) = (1.0, 0.32, 0.28);
/// 取不到系统强调色时的默认暖橙
pub const FALLBACK_ACCENT: (f64, f64, f64) = (1.0, 0.72, 0.55);
/// 选区外压暗强度
pub const DIM: f64 = 0.45;
/// 手柄边长（基准逻辑像素）
pub const HANDLE: f64 = 7.0;
/// 手柄命中半径（基准逻辑像素）
pub const HANDLE_HIT: f64 = 9.0;
/// 马赛克块尺寸（基准逻辑像素）
pub const MOSAIC_BLOCK: f64 = 12.0;

/// 24 色调色板
pub const PALETTE: [((f64, f64, f64), &str); 24] = [
    ((1.0, 1.0, 1.0), "#ffffff"),
    ((0.78, 0.78, 0.78), "#c8c8c8"),
    ((0.5, 0.5, 0.5), "#808080"),
    ((0.12, 0.12, 0.12), "#1f1f1f"),
    ((1.0, 0.32, 0.28), "#ff5247"),
    ((1.0, 0.54, 0.24), "#ff8a3d"),
    ((1.0, 0.78, 0.2), "#ffc733"),
    ((1.0, 0.91, 0.3), "#ffe94d"),
    ((0.71, 0.91, 0.29), "#b6e84a"),
    ((0.35, 0.85, 0.42), "#59d96b"),
    ((0.18, 0.75, 0.61), "#2fbf9b"),
    ((0.21, 0.79, 0.84), "#35c9d6"),
    ((0.32, 0.66, 1.0), "#52a8ff"),
    ((0.24, 0.42, 1.0), "#3d6bff"),
    ((0.42, 0.36, 1.0), "#6b5bff"),
    ((0.64, 0.36, 1.0), "#a35bff"),
    ((1.0, 0.36, 0.69), "#ff5bb0"),
    ((1.0, 0.3, 0.55), "#ff4d8d"),
    ((1.0, 0.48, 0.56), "#ff7a90"),
    ((0.66, 0.44, 0.29), "#a9714b"),
    ((0.88, 0.79, 0.65), "#e0c9a6"),
    ((0.66, 0.9, 0.81), "#a8e6cf"),
    ((0.82, 0.91, 1.0), "#d0e8ff"),
    ((1.0, 0.85, 0.75), "#ffd9c0"),
];

/// 八个手柄的中心点：四角 + 四边中点
pub fn handle_points(r: Rect4) -> [(f64, f64); 8] {
    let (x0, y0, x1, y1) = r;
    let cx = (x0 + x1) / 2.0;
    let cy = (y0 + y1) / 2.0;
    [
        (x0, y0),
        (cx, y0),
        (x1, y0),
        (x1, cy),
        (x1, y1),
        (cx, y1),
        (x0, y1),
        (x0, cy),
    ]
}

/// 手柄命中测试
pub fn handle_at(r: Rect4, x: f64, y: f64, hit_radius: f64) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (i, (hx, hy)) in handle_points(r).iter().enumerate() {
        let d = (x - hx).abs().max((y - hy).abs());
        if d <= hit_radius && best.map(|(_, bd)| d < bd).unwrap_or(true) {
            best = Some((i, d));
        }
    }
    best.map(|(i, _)| i)
}

/// 文字工具的字号：跟着线宽走
pub fn text_px(width: f64) -> f64 {
    (width * 5.0).max(13.0)
}

/// 0xRRGGBB → 0..1 的三元组
pub fn hex_rgb(hex: u32) -> (f64, f64, f64) {
    (
        f64::from((hex >> 16) & 0xff) / 255.0,
        f64::from((hex >> 8) & 0xff) / 255.0,
        f64::from(hex & 0xff) / 255.0,
    )
}

/// 0..1 三元组 → #rrggbb
pub fn rgb_hex(c: (f64, f64, f64)) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        (c.0 * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.1 * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.2 * 255.0).round().clamp(0.0, 255.0) as u8
    )
}

/// 避免文件重名覆盖（可指定扩展名，不带前导点）
pub fn unique_path_with_ext(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let ext = ext.trim_start_matches('.');
    let mut p = dir.join(format!("{stem}.{ext}"));
    let mut i = 2;
    while p.exists() {
        p = dir.join(format!("{stem}-{i}.{ext}"));
        i += 1;
    }
    p
}

/// 避免文件重名覆盖
pub fn unique_path(dir: &Path, base: &str) -> PathBuf {
    unique_path_with_ext(dir, base, "png")
}

/// BGRA8888 → RGBA8888
pub fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; bgra.len()];
    for (s, d) in bgra.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
    out
}

/// 从 RGBA 像素编码 PNG
pub fn encode_png_rgba(rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(rgba, w, h, image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("编码 PNG 失败: {e}"))?;
    Ok(out)
}

/// 把 RGBA 像素保存为 PNG 到指定路径
pub fn save_rgba_to_path(rgba: &[u8], w: u32, h: u32, path: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
    }
    let bytes = encode_png_rgba(rgba, w, h)?;
    std::fs::write(path, bytes).map_err(|e| format!("写入文件失败: {e}"))?;
    Ok(path.to_path_buf())
}

/// 把 RGBA 像素保存为 PNG 到目录（按传入时间戳命名，防重名）
pub fn save_rgba_png_with_stamp(
    rgba: &[u8],
    w: u32,
    h: u32,
    dir: &Path,
    stamp: &str,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败: {e}"))?;
    let path = unique_path(dir, stamp);
    let bytes = encode_png_rgba(rgba, w, h)?;
    std::fs::write(&path, bytes).map_err(|e| format!("写入文件失败: {e}"))?;
    Ok(path)
}

/// 按全局块网格对 BGRA 画面计算块平均小图，返回 (BGRA 块图, cols, rows, grid_origin)
pub fn build_mosaic_bgra(
    bgra: &[u8],
    pw: u32,
    ph: u32,
    origin: (f64, f64),
    size: (f64, f64),
    block_px: f64,
) -> Option<(Vec<u8>, u32, u32, (f64, f64))> {
    if pw == 0 || ph == 0 || block_px <= 0.0 {
        return None;
    }
    let stride = pw as usize * 4;
    if bgra.len() < stride * ph as usize {
        return None;
    }
    let gx0 = (origin.0 / block_px).floor() * block_px;
    let gy0 = (origin.1 / block_px).floor() * block_px;
    let cols = ((size.0 + (origin.0 - gx0)) / block_px).ceil() as usize;
    let rows = ((size.1 + (origin.1 - gy0)) / block_px).ceil() as usize;
    if cols == 0 || rows == 0 {
        return None;
    }
    let sx = pw as f64 / size.0.max(1.0);
    let sy = ph as f64 / size.1.max(1.0);
    let bw = pw as i32;
    let bh = ph as i32;

    let mut dst = vec![0u8; cols * rows * 4];
    for j in 0..rows {
        for i in 0..cols {
            let lx0 = gx0 + (i as f64) * block_px;
            let ly0 = gy0 + (j as f64) * block_px;
            let px0 = (((lx0 - origin.0) * sx).round().max(0.0) as i32).clamp(0, bw - 1);
            let py0 = (((ly0 - origin.1) * sy).round().max(0.0) as i32).clamp(0, bh - 1);
            let px1 = (((lx0 + block_px - origin.0) * sx).round() as i32)
                .clamp(px0 + 1, bw) as usize;
            let py1 = (((ly0 + block_px - origin.1) * sy).round() as i32)
                .clamp(py0 + 1, bh) as usize;
            let (mut rs, mut gs, mut bs, mut n) = (0u64, 0u64, 0u64, 0u64);
            for py in py0 as usize..py1 {
                let row = py * stride;
                for px in px0 as usize..px1 {
                    let k = row + px * 4;
                    bs += bgra[k] as u64;
                    gs += bgra[k + 1] as u64;
                    rs += bgra[k + 2] as u64;
                    n += 1;
                }
            }
            let o = (j * cols + i) * 4;
            if n > 0 {
                dst[o] = (bs / n) as u8;
                dst[o + 1] = (gs / n) as u8;
                dst[o + 2] = (rs / n) as u8;
            }
            dst[o + 3] = 255;
        }
    }
    Some((dst, cols as u32, rows as u32, (gx0, gy0)))
}

const GAP_MAX: f64 = 40.0;
const MIN_W: f64 = 80.0;
const MIN_H: f64 = 80.0;
const EDGE_MIN: f32 = 18.0;

#[inline]
fn luma(px: &[u8]) -> f32 {
    0.114 * px[0] as f32 + 0.587 * px[1] as f32 + 0.299 * px[2] as f32
}

#[inline]
fn lum_at(data: &[u8], stride: usize, x: usize, y: usize) -> f32 {
    let i = y * stride + x * 4;
    if i + 3 >= data.len() {
        return 0.0;
    }
    0.114 * data[i] as f32 + 0.587 * data[i + 1] as f32 + 0.299 * data[i + 2] as f32
}

fn has_h_edge(data: &[u8], stride: usize, x0: usize, x1: usize, y: usize) -> bool {
    if x1 <= x0 {
        return false;
    }
    let mut acc = 0f32;
    let mut n = 0f32;
    let mut x = x0;
    while x < x1 {
        acc += (lum_at(data, stride, x, y) - lum_at(data, stride, x, y + 1)).abs();
        n += 1.0;
        x += 4;
    }
    n > 0.0 && acc / n > 10.0
}

fn horizontal_bounds(
    data: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    sy: f64,
    want: f64,
) -> Option<(f64, f64)> {
    let mut row = vec![0f32; h];
    for (y, slot) in row.iter_mut().enumerate().take(h - 1) {
        let mut acc = 0f32;
        let mut x = 0usize;
        while x < w - 1 {
            acc += (lum_at(data, stride, x, y) - lum_at(data, stride, x, y + 1)).abs();
            x += 2;
        }
        *slot = acc;
    }
    let max = row.iter().cloned().fold(0f32, f32::max);
    if max <= 0.0 {
        return None;
    }
    let thr = max * 0.25;
    let mut peaks: Vec<(usize, f32)> = Vec::new();
    for y in 1..h - 1 {
        if row[y] >= thr && row[y] >= row[y - 1] && row[y] >= row[y + 1] {
            peaks.push((y, row[y]));
        }
    }
    if peaks.len() < 2 {
        return None;
    }
    if want > 8.0 {
        let tol = (4.0 * sy).max(6.0);
        let mut best: Option<(usize, usize, f32)> = None;
        for i in 0..peaks.len() {
            for j in i + 1..peaks.len() {
                let d = (peaks[j].0 - peaks[i].0) as f64;
                if (d - want).abs() > tol {
                    continue;
                }
                let s = peaks[i].1 + peaks[j].1;
                if best.map(|(_, _, bs)| s > bs).unwrap_or(true) {
                    best = Some((peaks[i].0, peaks[j].0, s));
                }
            }
        }
        if let Some((a, b, _)) = best {
            return Some(((a + 1) as f64 / sy, b as f64 / sy));
        }
    }
    let mut best: Option<(usize, usize, f32)> = None;
    for i in 0..peaks.len() {
        for j in i + 1..peaks.len() {
            let d = peaks[j].0 - peaks[i].0;
            if (d as f64) < h as f64 * 0.5 {
                continue;
            }
            let s = peaks[i].1 + peaks[j].1;
            if best.map(|(_, _, bs)| s > bs).unwrap_or(true) {
                best = Some((peaks[i].0, peaks[j].0, s));
            }
        }
    }
    let (a, b, _) = best?;
    Some(((a + 1) as f64 / sy, b as f64 / sy))
}

/// 纯像素边缘窗口检测（用于离线图片调试）
pub fn detect_edges_bgra(
    data: &[u8],
    w: usize,
    h: usize,
    stride: usize,
    sx: f64,
    sy: f64,
    area: (f64, f64),
) -> Vec<Rect> {
    if w < 64 || h < 64 || data.len() < stride * h {
        return Vec::new();
    }
    let soft = EDGE_MIN * 0.3;
    let mut score = vec![0f32; w];
    let mut run = vec![(0usize, 0usize); w];
    for x in 0..w - 1 {
        let mut acc = 0f32;
        let (mut best_start, mut best_len) = (0usize, 0usize);
        let (mut cur_start, mut cur_len) = (0usize, 0usize);
        let (mut soft_start, mut soft_len) = (0usize, 0usize);
        let (mut sc, mut sl) = (0usize, 0usize);
        for y in 0..h {
            let d = (lum_at(data, stride, x, y) - lum_at(data, stride, x + 1, y)).abs();
            acc += d;
            if d >= EDGE_MIN {
                if cur_len == 0 {
                    cur_start = y;
                }
                cur_len += 1;
                if cur_len > best_len {
                    best_len = cur_len;
                    best_start = cur_start;
                }
            } else {
                cur_len = 0;
            }
            if d >= soft {
                if sl == 0 {
                    sc = y;
                }
                sl += 1;
                if sl > soft_len {
                    soft_len = sl;
                    soft_start = sc;
                }
            } else {
                sl = 0;
            }
        }
        score[x] = acc;
        let max_extra = (GAP_MAX * 3.0) as usize;
        let lo = soft_start.max(best_start.saturating_sub(max_extra));
        let hi = (soft_start + soft_len).min(best_start + best_len + max_extra);
        run[x] = (lo, hi.saturating_sub(lo).max(best_len));
    }

    let max_score = score.iter().cloned().fold(0f32, f32::max);
    if max_score <= 0.0 {
        return Vec::new();
    }
    let thr = max_score * 0.12;

    let mut edges: Vec<(usize, (usize, usize))> = Vec::new();
    let mut x = 0usize;
    while x < w - 1 {
        if score[x] >= thr {
            let mut best = x;
            while x < w - 1 && score[x] >= thr {
                if score[x] > score[best] {
                    best = x;
                }
                x += 1;
            }
            if run[best].1 * 8 >= h {
                edges.push((best, run[best]));
            }
        } else {
            x += 1;
        }
    }
    if edges.len() < 2 {
        return Vec::new();
    }

    let cluster_px = 24.0 * sx;
    let mut bounds: Vec<(usize, usize)> = Vec::new();
    for (ex, _) in &edges {
        match bounds.last_mut() {
            Some(last) if (*ex - last.1) as f64 <= cluster_px => last.1 = *ex,
            _ => bounds.push((*ex, *ex)),
        }
    }
    if bounds.is_empty() {
        return Vec::new();
    }
    if (bounds[0].0 as f64) > cluster_px {
        bounds.insert(0, (0, 0));
    }
    if ((w - bounds[bounds.len() - 1].1) as f64) > cluster_px {
        bounds.push((w, w));
    }

    let mut out: Vec<Rect> = Vec::new();
    let full = (0usize, h);
    for i in 0..bounds.len().saturating_sub(1) {
        let l = bounds[i].1;
        let r = bounds[i + 1].0;
        let ly = edges.iter().find(|e| e.0 == l).map(|e| e.1).unwrap_or(full);
        let ry = edges.iter().find(|e| e.0 == r).map(|e| e.1).unwrap_or(full);
        let y0 = ly.0.min(ry.0) as f64 / sy;
        let y1 = (ly.0 + ly.1).max(ry.0 + ry.1) as f64 / sy;
        let rect = Rect {
            x0: l as f64 / sx,
            y0,
            x1: r as f64 / sx,
            y1,
        };
        if rect.width() >= MIN_W
            && rect.height() >= MIN_H
            && rect.x0 >= -1.0
            && rect.x1 <= area.0 + 1.0
            && rect.y1 <= area.1 + 1.0
        {
            out.push(rect);
        }
    }

    if let Some((y0, y1)) = horizontal_bounds(data, stride, w, h, sy, 0.0) {
        let py0 = y0 * sy;
        let py1 = y1 * sy;
        for r in out.iter_mut() {
            let x0 = (r.x0 * sx).max(0.0) as usize;
            let x1 = ((r.x1 * sx) as usize).min(w - 2);
            let own_top = has_h_edge(data, stride, x0, x1, py0 as usize);
            let own_bottom = has_h_edge(data, stride, x0, x1, py1 as usize);
            if !(own_top && own_bottom) {
                r.y0 = y0;
                r.y1 = y1;
            }
        }
    }
    out
}

/// 给定列宽先验在画面中解偏移（供 detect --cols 离线验证）
pub fn solve_offset_bgra(
    data: &[u8],
    w: usize,
    h: usize,
    stride: usize,
    sx: f64,
    sy: f64,
    area: (f64, f64),
    cols: &[(f64, f64)],
) -> Option<Vec<Rect>> {
    if w < 64 || h < 64 || cols.is_empty() || data.len() < stride * h {
        return None;
    }
    let mut score = vec![0f32; w];
    let step = if h > 256 { 2 } else { 1 };
    let mut y = 0;
    while y < h {
        let row = &data[y * stride..(y * stride + w * 4).min(data.len())];
        let mut prev = 0f32;
        for (i, px) in row.chunks_exact(4).enumerate() {
            let cur = luma(px);
            if i > 0 {
                score[i - 1] += (prev - cur).abs();
            }
            prev = cur;
        }
        y += step;
    }
    let max_score = score.iter().cloned().fold(0f32, f32::max);
    if max_score <= 0.0 {
        return None;
    }
    let gap0 = 10.0;
    let mut best: Option<(f64, f64, f32)> = None;
    for gap in [gap0 - 2.0, gap0, gap0 + 2.0, gap0 + 4.0] {
        if gap < 0.0 {
            continue;
        }
        let total: f64 = cols.iter().map(|c| c.1 + gap).sum();
        let mut t = -total;
        while t <= area.0 {
            let mut s = 0f32;
            let mut x = t;
            for c in cols {
                for b in [x, x + c.0] {
                    if b >= 0.0 && b < area.0 {
                        let px = ((b * sx).round() as usize).min(w - 2);
                        s += score[px];
                    }
                }
                x += c.1 + gap;
            }
            if best.map(|(_, _, bs)| s > bs).unwrap_or(true) {
                best = Some((t, gap, s));
            }
            t += 1.0;
        }
    }
    let (t, gap, best_score) = best?;
    if best_score < max_score * 0.5 {
        return None;
    }
    let (top, bottom) = horizontal_bounds(data, stride, w, h, sy, 0.0).unwrap_or((0.0, area.1));
    let mut rects = Vec::new();
    let mut x = t;
    for c in cols {
        let x0 = x.max(0.0);
        let x1 = (x + c.0).min(area.0);
        if x1 - x0 >= MIN_W && bottom - top >= MIN_H {
            rects.push(Rect {
                x0,
                y0: top,
                x1,
                y1: bottom,
            });
        }
        x += c.1 + gap;
    }
    if rects.is_empty() {
        None
    } else {
        Some(rects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersect_and_union_work() {
        assert_eq!(
            intersect((0.0, 0.0, 100.0, 100.0), (50.0, 20.0, 150.0, 80.0)),
            Some((50.0, 20.0, 100.0, 80.0))
        );
        assert_eq!(
            intersect((0.0, 0.0, 10.0, 10.0), (10.0, 0.0, 20.0, 10.0)),
            None
        );
        assert_eq!(
            union((10.0, 20.0, 30.0, 40.0), (0.0, 25.0, 50.0, 35.0)),
            (0.0, 20.0, 50.0, 40.0)
        );
    }

    #[test]
    fn handle_at_picks_nearest() {
        let r = (10.0, 10.0, 110.0, 60.0);
        assert_eq!(handle_at(r, 10.0, 10.0, HANDLE_HIT), Some(0));
        assert_eq!(handle_at(r, 110.0, 60.0, HANDLE_HIT), Some(4));
        assert_eq!(handle_at(r, 60.0, 10.0, HANDLE_HIT), Some(1));
        assert_eq!(handle_at(r, 110.0, 35.0, HANDLE_HIT), Some(3));
        assert_eq!(handle_at(r, 6.0, 6.0, HANDLE_HIT), Some(0));
        assert_eq!(handle_at(r, 60.0, 35.0, HANDLE_HIT), None);
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(rgb_hex(hex_rgb(0x3584e4)), "#3584e4");
        assert_eq!(rgb_hex(FALLBACK_ACCENT), "#ffb88c");
    }

    #[test]
    fn bgra_to_rgba_and_png_roundtrip() {
        let bgra = vec![10, 20, 30, 255, 40, 50, 60, 255];
        let rgba = bgra_to_rgba(&bgra);
        assert_eq!(rgba, vec![30, 20, 10, 255, 60, 50, 40, 255]);
        let png = encode_png_rgba(&rgba, 2, 1).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.as_raw(), &rgba);
    }

    #[test]
    fn unique_path_avoids_overwrite() {
        let dir = std::env::temp_dir().join(format!("fs-model-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = unique_path(&dir, "shot");
        std::fs::write(&first, b"x").unwrap();
        let second = unique_path(&dir, "shot");
        assert_ne!(first, second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_mosaic_averages_blocks_and_aligns_grid() {
        // 24x12，左半黑右半白
        let (pw, ph) = (24u32, 12u32);
        let mut bgra = vec![0u8; (pw * ph * 4) as usize];
        for y in 0..ph as usize {
            for x in 0..pw as usize {
                let i = (y * pw as usize + x) * 4;
                let v = if x >= 12 { 255u8 } else { 0u8 };
                bgra[i] = v;
                bgra[i + 1] = v;
                bgra[i + 2] = v;
                bgra[i + 3] = 255;
            }
        }
        let (mosaic, cols, rows, grid_origin) =
            build_mosaic_bgra(&bgra, pw, ph, (0.0, 0.0), (24.0, 12.0), 12.0).unwrap();
        assert_eq!((cols, rows), (2, 1));
        assert_eq!(grid_origin, (0.0, 0.0));
        assert_eq!(mosaic[0], 0);
        assert_eq!(mosaic[4], 255);
    }

    #[test]
    fn detect_edges_finds_two_windows() {
        let (w, h) = (214usize, 240usize);
        let mut data = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let in_win = (x >= 14 && x < 100) || (x >= 114 && x < 200);
                let v = if in_win { 200u8 } else { 40u8 };
                data[i] = v;
                data[i + 1] = v;
                data[i + 2] = v;
                data[i + 3] = 255;
            }
        }
        let rects = detect_edges_bgra(&data, w, h, w * 4, 1.0, 1.0, (w as f64, h as f64));
        assert_eq!(rects.len(), 2, "got {rects:?}");
        assert!((rects[0].x0 - 14.0).abs() <= 2.0);
        assert!((rects[1].x1 - 200.0).abs() <= 2.0);
    }
}
