//! 极限录屏 · 界面
//!
//! 几个置顶窗口各司其职，并且都设置了 WDA_EXCLUDEFROMCAPTURE（不会被录进视频）：
//! - **暗化层 dim**：覆盖整个虚拟桌面的分层窗口，只负责把选区以外调暗、画录制红框；平时鼠标穿透。
//!   「框选 / 选窗口」时才临时接收鼠标。
//! - **选框层 sel**：选区外一圈细边框 + 8 个白色拖动手柄；只有这一圈（以及肉眼不可见的 alpha=1 热区）能点，
//!   内部完全透明穿透，所以不会妨碍操作/拖动桌面上的其它窗口。
//! - **画笔层 ink**：标注时盖在录制范围上，接收鼠标画箭头 / 方框、放置文字。
//! - **标题栏 bar**：独立窗口，始终在选框外侧（上方；上方放不下就放下方），图标按钮：选择 / 设定 / 摄像机(录制) / 最小化 / 关闭。

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCSTR, PCWSTR, w};

use crate::annotate::{self, Mask, Shape, Tool};
use crate::config::Config;
use crate::geom::{self, Hit, MIN_SIZE, Rc};
use crate::ico;
use crate::keys::{self, KeyCast};
use crate::recorder::{self, Control, RecCfg, Shared, Source};

// ───────────────────────── 常量 ─────────────────────────

const WM_SAVED: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_TRAY: u32 = WM_APP + 2;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
const TIMER_REC: usize = 1;
const TIMER_TRACK: usize = 3;
const HOTKEY_ID: i32 = 1;
// 以下只在录制期间注册，平时不占用其它程序的 Ctrl+数字
const HOTKEY_TOOL0: i32 = 2; // 2..=4 = Ctrl+1..3 箭头/方框/文字
const HOTKEY_ZOOM_FOLLOW: i32 = 5;
const HOTKEY_ZOOM_CORNER: i32 = 6;
const REC_HOTKEYS: [(i32, u8); 5] = [
    (HOTKEY_TOOL0, b'1'),
    (HOTKEY_TOOL0 + 1, b'2'),
    (HOTKEY_TOOL0 + 2, b'3'),
    (HOTKEY_ZOOM_FOLLOW, b'5'),
    (HOTKEY_ZOOM_CORNER, b'6'),
];
const TOOLS: [Tool; 3] = [Tool::Arrow, Tool::Rect, Tool::Text];
const TIMER_ZOOM: usize = 4;
/// 放大范围提示框颜色
const AMBER: (u8, u8, u8) = (255, 196, 0);

// 逻辑像素（96dpi），使用时乘以系统缩放
const BAR_H: i32 = 36;
const BAR_MIN_W: i32 = 338;
const BAR_GAP: i32 = 10; // 标题栏与选框的间距
const HIT_M: i32 = 8; // 选框边缘的可点击范围
const CELL_W: i32 = 36; // 标题栏图标按钮宽度

const MIN_W: i32 = MIN_SIZE;
const MIN_H: i32 = MIN_SIZE;

const IDM_AREA: u32 = 101;
const IDM_WINDOW: u32 = 102;
const IDM_RES0: u32 = 110; // 110..=112 预设
const IDM_RES_CUSTOM: u32 = 113;
const IDM_FPS0: u32 = 120; // 120/121/122 = 24/30/60
const IDM_QUALITY0: u32 = 150; // 150/151/152 = 原画/高清/普通
const IDM_ENC_GPU: u32 = 160;
const IDM_ENC_CPU: u32 = 161;
const IDM_HIGHLIGHT: u32 = 130;
const IDM_TRAY: u32 = 132;
const IDM_TRAY_SHOW: u32 = 170;
const IDM_TRAY_EXIT: u32 = 171;
const IDM_CLICKFX: u32 = 131;
const IDM_KEYS: u32 = 133;
const IDM_TOOL0: u32 = 180; // 180..=182 = 箭头/方框/文字
const IDM_UNDO: u32 = 183;
const IDM_CLEAR: u32 = 184;
const IDM_MARK_OFF: u32 = 185;
const IDM_HOTKEY: u32 = 140;
const IDM_SAVEDIR: u32 = 141;

const PRESETS: [(i32, i32); 3] = [(1024, 768), (1280, 720), (1920, 1080)];
const FPS_LIST: [u32; 3] = [24, 30, 60];

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const C_TITLE: COLORREF = rgb(0x24, 0x24, 0x26);
const C_HOVER: COLORREF = rgb(58, 58, 62);
const C_CLOSE_HOVER: COLORREF = rgb(196, 43, 28);
const C_TEXT: COLORREF = rgb(240, 242, 246);
const C_DIM: COLORREF = rgb(140, 140, 148);
const C_DISABLED: COLORREF = rgb(84, 84, 90);
const C_OK: COLORREF = rgb(120, 214, 150);
const C_ERR: COLORREF = rgb(255, 128, 128);
const C_PANEL: COLORREF = rgb(31, 32, 36);

/// 选框颜色 #5865D8 与录制红色
const ACCENT: (u8, u8, u8) = (0x58, 0x65, 0xD8);
const RED: (u8, u8, u8) = (229, 72, 77);

const fn mul_alpha(c: u8, a: u8) -> u32 {
    c as u32 * a as u32 / 255
}
const fn premul(r: u8, g: u8, b: u8, a: u8) -> u32 {
    (a as u32) << 24 | mul_alpha(r, a) << 16 | mul_alpha(g, a) << 8 | mul_alpha(b, a)
}
/// alpha=1 的"几乎透明"像素：肉眼看不见，但能接收鼠标事件
const HOLE: u32 = 0x0100_0000;

/// 内嵌的图标数据：exe 里的图标资源加载失败（例如构建机没有 rc.exe）时用它兜底
const ICON_BYTES: &[u8] = include_bytes!("../assets/jsrec.ico");

/// MAKEINTRESOURCE：把整数资源 ID 当作"指针"传给 Win32。
/// 注意：不要写成字面量 `1usize as *const u16`——clippy 的 manual_dangling_ptr 会把它自动"修复"成
/// `ptr::dangling::<u16>()`，而那个指针的值是 2 而不是 1，会悄悄加载错资源（曾导致托盘图标空白）。
fn int_resource(id: u16) -> PCWSTR {
    PCWSTR(usize::from(id) as *const u16)
}

/// 加载 size×size 的程序图标：先从 exe 资源按尺寸加载，失败则从内嵌的 .ico 数据创建。
unsafe fn load_icon(hinst: HINSTANCE, size: i32) -> HICON {
    unsafe {
        if let Ok(h) = LoadImageW(Some(hinst), int_resource(1), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            && !h.is_invalid()
        {
            return HICON(h.0);
        }
        if let Some(img) = ico::pick(ICON_BYTES, size.max(16) as u32)
            && let Ok(h) = CreateIconFromResourceEx(img, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR)
        {
            return h;
        }
        HICON::default()
    }
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static DLG: RefCell<Option<Dlg>> = const { RefCell::new(None) };
}
static RESULT: Mutex<Option<Result<PathBuf, String>>> = Mutex::new(None);

/// 在 App 上执行闭包。若已被借用（窗口消息重入）则安静地返回 None。
fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}
fn with_dlg<R>(f: impl FnOnce(&mut Dlg) -> R) -> Option<R> {
    DLG.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

// ───────────────────────── 数据结构 ─────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Region,
    Window,
}

/// 当前交互：平时 Idle；框选 / 选窗口时暗化层临时接收鼠标
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Idle,
    Draw,
    Pick,
}

#[derive(Clone)]
struct WinInfo {
    hwnd: isize,
    rect: Rc,
    title: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hot {
    None,
    Select,
    Mark,
    Settings,
    Rec,
    Mic,
    Audio,
    Close,
    Folder,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuKind {
    Select,
    Mark,
    Settings,
}

enum Action {
    Menu(MenuKind),
    Record,
    ToggleAudio,
    ToggleMic,
    Close,
    OpenFolder,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Notice {
    Ok,
    Err,
    Info,
}

#[derive(Clone, Copy)]
enum DragKind {
    New,
    Move,
    BarMove,
    Resize(i32, i32),
}

struct Drag {
    kind: DragKind,
    start: (i32, i32),
    start_rect: Rc,
    bounds: Rc,
}

struct Rec {
    control: Option<Control>,
    shared: Arc<Shared>,
    hook: Option<HHOOK>,
    started: Instant,
    audio_checked: bool,
    /// 已画在暗化层上的放大范围
    view: Option<Rc>,
    /// 区域录制：(显示器, 起始录制范围, 起始选框左上角)
    region: Option<(Rc, Rc, (i32, i32))>,
}

struct Dib {
    hdc: HDC,
    bmp: HBITMAP,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl Dib {
    fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let screen = GetDC(None);
            let hdc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            SelectObject(hdc, bmp.into());
            Some(Self { hdc, bmp, bits: bits.cast(), w, h })
        }
    }
    fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.hdc);
            let _ = DeleteObject(self.bmp.into());
        }
    }
}

struct App {
    /// 标题栏窗口（也是对话框 / 菜单的所有者，故沿用 frame 这个名字）
    frame: HWND,
    dim: HWND,
    selw: HWND,
    ink: HWND,
    /// 画笔层位图与屏幕范围；Some = 正在画箭头
    ink_dib: Option<(Dib, Rc)>,
    /// 鼠标正按着拖一个箭头 / 方框
    ink_down: bool,
    annotating: bool,
    tool: Tool,
    marks: Arc<Mutex<Vec<Shape>>>,
    /// 正在输入的文字，以及输入前的前台窗口
    typing: Option<(Vec<u16>, isize)>,
    keyw: HWND,
    keycast: KeyCast,
    key_hook: Option<HHOOK>,
    hinst: HINSTANCE,
    icon: HICON,
    in_tray: bool,
    font: HFONT,
    font_bold: HFONT,
    scale: f32,

    virt: Rc,
    dim_dib: Option<Dib>,
    dim_rect: Rc,
    dim_visible: bool,
    sel_dib: Dib,
    dim_painted: Option<Rc>,
    sel_visible: bool,
    minimized: bool,

    mode: Mode,
    op: Op,
    /// 区域模式下的选区（被录制的区域）
    sel: Rc,
    target: Option<WinInfo>,
    hover: Option<WinInfo>,
    draw_rect: Option<Rc>,
    drag: Option<Drag>,
    last_aspect: f64,

    cfg: Config,
    hot: Hot,
    notice: Option<(String, Notice)>,
    notice_since: Option<Instant>,
    last_file: Option<PathBuf>,
    rec: Option<Rec>,
    saving: bool,
    hk_registered: bool,
}

struct TitleLayout {
    sel: Rc,
    mark: Rc,
    set: Rc,
    mid: Rc,
    rec: Rc,
    mic: Rc,
    audio: Rc,
    close: Rc,
    folder: Rc,
}

struct MenuState {
    frame: HWND,
    x: i32,
    y: i32,
    mode: Mode,
    fps: u32,
    highlight: bool,
    click_fx: bool,
    keys: bool,
    /// Some = 正在标注
    tool: Option<Tool>,
    quality: u8,
    hardware: bool,
    tray: bool,
    /// 工具条在屏幕下半部分时，菜单向上展开，避免盖住工具条
    up: bool,
    inner: (i32, i32),
}

// ───────────────────────── 小工具 ─────────────────────────

fn loword(v: isize) -> i32 {
    (v & 0xFFFF) as i16 as i32
}
fn hiword(v: isize) -> i32 {
    ((v >> 16) & 0xFFFF) as i16 as i32
}
fn to_rect(r: Rc) -> RECT {
    RECT { left: r.l, top: r.t, right: r.r, bottom: r.b }
}
fn from_rect(r: RECT) -> Rc {
    Rc::new(r.left, r.top, r.right, r.bottom)
}
fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}
fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}
fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

fn monitor_info_at(x: i32, y: i32) -> MONITORINFO {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
            mi.rcWork = mi.rcMonitor;
        }
        mi
    }
}
fn monitor_rect_at(x: i32, y: i32) -> Rc {
    from_rect(monitor_info_at(x, y).rcMonitor)
}
fn work_area_at(x: i32, y: i32) -> Rc {
    from_rect(monitor_info_at(x, y).rcWork)
}

fn frame_bounds(hwnd: HWND) -> Option<Rc> {
    let mut rc = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rc as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    Some(from_rect(rc))
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

struct EnumState {
    skip: Vec<isize>,
    point: (i32, i32),
    found: Option<WinInfo>,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let st = unsafe { &mut *(lparam.0 as *mut EnumState) };
    unsafe {
        if st.skip.contains(&(hwnd.0 as isize)) || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            return BOOL(1);
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
        if cloaked != 0 {
            return BOOL(1);
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut cls);
        let cls = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
        if cls == "Progman" || cls == "WorkerW" {
            return BOOL(1);
        }
        let title = window_text(hwnd);
        if title.is_empty() {
            return BOOL(1);
        }
        if let Some(r) = frame_bounds(hwnd)
            && r.contains(st.point.0, st.point.1)
            && r.w() > 0
            && r.h() > 0
        {
            st.found = Some(WinInfo { hwnd: hwnd.0 as isize, rect: r, title });
            return BOOL(0);
        }
    }
    BOOL(1)
}

fn videos_dir() -> PathBuf {
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None) {
            let s = p.to_string();
            CoTaskMemFree(Some(p.0 as *const c_void));
            if let Ok(s) = s {
                return PathBuf::from(s);
            }
        }
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into())).join("Videos")
}

fn default_save_dir() -> PathBuf {
    videos_dir().join("极限录屏")
}

fn new_output_path(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("无法创建保存目录：{e}"))?;
    let t = unsafe { GetLocalTime() };
    Ok(dir.join(format!(
        "录屏_{:04}{:02}{:02}_{:02}{:02}{:02}.mp4",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )))
}

/// 快捷键文字，如 "Ctrl+Alt+R"
fn hotkey_text(mods: u32, vk: u32) -> String {
    let mut parts: Vec<String> = vec![];
    if mods & MOD_CONTROL.0 != 0 {
        parts.push("Ctrl".into());
    }
    if mods & MOD_ALT.0 != 0 {
        parts.push("Alt".into());
    }
    if mods & MOD_SHIFT.0 != 0 {
        parts.push("Shift".into());
    }
    if mods & MOD_WIN.0 != 0 {
        parts.push("Win".into());
    }
    if vk != 0 {
        parts.push(match vk {
            0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
            0x70..=0x87 => format!("F{}", vk - 0x6F),
            0x20 => "Space".into(),
            _ => unsafe {
                let sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
                let mut buf = [0u16; 32];
                let n = GetKeyNameTextW((sc << 16) as i32, &mut buf);
                if n > 0 { String::from_utf16_lossy(&buf[..n as usize]) } else { format!("0x{vk:02X}") }
            },
        });
    }
    parts.join("+")
}

// ───────────────────────── 键盘钩子 ─────────────────────────

static KEY_EVENTS: Mutex<Vec<(u32, u8)>> = Mutex::new(Vec::new());

/// 只在录制且开启「按键显示」时安装；内容仅留在内存里用于画面提示。
unsafe extern "system" fn key_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
            let vk = (*(lparam.0 as *const KBDLLHOOKSTRUCT)).vkCode;
            let down = |k: VIRTUAL_KEY| GetAsyncKeyState(k.0 as i32) < 0;
            let mut mods = 0;
            for (on, bit) in [
                (down(VK_CONTROL), keys::CTRL),
                (down(VK_MENU), keys::ALT),
                (down(VK_SHIFT), keys::SHIFT),
                (down(VK_LWIN) || down(VK_RWIN), keys::WIN),
            ] {
                if on {
                    mods |= bit;
                }
            }
            if let Ok(mut q) = KEY_EVENTS.try_lock()
                && q.len() < 64
            {
                q.push((vk, mods));
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

fn install_key_hook() -> Option<HHOOK> {
    KEY_EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    unsafe {
        let hmod = GetModuleHandleW(PCWSTR::null()).ok()?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), Some(HINSTANCE(hmod.0)), 0).ok()
    }
}

// ───────────────────────── 绘图辅助 ─────────────────────────

/// 在预乘 alpha 像素上叠加一层颜色（source-over）
fn over(p: &mut u32, rgb: (u8, u8, u8), alpha: f32) {
    let a = (alpha * 255.0) as u32;
    let under = |shift: u32| (((*p >> shift) & 0xFF) * (255 - a) / 255) << shift;
    *p = premul(rgb.0, rgb.1, rgb.2, a as u8) + (under(24) | under(16) | under(8) | under(0));
}

/// 把整张位图贴到分层窗口的 (x, y) 处
fn present(hwnd: HWND, dib: &Dib, x: i32, y: i32) {
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    unsafe {
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&POINT { x, y }),
            Some(&SIZE { cx: dib.w, cy: dib.h }),
            Some(dib.hdc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

/// 用 GDI 把一行文字渲染成覆盖度蒙版；`edge` 为描边半径。空字符串返回 None。
fn text_mask(text: &str, size: i32, edge: i32) -> Option<Mask> {
    if text.is_empty() {
        return None;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let font = CreateFontW(
            -size,
            0,
            0,
            0,
            700,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        );
        let probe = Dib::new(1, 1)?;
        let old = SelectObject(probe.hdc, font.into());
        let mut rc = RECT::default();
        DrawTextW(probe.hdc, &mut wide, &mut rc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(probe.hdc, old);
        let (w, h) = ((rc.right + edge * 2 + 2).min(4096), rc.bottom + edge * 2);
        let mask = Dib::new(w, h).map(|mut dib| {
            let old = SelectObject(dib.hdc, font.into());
            SetTextColor(dib.hdc, rgb(255, 255, 255));
            SetBkMode(dib.hdc, TRANSPARENT);
            let mut at = RECT { left: edge, top: edge, right: w, bottom: h };
            DrawTextW(dib.hdc, &mut wide, &mut at, DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(dib.hdc, old);
            let _ = GdiFlush();
            let fill: Vec<u8> = dib.pixels().iter().map(|p| (p >> 8) as u8).collect();
            // 描边 = 邻域取最大值
            let mut grown = fill.clone();
            for y in 0..h {
                for x in 0..w {
                    let v = fill[(y * w + x) as usize];
                    if v == 0 || edge == 0 {
                        continue;
                    }
                    for ny in (y - edge).max(0)..=(y + edge).min(h - 1) {
                        for nx in (x - edge).max(0)..=(x + edge).min(w - 1) {
                            let g = &mut grown[(ny * w + nx) as usize];
                            *g = (*g).max(v);
                        }
                    }
                }
            }
            Mask { w, h, fill, edge: grown }
        });
        let _ = DeleteObject(font.into());
        mask
    }
}

fn fill_rect(px: &mut [u32], stride: usize, clip: Rc, r: Rc, color: u32) {
    if let Some(r) = r.intersect(&clip) {
        for y in r.t..r.b {
            let row = y as usize * stride;
            px[row + r.l as usize..row + r.r as usize].fill(color);
        }
    }
}

fn outline(px: &mut [u32], stride: usize, clip: Rc, r: Rc, t: i32, color: u32) {
    fill_rect(px, stride, clip, Rc::new(r.l - t, r.t - t, r.r + t, r.t), color);
    fill_rect(px, stride, clip, Rc::new(r.l - t, r.b, r.r + t, r.b + t), color);
    fill_rect(px, stride, clip, Rc::new(r.l - t, r.t, r.l, r.b), color);
    fill_rect(px, stride, clip, Rc::new(r.r, r.t, r.r + t, r.b), color);
}

unsafe fn gdi_fill(hdc: HDC, r: Rc, color: COLORREF) {
    unsafe {
        let br = CreateSolidBrush(color);
        FillRect(hdc, &to_rect(r), br);
        let _ = DeleteObject(br.into());
    }
}

unsafe fn gdi_round(hdc: HDC, r: Rc, radius: i32, fill: COLORREF) {
    unsafe {
        let br = CreateSolidBrush(fill);
        let pen = CreatePen(PS_NULL, 0, COLORREF(0));
        let ob = SelectObject(hdc, br.into());
        let op = SelectObject(hdc, pen.into());
        let _ = RoundRect(hdc, r.l, r.t, r.r, r.b, radius * 2, radius * 2);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
        let _ = DeleteObject(br.into());
        let _ = DeleteObject(pen.into());
    }
}

unsafe fn gdi_text(hdc: HDC, text: &str, r: Rc, color: COLORREF, flags: DRAW_TEXT_FORMAT) {
    unsafe {
        SetTextColor(hdc, color);
        SetBkMode(hdc, TRANSPARENT);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = to_rect(r);
        DrawTextW(hdc, &mut wide, &mut rc, flags | DT_NOPREFIX);
    }
}

unsafe fn gdi_line(hdc: HDC, x0: i32, y0: i32, x1: i32, y1: i32, width: i32, color: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        let op = SelectObject(hdc, pen.into());
        let _ = MoveToEx(hdc, x0, y0, None);
        let _ = LineTo(hdc, x1, y1);
        SelectObject(hdc, op);
        let _ = DeleteObject(pen.into());
    }
}

// ───────────────────────── 标题栏图标（GDI 矢量绘制，统一 16px 图标盒、2px 线宽） ─────────────────────────

unsafe fn gdi_polygon(hdc: HDC, pts: &[POINT], color: COLORREF) {
    unsafe {
        let br = CreateSolidBrush(color);
        let pen = CreatePen(PS_NULL, 0, COLORREF(0));
        let ob = SelectObject(hdc, br.into());
        let op = SelectObject(hdc, pen.into());
        let _ = Polygon(hdc, pts);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
        let _ = DeleteObject(br.into());
        let _ = DeleteObject(pen.into());
    }
}

/// 选择：四个角括号（取景框）
unsafe fn icon_select(hdc: HDC, c: Rc, col: COLORREF, s: i32) {
    let (cx, cy) = c.center();
    let arm = s * 2 / 3 + 1;
    let wd = (s / 4).max(2);
    for (sx, sy) in [(-1, -1), (1, -1), (1, 1), (-1, 1)] {
        let (x, y) = (cx + sx * s, cy + sy * s);
        unsafe {
            gdi_line(hdc, x, y, x - sx * arm, y, wd, col);
            gdi_line(hdc, x, y, x, y - sy * arm, wd, col);
        }
    }
}

/// 设定：齿轮
unsafe fn icon_gear(hdc: HDC, c: Rc, col: COLORREF, bg: COLORREF, s: i32) {
    let (cx, cy) = c.center();
    let (ro, ri) = (s as f64 + 1.0, s as f64 * 0.70);
    let mut pts = Vec::with_capacity(32);
    for i in 0..8 {
        let a = i as f64 * std::f64::consts::TAU / 8.0;
        for (da, r) in [(-0.34, ri), (-0.20, ro), (0.20, ro), (0.34, ri)] {
            let ang = a + da;
            pts.push(POINT {
                x: (cx as f64 + r * ang.cos()).round() as i32,
                y: (cy as f64 + r * ang.sin()).round() as i32,
            });
        }
    }
    let hr = ((s as f64 * 0.36) as i32).max(2);
    unsafe {
        gdi_polygon(hdc, &pts, col);
        gdi_round(hdc, Rc::new(cx - hr, cy - hr, cx + hr, cy + hr), hr, bg);
    }
}

/// 录制：摄像机（机身 + 镜头，与应用图标同款造型）
unsafe fn icon_camera(hdc: HDC, c: Rc, col: COLORREF, s: i32) {
    let (cx, cy) = c.center();
    let body = Rc::new(cx - s, cy - s * 5 / 8, cx + s * 3 / 8, cy + s * 5 / 8);
    let (x0, x1) = (cx + s / 2, cx + s + 1);
    let lens = [
        POINT { x: x0, y: cy - s / 5 },
        POINT { x: x1, y: cy - s * 11 / 20 },
        POINT { x: x1, y: cy + s * 11 / 20 },
        POINT { x: x0, y: cy + s / 5 },
    ];
    unsafe {
        gdi_round(hdc, body, (s / 4).max(2), col);
        gdi_polygon(hdc, &lens, col);
    }
}

/// 录制中：停止方块
unsafe fn icon_stop(hdc: HDC, c: Rc, col: COLORREF, s: i32) {
    let (cx, cy) = c.center();
    let h = s * 3 / 4;
    unsafe {
        gdi_round(hdc, Rc::new(cx - h, cy - h, cx + h, cy + h), (s / 5).max(1), col);
    }
}

/// 打开文件夹：文件夹造型
unsafe fn icon_folder(hdc: HDC, c: Rc, col: COLORREF, s: i32) {
    let (cx, cy) = c.center();
    let r = (s / 5).max(1);
    unsafe {
        gdi_round(hdc, Rc::new(cx - s, cy - s * 3 / 4, cx - s / 8, cy - s / 4), r, col); // 标签
        gdi_round(hdc, Rc::new(cx - s, cy - s / 2, cx + s, cy + s * 3 / 4), r + 1, col); // 本体
    }
}

/// 音频开关：喇叭（开：带两道声波；关：灰色 + 斜线）
unsafe fn icon_speaker(hdc: HDC, c: Rc, col: COLORREF, s: i32, on: bool) {
    let (cx, cy) = c.center();
    let wd = (s / 4).max(2);
    let pts = [
        POINT { x: cx - s, y: cy - s / 3 },
        POINT { x: cx - s / 3, y: cy - s / 3 },
        POINT { x: cx + s / 5, y: cy - s * 3 / 4 },
        POINT { x: cx + s / 5, y: cy + s * 3 / 4 },
        POINT { x: cx - s / 3, y: cy + s / 3 },
        POINT { x: cx - s, y: cy + s / 3 },
    ];
    unsafe {
        gdi_polygon(hdc, &pts, col);
        if on {
            let pen = CreatePen(PS_SOLID, wd, col);
            let op = SelectObject(hdc, pen.into());
            let cxc = cx + s / 6;
            for r in [s / 2, s * 19 / 20] {
                let k = (r as f64 * std::f64::consts::FRAC_1_SQRT_2) as i32; // 取 ±45° 的圆弧
                let _ = Arc(hdc, cxc - r, cy - r, cxc + r, cy + r, cxc + k, cy + k, cxc + k, cy - k);
            }
            SelectObject(hdc, op);
            let _ = DeleteObject(pen.into());
        } else {
            gdi_line(hdc, cx - s, cy - s, cx + s, cy + s, wd, col);
        }
    }
}

/// 麦克风开关：话筒（开：正常；关：灰色 + 斜线）
unsafe fn icon_mic(hdc: HDC, c: Rc, col: COLORREF, s: i32, on: bool) {
    let (cx, cy) = c.center();
    let wd = (s / 4).max(2);
    let cap_w = s * 3 / 8;
    unsafe {
        // 话筒头（胶囊）
        gdi_round(hdc, Rc::new(cx - cap_w, cy - s, cx + cap_w, cy + s / 8), cap_w, col);
        // 拾音支架（下半圆弧）+ 立柱 + 底座
        let pen = CreatePen(PS_SOLID, wd, col);
        let op = SelectObject(hdc, pen.into());
        let (ay, r) = (cy - s / 8, s * 3 / 4);
        let _ = Arc(hdc, cx - r, ay - r, cx + r, ay + r, cx - r, ay, cx + r, ay);
        SelectObject(hdc, op);
        let _ = DeleteObject(pen.into());
        gdi_line(hdc, cx, ay + r, cx, cy + s, wd, col);
        gdi_line(hdc, cx - s / 2, cy + s, cx + s / 2, cy + s, wd, col);
        if !on {
            gdi_line(hdc, cx - s, cy - s, cx + s, cy + s, wd, col);
        }
    }
}

unsafe fn icon_close(hdc: HDC, c: Rc, col: COLORREF, s: i32) {
    let (cx, cy) = c.center();
    let d = s * 4 / 5;
    let wd = (s / 4).max(2);
    unsafe {
        gdi_line(hdc, cx - d, cy - d, cx + d, cy + d, wd, col);
        gdi_line(hdc, cx - d, cy + d, cx + d, cy - d, wd, col);
    }
}

// ───────────────────────── App ─────────────────────────

impl App {
    fn px(&self, v: i32) -> i32 {
        (v as f32 * self.scale).round() as i32
    }
    fn th(&self) -> i32 {
        self.px(BAR_H)
    }
    fn busy(&self) -> bool {
        self.rec.is_some() || self.saving
    }

    /// 被录制的区域：区域模式 = 选区，窗口模式 = 目标窗口
    fn frame_rect(&self) -> Rc {
        match (&self.mode, &self.target) {
            (Mode::Window, Some(t)) => t.rect,
            _ => self.sel,
        }
    }
    fn inner_rect(&self) -> Rc {
        self.frame_rect()
    }
    /// 标题栏窗口当前矩形
    fn outer_rect(&self) -> Rc {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.frame, &mut r);
        }
        from_rect(r)
    }

    /// 工具条位置：始终在选框外侧——优先下方；下方放不下放上方；都放不下（选区占满屏幕高度）才叠在选区底部
    fn bar_rect(&self) -> Rc {
        let f = self.frame_rect();
        let t = self.th();
        let bw = f.w().max(self.px(BAR_MIN_W));
        let (cx, cy) = f.center();
        let wa = work_area_at(cx, cy);
        let gap = self.px(BAR_GAP);
        let x = f.l.clamp(wa.l, (wa.r - bw).max(wa.l));
        let y = if f.b + gap + t <= wa.b {
            f.b + gap
        } else if f.t - gap - t >= wa.t {
            f.t - gap - t
        } else {
            (f.b - gap - t).max(wa.t)
        };
        Rc::new(x, y, x + bw, y + t)
    }

    fn place_bar(&self) {
        if self.minimized {
            return;
        }
        let r = self.bar_rect();
        unsafe {
            let _ = SetWindowPos(self.frame, Some(HWND_TOPMOST), r.l, r.t, r.w(), r.h(), SWP_NOACTIVATE);
        }
    }

    fn raise_all(&self) {
        if self.minimized {
            return;
        }
        let mut order = vec![self.dim];
        if self.sel_visible {
            order.push(self.selw);
        }
        if self.annotating {
            order.push(self.ink);
        }
        order.push(self.frame);
        for h in order {
            unsafe {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.frame), None, false);
        }
    }

    /// 选区 / 目标窗口 / 模式变化后，统一刷新三个窗口
    fn relayout(&mut self) {
        if self.minimized {
            return;
        }
        self.refresh_dim(false);
        self.update_sel_window();
        self.refresh_ink();
        self.place_bar();
        self.repaint();
    }

    // ───────────── 标题栏 ─────────────

    fn title_layout(&self, w: i32) -> TitleLayout {
        let p = |v: i32| self.px(v);
        let t = self.th();
        let (pad, cw, gap) = (p(4), p(CELL_W), p(2));
        let sel = Rc::new(p(6), pad, p(6) + cw, t - pad);
        let mark = Rc::new(sel.r + gap, pad, sel.r + gap + cw, t - pad);
        let set = Rc::new(mark.r + gap, pad, mark.r + gap + cw, t - pad);
        let close = Rc::new(w - p(6) - cw, pad, w - p(6), t - pad);
        // 录制中，摄像机按钮变宽以显示计时
        let rec_w = if self.rec.is_some() { cw + p(52) } else { cw };
        let rec = Rc::new(close.l - gap - rec_w, pad, close.l - gap, t - pad);
        let audio = Rc::new(rec.l - gap - cw, pad, rec.l - gap, t - pad); // 系统声音开关在录制按钮左侧
        let mic = Rc::new(audio.l - gap - cw, pad, audio.l - gap, t - pad); // 麦克风开关再往左
        // 录完一段后出现「打开文件夹」按钮（提示文字本身不拦截鼠标，所以工具条空白处始终可拖动）
        let folder = if self.last_file.is_some() {
            Rc::new(mic.l - gap - cw, pad, mic.l - gap, t - pad)
        } else {
            Rc::new(0, 0, 0, 0)
        };
        let mid_r = if self.last_file.is_some() { folder.l } else { rec.l };
        let mid = Rc::new(set.r + p(8), 0, mid_r - p(8), t);
        TitleLayout { sel, mark, set, mid, rec, mic, audio, close, folder }
    }

    fn hit_hot(&self, x: i32, y: i32) -> Hot {
        let w = self.outer_rect().w();
        let l = self.title_layout(w);
        if l.close.contains(x, y) {
            Hot::Close
        } else if l.mic.contains(x, y) {
            Hot::Mic
        } else if l.audio.contains(x, y) {
            Hot::Audio
        } else if l.rec.contains(x, y) {
            Hot::Rec
        } else if l.mark.contains(x, y) {
            Hot::Mark
        } else if l.sel.contains(x, y) {
            Hot::Select
        } else if l.set.contains(x, y) {
            Hot::Settings
        } else if l.folder.contains(x, y) {
            Hot::Folder
        } else {
            Hot::None
        }
    }

    fn hot_enabled(&self, h: Hot) -> bool {
        match h {
            Hot::Select | Hot::Settings => !self.busy() && self.op == Op::Idle,
            Hot::Mark => !self.saving && self.op == Op::Idle,
            Hot::Rec => !self.saving,
            Hot::Close => !self.busy(),
            Hot::Folder => self.last_file.is_some(),
            Hot::Audio | Hot::Mic => !self.busy(),
            _ => true,
        }
    }

    fn mid_text(&self) -> (String, COLORREF) {
        if self.hot != Hot::None && self.hot_enabled(self.hot) {
            let hint = match self.hot {
                Hot::Select => "选择".to_string(),
                Hot::Mark => "标注".to_string(),
                Hot::Settings => "设定".to_string(),
                Hot::Rec if self.rec.is_some() => "停止录制".to_string(),
                Hot::Rec => format!("开始录制　{}", hotkey_text(self.cfg.hk_mods, self.cfg.hk_vk)),
                Hot::Mic => {
                    if self.cfg.mic {
                        "录制麦克风：开".to_string()
                    } else {
                        "录制麦克风：关".to_string()
                    }
                }
                Hot::Audio => {
                    if self.cfg.audio {
                        "录制系统声音：开".to_string()
                    } else {
                        "录制系统声音：关".to_string()
                    }
                }
                Hot::Folder => self
                    .last_file
                    .as_ref()
                    .and_then(|p| p.parent())
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|| "打开保存文件夹".to_string()),
                _ => "关闭".to_string(),
            };
            return (hint, C_TEXT);
        }
        if self.saving {
            return ("正在保存…".into(), C_DIM);
        }
        let zoom = self.rec.as_ref().map_or(0, |r| r.shared.zoom.load(Ordering::Relaxed));
        let zoomed = zoom != 0;
        let hint = match (self.annotating, zoomed) {
            _ if self.typing.is_some() => Some("回车完成 · Esc 取消"),
            (true, true) => Some("标注中 · 已放大"),
            (true, false) => Some("标注中 · 右键撤销"),
            (false, true) if zoom == recorder::ZOOM_CORNER => Some("已放大 · Ctrl+6 还原"),
            (false, true) => Some("已放大 · Ctrl+5 还原"),
            (false, false) => None,
        };
        if let Some(h) = hint {
            return (h.into(), C_TEXT);
        }
        if let Some((msg, kind)) = &self.notice {
            return (
                msg.clone(),
                match kind {
                    Notice::Ok => C_OK,
                    Notice::Err => C_ERR,
                    Notice::Info => C_TEXT,
                },
            );
        }
        let s = match (&self.mode, &self.target) {
            (Mode::Window, Some(t)) => format!("{}  ·  {} × {}", t.title, t.rect.w(), t.rect.h()),
            _ => {
                let i = self.frame_rect();
                if self.rec.is_some() {
                    format!("{} × {}  ·  {} fps", i.w() & !1, i.h() & !1, self.cfg.fps)
                } else {
                    format!("{} × {}", i.w(), i.h())
                }
            }
        };
        (s, C_DIM)
    }

    fn paint(&self, hdc: HDC, w: i32, h: i32) {
        let l = self.title_layout(w);
        let p = |v: i32| self.px(v);
        let s = p(8); // 图标半边长（16px 图标盒）
        unsafe {
            gdi_fill(hdc, Rc::new(0, 0, w, h), C_TITLE);
            for (r, hot) in [
                (l.sel, Hot::Select),
                (l.mark, Hot::Mark),
                (l.set, Hot::Settings),
                (l.folder, Hot::Folder),
                (l.mic, Hot::Mic),
                (l.audio, Hot::Audio),
                (l.rec, Hot::Rec),
                (l.close, Hot::Close),
            ] {
                if r.w() == 0 {
                    continue; // 没有这个按钮
                }
                let enabled = self.hot_enabled(hot);
                let hovered = self.hot == hot && enabled;
                let bg = if hovered { if hot == Hot::Close { C_CLOSE_HOVER } else { C_HOVER } } else { C_TITLE };
                let active = hot == Hot::Mark && self.annotating;
                let bg = if active { rgb(ACCENT.0, ACCENT.1, ACCENT.2) } else { bg };
                if hovered || active {
                    gdi_round(hdc, r, p(6), bg);
                }
                let col = if enabled { C_TEXT } else { C_DISABLED };
                match hot {
                    Hot::Select => icon_select(hdc, r, col, s),
                    Hot::Mark => {
                        // 铅笔
                        let (cx, cy) = r.center();
                        gdi_line(hdc, cx - s / 3, cy + s / 3, cx + s * 3 / 4, cy - s * 3 / 4, (s / 2).max(3), col);
                        let tip = [(cx - s, cy + s), (cx - s * 2 / 3, cy + s / 5), (cx - s / 5, cy + s * 2 / 3)];
                        gdi_polygon(hdc, &tip.map(|(x, y)| POINT { x, y }), col);
                    }
                    Hot::Settings => icon_gear(hdc, r, col, bg, s),
                    Hot::Folder => icon_folder(hdc, r, col, s),
                    Hot::Mic => icon_mic(hdc, r, if enabled && !self.cfg.mic { C_DIM } else { col }, s, self.cfg.mic),
                    Hot::Audio => {
                        icon_speaker(hdc, r, if enabled && !self.cfg.audio { C_DIM } else { col }, s, self.cfg.audio)
                    }
                    Hot::Close => icon_close(hdc, r, col, s),
                    _ => {
                        if let Some(rec) = &self.rec {
                            // 停止方块 + 计时
                            let icon_cell = Rc::new(r.l, r.t, r.l + p(CELL_W), r.b);
                            icon_stop(hdc, icon_cell, C_TEXT, s);
                            let secs = rec.started.elapsed().as_secs();
                            let t = if secs >= 3600 {
                                format!("{:01}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
                            } else {
                                format!("{:02}:{:02}", secs / 60, secs % 60)
                            };
                            SelectObject(hdc, self.font_bold.into());
                            gdi_text(
                                hdc,
                                &t,
                                Rc::new(icon_cell.r - p(4), r.t, r.r, r.b),
                                C_TEXT,
                                DT_VCENTER | DT_SINGLELINE,
                            );
                        } else {
                            icon_camera(hdc, r, col, s); // 与其它按钮同色
                        }
                    }
                }
            }
            if l.mid.w() > p(60) {
                SelectObject(hdc, self.font.into());
                let (text, col) = self.mid_text();
                gdi_text(
                    hdc,
                    &text,
                    l.mid,
                    col,
                    DT_CENTER
                        | DT_VCENTER
                        | DT_SINGLELINE
                        | if self.hot == Hot::Folder { DT_PATH_ELLIPSIS } else { DT_END_ELLIPSIS },
                );
            }
        }
    }

    fn set_notice(&mut self, msg: impl Into<String>, kind: Notice) {
        self.notice = Some((msg.into(), kind));
        self.notice_since = Some(Instant::now());
    }

    fn set_hot(&mut self, h: Hot) {
        if self.hot != h {
            self.hot = h;
            self.repaint();
        }
    }

    fn on_click(&mut self, x: i32, y: i32) -> Option<Action> {
        let hot = self.hit_hot(x, y);
        if hot != Hot::None && !self.hot_enabled(hot) {
            return None;
        }
        match hot {
            Hot::Select => Some(Action::Menu(MenuKind::Select)),
            Hot::Mark => Some(Action::Menu(MenuKind::Mark)),
            Hot::Settings => Some(Action::Menu(MenuKind::Settings)),
            Hot::Rec => Some(Action::Record),
            Hot::Audio => Some(Action::ToggleAudio),
            Hot::Mic => Some(Action::ToggleMic),
            Hot::Close => Some(Action::Close),
            Hot::Folder => Some(Action::OpenFolder),
            Hot::None => None,
        }
    }

    /// 标题栏按下：命中按钮 → 动作；点在空白处 → 开始拖动整个录制框
    fn bar_down(&mut self, x: i32, y: i32) -> Option<Action> {
        let a = self.on_click(x, y);
        if a.is_none()
            && self.hit_hot(x, y) == Hot::None
            && self.mode == Mode::Region
            && self.op == Op::Idle
            && (!self.busy() || self.rec.is_some())
        {
            let p = cursor_pos();
            self.begin_drag(DragKind::BarMove, p, self.frame);
        }
        a
    }

    // ───────────── 暗化层 ─────────────

    fn dim_visuals(&self) -> Vec<(Rc, u8)> {
        // kind: 0 框选中的新选框  1 窗口悬停  2 窗口已选  3 录制红框  4 放大范围（全部只画边框）
        if let Some(rec) = &self.rec {
            let mut v = vec![(self.frame_rect(), 3)];
            if let Some(r) = rec.view {
                v.push((r.inflate(-(self.scale.round() as i32).max(1) * 2), 4));
            }
            return v;
        }
        if self.saving {
            return vec![];
        }
        match self.op {
            Op::Draw => self.draw_rect.map(|r| vec![(r, 0)]).unwrap_or_default(),
            Op::Pick => self.hover.as_ref().map(|h| vec![(h.rect, 1)]).unwrap_or_default(),
            Op::Idle => match self.mode {
                Mode::Region => vec![],
                Mode::Window => self.target.as_ref().map(|t| vec![(t.rect, 2)]).unwrap_or_default(),
            },
        }
    }

    /// 刷新暗化层（现在只用来画细边框 / 录制红框 / 框选与选窗口时接收鼠标）。
    /// 按需分配：没有东西要画时隐藏窗口并释放位图；平时只包住要画的区域，框选 / 选窗口时才铺满桌面。
    fn refresh_dim(&mut self, full: bool) {
        let vs = self.dim_visuals();
        let pad = self.px(14);
        let nb = vs.iter().map(|(r, _)| r.inflate(pad)).reduce(|a, b| a.union(&b));
        let want = if self.minimized {
            None
        } else if self.op != Op::Idle && !self.busy() {
            Some(self.virt)
        } else {
            nb.and_then(|r| r.intersect(&self.virt))
        };
        let Some(area) = want else {
            if self.dim_visible {
                unsafe {
                    let _ = ShowWindow(self.dim, SW_HIDE);
                }
                self.dim_visible = false;
            }
            self.dim_dib = None;
            self.dim_painted = None;
            return;
        };
        let mut full = full;
        if self.dim_dib.is_none() || self.dim_rect != area {
            let Some(d) = Dib::new(area.w(), area.h()) else { return };
            self.dim_dib = Some(d);
            self.dim_rect = area;
            unsafe {
                let _ = SetWindowPos(self.dim, Some(HWND_TOPMOST), area.l, area.t, area.w(), area.h(), SWP_NOACTIVATE);
            }
            full = true;
        }
        let dirty = if full {
            Some(area)
        } else {
            match (self.dim_painted, nb) {
                (Some(a), Some(b)) => Some(a.union(&b)),
                (a, b) => a.or(b),
            }
        };
        if let Some(d) = dirty {
            self.paint_dim(&vs, d);
            self.present_dim(d);
        }
        self.dim_painted = nb;
        if !self.dim_visible {
            unsafe {
                let _ = ShowWindow(self.dim, SW_SHOWNA);
            }
            self.dim_visible = true;
            self.raise_all();
        }
    }

    fn paint_dim(&mut self, vs: &[(Rc, u8)], dirty: Rc) {
        let area = self.dim_rect;
        let Some(d) = dirty.intersect(&area) else { return };
        let (vx, vy) = (area.l, area.t);
        let stride = area.w() as usize;
        let clip = d.offset(-vx, -vy);
        // 平时完全透明；框选 / 选窗口时用肉眼不可见的 alpha=1 来接收鼠标
        let base = if self.busy() || self.op == Op::Idle { 0 } else { HOLE };
        let bw = (self.scale.round() as i32).max(1);
        let Some(dib) = self.dim_dib.as_mut() else { return };
        let px = dib.pixels();
        fill_rect(px, stride, clip, clip, base);
        let acc = premul(ACCENT.0, ACCENT.1, ACCENT.2, 255);
        for &(r, kind) in vs {
            let r = r.offset(-vx, -vy);
            match kind {
                // 框选中的新选框 / 已选窗口：细边框；选窗口时的悬停高亮稍粗一点，便于看清；录制红框
                0 | 2 => outline(px, stride, clip, r, bw, acc),
                1 => outline(px, stride, clip, r, bw + 1, acc),
                4 => outline(px, stride, clip, r, bw * 2, premul(AMBER.0, AMBER.1, AMBER.2, 255)),
                _ => outline(px, stride, clip, r, bw, premul(RED.0, RED.1, RED.2, 255)),
            }
        }
    }

    fn present_dim(&self, dirty: Rc) {
        let area = self.dim_rect;
        let (Some(dib), Some(d)) = (&self.dim_dib, dirty.intersect(&area)) else { return };
        let rc = to_rect(d.offset(-area.l, -area.t));
        let dst = POINT { x: area.l, y: area.t };
        let size = SIZE { cx: area.w(), cy: area.h() };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: &dst,
            psize: &size,
            hdcSrc: dib.hdc,
            pptSrc: &src,
            crKey: COLORREF(0),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &rc,
        };
        unsafe {
            let _ = UpdateLayeredWindowIndirect(self.dim, &info);
        }
    }

    /// 平时暗化层鼠标穿透；框选 / 选窗口时才接收鼠标
    fn set_dim_interactive(&self, on: bool) {
        unsafe {
            let ex = GetWindowLongPtrW(self.dim, GWL_EXSTYLE);
            let t = WS_EX_TRANSPARENT.0 as isize;
            SetWindowLongPtrW(self.dim, GWL_EXSTYLE, if on { ex & !t } else { ex | t });
        }
    }

    // ───────────── 选框层（边框 + 手柄 + 不可见热区） ─────────────

    fn sel_should_show(&self) -> bool {
        self.mode == Mode::Region && self.op == Op::Idle && !self.busy() && !self.minimized
    }

    fn update_sel_window(&mut self) {
        if !self.sel_should_show() {
            if self.sel_visible {
                unsafe {
                    let _ = ShowWindow(self.selw, SW_HIDE);
                }
                self.sel_visible = false;
            }
            return;
        }
        self.render_sel();
        if !self.sel_visible {
            unsafe {
                let _ = ShowWindow(self.selw, SW_SHOWNA);
            }
            self.sel_visible = true;
            self.raise_all();
        }
    }

    fn render_sel(&mut self) {
        let m = self.px(HIT_M);
        let r = self.sel;
        let win = r.inflate(m);
        let (ww, wh) = (win.w(), win.h());
        if self.sel_dib.w < ww || self.sel_dib.h < wh {
            let (nw, nh) = (ww.max(self.sel_dib.w), wh.max(self.sel_dib.h));
            if let Some(d) = Dib::new(nw, nh) {
                self.sel_dib = d;
            } else {
                return;
            }
        }
        let stride = self.sel_dib.w as usize;
        let clip = Rc::new(0, 0, ww, wh);
        let loc = Rc::new(m, m, m + r.w(), m + r.h());
        let s = self.scale;
        let bw = (s.round() as i32).max(1);
        let acc = premul(ACCENT.0, ACCENT.1, ACCENT.2, 255);
        let px = self.sel_dib.pixels();
        fill_rect(px, stride, clip, clip, HOLE); // 整圈热区：alpha=1，看不见但能点
        let inner = loc.inflate(-m);
        if inner.w() > 0 && inner.h() > 0 {
            fill_rect(px, stride, clip, inner, 0); // 内部完全透明 → 鼠标穿透到桌面
        }
        outline(px, stride, clip, loc, bw, acc); // 只有蓝色边框；缩放靠边缘 / 四角的隐形热区（指针会变成缩放形状）

        let dst = POINT { x: win.l, y: win.t };
        let size = SIZE { cx: ww, cy: wh };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: &dst,
            psize: &size,
            hdcSrc: self.sel_dib.hdc,
            pptSrc: &src,
            crKey: COLORREF(0),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: std::ptr::null(),
        };
        unsafe {
            let _ = UpdateLayeredWindowIndirect(self.selw, &info);
        }
    }

    // ───────────── 拖动选框 / 标题栏 ─────────────

    fn begin_drag(&mut self, kind: DragKind, pt: (i32, i32), capture: HWND) {
        let (cx, cy) = self.sel.center();
        if self.sel.h() > 0 {
            self.last_aspect = self.sel.w() as f64 / self.sel.h() as f64;
        }
        self.drag = Some(Drag { kind, start: pt, start_rect: self.sel, bounds: monitor_rect_at(cx, cy) });
        self.notice = None;
        unsafe {
            SetCapture(capture);
        }
    }

    fn sel_down(&mut self, x: i32, y: i32) {
        if self.busy() || self.op != Op::Idle || self.mode != Mode::Region {
            return;
        }
        let kind = match geom::hit_test(self.sel, x, y, self.px(HIT_M)) {
            Hit::Handle(hx, hy) => DragKind::Resize(hx, hy),
            Hit::Inside => DragKind::Move,
            Hit::Outside => return,
        };
        self.begin_drag(kind, (x, y), self.selw);
    }

    /// 拖动 / 缩放（Shift = 等比例）
    fn drag_move(&mut self, x: i32, y: i32) {
        let Some(d) = &self.drag else { return };
        let (dx, dy) = (x - d.start.0, y - d.start.1);
        let r = match d.kind {
            // 录制中不能跨显示器
            DragKind::Move | DragKind::BarMove => {
                let bounds = if self.rec.is_some() { d.bounds } else { monitor_rect_at(x, y) };
                geom::move_rect(d.start_rect, dx, dy, bounds)
            }
            DragKind::Resize(hx, hy) => geom::resize(d.start_rect, hx, hy, dx, dy, shift_down(), d.bounds),
            DragKind::New => return,
        };
        if r != self.sel {
            self.sel = r;
            self.follow_region();
            self.relayout();
        }
    }

    /// 录制中选框移动后，让抓取范围和按键提示条跟上
    fn follow_region(&mut self) {
        let Some(rec) = &self.rec else { return };
        let Some((mon, area, start)) = rec.region else { return };
        let dx = (self.sel.l - start.0).clamp((mon.l - area.l).min(0), (mon.r - area.r).max(0));
        let dy = (self.sel.t - start.1).clamp((mon.t - area.t).min(0), (mon.b - area.b).max(0));
        if let Ok(mut o) = rec.shared.offset.lock() {
            *o = (dx, dy);
        }
        self.place_keys();
    }

    /// 按键提示条贴在录制范围底部居中
    fn place_keys(&self) {
        let f = self.frame_rect();
        let mut r = RECT::default();
        unsafe {
            if GetWindowRect(self.keyw, &mut r).is_ok() {
                let x = f.center().0 - (r.right - r.left) / 2;
                let y = f.b - (recorder::KEYS_MARGIN * self.scale) as i32 - (r.bottom - r.top);
                let _ = SetWindowPos(self.keyw, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn drag_end(&mut self) {
        if self.drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.save_frame();
        }
    }

    // ───────────── 框选 / 选窗口（暗化层临时接收鼠标） ─────────────

    fn begin_op(&mut self, op: Op, msg: &str) {
        if self.busy() || self.minimized {
            return;
        }
        self.end_op();
        self.stop_drawing();
        self.op = op;
        self.hover = None;
        self.draw_rect = None;
        self.drag = None;
        self.set_dim_interactive(true);
        self.set_notice(msg, Notice::Info);
        self.update_sel_window();
        self.refresh_dim(true);
        self.raise_all();
        unsafe {
            let _ = SetForegroundWindow(self.frame); // 让 Esc 能被标题栏收到
        }
        self.repaint();
    }

    fn start_draw(&mut self) {
        self.begin_op(Op::Draw, "拖动鼠标框选录制区域（按住 Shift 等比例）　·　Esc / 右键取消");
    }

    fn start_pick(&mut self) {
        self.begin_op(Op::Pick, "单击要录制的窗口　·　Esc / 右键取消");
    }

    /// 结束框选 / 选窗口，回到平时状态
    fn end_op(&mut self) {
        if self.op == Op::Idle {
            return;
        }
        if self.drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.op = Op::Idle;
        self.draw_rect = None;
        self.hover = None;
        self.set_dim_interactive(false);
        if matches!(self.notice, Some((_, Notice::Info))) {
            self.notice = None;
        }
        self.refresh_dim(true);
        self.update_sel_window();
        self.place_bar();
        self.repaint();
    }

    fn dim_down(&mut self, x: i32, y: i32) {
        match self.op {
            Op::Draw if self.drag.is_none() => {
                if self.sel.h() > 0 {
                    self.last_aspect = self.sel.w() as f64 / self.sel.h() as f64;
                }
                self.drag = Some(Drag {
                    kind: DragKind::New,
                    start: (x, y),
                    start_rect: self.sel,
                    bounds: monitor_rect_at(x, y),
                });
                unsafe {
                    SetCapture(self.dim);
                }
            }
            Op::Pick => self.pick_click(),
            _ => {}
        }
    }

    fn dim_move(&mut self, x: i32, y: i32) {
        match self.op {
            Op::Draw => {
                if let Some(d) = &self.drag {
                    let aspect = shift_down().then_some(self.last_aspect.max(0.1));
                    let r = geom::new_rect(d.start, (x, y), aspect, d.bounds);
                    if self.draw_rect != Some(r) {
                        self.draw_rect = Some(r);
                        self.refresh_dim(false);
                    }
                }
            }
            Op::Pick => self.pick_move(x, y),
            Op::Idle => {}
        }
    }

    fn dim_up(&mut self) {
        if self.op == Op::Draw && self.drag.is_some() {
            match self.draw_rect.filter(|r| r.w() >= MIN_W && r.h() >= MIN_H) {
                Some(r) => {
                    self.sel = r;
                    self.mode = Mode::Region;
                    self.target = None;
                    self.save_frame();
                    self.end_op();
                }
                None => {
                    // 只是单击 / 拖得太小：留在框选状态，等用户再拖一次
                    self.drag = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.draw_rect = None;
                    self.refresh_dim(false);
                }
            }
        }
    }

    fn pick_move(&mut self, x: i32, y: i32) {
        let mut st = EnumState {
            skip: vec![self.dim.0 as isize, self.selw.0 as isize, self.frame.0 as isize],
            point: (x, y),
            found: None,
        };
        unsafe {
            let _ = EnumWindows(Some(enum_proc), LPARAM(&mut st as *mut EnumState as isize));
        }
        if st.found.as_ref().map(|w| (w.hwnd, w.rect)) != self.hover.as_ref().map(|w| (w.hwnd, w.rect)) {
            self.hover = st.found;
            self.refresh_dim(false);
        }
    }

    fn pick_click(&mut self) {
        if let Some(h) = self.hover.clone() {
            self.mode = Mode::Window;
            self.target = Some(h);
            self.end_op();
        }
    }

    // ───────────── 模式 / 尺寸 / 最小化 ─────────────

    /// 把选区设为 w×h（居中于当前位置，必要时等比缩小以放进显示器）
    fn apply_inner_size(&mut self, w: i32, h: i32) {
        if self.busy() {
            return;
        }
        self.end_op();
        let (cx, cy) = self.frame_rect().center();
        let mon = monitor_rect_at(cx, cy);
        self.sel = geom::centered(cx, cy, w, h, mon);
        self.mode = Mode::Region;
        self.target = None;
        self.notice = None;
        self.save_frame();
        self.refresh_dim(true);
        self.update_sel_window();
        self.refresh_ink();
        self.place_bar();
        self.repaint();
    }

    /// 窗口模式：选框跟随目标窗口；窗口没了则回到区域模式
    fn on_track(&mut self) {
        // 保存成功 / 失败的提示 10 秒后自动消失
        if matches!(self.notice, Some((_, Notice::Ok | Notice::Err)))
            && self.notice_since.is_some_and(|t| t.elapsed().as_secs() >= 10)
        {
            self.notice = None;
            self.notice_since = None;
            self.repaint();
        }
        if self.mode != Mode::Window || self.op == Op::Pick || self.minimized {
            return;
        }
        let Some(t) = self.target.clone() else { return };
        let hwnd = HWND(t.hwnd as *mut c_void);
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                if self.rec.is_none() {
                    self.mode = Mode::Region;
                    self.target = None;
                    self.refresh_dim(true);
                    self.update_sel_window();
                    self.place_bar();
                    self.repaint();
                }
                return;
            }
            if IsIconic(hwnd).as_bool() {
                return;
            }
        }
        if let Some(r) = frame_bounds(hwnd)
            && r != t.rect
        {
            if let Some(tt) = &mut self.target {
                tt.rect = r;
            }
            self.relayout();
        }
    }

    // ───────────── 托盘（图标常驻） ─────────────

    fn tray_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.frame,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        }
    }

    fn tray_add(&self) {
        let mut nid = self.tray_data();
        let tip: Vec<u16> = "极限录屏".encode_utf16().collect();
        nid.szTip[..tip.len()].copy_from_slice(&tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    fn tray_remove(&self) {
        let nid = self.tray_data();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    /// 收起到系统托盘：隐藏选框和工具条（全局快捷键仍可开始 / 停止录制）
    fn hide_to_tray(&mut self) {
        if self.busy() || self.in_tray {
            return;
        }
        self.end_op();
        self.in_tray = true;
        self.set_minimized(true);
        unsafe {
            let _ = ShowWindow(self.frame, SW_HIDE);
        }
    }

    /// 托盘图标点击 / 「显示」：从托盘恢复；本来就显示着则提到前台
    fn restore_from_tray(&mut self) {
        self.in_tray = false;
        unsafe {
            let _ = ShowWindow(self.frame, SW_SHOW);
            if IsIconic(self.frame).as_bool() {
                let _ = ShowWindow(self.frame, SW_RESTORE);
            }
        }
        self.set_minimized(false);
        unsafe {
            let _ = SetForegroundWindow(self.frame);
        }
    }

    fn set_minimized(&mut self, m: bool) {
        if self.minimized == m {
            return;
        }
        if m {
            self.stop_drawing();
        }
        self.minimized = m;
        unsafe {
            if m {
                self.end_op();
                let _ = ShowWindow(self.selw, SW_HIDE);
                self.sel_visible = false;
                self.refresh_dim(true); // minimized 为真：隐藏并释放暗化层
            } else {
                self.refresh_dim(true);
                self.update_sel_window();
                self.place_bar();
                self.raise_all();
                self.repaint();
            }
        }
    }

    // ───────────── 录制 ─────────────

    fn toggle_record(&mut self) {
        if self.rec.is_some() {
            self.end_record();
        } else {
            self.begin_record();
        }
    }

    fn begin_record(&mut self) {
        if self.busy() {
            return;
        }
        self.end_op();
        if let Err(e) = self.try_begin_record() {
            self.set_notice(e, Notice::Err);
            self.repaint();
        }
    }

    fn try_begin_record(&mut self) -> Result<(), String> {
        let mut region = None;
        let (source, out_w, out_h) = match self.mode {
            Mode::Region => {
                let inner = self.sel;
                let (cx, cy) = inner.center();
                let mon = monitor_rect_at(cx, cy);
                let r = inner.intersect(&mon).ok_or("选框不在任何显示器上")?;
                let (w, h) = (r.w() & !1, r.h() & !1);
                if w < MIN_W || h < MIN_H {
                    return Err("录制区域太小".into());
                }
                let hmon = unsafe { MonitorFromPoint(POINT { x: cx, y: cy }, MONITOR_DEFAULTTONEAREST) };
                let crop =
                    ((r.l - mon.l) as u32, (r.t - mon.t) as u32, (r.l - mon.l + w) as u32, (r.t - mon.t + h) as u32);
                region = Some((mon, Rc::new(r.l, r.t, r.l + w, r.t + h), (self.sel.l, self.sel.t)));
                (Source::Region { monitor: hmon.0 as isize, crop, origin: (r.l, r.t) }, w as u32, h as u32)
            }
            Mode::Window => {
                let t = self.target.clone().ok_or("请先在「选择」菜单中选取窗口")?;
                let hwnd = HWND(t.hwnd as *mut c_void);
                unsafe {
                    if !IsWindow(Some(hwnd)).as_bool() {
                        return Err("所选窗口已不存在".into());
                    }
                    if IsIconic(hwnd).as_bool() {
                        return Err("所选窗口已最小化，请先还原".into());
                    }
                }
                let r = frame_bounds(hwnd).unwrap_or(t.rect);
                let (w, h) = (r.w() & !1, r.h() & !1);
                if w < MIN_W || h < MIN_H {
                    return Err("窗口太小".into());
                }
                (Source::Window { hwnd: t.hwnd }, w as u32, h as u32)
            }
        };
        let dir = self.cfg.save_dir.clone().unwrap_or_else(default_save_dir);
        let path = new_output_path(&dir)?;
        let shared = Shared::new(RecCfg {
            source,
            out_w,
            out_h,
            fps: self.cfg.fps,
            highlight: self.cfg.highlight,
            click_fx: self.cfg.click_fx,
            quality: self.cfg.quality,
            audio: self.cfg.audio,
            mic: self.cfg.mic,
            hardware: self.cfg.hardware,
            ui_scale: self.scale,
            path,
            marks: self.marks.clone(),
        });
        shared.drawing.store(self.annotating, Ordering::Relaxed);
        let control = recorder::start(shared.clone())?;
        let hook = if self.cfg.click_fx { recorder::install_mouse_hook() } else { None };
        self.rec = Some(Rec {
            control: Some(control),
            shared,
            hook,
            started: Instant::now(),
            audio_checked: false,
            view: None,
            region,
        });
        self.notice = None;
        self.register_rec_hotkeys();
        if self.cfg.keys {
            self.key_hook = install_key_hook();
        }
        self.save_frame();
        unsafe {
            SetTimer(Some(self.frame), TIMER_REC, 250, None);
            SetTimer(Some(self.frame), TIMER_ZOOM, 33, None);
        }
        self.refresh_dim(true); // 去掉暗化，只留红框
        self.update_sel_window(); // 隐藏手柄
        self.place_bar();
        self.raise_all();
        self.repaint();
        Ok(())
    }

    fn end_record(&mut self) {
        self.stop_drawing();
        self.unregister_rec_hotkeys();
        if let Some(h) = self.key_hook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(h);
            }
        }
        self.keycast = KeyCast::default();
        unsafe {
            let _ = ShowWindow(self.keyw, SW_HIDE);
        }
        let Some(mut rec) = self.rec.take() else { return };
        if let Some(h) = rec.hook.take() {
            recorder::remove_mouse_hook(h);
        }
        unsafe {
            let _ = KillTimer(Some(self.frame), TIMER_REC);
            let _ = KillTimer(Some(self.frame), TIMER_ZOOM);
        }
        self.saving = true;
        let control = rec.control.take();
        let shared = rec.shared.clone();
        let fr = self.frame.0 as isize;
        std::thread::spawn(move || {
            let r = match control {
                Some(c) => recorder::finish(c, &shared),
                None => Err("录制没有成功启动".to_string()),
            };
            *RESULT.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            unsafe {
                let _ = PostMessageW(Some(HWND(fr as *mut c_void)), WM_SAVED, WPARAM(0), LPARAM(0));
            }
        });
        self.refresh_dim(true);
        self.place_bar();
        self.repaint();
    }

    fn on_saved(&mut self) {
        self.saving = false;
        let r = RESULT.lock().unwrap_or_else(|e| e.into_inner()).take();
        match r {
            Some(Ok(p)) => {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.set_notice(format!("已保存 {name}"), Notice::Ok);
                self.last_file = Some(p);
            }
            Some(Err(e)) => self.set_notice(format!("录制失败：{e}"), Notice::Err),
            None => {}
        }
        // 恢复暗化与手柄
        self.refresh_dim(true);
        self.update_sel_window();
        self.place_bar();
        self.repaint();
    }

    fn on_tick(&mut self) {
        let mut stop = false;
        let mut warn_audio: Option<String> = None;
        if let Some(rec) = &mut self.rec {
            // 想录音却没有可用的音频输出设备：开始后不久提示一次
            if !rec.audio_checked && rec.started.elapsed().as_millis() > 800 {
                rec.audio_checked = true;
                let mut failed: Vec<&str> = Vec::new();
                if self.cfg.audio && !rec.shared.audio_active.load(Ordering::Relaxed) {
                    failed.push("系统声音（未检测到可用的音频输出设备）");
                }
                if self.cfg.mic && !rec.shared.mic_active.load(Ordering::Relaxed) {
                    failed.push("麦克风（请检查 Windows「隐私 → 麦克风」中是否允许桌面应用访问）");
                }
                if !failed.is_empty() {
                    warn_audio = Some(format!("未能录制：{}", failed.join("；")));
                }
            }
            if rec.control.as_ref().is_some_and(|c| c.is_finished())
                || rec.shared.error.lock().map(|e| e.is_some()).unwrap_or(false)
            {
                stop = true;
            }
        }
        if let Some(msg) = warn_audio {
            self.set_notice(msg, Notice::Err);
        }
        if stop {
            self.end_record();
        } else {
            self.repaint();
        }
    }

    fn save_frame(&mut self) {
        let s = self.sel;
        self.cfg.frame = Some((s.l, s.t, s.w(), s.h()));
        self.cfg.save();
    }

    /// Esc / 右键：取消框选或选窗口
    fn cancel_op(&mut self) {
        self.end_op();
    }

    // ───────────── 录制中：放大 / 画箭头 ─────────────

    fn register_rec_hotkeys(&mut self) {
        let mut taken = Vec::new();
        for (id, key) in REC_HOTKEYS {
            let mods = MOD_CONTROL | MOD_NOREPEAT;
            if unsafe { RegisterHotKey(Some(self.frame), id, mods, u32::from(key)) }.is_err() {
                taken.push(format!("Ctrl+{}", char::from(key)));
            }
        }
        if !taken.is_empty() {
            self.set_notice(format!("快捷键 {} 被占用", taken.join("、")), Notice::Err);
        }
    }

    fn unregister_rec_hotkeys(&self) {
        for (id, _) in REC_HOTKEYS {
            unsafe {
                let _ = UnregisterHotKey(Some(self.frame), id);
            }
        }
    }

    /// 同一方式再按一次还原，另一种方式则直接切换
    fn toggle_zoom(&mut self, mode: u8) {
        if let Some(rec) = &self.rec {
            let next = if rec.shared.zoom.load(Ordering::Relaxed) == mode { 0 } else { mode };
            rec.shared.zoom.store(next, Ordering::Relaxed);
            self.repaint();
        }
    }

    /// 收集按键、更新屏幕底部的提示条（屏幕上的这份不会被录进视频，视频里另行合成）
    fn update_keys(&mut self) {
        let now = Instant::now();
        let mut changed = false;
        let events = std::mem::take(&mut *KEY_EVENTS.lock().unwrap_or_else(|e| e.into_inner()));
        for (vk, mods) in events {
            let caps = unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0;
            changed |= self.keycast.press(vk, mods, caps, now);
        }
        changed |= self.keycast.expire(now);
        if !changed {
            return;
        }
        let mask = text_mask(&self.keycast.text, self.px(24), 0).map(Arc::new);
        if let Some(rec) = &self.rec
            && let Ok(mut k) = rec.shared.keys.lock()
        {
            *k = mask.clone();
        }
        let f = self.frame_rect();
        let Some((m, mut dib)) = mask.and_then(|m| Dib::new(m.w + m.h, m.h).map(|d| (m, d))) else {
            unsafe {
                let _ = ShowWindow(self.keyw, SW_HIDE);
            }
            return;
        };
        let (w, h) = (dib.w, dib.h);
        let px = dib.pixels();
        annotate::draw_label(&m, (w as f32 / 2.0, h as f32), 1.0, (w, h), |x, y, rgb, a| {
            over(&mut px[(y * w + x) as usize], rgb, a)
        });
        present(self.keyw, &dib, f.l, f.t);
        self.place_keys();
        unsafe {
            let _ = ShowWindow(self.keyw, SW_SHOWNA);
        }
    }

    /// 更新按键提示，以及放大范围的提示框
    fn on_fast_tick(&mut self) {
        self.update_keys();
        let Some(rec) = &mut self.rec else { return };
        let view = rec.shared.view.lock().map(|v| *v).unwrap_or(None);
        let view = view.map(|(x, y, w, h)| Rc::new(x, y, x + w, y + h));
        if rec.view != view {
            rec.view = view;
            self.refresh_dim(false);
        }
    }

    // ───────────── 标注（箭头 / 方框 / 文字） ─────────────

    /// 当前工具的快捷键再按一次退出标注，其它工具的则切换过去（保留已画内容）
    fn toggle_tool(&mut self, tool: Tool) {
        if self.annotating && self.tool == tool {
            self.stop_drawing();
        } else {
            self.select_tool(tool);
        }
    }

    fn select_tool(&mut self, tool: Tool) {
        self.commit_text(true);
        self.tool = tool;
        self.start_drawing();
    }

    fn start_drawing(&mut self) {
        if self.minimized || self.saving || self.op != Op::Idle {
            return;
        }
        self.annotating = true;
        if let Some(rec) = &self.rec {
            rec.shared.drawing.store(true, Ordering::Relaxed);
        }
        self.refresh_ink();
        unsafe {
            let _ = ShowWindow(self.ink, SW_SHOWNA);
        }
        self.raise_all();
        self.repaint();
    }

    /// 收起画笔层并清掉所有标注
    fn stop_drawing(&mut self) {
        if !self.annotating {
            return;
        }
        self.commit_text(true);
        self.annotating = false;
        self.ink_down = false;
        self.ink_dib = None;
        if let Some(rec) = &self.rec {
            rec.shared.drawing.store(false, Ordering::Relaxed);
        }
        self.clear_marks();
        unsafe {
            let _ = ReleaseCapture();
            let _ = ShowWindow(self.ink, SW_HIDE);
        }
        self.repaint();
    }

    fn marks(&self) -> std::sync::MutexGuard<'_, Vec<Shape>> {
        self.marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear_marks(&mut self) {
        self.commit_text(false);
        self.marks().clear();
        self.refresh_ink();
    }

    /// 重画画笔层（位置跟随录制范围）
    fn refresh_ink(&mut self) {
        if !self.annotating {
            return;
        }
        let Some(area) = self.frame_rect().intersect(&self.virt) else { return };
        if self.ink_dib.as_ref().is_none_or(|(_, r)| *r != area) {
            let Some(d) = Dib::new(area.w(), area.h()) else { return };
            self.ink_dib = Some((d, area));
        }
        let width = recorder::ARROW_W * self.scale;
        let shapes = self.marks().clone();
        let Some((dib, _)) = &mut self.ink_dib else { return };
        let (w, h) = (dib.w, dib.h);
        let px = dib.pixels();
        px.fill(HOLE); // 看不见但能接收鼠标
        for s in shapes {
            let local = |p: (f32, f32)| (p.0 - area.l as f32, p.1 - area.t as f32);
            let s = Shape { from: local(s.from), to: local(s.to), ..s };
            s.rasterize(width, 1.0, (w, h), |x, y, rgb, a| over(&mut px[(y * w + x) as usize], rgb, a));
        }
        present(self.ink, dib, area.l, area.t);
    }

    fn ink_press(&mut self, x: i32, y: i32) {
        self.commit_text(true);
        let p = (x as f32, y as f32);
        self.marks().push(Shape { tool: self.tool, from: p, to: p, mask: None });
        if self.tool == Tool::Text {
            let prev = unsafe { GetForegroundWindow() }.0 as isize;
            self.typing = Some((Vec::new(), prev));
            unsafe {
                let _ = SetForegroundWindow(self.ink);
                let _ = SetFocus(Some(self.ink));
                let _ = CreateCaret(self.ink, None, 1, self.px(24));
            }
            self.render_text(true);
            self.repaint();
        } else {
            self.ink_down = true;
            unsafe {
                SetCapture(self.ink);
            }
        }
    }

    /// 重新渲染正在输入的文字（`caret` = 末尾带光标）
    fn render_text(&mut self, caret: bool) {
        let Some((buf, _)) = &self.typing else { return };
        let mut text = String::from_utf16_lossy(buf);
        if caret {
            text.push('|');
        }
        let mask = text_mask(&text, self.px(26), self.px(1).max(1)).map(Arc::new);
        let mut origin = (0.0, 0.0);
        if let Some(last) = self.marks().last_mut() {
            origin = last.from;
            last.mask = mask.clone();
        }
        // 让输入法候选框跟在文字后面
        if let (Some(m), Some((_, area))) = (mask, &self.ink_dib) {
            unsafe {
                let _ = SetCaretPos(origin.0 as i32 - area.l + m.w, origin.1 as i32 - area.t);
            }
        }
        self.refresh_ink();
    }

    fn ink_char(&mut self, c: u16) {
        let Some((buf, _)) = &mut self.typing else { return };
        match c {
            13 => return self.commit_text(true),
            27 => {
                buf.clear();
                return self.commit_text(true);
            }
            8 => {
                // 代理对要整对删除
                if buf.pop().is_some_and(|u| (0xDC00..=0xDFFF).contains(&u)) {
                    buf.pop();
                }
            }
            32.. => buf.push(c),
            _ => return,
        }
        self.render_text(true);
    }

    /// 结束文字输入；空文字直接丢弃。`restore` = 把焦点还给原来的窗口
    fn commit_text(&mut self, restore: bool) {
        let Some((buf, prev)) = &self.typing else { return };
        let (empty, prev) = (buf.is_empty(), *prev);
        if empty {
            self.marks().pop();
            self.refresh_ink();
        } else {
            self.render_text(false);
        }
        self.typing = None;
        unsafe {
            let _ = DestroyCaret();
            if restore {
                let _ = SetForegroundWindow(HWND(prev as *mut c_void));
            }
        }
        self.repaint();
    }

    fn ink_drag(&mut self, x: i32, y: i32) {
        if !self.ink_down {
            return;
        }
        if let Some(last) = self.marks().last_mut() {
            last.to = (x as f32, y as f32);
        }
        self.refresh_ink();
    }

    fn ink_release(&mut self) {
        if !self.ink_down {
            return;
        }
        self.ink_down = false;
        unsafe {
            let _ = ReleaseCapture();
        }
        // 只点了一下、没拖开的不算
        let min = 8.0 * self.scale;
        {
            let mut m = self.marks();
            if m.last().is_some_and(|l| l.len() < min) {
                m.pop();
            }
        }
        self.refresh_ink();
    }

    fn ink_undo(&mut self) {
        if self.ink_down {
            return;
        }
        self.commit_text(true);
        self.marks().pop();
        self.refresh_ink();
    }

    // ───────────── 快捷键 ─────────────

    fn unregister_hotkey(&mut self) {
        if self.hk_registered {
            unsafe {
                let _ = UnregisterHotKey(Some(self.frame), HOTKEY_ID);
            }
            self.hk_registered = false;
        }
    }

    fn ensure_hotkey(&mut self) -> bool {
        if !self.hk_registered {
            self.hk_registered = unsafe {
                RegisterHotKey(
                    Some(self.frame),
                    HOTKEY_ID,
                    HOT_KEY_MODIFIERS(self.cfg.hk_mods) | MOD_NOREPEAT,
                    self.cfg.hk_vk,
                )
                .is_ok()
            };
        }
        self.hk_registered
    }

    fn set_hotkey(&mut self, mods: u32, vk: u32) -> Result<(), String> {
        let old = (self.cfg.hk_mods, self.cfg.hk_vk);
        self.unregister_hotkey();
        self.cfg.hk_mods = mods;
        self.cfg.hk_vk = vk;
        if self.ensure_hotkey() {
            self.cfg.save();
            Ok(())
        } else {
            self.cfg.hk_mods = old.0;
            self.cfg.hk_vk = old.1;
            self.ensure_hotkey();
            Err("该组合已被其它程序占用，请换一个".into())
        }
    }

    // ───────────── 菜单 ─────────────

    fn menu_state(&self, kind: MenuKind) -> MenuState {
        let o = self.outer_rect();
        let l = self.title_layout(o.w());
        let item = match kind {
            MenuKind::Select => l.sel,
            MenuKind::Mark => l.mark,
            MenuKind::Settings => l.set,
        };
        let inner = self.frame_rect();
        let wa = work_area_at(o.center().0, o.center().1);
        let up = o.t > (wa.t + wa.b) / 2;
        MenuState {
            frame: self.frame,
            x: o.l + item.l,
            y: if up { o.t } else { o.b },
            up,
            quality: self.cfg.quality,
            hardware: self.cfg.hardware,
            mode: self.mode,
            fps: self.cfg.fps,
            highlight: self.cfg.highlight,
            click_fx: self.cfg.click_fx,
            keys: self.cfg.keys,
            tool: self.annotating.then_some(self.tool),
            inner: (inner.w(), inner.h()),
            tray: self.cfg.tray,
        }
    }
}

// ───────────────────────── 菜单（原生弹出菜单） ─────────────────────────

fn add_item(menu: HMENU, flags: MENU_ITEM_FLAGS, id: u32, text: &str) {
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING | flags, id as usize, &HSTRING::from(text));
    }
}
fn add_sub(menu: HMENU, sub: HMENU, text: &str) {
    unsafe {
        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &HSTRING::from(text));
    }
}
fn chk(on: bool) -> MENU_ITEM_FLAGS {
    if on { MF_CHECKED } else { MF_UNCHECKED }
}

fn show_menu(kind: MenuKind) {
    let Some(st) = with(|a| a.menu_state(kind)) else { return };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        match kind {
            MenuKind::Select => {
                add_item(menu, chk(st.mode == Mode::Region), IDM_AREA, "框选");
                add_item(menu, chk(st.mode == Mode::Window), IDM_WINDOW, "窗口");
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                if let Ok(sub) = CreatePopupMenu() {
                    for (i, (pw, ph)) in PRESETS.iter().enumerate() {
                        let on = st.mode == Mode::Region && st.inner == (*pw, *ph);
                        add_item(sub, chk(on), IDM_RES0 + i as u32, &format!("{pw} × {ph}"));
                    }
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                    let custom = st.mode == Mode::Region && !PRESETS.contains(&st.inner);
                    add_item(sub, chk(custom), IDM_RES_CUSTOM, "自定义…");
                    add_sub(menu, sub, "分辨率");
                }
            }
            MenuKind::Mark => {
                for (i, (t, name)) in
                    [(Tool::Arrow, "箭头\tCtrl+1"), (Tool::Rect, "方框\tCtrl+2"), (Tool::Text, "文字\tCtrl+3")]
                        .iter()
                        .enumerate()
                {
                    add_item(menu, chk(st.tool == Some(*t)), IDM_TOOL0 + i as u32, name);
                }
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let off = if st.tool.is_some() { MF_UNCHECKED } else { MF_GRAYED };
                add_item(menu, off, IDM_UNDO, "撤销");
                add_item(menu, off, IDM_CLEAR, "清除");
                add_item(menu, off, IDM_MARK_OFF, "退出");
            }
            MenuKind::Settings => {
                if let Ok(sub) = CreatePopupMenu() {
                    for (i, f) in FPS_LIST.iter().enumerate() {
                        add_item(sub, chk(st.fps == *f), IDM_FPS0 + i as u32, &format!("{f} fps"));
                    }
                    add_sub(menu, sub, "帧率");
                }
                if let Ok(sub) = CreatePopupMenu() {
                    for (i, name) in crate::config::QUALITY_NAMES.iter().enumerate() {
                        add_item(sub, chk(st.quality as usize == i), IDM_QUALITY0 + i as u32, name);
                    }
                    add_sub(menu, sub, "品质");
                }
                if let Ok(sub) = CreatePopupMenu() {
                    add_item(sub, chk(st.hardware), IDM_ENC_GPU, "GPU（硬件加速）");
                    add_item(sub, chk(!st.hardware), IDM_ENC_CPU, "CPU（软件编码）");
                    add_sub(menu, sub, "编码器");
                }
                add_item(menu, chk(st.highlight), IDM_HIGHLIGHT, "鼠标高亮");
                add_item(menu, chk(st.click_fx), IDM_CLICKFX, "点击效果");
                add_item(menu, chk(st.keys), IDM_KEYS, "按键显示");
                add_item(menu, chk(st.tray), IDM_TRAY, "关闭到托盘");
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                add_item(menu, MF_UNCHECKED, IDM_HOTKEY, "快捷键");
                add_item(menu, MF_UNCHECKED, IDM_SAVEDIR, "保存路径");
            }
        }
        let _ = SetForegroundWindow(st.frame);
        let valign = if st.up { TPM_BOTTOMALIGN } else { TPM_TOPALIGN };
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | valign,
            st.x,
            st.y,
            None,
            st.frame,
            None,
        );
        let _ = DestroyMenu(menu);
        if cmd.0 > 0 {
            handle_cmd(cmd.0 as u32);
        }
    }
}

fn handle_cmd(cmd: u32) {
    match cmd {
        IDM_AREA => {
            with(|a| a.start_draw());
        }
        IDM_WINDOW => {
            with(|a| a.start_pick());
        }
        c if (IDM_RES0..IDM_RES0 + PRESETS.len() as u32).contains(&c) => {
            let (pw, ph) = PRESETS[(c - IDM_RES0) as usize];
            with(|a| a.apply_inner_size(pw, ph));
        }
        IDM_RES_CUSTOM => open_dialog(DlgKind::Size),
        c if (IDM_FPS0..IDM_FPS0 + FPS_LIST.len() as u32).contains(&c) => {
            with(|a| {
                a.cfg.fps = FPS_LIST[(c - IDM_FPS0) as usize];
                a.cfg.save();
                a.repaint();
            });
        }
        c if (IDM_QUALITY0..IDM_QUALITY0 + 3).contains(&c) => {
            with(|a| {
                a.cfg.quality = (c - IDM_QUALITY0) as u8;
                a.cfg.save();
            });
        }
        IDM_ENC_GPU | IDM_ENC_CPU => {
            with(|a| {
                a.cfg.hardware = cmd == IDM_ENC_GPU;
                a.cfg.save();
            });
        }
        IDM_HIGHLIGHT => {
            with(|a| {
                a.cfg.highlight = !a.cfg.highlight;
                a.cfg.save();
            });
        }
        IDM_TRAY => {
            with(|a| {
                a.cfg.tray = !a.cfg.tray;
                a.cfg.save();
            });
        }
        IDM_CLICKFX => {
            with(|a| {
                a.cfg.click_fx = !a.cfg.click_fx;
                a.cfg.save();
            });
        }
        IDM_KEYS => {
            with(|a| {
                a.cfg.keys = !a.cfg.keys;
                a.cfg.save();
            });
        }
        c if (IDM_TOOL0..IDM_TOOL0 + 3).contains(&c) => {
            with(|a| a.select_tool(TOOLS[(c - IDM_TOOL0) as usize]));
        }
        IDM_UNDO => {
            with(|a| a.ink_undo());
        }
        IDM_CLEAR => {
            with(|a| a.clear_marks());
        }
        IDM_MARK_OFF => {
            with(|a| a.stop_drawing());
        }
        IDM_HOTKEY => open_dialog(DlgKind::Hotkey),
        IDM_SAVEDIR => {
            let Some((frame, cur)) = with(|a| (a.frame, a.cfg.save_dir.clone().unwrap_or_else(default_save_dir)))
            else {
                return;
            };
            if let Some(p) = browse_folder(frame, &cur) {
                with(|a| {
                    a.cfg.save_dir = Some(p);
                    a.cfg.save();
                    a.notice = None;
                    a.repaint();
                });
            }
        }
        _ => {}
    }
}

fn browse_folder(owner: HWND, initial: &Path) -> Option<PathBuf> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dlg.GetOptions().ok()?;
        dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dlg.SetTitle(w!("选择视频保存路径"));
        if initial.exists()
            && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                &HSTRING::from(initial.to_string_lossy().as_ref()),
                None,
            )
        {
            let _ = dlg.SetFolder(&item);
        }
        dlg.Show(Some(owner)).ok()?;
        let item = dlg.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const c_void));
        s.map(PathBuf::from)
    }
}

// ───────────────────────── 对话框（自定义分辨率 / 设置快捷键） ─────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum DlgKind {
    Size,
    Hotkey,
}

struct Dlg {
    hwnd: HWND,
    kind: DlgKind,
    owner: HWND,
    edit_w: HWND,
    edit_h: HWND,
    info: HWND,
    bg: HBRUSH,
}

fn mk_ctl(parent: HWND, class: PCWSTR, text: &str, style: u32, r: Rc, font: HFONT, id: usize) -> HWND {
    unsafe {
        let hinst = HINSTANCE(GetModuleHandleW(PCWSTR::null()).map(|m| m.0).unwrap_or_default());
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &HSTRING::from(text),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            r.l,
            r.t,
            r.w(),
            r.h(),
            Some(parent),
            Some(HMENU(id as *mut c_void)),
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        h
    }
}

fn open_dialog(kind: DlgKind) {
    if let Some(h) = DLG.with(|d| d.borrow().as_ref().map(|d| d.hwnd)) {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    let Some((frame, hinst, font, scale, inner, outer)) =
        with(|a| (a.frame, a.hinst, a.font, a.scale, a.inner_rect(), a.outer_rect()))
    else {
        return;
    };
    if kind == DlgKind::Hotkey {
        with(|a| a.unregister_hotkey()); // 否则按下当前快捷键会直接触发录制
    }
    let p = |v: i32| (v as f32 * scale).round() as i32;
    unsafe {
        let (cw, ch) = if kind == DlgKind::Size { (p(340), p(150)) } else { (p(400), p(146)) };
        let mut r = RECT { left: 0, top: 0, right: cw, bottom: ch };
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let _ = AdjustWindowRectEx(&mut r, style, false, WS_EX_DLGMODALFRAME);
        let (ow, oh) = (r.right - r.left, r.bottom - r.top);
        let (cx, cy) = outer.center();
        let wa = work_area_at(cx, cy);
        let x = (cx - ow / 2).clamp(wa.l, (wa.r - ow).max(wa.l));
        let y = (cy - oh / 2).clamp(wa.t, (wa.b - oh).max(wa.t));
        let title = if kind == DlgKind::Size { w!("自定义分辨率") } else { w!("设置快捷键") };
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_DLGMODALFRAME,
            w!("JsRecDlg"),
            title,
            style,
            x,
            y,
            ow,
            oh,
            Some(frame),
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
        let bg = CreateSolidBrush(C_PANEL);
        let mut dlg = Dlg {
            hwnd,
            kind,
            owner: frame,
            edit_w: HWND::default(),
            edit_h: HWND::default(),
            info: HWND::default(),
            bg,
        };
        if kind == DlgKind::Size {
            let row = p(24);
            mk_ctl(hwnd, w!("STATIC"), "宽", 0, Rc::new(p(28), row + p(4), p(48), row + p(26)), font, 0);
            dlg.edit_w = mk_ctl(
                hwnd,
                w!("EDIT"),
                &inner.w().to_string(),
                (ES_CENTER | ES_NUMBER | ES_AUTOHSCROLL) as u32 | WS_TABSTOP.0 | WS_BORDER.0,
                Rc::new(p(52), row, p(142), row + p(28)),
                font,
                0,
            );
            mk_ctl(hwnd, w!("STATIC"), "×", 1, Rc::new(p(146), row + p(4), p(176), row + p(26)), font, 0);
            mk_ctl(hwnd, w!("STATIC"), "高", 0, Rc::new(p(182), row + p(4), p(202), row + p(26)), font, 0);
            dlg.edit_h = mk_ctl(
                hwnd,
                w!("EDIT"),
                &inner.h().to_string(),
                (ES_CENTER | ES_NUMBER | ES_AUTOHSCROLL) as u32 | WS_TABSTOP.0 | WS_BORDER.0,
                Rc::new(p(206), row, p(296), row + p(28)),
                font,
                0,
            );
            let _ = SetWindowTheme(dlg.edit_w, w!("DarkMode_CFD"), PCWSTR::null());
            let _ = SetWindowTheme(dlg.edit_h, w!("DarkMode_CFD"), PCWSTR::null());
            dlg.info = mk_ctl(
                hwnd,
                w!("STATIC"),
                &format!("单位像素　宽 ≥ {}，高 ≥ {}", MIN_W, MIN_H),
                1,
                Rc::new(p(20), p(62), p(320), p(84)),
                font,
                0,
            );
            let ok =
                mk_ctl(hwnd, w!("BUTTON"), "确定", 1 | WS_TABSTOP.0, Rc::new(p(64), p(100), p(164), p(130)), font, 1);
            let cancel =
                mk_ctl(hwnd, w!("BUTTON"), "取消", WS_TABSTOP.0, Rc::new(p(176), p(100), p(276), p(130)), font, 2);
            for b in [ok, cancel] {
                let _ = SetWindowTheme(b, w!("DarkMode_Explorer"), PCWSTR::null());
            }
        } else {
            let (mods, vk) = with(|a| (a.cfg.hk_mods, a.cfg.hk_vk)).unwrap_or((3, 0x52));
            dlg.info = mk_ctl(
                hwnd,
                w!("STATIC"),
                &hotkey_dialog_text(&format!("当前：{}", hotkey_text(mods, vk))),
                1,
                Rc::new(p(20), p(16), p(380), p(128)),
                font,
                0,
            );
        }
        DLG.with(|d| *d.borrow_mut() = Some(dlg));
        let _ = EnableWindow(frame, false);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if kind == DlgKind::Size {
            let _ = SetFocus(Some(with_dlg(|d| d.edit_w).unwrap_or_default()));
        } else {
            let _ = SetFocus(Some(hwnd));
        }
    }
}

/// 设置快捷键弹窗的文字：固定三行说明 + 一行状态（行短，避免被控件高度截断）
fn hotkey_dialog_text(status: &str) -> String {
    format!("请按下新的快捷键组合\n需包含 Ctrl、Alt、Shift 或 Win 之一\nF1–F12 可单独使用，Esc 取消\n\n{status}")
}

fn close_dialog() {
    let d = DLG.with(|x| x.borrow_mut().take());
    if let Some(d) = d {
        unsafe {
            let _ = EnableWindow(d.owner, true);
            let _ = DestroyWindow(d.hwnd);
            let _ = DeleteObject(d.bg.into());
            let _ = SetForegroundWindow(d.owner);
        }
        if d.kind == DlgKind::Hotkey {
            with(|a| a.ensure_hotkey());
        }
    }
}

fn read_int(h: HWND) -> Option<i32> {
    let mut buf = [0u16; 16];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().parse().ok()
}

unsafe extern "system" fn dlg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                match loword(wparam.0 as isize) {
                    1 => {
                        // 确定
                        if let Some((ew, eh)) = with_dlg(|d| (d.edit_w, d.edit_h)) {
                            let (w, h) = (read_int(ew), read_int(eh));
                            let min_w = MIN_W;
                            match (w, h) {
                                (Some(w), Some(h)) if w >= min_w && h >= MIN_H && w <= 16384 && h <= 16384 => {
                                    close_dialog();
                                    with(|a| a.apply_inner_size(w, h));
                                }
                                _ => {
                                    with_dlg(|d| {
                                        let _ = SetWindowTextW(
                                            d.info,
                                            &HSTRING::from(format!(
                                                "请输入有效尺寸：宽 {min_w}–16384，高 {MIN_H}–16384"
                                            )),
                                        );
                                    });
                                }
                            }
                        }
                    }
                    2 => close_dialog(),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if with_dlg(|d| d.kind) == Some(DlgKind::Hotkey) {
                    let vk = wparam.0 as u32;
                    if matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
                        // 只按下了修饰键：显示实时组合
                        let mods = current_mods();
                        with_dlg(|d| {
                            let _ = SetWindowTextW(
                                d.info,
                                &HSTRING::from(hotkey_dialog_text(&format!("{}…", hotkey_text(mods, 0)))),
                            );
                        });
                    } else if vk == VK_ESCAPE.0 as u32 && current_mods() == 0 {
                        close_dialog();
                    } else {
                        let mods = current_mods();
                        let is_f = (0x70..=0x7B).contains(&vk); // F1..F12 可单独使用
                        if mods == 0 && !is_f {
                            with_dlg(|d| {
                                let _ = SetWindowTextW(
                                    d.info,
                                    &HSTRING::from(hotkey_dialog_text("需要至少一个修饰键，请重新按下")),
                                );
                            });
                        } else {
                            match with(|a| a.set_hotkey(mods, vk)) {
                                Some(Ok(())) => close_dialog(),
                                Some(Err(e)) => {
                                    with_dlg(|d| {
                                        let _ = SetWindowTextW(d.info, &HSTRING::from(hotkey_dialog_text(&e)));
                                    });
                                }
                                None => {}
                            }
                        }
                    }
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SYSCHAR | WM_CHAR => {
                if with_dlg(|d| d.kind) == Some(DlgKind::Hotkey) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, C_TEXT);
                SetBkColor(hdc, C_PANEL);
                let br = with_dlg(|d| d.bg).unwrap_or_default();
                LRESULT(br.0 as isize)
            }
            WM_CLOSE => {
                close_dialog();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn current_mods() -> u32 {
    let mut m = 0;
    if key_down(VK_CONTROL) {
        m |= MOD_CONTROL.0;
    }
    if key_down(VK_MENU) {
        m |= MOD_ALT.0;
    }
    if key_down(VK_SHIFT) {
        m |= MOD_SHIFT.0;
    }
    if key_down(VK_LWIN) || key_down(VK_RWIN) {
        m |= MOD_WIN.0;
    }
    m
}

// ───────────────────────── 窗口过程 ─────────────────────────

fn open_folder() {
    if let Some(Some(p)) = with(|a| a.last_file.clone()) {
        unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                w!("explorer.exe"),
                &HSTRING::from(format!("/select,\"{}\"", p.display())),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

impl App {
    /// 选框层上的鼠标指针形状
    fn sel_cursor(&self, x: i32, y: i32) -> PCWSTR {
        let kind = match &self.drag {
            Some(d) => match d.kind {
                DragKind::Resize(hx, hy) => Hit::Handle(hx, hy),
                _ => Hit::Inside,
            },
            None => geom::hit_test(self.sel, x, y, self.px(HIT_M)),
        };
        match kind {
            Hit::Handle(hx, 0) if hx != 0 => IDC_SIZEWE,
            Hit::Handle(0, _) => IDC_SIZENS,
            Hit::Handle(hx, hy) if hx == hy => IDC_SIZENWSE,
            Hit::Handle(..) => IDC_SIZENESW,
            Hit::Inside => IDC_SIZEALL,
            Hit::Outside => IDC_ARROW,
        }
    }
}

unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let (w, h) = (rc.right, rc.bottom);
                let mem = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, w, h);
                let old = SelectObject(mem, bmp.into());
                with(|a| a.paint(mem, w, h));
                let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(mem);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let (x, y) = (loword(lparam.0), hiword(lparam.0));
                with(|a| {
                    if a.drag.is_some() {
                        let (cx, cy) = cursor_pos();
                        a.drag_move(cx, cy);
                    } else {
                        let h = a.hit_hot(x, y);
                        a.set_hot(h);
                    }
                });
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with(|a| a.set_hot(Hot::None));
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = (loword(lparam.0), hiword(lparam.0));
                match with(|a| a.bar_down(x, y)).flatten() {
                    Some(Action::Menu(k)) => show_menu(k),
                    Some(Action::Record) => {
                        with(|a| a.toggle_record());
                    }
                    Some(Action::ToggleMic) => {
                        with(|a| {
                            a.cfg.mic = !a.cfg.mic;
                            a.cfg.save();
                            a.repaint();
                        });
                    }
                    Some(Action::ToggleAudio) => {
                        with(|a| {
                            a.cfg.audio = !a.cfg.audio;
                            a.cfg.save();
                            a.repaint();
                        });
                    }
                    Some(Action::Close) => {
                        let to_tray = with(|a| {
                            if a.cfg.tray {
                                a.hide_to_tray();
                            }
                            a.cfg.tray
                        })
                        .unwrap_or(false);
                        if !to_tray {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                    Some(Action::OpenFolder) => open_folder(),
                    None => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                with(|a| a.drag_end());
                LRESULT(0)
            }
            WM_SIZE => {
                match wparam.0 as u32 {
                    SIZE_MINIMIZED => {
                        with(|a| a.set_minimized(true));
                    }
                    SIZE_RESTORED | SIZE_MAXIMIZED => {
                        with(|a| a.set_minimized(false));
                    }
                    _ => {}
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SYSCOMMAND => {
                if (wparam.0 & 0xFFF0) as u32 == SC_MAXIMIZE {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_TIMER => {
                match wparam.0 {
                    TIMER_REC => {
                        with(|a| a.on_tick());
                    }
                    TIMER_ZOOM => {
                        with(|a| a.on_fast_tick());
                    }
                    TIMER_TRACK => {
                        with(|a| a.on_track());
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                match wparam.0 as i32 {
                    HOTKEY_ID => with(|a| a.toggle_record()),
                    id @ HOTKEY_TOOL0..=4 => with(|a| a.toggle_tool(TOOLS[(id - HOTKEY_TOOL0) as usize])),
                    HOTKEY_ZOOM_FOLLOW => with(|a| a.toggle_zoom(recorder::ZOOM_FOLLOW)),
                    HOTKEY_ZOOM_CORNER => with(|a| a.toggle_zoom(recorder::ZOOM_CORNER)),
                    _ => None,
                };
                LRESULT(0)
            }
            WM_SAVED => {
                with(|a| a.on_saved());
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0 {
                    with(|a| a.cancel_op());
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                if with(|a| a.busy()).unwrap_or(false) {
                    LRESULT(0) // 录制中不允许关闭，避免丢失视频
                } else if with(|a| a.cfg.tray).unwrap_or(false) {
                    with(|a| a.hide_to_tray());
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_TRAY => {
                match (lparam.0 & 0xFFFF) as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        with(|a| a.restore_from_tray());
                    }
                    WM_RBUTTONUP => tray_menu(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                // 资源管理器重启后托盘图标会丢失，重新添加
                with(|a| a.tray_add());
                LRESULT(0)
            }
            WM_DESTROY => {
                let hs = with(|a| {
                    a.tray_remove();
                    a.unregister_hotkey();
                    a.unregister_rec_hotkeys();
                    a.stop_drawing();
                    a.end_op();
                    a.save_frame();
                    [a.dim, a.selw, a.ink, a.keyw]
                });
                for h in hs.into_iter().flatten() {
                    let _ = DestroyWindow(h);
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe extern "system" fn dim_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                let (x, y) = cursor_pos();
                with(|a| a.dim_down(x, y));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = cursor_pos();
                with(|a| a.dim_move(x, y));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                with(|a| a.dim_up());
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                with(|a| a.cancel_op());
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let idc = match with(|a| a.op) {
                    Some(Op::Draw) => IDC_CROSS,
                    Some(Op::Pick) => IDC_HAND,
                    _ => IDC_ARROW,
                };
                if let Ok(c) = LoadCursorW(None, idc) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe extern "system" fn ink_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                let (x, y) = cursor_pos();
                with(|a| a.ink_press(x, y));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = cursor_pos();
                with(|a| a.ink_drag(x, y));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                with(|a| a.ink_release());
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                with(|a| a.ink_undo()); // 右键撤销上一个标注
                LRESULT(0)
            }
            WM_CHAR => {
                with(|a| a.ink_char(wparam.0 as u16));
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                with(|a| a.commit_text(false));
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if let Ok(c) = LoadCursorW(None, IDC_CROSS) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe extern "system" fn sel_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                let (x, y) = cursor_pos();
                with(|a| a.sel_down(x, y));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = cursor_pos();
                with(|a| {
                    if a.drag.is_some() {
                        a.drag_move(x, y);
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                with(|a| a.drag_end());
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let (x, y) = cursor_pos();
                let idc = with(|a| a.sel_cursor(x, y)).unwrap_or(IDC_ARROW);
                if let Ok(c) = LoadCursorW(None, idc) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// ───────────────────────── 入口 ─────────────────────────

/// 让原生弹出菜单使用深色（uxtheme 未公开序号：135 = SetPreferredAppMode，136 = FlushMenuThemes）。失败则忽略。
unsafe fn enable_dark_menus() {
    unsafe {
        if let Ok(m) = LoadLibraryW(w!("uxtheme.dll")) {
            if let Some(f) = GetProcAddress(m, PCSTR(135 as *const u8)) {
                let set_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
                set_mode(2); // ForceDark
            }
            if let Some(f) = GetProcAddress(m, PCSTR(136 as *const u8)) {
                let flush: extern "system" fn() = std::mem::transmute(f);
                flush();
            }
        }
    }
}

fn tray_menu(hwnd: HWND) {
    let busy = with(|a| a.busy()).unwrap_or(false);
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let mi = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_STYLE,
            dwStyle: MNS_NOCHECK,
            ..Default::default()
        };
        let _ = SetMenuInfo(menu, &mi);
        add_item(menu, MF_UNCHECKED, IDM_TRAY_SHOW, "显示");
        add_item(menu, if busy { MF_GRAYED } else { MF_UNCHECKED }, IDM_TRAY_EXIT, "退出");
        let (x, y) = cursor_pos();
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            x,
            y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        match cmd.0 as u32 {
            IDM_TRAY_SHOW => {
                with(|a| a.restore_from_tray());
            }
            IDM_TRAY_EXIT => {
                let _ = DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

fn size_dialog_hwnd() -> Option<HWND> {
    DLG.with(|d| d.try_borrow().ok().and_then(|d| d.as_ref().filter(|d| d.kind == DlgKind::Size).map(|d| d.hwnd)))
}

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

pub fn run() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        enable_dark_menus();
        let hmod = GetModuleHandleW(PCWSTR::null()).expect("GetModuleHandle");
        let hinst = HINSTANCE(hmod.0);
        let scale = GetDpiForSystem() as f32 / 96.0;

        let dpi = GetDpiForSystem();
        let icon_big = load_icon(hinst, GetSystemMetricsForDpi(SM_CXICON, dpi));
        let icon = load_icon(hinst, GetSystemMetricsForDpi(SM_CXSMICON, dpi)); // 小图标：托盘 / 标题栏
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let classes: [(&str, WndProc, HBRUSH); 5] = [
            ("JsRecInk", ink_proc, HBRUSH::default()),
            ("JsRecBar", bar_proc, HBRUSH::default()),
            ("JsRecDim", dim_proc, HBRUSH::default()),
            ("JsRecSel", sel_proc, HBRUSH::default()),
            ("JsRecDlg", dlg_proc, CreateSolidBrush(C_PANEL)),
        ];
        for (name, proc_, brush) in classes {
            let wide = HSTRING::from(name);
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc_),
                hInstance: hinst,
                hIcon: icon_big,
                hIconSm: icon,
                hCursor: arrow,
                hbrBackground: brush,
                lpszClassName: PCWSTR(wide.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }

        let virt = Rc::new(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        let ex_layer = WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let dim = CreateWindowExW(
            ex_layer | WS_EX_TRANSPARENT,
            w!("JsRecDim"),
            w!("JsRec Dim"),
            WS_POPUP,
            virt.l,
            virt.t,
            virt.w(),
            virt.h(),
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("create dim");
        let selw = CreateWindowExW(
            ex_layer,
            w!("JsRecSel"),
            w!("JsRec Sel"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("create sel");
        let ink = CreateWindowExW(
            ex_layer,
            w!("JsRecInk"),
            w!("JsRec Ink"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("create ink");
        let keyw = CreateWindowExW(
            ex_layer | WS_EX_TRANSPARENT,
            w!("JsRecDim"),
            w!("JsRec Keys"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("create keys");
        let bar = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_APPWINDOW,
            w!("JsRecBar"),
            w!("极限录屏"),
            WS_POPUP | WS_MINIMIZEBOX,
            0,
            0,
            300,
            40,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("create bar");
        for h in [dim, selw, ink, keyw, bar] {
            let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
        }
        let no_border: u32 = DWMWA_COLOR_NONE;
        let _ =
            DwmSetWindowAttribute(bar, DWMWA_BORDER_COLOR, (&no_border as *const u32).cast(), size_of::<u32>() as u32);
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            bar,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let mk_font = |weight: u32| {
            CreateFontW(
                -((14.0 * scale).round() as i32),
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Microsoft YaHei UI"),
            )
        };

        let cfg = Config::load();
        // 初始选区：上次的位置（仍在某个显示器上时），否则 1280×720 居中于主显示器
        let prim = monitor_rect_at(0, 0);
        let default_sel = geom::centered(prim.center().0, prim.center().1, 1280, 720, prim);
        let sel = match cfg.frame {
            Some((l, t, w, h)) if w >= MIN_W && h >= MIN_H => {
                let r = Rc::new(l, t, l + w, t + h);
                let (cx, cy) = r.center();
                if r.intersect(&monitor_rect_at(cx, cy)).is_some_and(|i| i.w() * 2 > r.w() && i.h() * 2 > r.h()) {
                    r
                } else {
                    default_sel
                }
            }
            _ => default_sel,
        };

        let app = App {
            frame: bar,
            dim,
            selw,
            ink,
            ink_dib: None,
            ink_down: false,
            annotating: false,
            tool: Tool::default(),
            marks: Arc::default(),
            typing: None,
            keyw,
            keycast: KeyCast::default(),
            key_hook: None,
            hinst,
            icon,
            in_tray: false,
            font: mk_font(400),
            font_bold: mk_font(700),
            scale,
            virt,
            dim_dib: None,
            dim_rect: virt,
            dim_visible: false,
            sel_dib: Dib::new(800.min(virt.w()), 600.min(virt.h())).expect("create selection surface"),
            dim_painted: None,
            sel_visible: false,
            minimized: false,
            mode: Mode::Region,
            op: Op::Idle,
            sel,
            target: None,
            hover: None,
            draw_rect: None,
            drag: None,
            last_aspect: 16.0 / 9.0,
            cfg,
            hot: Hot::None,
            notice: None,
            notice_since: None,
            last_file: None,
            rec: None,
            saving: false,
            hk_registered: false,
        };
        APP.with(|a| *a.borrow_mut() = Some(app));
        with(|a| {
            a.refresh_dim(true);
            a.update_sel_window();
            let _ = ShowWindow(a.frame, SW_SHOW);
            a.place_bar();
            a.raise_all();
            a.tray_add();
            if !a.ensure_hotkey() {
                a.set_notice(
                    format!("快捷键 {} 被占用，可在「设定」中更换", hotkey_text(a.cfg.hk_mods, a.cfg.hk_vk)),
                    Notice::Err,
                );
            }
            let _ = SetForegroundWindow(a.frame);
            SetTimer(Some(a.frame), TIMER_TRACK, 120, None);
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if let Some(d) = size_dialog_hwnd()
                && IsDialogMessageW(d, &msg).as_bool()
            {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
