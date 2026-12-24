# 极限录屏（jsrec）

轻量、原生的 Windows 录屏工具，Rust 编写。只面向最新版 Windows 10（2004+）/ 11；无 Electron / Qt / FFmpeg，**单个 exe，免安装**。

## 特性

- 区域录制 / 窗口录制（窗口被遮挡也能录，选框跟随窗口移动）
- 选框只有一圈细边框，**框内与框外都不拦截鼠标**，桌面上其它窗口照常操作；拖边缘 / 四角缩放，按住 **Shift 等比例**
- 分辨率预设（1024×768 / 1280×720 / 1920×1080）与自定义
- 鼠标高亮 + 点击效果（按下变色、扩散涟漪），直接画进视频
- 录制中 **Ctrl+1/2/3** 标注，**Ctrl+5/6** 放大 2 倍；录制中拖动工具条可连同录制框一起移动
- 标注工具：箭头、方框、文字；可选按键显示（画面底部居中）
- 录制系统声音和 / 或麦克风（两个独立开关，同时开启会混音）
- 帧率 24 / 30 / 60，品质（原画 / 高清 / 普通），编码器 GPU（硬件加速）/ CPU（软件）
- 全局快捷键（默认 Ctrl+Alt+R，可改），托盘图标常驻，可关闭到托盘
- 所有界面窗口都不会被录进视频

## 下载与运行

到 [Releases](../../releases) 下载 `jsrec-vX.Y.Z-windows-x64.zip`，解压后运行 `jsrec.exe`（可用同目录的 `.sha256` 校验）。
视频默认保存在 `视频\极限录屏`，设置保存在 `%APPDATA%\jsrec\config.ini`。

## 使用

```
   ┌────────────────────────────┐
   │                            │  ← 选框：只有细边框（#5865D8）
   │        录制区域             │     指针移到边缘 / 四角会变成缩放形状
   │                            │
   └────────────────────────────┘
   ┌────────────────────────────┐
   │ ⌜⌟ ⚙   1280 × 720   📁 🎙 🔊 🎥 ✕ │  ← 底部工具条（选框外侧）；拖空白处 = 移动选框
   └────────────────────────────┘
```

- 工具条图标：选择（取景框）/ 设定（齿轮）/ 打开文件夹（录完一段后出现）/ 麦克风开关 / 系统声音开关 / 摄像机（录制）/ 关闭。开关关闭时图标变灰并带斜线。悬停时中间显示文字提示。
- 工具条优先放在选框下方，下方放不下放上方，选区占满屏幕高度时才叠在选区底部。
- 录制中：边框变红，摄像机变成「■ 计时」，点它停止。

**录制中的快捷键**（只在录制期间占用）
- `Ctrl+1` / `2` / `3`：箭头 / 方框 / 文字。再按当前工具的键退出（清除全部标注），按其它键切换工具。
- `Ctrl+5`：以鼠标处为中心放大 2 倍并跟随鼠标；再按一次还原。
- `Ctrl+6`：以左上角为基点向右下放大 2 倍，画面固定不动；再按一次还原。
- 放大只作用于视频，屏幕上用黄框标出录到的范围。

**标注**（工具条铅笔按钮，录制前后都可用）：箭头 / 方框（按住拖动）、文字（单击后输入，回车完成、Esc 取消）；右键撤销。

**选择**
- 框选：拖动鼠标拉出新选框（按住 Shift 沿用上一个选框的宽高比；Esc / 右键取消）
- 窗口：单击要录制的窗口（Esc / 右键取消）；想改回自由选区用「框选」
- 分辨率：预设 / 自定义…

**设定**
- 帧率、品质、编码器
- 鼠标高亮、点击效果、按键显示（默认关；输入密码前请关掉）、关闭到托盘
- 快捷键（点击后按下新的组合键）、保存路径

## 从源码构建

需要 Rust 1.88+ 和 Windows SDK（Visual Studio Build Tools，用于嵌入图标与清单；缺少时只警告，exe 没有图标）。

```powershell
cargo build --release      # 产物 target\release\jsrec.exe
cargo test                 # 单元测试（几何 / 配置 / 特效 / 音频转换 / 图标解析）
```

## 发布（维护者）

1. 修改 `Cargo.toml` 的 `version`（并更新 `CHANGELOG.md`），提交。
2. 打 tag 并推送：`git tag v0.7.0 && git push origin v0.7.0`。
3. `.github/workflows/release.yml` 会在 `windows-latest` 上测试、构建、打包，并用 `gh release create` 创建 Release（自动生成发布说明，tag 含 `-` 视为预发布）。
   也可在 Actions 页面手动运行，只构建并上传产物，不发布。

工作流里的官方 Action 均为 Node 24 版本（`checkout@v6`、`cache@v5`、`upload-artifact@v7`），发布步骤不依赖第三方 Action；`.github/dependabot.yml` 会每周检查 Actions 更新。

## 技术与结构

| 环节 | 技术 |
|---|---|
| 抓取 | Windows.Graphics.Capture（经 windows-capture） |
| 编码 | Media Foundation，H.264 + AAC / MP4；可选 GPU 硬件编码或 CPU 软件编码 |
| 音频 | WASAPI：环回采集系统声音 + 默认麦克风，各自转 48kHz 立体声后混音；没有数据时按时间补静音以保持音画同步 |
| 界面 | 纯 Win32：分层窗口 + GDI 矢量图标 + 原生深色弹出菜单，无 UI 框架 |

```
src/ui.rs        工具条、选框层、菜单、对话框、托盘、录制状态机
src/recorder.rs  WGC 抓取 → 定时合成（鼠标特效）→ Media Foundation 编码；WASAPI 环回音频线程
src/annotate.rs  放大与箭头的计算和绘制（有单元测试）
src/keys.rs      按键显示的文字整理（有单元测试）
src/geom.rs      选框几何（移动 / 缩放 / Shift 等比例 / 边界）      ┐
src/config.rs    配置与码率换算                                      │ 纯逻辑，
src/effects.rs   鼠标高亮 / 点击涟漪的软件绘制                       │ 有单元测试
src/audio.rs     音频格式转换 / 重采样 / 混音                        │
src/ico.rs       .ico 解析（图标资源加载失败时的兜底）               ┘
assets/          图标（jsrec.svg → gen_ico.py → jsrec.ico）与应用清单（高 DPI、视觉样式）
vendor/          windows-capture 2.0.1 的本地副本（见下）
.github/         CI、Release 工作流与 Dependabot 配置
```

## 第三方

`vendor/windows-capture` 是 [windows-capture](https://github.com/NiiightmareXD/windows-capture) 2.0.1（MIT，见其中的 `LICENCE`）的本地副本，
相对上游只加了 `VideoSettingsBuilder::hardware(bool)` 以便切换 CPU / GPU 编码，详见 `vendor/windows-capture/JSREC-PATCH.md`。

## 限制

- 麦克风 / 系统声音都用系统默认设备；麦克风需要在 Windows「设置 → 隐私和安全性 → 麦克风」中允许桌面应用访问，否则会提示并只录其它来源。
- 同时录麦克风和系统声音时，外放可能被麦克风收进去产生回声，建议戴耳机。
- 选区必须在单个显示器内；最小 32×32。
- 画面合成在 CPU 上完成，1080p60 没问题，4K60 可能吃力；CPU 编码 + 原画品质时尤其吃力。
