// Windows 命令行入口（默认无黑框常驻系统托盘，保留完整 CLI 子命令与管道输出）
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::model::{detect_edges_bgra, parse_rect, solve_offset_bgra};
use crate::win::config::{normalize_record_fps, Config, RecordQuality, RecordResolution};
use crate::win::record::{self, RecordOutcome, RecordRegion, RecordSpec};
use crate::win::record_ui;
use crate::win::{capture, export, overlay, tray, util, windows as win_detect};

fn help() {
    println!(
        "FocusSnapS {}\n\n\
         用法:\n  \
         FocusSnapS [--tray] [--hotkey 快捷键] [--cursor]    启动并常驻系统托盘（默认行为，无黑框）\n  \
         FocusSnapS snap [-o 显示器] [--cursor]              单次打开截图浮层（不常驻）\n  \
         FocusSnapS record [--full] [-o 显示器] [--region x,y,w,h] [--duration 秒] [--out 路径.mp4]\n                    [--fps 30] [--resolution 1080p] [--quality medium] [--cursor | --no-cursor]\n                                                      快速录屏（输出 H.264 MP4）\n  \
         FocusSnapS settings                                 打开设置窗口（修改快捷键/录屏规格/目录/自启）\n  \
         FocusSnapS grab -o 显示器 [--png 路径] [--cursor]   抓取一帧，默认以 8 字节头 + BGRA 写 stdout\n  \
         FocusSnapS full [-o 显示器] [--png 路径] [--cursor] [--delay 秒]\n                                                      直接整屏保存\n  \
         FocusSnapS list                                     列出显示器、分辨率与 DPI 缩放信息\n  \
         FocusSnapS detect -o 显示器 [--png 路径]            试跑窗口识别（排障用）\n  \
         FocusSnapS --version | --help\n\n\
         默认全局热键:\n  \
         Alt+Shift+S  区域截图    Alt+Shift+F  整屏保存    Win+Alt+R  框选录屏（可在「设置...」中修改）\n\n\
         浮层快捷键:\n  \
         单击窗口        选中整块窗口（悬停时有高亮预览）\n  \
         拖动            自由框选区域（可以跨多块屏）\n  \
         回车 / 空格 / 双击           复制到剪贴板（默认完成动作） / 录屏模式下开始录制\n  \
         Ctrl+S / Ctrl+C             保存文件 / 复制    Esc 退出\n  \
         拖动工具条左侧 ⠿  移动工具条\n  \
         Ctrl+A          选中整块屏幕    Ctrl+Z / Ctrl+Shift+Z 撤销 / 重做\n  \
         V 选择  B 画笔  H 高亮  L 直线  A 箭头  R 矩形  E 椭圆  T 文字  N 序号  M 马赛克  C 裁剪\n  \
         方向键微调选区（Shift 加速）    右键 清空选区 / 退出",
        env!("CARGO_PKG_VERSION")
    );
}

struct Args {
    rest: Vec<String>,
}

impl Args {
    fn value(&self, keys: &[&str]) -> Option<String> {
        let mut i = 0;
        while i < self.rest.len() {
            if keys.contains(&self.rest[i].as_str()) {
                return self.rest.get(i + 1).cloned();
            }
            i += 1;
        }
        None
    }
    fn flag(&self, keys: &[&str]) -> bool {
        self.rest.iter().any(|a| keys.contains(&a.as_str()))
    }
}

fn check_known(args: &[String], with_value: &[&str], flags: &[&str]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if with_value.contains(&a) {
            if args.get(i + 1).is_none() {
                return Some(format!("参数 {a} 缺少取值"));
            }
            i += 2;
            continue;
        }
        if flags.contains(&a) {
            i += 1;
            continue;
        }
        return Some(format!("未知参数: {a}"));
    }
    None
}

fn has_test_env() -> bool {
    std::env::var_os("FOCUSSNAPS_TEST_SELECT").is_some()
        || std::env::var_os("FOCUSSNAPS_TEST_SAVE").is_some()
        || std::env::var_os("FOCUSSNAPS_TEST_COPY").is_some()
}

pub fn run() -> i32 {
    util::init_dpi_awareness();
    util::init_com();
    util::install_panic_hook();

    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.first().map(|s| s.as_str()) {
        Some("grab") => {
            util::attach_parent_console_if_needed();
            cmd_grab(&argv[1..])
        }
        Some("full") => {
            util::attach_parent_console_if_needed();
            cmd_full(&argv[1..])
        }
        Some("list") => {
            util::attach_parent_console_if_needed();
            cmd_list(&argv[1..])
        }
        Some("detect") => {
            util::attach_parent_console_if_needed();
            cmd_detect(&argv[1..])
        }
        Some("snap") => cmd_snap(&argv[1..]),
        Some("record") => cmd_record(&argv[1..]),
        Some("settings") => cmd_settings(&argv[1..]),
        Some("--version") | Some("-V") => {
            util::attach_parent_console_if_needed();
            println!("FocusSnapS {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("--help") | Some("-h") | Some("help") => {
            util::attach_parent_console_if_needed();
            help();
            0
        }
        _ => cmd_default(&argv),
    }
}

fn cmd_snap(argv: &[String]) -> i32 {
    let args = Args {
        rest: argv.to_vec(),
    };
    if let Some(err) = check_known(
        argv,
        &["--output", "-o"],
        &["--cursor", "--no-cursor", "--once"],
    ) {
        util::attach_parent_console_if_needed();
        eprintln!("{err}");
        return 2;
    }
    let cfg = Config::load();
    let cursor = if args.flag(&["--cursor"]) {
        true
    } else if args.flag(&["--no-cursor"]) {
        false
    } else {
        cfg.include_cursor
    };
    overlay::run(overlay::Options {
        only: args.value(&["--output", "-o"]),
        cursor,
        notify_hwnd: None,
        save_dir: Some(cfg.effective_save_dir()),
        show_notifications: cfg.show_notifications,
        default_width: f64::from(cfg.default_width),
    })
}

fn cmd_settings(argv: &[String]) -> i32 {
    if let Some(err) = check_known(argv, &[], &[]) {
        util::attach_parent_console_if_needed();
        eprintln!("{err}");
        return 2;
    }
    if tray::focus_existing_settings() {
        return 0;
    }
    tray::run(None, None, true)
}

fn cmd_record(argv: &[String]) -> i32 {
    let args = Args {
        rest: argv.to_vec(),
    };
    if let Some(err) = check_known(
        argv,
        &[
            "--output",
            "-o",
            "--region",
            "--duration",
            "--out",
            "--fps",
            "--resolution",
            "--quality",
        ],
        &["--full", "--cursor", "--no-cursor"],
    ) {
        util::attach_parent_console_if_needed();
        eprintln!("{err}");
        return 2;
    }

    let duration = match args.value(&["--duration"]) {
        Some(v) => match v.parse::<f64>() {
            Ok(secs) if secs > 0.0 => Some(secs),
            _ => {
                util::attach_parent_console_if_needed();
                eprintln!("参数 --duration 必须是大于 0 的数字");
                return 2;
            }
        },
        None => None,
    };
    if duration.is_some() {
        util::attach_parent_console_if_needed();
    }

    let cfg = Config::load();
    let resolution = match args.value(&["--resolution"]) {
        Some(v) => match RecordResolution::parse(&v) {
            Some(r) => r,
            None => {
                util::attach_parent_console_if_needed();
                eprintln!("不支持的分辨率规格: {v}（可选: original, 2160p, 1440p, 1080p, 720p, 480p）");
                return 2;
            }
        },
        None => cfg.record_resolution,
    };
    let fps = match args.value(&["--fps"]) {
        Some(v) => match v.parse::<u32>() {
            Ok(n) if n > 0 => normalize_record_fps(n),
            _ => {
                util::attach_parent_console_if_needed();
                eprintln!("不支持的帧率参数: {v}（可选: 15, 24, 30, 60）");
                return 2;
            }
        },
        None => normalize_record_fps(cfg.record_fps),
    };
    let quality = match args.value(&["--quality"]) {
        Some(v) => match RecordQuality::parse(&v) {
            Some(q) => q,
            None => {
                util::attach_parent_console_if_needed();
                eprintln!("不支持的画质规格: {v}（可选: low, medium, high, ultra）");
                return 2;
            }
        },
        None => cfg.record_quality,
    };
    let include_cursor = if args.flag(&["--cursor"]) {
        true
    } else if args.flag(&["--no-cursor"]) {
        false
    } else {
        cfg.record_cursor
    };

    let spec = RecordSpec {
        resolution,
        fps,
        quality,
        include_cursor,
        save_dir: cfg.effective_record_dir(),
        output_path: args.value(&["--out"]).map(PathBuf::from),
    };
    let spec_summary = format!(
        "{} · {}fps · {}",
        resolution.short_label(),
        fps,
        quality.short_label()
    );

    let Some(_rec_lock) = util::SingleLock::recorder() else {
        util::attach_parent_console_if_needed();
        eprintln!("已经有一个录屏任务正在进行中");
        return 1;
    };

    let full_flag = args.flag(&["--full"]);
    let output_opt = args.value(&["--output", "-o"]);
    let region_opt = args.value(&["--region"]);

    let region = if let Some(rstr) = region_opt {
        let Some((x, y, w, h)) = parse_rect(&rstr) else {
            util::attach_parent_console_if_needed();
            eprintln!("参数 --region 格式应为 x,y,w,h");
            return 2;
        };
        if w < 2.0 || h < 2.0 {
            util::attach_parent_console_if_needed();
            eprintln!("录制区域宽高至少为 2 像素");
            return 2;
        }
        RecordRegion {
            x: x.round() as i32,
            y: y.round() as i32,
            width: w.round() as u32,
            height: h.round() as u32,
            scale: 1.0,
            track: None,
        }
    } else if full_flag || output_opt.is_some() || duration.is_some() {
        let monitors = match capture::probe() {
            Ok(m) if !m.is_empty() => m,
            Ok(_) => {
                util::attach_parent_console_if_needed();
                eprintln!("没有找到显示器");
                return 1;
            }
            Err(e) => {
                util::attach_parent_console_if_needed();
                eprintln!("探测显示器失败: {e}");
                return 1;
            }
        };
        let mon = match output_opt {
            Some(ref n) => match capture::find_monitor(&monitors, n) {
                Some(m) => m,
                None => {
                    util::attach_parent_console_if_needed();
                    let names: Vec<_> = monitors.iter().map(|m| m.name.as_str()).collect();
                    eprintln!("找不到显示器 {n}（可用: {}）", names.join(", "));
                    return 1;
                }
            },
            None => {
                let name = capture::focused_output(&monitors);
                name.as_deref()
                    .and_then(|n| capture::find_monitor(&monitors, n))
                    .unwrap_or(&monitors[0])
            }
        };
        RecordRegion {
            x: mon.rect.0,
            y: mon.rect.1,
            width: mon.width,
            height: mon.height,
            scale: mon.scale,
            track: None,
        }
    } else {
        let Some(picked) = overlay::pick_record_region(overlay::RecordPickOptions {
            only: None,
            cursor: include_cursor,
            spec_summary,
        }) else {
            return 0;
        };
        std::thread::sleep(std::time::Duration::from_millis(70));
        picked
    };

    let outcome = match duration {
        Some(secs) => match record::record_for_duration(region, spec, secs) {
            Ok(o) => o,
            Err(e) => RecordOutcome::Error(e),
        },
        None => record_ui::run_standalone_session(region, spec, cfg.record_hide_hud),
    };

    match outcome {
        RecordOutcome::Saved { path, .. } => {
            if duration.is_some() {
                println!("{}", path.display());
            } else {
                util::attach_parent_console_if_needed();
                println!("{}", path.display());
            }
            0
        }
        RecordOutcome::Cancelled => 0,
        RecordOutcome::Error(e) => {
            util::attach_parent_console_if_needed();
            eprintln!("录屏失败: {e}");
            1
        }
    }
}

fn cmd_default(argv: &[String]) -> i32 {
    let args = Args {
        rest: argv.to_vec(),
    };
    if let Some(err) = check_known(
        argv,
        &["--output", "-o", "--hotkey"],
        &["--cursor", "--no-cursor", "--tray", "--once"],
    ) {
        util::attach_parent_console_if_needed();
        eprintln!("{err}");
        return 2;
    }

    let wants_once = args.flag(&["--once"])
        || args.value(&["--output", "-o"]).is_some()
        || has_test_env();
    if wants_once && !args.flag(&["--tray"]) {
        let cfg = Config::load();
        let cursor = if args.flag(&["--cursor"]) {
            true
        } else if args.flag(&["--no-cursor"]) {
            false
        } else {
            cfg.include_cursor
        };
        return overlay::run(overlay::Options {
            only: args.value(&["--output", "-o"]),
            cursor,
            notify_hwnd: None,
            save_dir: Some(cfg.effective_save_dir()),
            show_notifications: cfg.show_notifications,
            default_width: f64::from(cfg.default_width),
        });
    }

    let cursor_override = if args.flag(&["--cursor"]) {
        Some(true)
    } else if args.flag(&["--no-cursor"]) {
        Some(false)
    } else {
        None
    };
    tray::run(args.value(&["--hotkey"]).as_deref(), cursor_override, false)
}

fn cmd_grab(argv: &[String]) -> i32 {
    let args = Args {
        rest: argv.to_vec(),
    };
    if let Some(err) = check_known(
        argv,
        &["--output", "-o", "--png"],
        &["--cursor", "--no-cursor"],
    ) {
        eprintln!("{err}");
        return 2;
    }
    let Some(name) = args.value(&["--output", "-o"]) else {
        eprintln!("用法: FocusSnapS grab -o 显示器名 [--png 路径] [--cursor]");
        return 2;
    };
    let monitors = match capture::probe() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("探测显示器失败: {e}");
            return 1;
        }
    };
    let Some(mon) = capture::find_monitor(&monitors, &name) else {
        let names: Vec<_> = monitors.iter().map(|m| m.name.as_str()).collect();
        eprintln!("找不到显示器 {name}（可用: {}）", names.join(", "));
        return 1;
    };
    let cap = match capture::capture_monitor(mon, args.flag(&["--cursor"])) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("抓屏失败: {e}");
            return 1;
        }
    };
    if let Some(path) = args.value(&["--png"]) {
        return match export::save_bgra_to_path(&cap.pixels, cap.width, cap.height, Path::new(&path)) {
            Ok(p) => {
                println!("{}x{} {}", cap.width, cap.height, p.display());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }

    let mut stdout = std::io::stdout().lock();
    if stdout.write_all(&cap.width.to_le_bytes()).is_err()
        || stdout.write_all(&cap.height.to_le_bytes()).is_err()
        || stdout.write_all(&cap.pixels).is_err()
        || stdout.flush().is_err()
    {
        eprintln!("写 stdout 失败");
        return 1;
    }
    0
}

fn cmd_full(argv: &[String]) -> i32 {
    let args = Args {
        rest: argv.to_vec(),
    };
    if let Some(err) = check_known(
        argv,
        &["--output", "-o", "--png", "--delay"],
        &["--cursor", "--no-cursor"],
    ) {
        eprintln!("{err}");
        return 2;
    }
    if let Some(secs) = args.value(&["--delay"]).and_then(|v| v.parse::<f64>().ok()) {
        if secs > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(secs));
        }
    }
    let monitors = match capture::probe() {
        Ok(m) if !m.is_empty() => m,
        Ok(_) => {
            eprintln!("没有找到显示器");
            return 1;
        }
        Err(e) => {
            eprintln!("探测显示器失败: {e}");
            return 1;
        }
    };
    let mon = match args.value(&["--output", "-o"]) {
        Some(n) => match capture::find_monitor(&monitors, &n) {
            Some(m) => m,
            None => {
                let names: Vec<_> = monitors.iter().map(|m| m.name.as_str()).collect();
                eprintln!("找不到显示器 {n}（可用: {}）", names.join(", "));
                return 1;
            }
        },
        None => {
            let name = capture::focused_output(&monitors);
            name.as_deref()
                .and_then(|n| capture::find_monitor(&monitors, n))
                .unwrap_or(&monitors[0])
        }
    };
    let cfg = Config::load();
    let cap = match capture::capture_monitor(mon, args.flag(&["--cursor"])) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("抓屏失败: {e}");
            return 1;
        }
    };
    let result = match args.value(&["--png"]) {
        Some(path) => export::save_bgra_to_path(&cap.pixels, cap.width, cap.height, Path::new(&path)),
        None => export::save_bgra_to_dir(&cap.pixels, cap.width, cap.height, &cfg.effective_save_dir()),
    };
    match result {
        Ok(path) => {
            println!("{}", path.display());
            0
        }
        Err(e) => {
            eprintln!("保存失败: {e}");
            1
        }
    }
}

fn cmd_detect(argv: &[String]) -> i32 {
    let args = Args {
        rest: argv.to_vec(),
    };
    if let Some(err) = check_known(argv, &["--output", "-o", "--png", "--file", "--cols"], &[]) {
        eprintln!("{err}");
        return 2;
    }
    let Some(name) = args.value(&["--output", "-o"]) else {
        eprintln!("用法: FocusSnapS detect -o 显示器名 [--png 路径] [--file 图.png] [--cols 900,900]");
        return 2;
    };

    if let Some(path) = args.value(&["--file"]) {
        let img = match image::open(&path) {
            Ok(i) => i.to_rgba8(),
            Err(e) => {
                eprintln!("读取 {path} 失败: {e}");
                return 1;
            }
        };
        let (w, h) = img.dimensions();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for px in img.as_raw().chunks_exact(4) {
            bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
        let area = (f64::from(w), f64::from(h));
        let rects = if let Some(spec) = args.value(&["--cols"]) {
            let plan: Vec<(f64, f64)> = spec
                .split(',')
                .filter_map(|v| v.trim().parse::<f64>().ok())
                .map(|cw| (cw, cw))
                .collect();
            solve_offset_bgra(&bgra, w as usize, h as usize, w as usize * 4, 1.0, 1.0, area, &plan)
                .unwrap_or_default()
        } else {
            detect_edges_bgra(&bgra, w as usize, h as usize, w as usize * 4, 1.0, 1.0, area)
        };
        println!("{name} 离线尺寸 {w}x{h}");
        for (i, r) in rects.iter().enumerate() {
            println!(
                "  #{i} x {:.0}..{:.0} y {:.0}..{:.0}  ({:.0}x{:.0})",
                r.x0,
                r.x1,
                r.y0,
                r.y1,
                r.width(),
                r.height()
            );
        }
        if rects.is_empty() {
            println!("  （没识别到窗口）");
        }
        if let Some(out_png) = args.value(&["--png"]) {
            if let Err(e) =
                export::draw_detect_overlay_png(&bgra, w, h, &rects, (0.0, 0.0), Path::new(&out_png))
            {
                eprintln!("{e}");
                return 1;
            }
            println!("标注图 -> {out_png}");
        }
        return 0;
    }

    let monitors = match capture::probe() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("探测显示器失败: {e}");
            return 1;
        }
    };
    let Some(mon) = capture::find_monitor(&monitors, &name) else {
        let names: Vec<_> = monitors.iter().map(|m| m.name.as_str()).collect();
        eprintln!("找不到显示器 {name}（可用: {}）", names.join(", "));
        return 1;
    };
    let rects = win_detect::detect_for_monitor(mon, 0);
    println!(
        "{} 物理 {}x{} @ ({}, {})  DPI {}x{}  缩放 {:.2}",
        mon.name, mon.width, mon.height, mon.rect.0, mon.rect.1, mon.dpi_x, mon.dpi_y, mon.scale
    );
    for (i, r) in rects.iter().enumerate() {
        println!(
            "  #{i} x {:.0}..{:.0} y {:.0}..{:.0}  ({:.0}x{:.0})",
            r.x0,
            r.x1,
            r.y0,
            r.y1,
            r.width(),
            r.height()
        );
    }
    if rects.is_empty() {
        println!("  （没识别到窗口）");
    }
    if let Some(out_png) = args.value(&["--png"]) {
        match capture::capture_monitor(mon, false) {
            Ok(cap) => {
                if let Err(e) = export::draw_detect_overlay_png(
                    &cap.pixels,
                    cap.width,
                    cap.height,
                    &rects,
                    mon.origin(),
                    Path::new(&out_png),
                ) {
                    eprintln!("{e}");
                    return 1;
                }
                println!("标注图 -> {out_png}");
            }
            Err(e) => {
                eprintln!("抓屏失败: {e}");
                return 1;
            }
        }
    }
    0
}

fn cmd_list(argv: &[String]) -> i32 {
    if let Some(err) = check_known(argv, &[], &[]) {
        eprintln!("{err}");
        return 2;
    }
    let metas = match capture::probe() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("探测显示器失败: {e}");
            return 1;
        }
    };
    if metas.is_empty() {
        eprintln!("没有探测到任何 Windows 显示器");
        return 1;
    }
    for m in &metas {
        let (lw, lh) = m.logical_size();
        println!(
            "{}{}",
            m.name,
            if m.primary { " (主显示器)" } else { "" }
        );
        println!(
            "  物理 {}x{} @ ({}, {})  旋转 {}°",
            m.width, m.height, m.rect.0, m.rect.1, m.orientation
        );
        println!(
            "  逻辑 {:.0}x{:.0}  DPI {}x{}  缩放 {:.2}",
            lw, lh, m.dpi_x, m.dpi_y, m.scale
        );
    }
    0
}
