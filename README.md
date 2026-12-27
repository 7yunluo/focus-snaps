# FocusSnapS

Linux Wayland（niri / wlroots 系）与 Windows（原生 Win32 + Direct2D）下的截图与标注工具：一次抓屏后在每个显示器上铺一层浮层，框选、标注、保存或复制。

![FocusSnapS 使用效果](docs/promo/focus-snaps-promo.png)

## 功能

- **多显示器**：每个显示器一个独立浮层，各自的分辨率、缩放与旋转互不干扰
- **跨屏框选**：选区可以横跨多块屏，各屏按同一套全局逻辑坐标拼接绘制，导出时按物理分辨率拼成一张整图
- **光标跟随**：框选时是十字准星，指针进到选区里变成移动光标，压到边/角上变成对应的伸缩光标；文字工具是 I 形
- **窗口选择**：悬停高亮整块窗口，单击选中；想自由框选就直接拖动，两种方式共存
- **分数缩放与旋转**：按输出实际像素换算，选区按物理分辨率导出，浮层所见即所得
- **选区**：8 个手柄缩放、内部拖动移动、方向键微调、`Ctrl+A` 全选当前屏
- **工具条**：框选完成后出现，抓住 `⠿` 把手可移动到顺手的位置，位置按屏记住
- **标注**：画笔、高亮、直线、箭头、矩形、椭圆、文字、序号、马赛克、裁剪；24 色调色板、线宽调节、撤销 / 重做
- **文字**：就地输入——文字、光标、虚线框直接出现在落点上，所见即所得，用系统界面字体；打字时滚轮可实时调字号，回车后虚线框能直接拖动改位置
- **跟随系统主题色**：选框、手柄、工具条高亮、调色板标记都用系统强调色，改主题色即时生效
- **默认完成动作是复制**，要落盘用 `Ctrl+S` 或工具条的「保存」
- **快速录屏（Windows）**：原生 Media Foundation H.264 MP4 编码，无需外部 ffmpeg；支持框选录屏（可点选窗口或跨屏拖选）、全屏录屏、录制中红框与防录进自身的悬浮控制条（暂停/继续、停止、取消），可在设置中选择分辨率、帧率、画质与保存目录

## 安装

### Linux (Wayland)

```bash
# Arch / pacman（在项目根目录）
./packaging/build-pkg.sh          # 打 tarball + makepkg -si，需要 sudo

# 或者只装到 ~/.local/bin
cargo install --path . --root ~/.local --force
```

装 `/usr/bin/FocusSnapS` 和桌面入口。依赖 `gtk4`、`gtk4-layer-shell`、`libnotify`；`wl-clipboard`（复制更可靠）与 `niri`（窗口选择）可选。

### Windows

原生 Win32 + Direct2D / DirectWrite 实现，单文件 `FocusSnapS.exe`，无外部 DLL 依赖：

```powershell
# 在项目根目录构建
.\packaging\build-win.ps1
# 或直接执行
cargo build --release
```

生成 `target\release\FocusSnapS.exe`。

## 用法

```
FocusSnapS                     Windows 下默认无黑框常驻系统托盘（再次运行可打开设置）；Linux 下打开浮层
FocusSnapS snap [-o 显示器]    单次打开浮层（Windows/Linux）
FocusSnapS record [--full] [-o 显示器] [--region x,y,w,h] [--duration 秒] [--out 路径.mp4]
                  [--fps 30] [--resolution 1080p] [--quality medium] [--cursor | --no-cursor]
                                 Windows 快速录屏（H.264 MP4；不带 --duration 时显示悬浮控制条）
FocusSnapS settings            Windows 下直接打开「设置」窗口（可录制修改快捷键、录屏规格、保存目录、开机自启）
FocusSnapS -o DP-2             只在指定显示器打开（Windows 下如 -o DISPLAY1）
FocusSnapS --cursor            抓屏时带上鼠标指针
FocusSnapS --tray [--hotkey Alt+Shift+S]
                               Windows 托盘与全局热键常驻模式

FocusSnapS grab -o 显示器 [--png 路径]
                                 抓一帧；不给 --png 时输出 8 字节头（宽、高，u32 小端）+ BGRA 到 stdout
FocusSnapS full [-o 显示器] [--png 路径]
                                 不打开浮层，直接整屏保存
FocusSnapS list                列出显示器模式、旋转、逻辑尺寸与缩放
FocusSnapS detect -o 显示器    试跑窗口识别并把结果打出来（排障用）
```

### Windows 常驻托盘与设置

- 双击 `FocusSnapS.exe` 即无黑框常驻后台并在任务栏托盘显示图标；默认全局热键为 `Alt+Shift+S`（区域截图）、`Alt+Shift+F`（整屏保存）和 `Win+Alt+R`（框选录屏，再次按下即可停止并保存；若被 Windows Game Bar 占用则自动跳过且不影响其他热键，可在设置中更换）。
- 左键单击托盘图标直接开始区域截图（录屏中则置顶控制条）；右键菜单支持：区域截图、延迟 3 秒截图、整屏保存、整屏复制、框选录屏、全屏录屏、开关抓屏指针、开关开机自启、打开截图/录屏目录、打开「设置...」窗口与退出；录屏期间右键菜单自动切换为停止、暂停/继续与取消。
- 「设置」窗口支持点击快捷键框直接按键录制自定义组合键（`BackSpace` 清除）、热键冲突检测、图形化选择截图与录屏保存目录、配置录屏规格（分辨率：原始 / 4K / 2K / 1080p / 720p / 480p，帧率：15 / 24 / 30 / 60 FPS，画质：流畅 / 标准 / 高清 / 超清，及是否录制鼠标指针）、默认画笔线宽、通知开关及开机自启动；配置保存在 `%APPDATA%\FocusSnapS\config.ini`。

### 浮层快捷键

| 按键 | 作用 |
| --- | --- |
| 单击窗口 | 选中整块窗口 |
| 拖动 | 自由框选区域（可以跨屏）/ 在选区内画标注 |
| 回车、空格、双击选区 | 复制到剪贴板（默认） |
| `Ctrl+S`、工具条「保存」 | 保存到图片目录 |
| `Ctrl+C` | 复制到剪贴板 |
| `Esc` | 退出 |
| `Ctrl+A` | 选中整块屏幕 |
| `Ctrl+Z` / `Ctrl+Shift+Z` | 撤销 / 重做 |
| 方向键 / `Shift`+方向键 | 微调选区 1px / 10px |
| 文字输入时滚轮 | 调整文字大小 |
| `Delete` | 清空选区与标注 |
| 右键 | 有选区时清空，无选区时退出 |
| `V B H L A R E T N M` | 选择、画笔、高亮、直线、箭头、矩形、椭圆、文字、序号、马赛克 |

工具按钮悬停可以看到名称与快捷键；调色板点工具条上的颜色圆点展开。

## 保存位置

- 截图：
  - Linux：默认 `$XDG_PICTURES_DIR/Screenshots`（未设置则为 `~/Pictures/Screenshots`）
  - Windows：默认系统「图片」目录的 `Screenshots` 子目录（通常为 `%USERPROFILE%\Pictures\Screenshots`）
  - 文件名均为 `年-月-日_时-分-秒.png`，重名自动加序号。可用环境变量 `FOCUSSNAPS_DIR` 覆盖。
- 录屏（Windows）：
  - 默认系统「视频」目录的 `Recordings` 子目录（通常为 `%USERPROFILE%\Videos\Recordings`）
  - 文件名为 `rec_年-月-日_时-分-秒.mp4`，重名自动加序号。可用环境变量 `FOCUSSNAPS_VIDEO_DIR` 覆盖。

## 已知限制

- 重新框选会重置标注（标注属于那一次选区）
- Linux 端需要合成器支持 `zwlr_screencopy_manager_v1` 与 `zwlr_layer_shell_v1`
- Linux 端文字输入依赖输入法，浮层需持有键盘焦点；分数缩放的输出上，浮层边缘可能有几个逻辑像素压不到（导出不受影响）
- Linux 端截图期间键盘由浮层接管：用 `-o` 只开单屏时会把焦点切到那块屏（退出时切回），多屏同时开浮层时键盘作用于当前焦点那一块
