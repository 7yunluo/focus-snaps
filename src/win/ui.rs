// Windows 浮层工具条与 24 色调色板布局与命中测试
#![allow(dead_code)]

use crate::model::{contains, Rect4, Tool, PALETTE};

const PALETTE_COLS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UiHit {
    Grip,
    Tool(Tool),
    ColorDot,
    WidthMinus,
    WidthValue,
    WidthPlus,
    Undo,
    Redo,
    Copy,
    Save,
    Cancel,
    RecordSpec,
    RecordFollow,
    RecordStart,
    RecordFull,
    Swatch(usize),
    PaletteBg,
    BarBg,
}

#[derive(Clone, Debug)]
pub struct HitItem {
    pub rect: Rect4,
    pub hit: UiHit,
}

/// 工具条与调色板的实时布局（本屏局部物理像素坐标）
#[derive(Clone, Debug)]
pub struct ToolbarLayout {
    pub bar_rect: Rect4,
    pub palette_rect: Option<Rect4>,
    pub items: Vec<HitItem>,
    pub swatches: Vec<(Rect4, usize)>,
    pub scale: f64,
}

impl ToolbarLayout {
    pub fn hit_test(&self, lx: f64, ly: f64) -> Option<UiHit> {
        if let Some(pr) = self.palette_rect {
            if contains(pr, lx, ly) {
                for (r, idx) in &self.swatches {
                    if contains(*r, lx, ly) {
                        return Some(UiHit::Swatch(*idx));
                    }
                }
                return Some(UiHit::PaletteBg);
            }
        }
        if contains(self.bar_rect, lx, ly) {
            for item in &self.items {
                if contains(item.rect, lx, ly) {
                    return Some(item.hit);
                }
            }
            return Some(UiHit::BarBg);
        }
        None
    }
}

pub fn tooltip_for(hit: UiHit) -> Option<String> {
    match hit {
        UiHit::Grip => Some("拖动工具条".into()),
        UiHit::Tool(t) => Some(format!(
            "{}（{}）\n{}",
            t.label(),
            t.shortcut().to_ascii_uppercase(),
            t.tip()
        )),
        UiHit::ColorDot => Some("颜色".into()),
        UiHit::WidthMinus => Some("减小线宽 / 字号".into()),
        UiHit::WidthValue => Some("线宽 / 字号（可悬停滚轮调节）".into()),
        UiHit::WidthPlus => Some("增大线宽 / 字号".into()),
        UiHit::Undo => Some("撤销（Ctrl+Z）".into()),
        UiHit::Redo => Some("重做（Ctrl+Shift+Z）".into()),
        UiHit::Copy => Some("复制到剪贴板（回车/空格/双击）".into()),
        UiHit::Save => Some("保存到图片目录（Ctrl+S）".into()),
        UiHit::Cancel => Some("退出（Esc）".into()),
        UiHit::RecordSpec => Some("当前录屏规格（可在托盘「设置...」中修改）".into()),
        UiHit::RecordFollow => Some("点击切换「跟随窗口移动」或「固定屏幕区域」".into()),
        UiHit::RecordStart => Some("开始录制选区（回车/空格/双击）".into()),
        UiHit::RecordFull => Some("直接录制整块显示器".into()),
        UiHit::Swatch(i) => PALETTE.get(i).map(|(_, hex)| (*hex).to_string()),
        UiHit::PaletteBg | UiHit::BarBg => None,
    }
}

/// 根据选区、屏幕尺寸、DPI 缩放和手动拖动偏移计算工具条与调色板几何
pub fn compute_layout(
    sel_local: Rect4,
    area: (f64, f64),
    scale: f64,
    manual: Option<(f64, f64)>,
    palette_open: bool,
) -> ToolbarLayout {
    let s = scale.max(0.75);
    let pad = 6.0 * s;
    let row_gap = 4.0 * s;
    let gap = 3.0 * s;
    let btn_h = 26.0 * s;
    let grip_w = 18.0 * s;
    let tool_w = 26.0 * s;

    // 第一行：把手 + 11 个工具
    let row1_w = grip_w + gap + (Tool::ALL.len() as f64) * tool_w + ((Tool::ALL.len() - 1) as f64) * gap;

    // 第二行：颜色 + 线宽(- val +) + 撤销 重做 + 复制 保存 取消
    let color_w = 28.0 * s;
    let sep_w = 7.0 * s;
    let pm_w = 20.0 * s;
    let val_w = 26.0 * s;
    let act_w = 42.0 * s;
    let row2_w = color_w
        + sep_w
        + (pm_w + val_w + pm_w)
        + sep_w
        + (act_w * 2.0 + gap)
        + sep_w
        + (act_w * 3.0 + gap * 2.0);

    let bar_w = row1_w.max(row2_w) + pad * 2.0;
    let bar_h = pad * 2.0 + btn_h * 2.0 + row_gap;

    let (bx, by) = if let Some((mx, my)) = manual {
        (
            mx.clamp(0.0, (area.0 - bar_w).max(0.0)),
            my.clamp(0.0, (area.1 - bar_h).max(0.0)),
        )
    } else {
        let m = 10.0 * s;
        let edge = 8.0 * s;
        let (sx0, sy0, _sx1, sy1) = sel_local;
        let x = if sx0 + bar_w <= area.0 - edge {
            sx0.max(4.0 * s)
        } else {
            (area.0 - bar_w - edge).max(4.0 * s)
        };
        let y = if sy1 + m + bar_h <= area.1 - edge {
            sy1 + m
        } else if sy0 - m - bar_h >= 4.0 * s {
            sy0 - m - bar_h
        } else if sy1 - bar_h - m >= 4.0 * s {
            sy1 - bar_h - m
        } else {
            (sy1 - bar_h - 4.0 * s).max(4.0 * s)
        };
        (
            x.clamp(0.0, (area.0 - bar_w).max(0.0)),
            y.clamp(0.0, (area.1 - bar_h).max(0.0)),
        )
    };

    let mut items = Vec::with_capacity(24);
    let mut x = bx + pad;
    let y1 = by + pad;
    items.push(HitItem {
        rect: (x, y1, x + grip_w, y1 + btn_h),
        hit: UiHit::Grip,
    });
    x += grip_w + gap;
    for tool in Tool::ALL {
        items.push(HitItem {
            rect: (x, y1, x + tool_w, y1 + btn_h),
            hit: UiHit::Tool(tool),
        });
        x += tool_w + gap;
    }

    let y2 = y1 + btn_h + row_gap;
    let mut x = bx + pad;
    items.push(HitItem {
        rect: (x, y2, x + color_w, y2 + btn_h),
        hit: UiHit::ColorDot,
    });
    x += color_w + sep_w;

    items.push(HitItem {
        rect: (x, y2, x + pm_w, y2 + btn_h),
        hit: UiHit::WidthMinus,
    });
    x += pm_w;
    items.push(HitItem {
        rect: (x, y2, x + val_w, y2 + btn_h),
        hit: UiHit::WidthValue,
    });
    x += val_w;
    items.push(HitItem {
        rect: (x, y2, x + pm_w, y2 + btn_h),
        hit: UiHit::WidthPlus,
    });
    x += pm_w + sep_w;

    items.push(HitItem {
        rect: (x, y2, x + act_w, y2 + btn_h),
        hit: UiHit::Undo,
    });
    x += act_w + gap;
    items.push(HitItem {
        rect: (x, y2, x + act_w, y2 + btn_h),
        hit: UiHit::Redo,
    });
    x += act_w + sep_w;

    items.push(HitItem {
        rect: (x, y2, x + act_w, y2 + btn_h),
        hit: UiHit::Copy,
    });
    x += act_w + gap;
    items.push(HitItem {
        rect: (x, y2, x + act_w, y2 + btn_h),
        hit: UiHit::Save,
    });
    x += act_w + gap;
    items.push(HitItem {
        rect: (x, y2, x + act_w, y2 + btn_h),
        hit: UiHit::Cancel,
    });

    let mut palette_rect = None;
    let mut swatches = Vec::new();
    if palette_open {
        let ppad = 7.0 * s;
        let sw = 21.0 * s;
        let sgap = 4.0 * s;
        let rows = PALETTE.len().div_ceil(PALETTE_COLS);
        let pw = ppad * 2.0 + (PALETTE_COLS as f64) * sw + ((PALETTE_COLS - 1) as f64) * sgap;
        let ph = ppad * 2.0 + (rows as f64) * sw + ((rows - 1) as f64) * sgap;
        let px = bx.clamp(0.0, (area.0 - pw).max(0.0));
        let below = by + bar_h + 6.0 * s;
        let py = if below + ph <= area.1 - 4.0 * s {
            below
        } else {
            (by - ph - 6.0 * s).max(4.0 * s)
        };
        palette_rect = Some((px, py, px + pw, py + ph));
        for idx in 0..PALETTE.len() {
            let r = idx / PALETTE_COLS;
            let c = idx % PALETTE_COLS;
            let sx = px + ppad + (c as f64) * (sw + sgap);
            let sy = py + ppad + (r as f64) * (sw + sgap);
            swatches.push(((sx, sy, sx + sw, sy + sw), idx));
        }
    }

    ToolbarLayout {
        bar_rect: (bx, by, bx + bar_w, by + bar_h),
        palette_rect,
        items,
        swatches,
        scale: s,
    }
}

/// 录屏选区模式下的单行紧凑控制条：[⠿ 把手] [规格标签] [跟随窗口/固定区域] [● 开始录制] [全屏录制] [取消]
pub fn compute_record_layout(
    sel_local: Rect4,
    area: (f64, f64),
    scale: f64,
    manual: Option<(f64, f64)>,
    spec_text: &str,
    has_window_target: bool,
) -> ToolbarLayout {
    let s = scale.max(0.75);
    let pad = 6.0 * s;
    let gap = 5.0 * s;
    let btn_h = 28.0 * s;
    let grip_w = 18.0 * s;
    let char_count = spec_text.chars().count() as f64;
    let spec_w = (char_count * 7.8 * s + 16.0 * s).clamp(96.0 * s, 210.0 * s);
    let follow_w = if has_window_target { 68.0 * s } else { 0.0 };
    let follow_extra = if has_window_target { follow_w + gap } else { 0.0 };
    let start_w = 88.0 * s;
    let full_w = 68.0 * s;
    let cancel_w = 46.0 * s;

    let bar_w =
        pad * 2.0 + grip_w + gap + spec_w + gap + follow_extra + start_w + gap + full_w + gap + cancel_w;
    let bar_h = pad * 2.0 + btn_h;

    let (bx, by) = if let Some((mx, my)) = manual {
        (
            mx.clamp(0.0, (area.0 - bar_w).max(0.0)),
            my.clamp(0.0, (area.1 - bar_h).max(0.0)),
        )
    } else {
        let m = 10.0 * s;
        let edge = 8.0 * s;
        let (sx0, _sy0, sx1, sy1) = sel_local;
        let x = ((sx0 + sx1) / 2.0 - bar_w / 2.0).clamp(edge, (area.0 - bar_w - edge).max(edge));
        let y = if sy1 + m + bar_h <= area.1 - edge {
            sy1 + m
        } else {
            (sy1.min(area.1) - bar_h - m).max(edge)
        };
        (
            x.clamp(0.0, (area.0 - bar_w).max(0.0)),
            y.clamp(0.0, (area.1 - bar_h).max(0.0)),
        )
    };

    let mut items = Vec::with_capacity(6);
    let mut x = bx + pad;
    let y = by + pad;
    items.push(HitItem {
        rect: (x, y, x + grip_w, y + btn_h),
        hit: UiHit::Grip,
    });
    x += grip_w + gap;
    items.push(HitItem {
        rect: (x, y, x + spec_w, y + btn_h),
        hit: UiHit::RecordSpec,
    });
    x += spec_w + gap;
    if has_window_target {
        items.push(HitItem {
            rect: (x, y, x + follow_w, y + btn_h),
            hit: UiHit::RecordFollow,
        });
        x += follow_w + gap;
    }
    items.push(HitItem {
        rect: (x, y, x + start_w, y + btn_h),
        hit: UiHit::RecordStart,
    });
    x += start_w + gap;
    items.push(HitItem {
        rect: (x, y, x + full_w, y + btn_h),
        hit: UiHit::RecordFull,
    });
    x += full_w + gap;
    items.push(HitItem {
        rect: (x, y, x + cancel_w, y + btn_h),
        hit: UiHit::Cancel,
    });

    ToolbarLayout {
        bar_rect: (bx, by, bx + bar_w, by + bar_h),
        palette_rect: None,
        items,
        swatches: Vec::new(),
        scale: s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_below_selection_when_space_available() {
        let layout = compute_layout((100.0, 100.0, 500.0, 400.0), (1920.0, 1080.0), 1.0, None, false);
        assert!(layout.bar_rect.1 > 400.0);
        assert!(layout.bar_rect.0 >= 100.0);
    }

    #[test]
    fn places_above_when_bottom_is_tight() {
        let layout = compute_layout((100.0, 600.0, 500.0, 1060.0), (1920.0, 1080.0), 1.0, None, false);
        assert!(layout.bar_rect.3 < 600.0);
    }

    #[test]
    fn hit_test_finds_tool_and_palette_swatches() {
        let layout = compute_layout((100.0, 100.0, 500.0, 300.0), (1920.0, 1080.0), 1.5, None, true);
        let first_tool = layout
            .items
            .iter()
            .find(|i| i.hit == UiHit::Tool(Tool::Select))
            .unwrap();
        let cx = (first_tool.rect.0 + first_tool.rect.2) / 2.0;
        let cy = (first_tool.rect.1 + first_tool.rect.3) / 2.0;
        assert_eq!(layout.hit_test(cx, cy), Some(UiHit::Tool(Tool::Select)));

        let (sr, idx) = layout.swatches[5];
        assert_eq!(
            layout.hit_test((sr.0 + sr.2) / 2.0, (sr.1 + sr.3) / 2.0),
            Some(UiHit::Swatch(idx))
        );
    }
}
