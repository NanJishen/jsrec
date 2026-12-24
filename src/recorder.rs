//! 录制核心：
//! - Windows.Graphics.Capture（经 windows-capture）抓取显示器 / 窗口
//! - 抓取回调只负责把"最新一帧的裁剪区域"拷贝进共享缓冲
//! - 独立的定时线程按固定帧率合成（缩放 + 鼠标高亮/点击效果）并送入
//!   Media Foundation（经 MediaTranscoder，H.264 / MP4，优先走硬件编码）
//!   这样即使画面静止，点击涟漪动画也不会卡住。

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer, TIMER_ALL_ACCESS,
    WaitForSingleObject,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, HHOOK, MSLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
};
use windows::core::PCWSTR;

use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::encoder::{
    AudioSettingsBuilder, ContainerSettingsBuilder, VideoEncoder, VideoSettingsBuilder, VideoSettingsSubType,
};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
    SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use crate::annotate::{self, Mask, Shape, Zoom};
use crate::effects::{self, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Canvas, RIPPLE_SECS, Ripple};

type DynErr = Box<dyn std::error::Error + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ───────────────────────── 全局鼠标钩子 ─────────────────────────

struct MouseEv {
    x: i32,
    y: i32,
    button: u8,
}

static EVENTS: Mutex<Vec<MouseEv>> = Mutex::new(Vec::new());
static PRESSED: AtomicU8 = AtomicU8::new(0);

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let (button, down) = match wparam.0 as u32 {
            WM_LBUTTONDOWN => (BTN_LEFT, true),
            WM_LBUTTONUP => (BTN_LEFT, false),
            WM_RBUTTONDOWN => (BTN_RIGHT, true),
            WM_RBUTTONUP => (BTN_RIGHT, false),
            WM_MBUTTONDOWN => (BTN_MIDDLE, true),
            WM_MBUTTONUP => (BTN_MIDDLE, false),
            _ => (0, false),
        };
        if button != 0 {
            if down {
                PRESSED.fetch_or(button, Ordering::Relaxed);
                if let Ok(mut ev) = EVENTS.try_lock()
                    && ev.len() < 256
                {
                    ev.push(MouseEv { x: info.pt.x, y: info.pt.y, button });
                }
            } else {
                PRESSED.fetch_and(!button, Ordering::Relaxed);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 安装低级鼠标钩子（必须在有消息循环的线程调用，即 UI 线程）。
pub fn install_mouse_hook() -> Option<HHOOK> {
    lock(&EVENTS).clear();
    PRESSED.store(0, Ordering::Relaxed);
    unsafe {
        let hmod = GetModuleHandleW(PCWSTR::null()).ok()?;
        SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), Some(HINSTANCE(hmod.0)), 0).ok()
    }
}

pub fn remove_mouse_hook(h: HHOOK) {
    unsafe {
        let _ = UnhookWindowsHookEx(h);
    }
    PRESSED.store(0, Ordering::Relaxed);
}

// ───────────────────────── 共享数据 ─────────────────────────

#[derive(Clone, Copy, Debug)]
pub enum Source {
    /// 显示器上的一块区域。crop 为相对显示器左上角的像素范围，origin 为该区域左上角的屏幕坐标。
    Region {
        monitor: isize,
        crop: (u32, u32, u32, u32),
        origin: (i32, i32),
    },
    Window {
        hwnd: isize,
    },
}

pub struct RecCfg {
    pub source: Source,
    pub out_w: u32,
    pub out_h: u32,
    pub fps: u32,
    pub highlight: bool,
    pub click_fx: bool,
    /// 画质 0 原画 / 1 高清 / 2 普通
    pub quality: u8,
    /// 是否录制系统声音
    pub audio: bool,
    /// 是否录制麦克风
    pub mic: bool,
    /// true = GPU 硬件编码；false = CPU 软件编码
    pub hardware: bool,
    /// 系统 DPI 缩放（1.0 = 96dpi），用于特效尺寸
    pub ui_scale: f32,
    pub path: PathBuf,
    /// 标注（屏幕坐标），与界面共享
    pub marks: Arc<Mutex<Vec<Shape>>>,
}

#[derive(Default)]
struct Latest {
    w: u32,
    h: u32,
    data: Vec<u8>,
    has: bool,
}

pub struct Shared {
    pub cfg: RecCfg,
    latest: Mutex<Latest>,
    pub stop: AtomicBool,
    pub error: Mutex<Option<String>>,
    /// 本次录制是否真的在录音（想录但没有音频设备时为 false，UI 据此提示）
    pub audio_active: AtomicBool,
    /// 同上，麦克风
    pub mic_active: AtomicBool,
    /// 放大方式：0 不放大，ZOOM_FOLLOW 跟随鼠标，ZOOM_CORNER 固定左上角
    pub zoom: AtomicU8,
    /// 区域录制中选框相对起始位置的位移（拖动工具条时更新）
    pub offset: Mutex<(i32, i32)>,
    /// 正在标注（此时放大画面停止跟随，点击不产生涟漪）
    pub drawing: AtomicBool,
    /// 按键提示条内容（None = 不显示）
    pub keys: Mutex<Option<Arc<Mask>>>,
    /// 放大时的可见范围（屏幕坐标 x, y, w, h），供界面画提示框
    pub view: Mutex<Option<(i32, i32, i32, i32)>>,
    pacer: Mutex<Option<JoinHandle<Result<(), String>>>>,
}

impl Shared {
    pub fn new(cfg: RecCfg) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            latest: Mutex::new(Latest::default()),
            stop: AtomicBool::new(false),
            error: Mutex::new(None),
            audio_active: AtomicBool::new(false),
            mic_active: AtomicBool::new(false),
            zoom: AtomicU8::new(0),
            offset: Mutex::new((0, 0)),
            drawing: AtomicBool::new(false),
            keys: Mutex::new(None),
            view: Mutex::new(None),
            pacer: Mutex::new(None),
        })
    }

    fn fail(&self, msg: String) {
        let mut e = lock(&self.error);
        if e.is_none() {
            *e = Some(msg);
        }
    }
}

// ───────────────────────── 抓取处理器 ─────────────────────────

pub struct Handler {
    shared: Arc<Shared>,
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Arc<Shared>;
    type Error = DynErr;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let shared = ctx.flags;
        let c = &shared.cfg;
        let bitrate = crate::config::bitrate(c.quality, c.out_w, c.out_h, c.fps);
        // 想录音但系统没有可用的音频输出设备时，安静地退化为只录画面
        let sys_ok = c.audio && probe_stream(true);
        let mic_ok = c.mic && probe_stream(false);
        shared.audio_active.store(sys_ok, Ordering::Relaxed);
        shared.mic_active.store(mic_ok, Ordering::Relaxed);
        let use_audio = sys_ok || mic_ok;
        let encoder = VideoEncoder::new(
            VideoSettingsBuilder::new(c.out_w, c.out_h)
                .sub_type(VideoSettingsSubType::H264)
                .frame_rate(c.fps)
                .bitrate(bitrate)
                .hardware(c.hardware),
            AudioSettingsBuilder::default()
                .sample_rate(crate::audio::OUT_RATE)
                .channel_count(2)
                .bit_per_sample(16)
                .disabled(!use_audio),
            ContainerSettingsBuilder::default(),
            &c.path,
        )?;
        let s2 = shared.clone();
        let jh = std::thread::Builder::new().name("screenrec-pacer".into()).spawn(move || run_pacer(s2, encoder))?;
        *lock(&shared.pacer) = Some(jh);
        Ok(Self { shared })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _ctl: InternalCaptureControl) -> Result<(), Self::Error> {
        if self.shared.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let (fw, fh) = (frame.width(), frame.height());
        let mut fb = match self.shared.cfg.source {
            Source::Region { crop: (l, t, r, b), .. } => {
                let (dx, dy) = *lock(&self.shared.offset);
                let (l, t) = (l.saturating_add_signed(dx), t.saturating_add_signed(dy));
                let (r, b) = (r.saturating_add_signed(dx), b.saturating_add_signed(dy));
                let (l, t) = (l.min(fw.saturating_sub(1)), t.min(fh.saturating_sub(1)));
                let (r, b) = (r.min(fw).max(l + 1), b.min(fh).max(t + 1));
                frame.buffer_crop(l, t, r, b)?
            }
            Source::Window { .. } => frame.buffer()?,
        };
        let (w, h) = (fb.width() as usize, fb.height() as usize);
        let pitch = fb.row_pitch() as usize;
        let raw = fb.as_raw_buffer();
        let mut lat = lock(&self.shared.latest);
        lat.data.resize(w * h * 4, 0);
        for y in 0..h {
            lat.data[y * w * 4..(y + 1) * w * 4].copy_from_slice(&raw[y * pitch..y * pitch + w * 4]);
        }
        lat.w = w as u32;
        lat.h = h as u32;
        lat.has = true;
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        // 被录制的窗口关闭
        self.shared.fail("被录制的窗口已关闭".into());
        Ok(())
    }
}

pub type Control = CaptureControl<Handler, DynErr>;

/// 启动抓取（非阻塞）。
pub fn start(shared: Arc<Shared>) -> Result<Control, String> {
    macro_rules! settings {
        ($item:expr) => {
            Settings::new(
                $item,
                CursorCaptureSettings::WithCursor,
                DrawBorderSettings::WithoutBorder,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                shared.clone(),
            )
        };
    }
    match shared.cfg.source {
        Source::Region { monitor, .. } => {
            let m = Monitor::from_raw_hmonitor(monitor as *mut c_void);
            Handler::start_free_threaded(settings!(m)).map_err(|e| format!("{e:?}"))
        }
        Source::Window { hwnd } => {
            let w = Window::from_raw_hwnd(hwnd as *mut c_void);
            Handler::start_free_threaded(settings!(w)).map_err(|e| format!("{e:?}"))
        }
    }
}

/// 停止：先停抓取，再让合成线程收尾（写完 MP4）。可能耗时 1 秒左右，请在后台线程调用。
pub fn finish(control: Control, shared: &Arc<Shared>) -> Result<PathBuf, String> {
    let stop_err = control.stop().err().map(|e| format!("{e:?}"));
    shared.stop.store(true, Ordering::SeqCst);
    let jh = lock(&shared.pacer).take();
    let res = match jh {
        Some(jh) => jh.join().unwrap_or_else(|_| Err("合成线程异常退出".into())),
        None => Err("录制没有成功启动".into()),
    };
    if let Some(e) = lock(&shared.error).clone() {
        // 窗口关闭属于正常结束，不当作失败
        if res.is_ok() && e == "被录制的窗口已关闭" {
            return Ok(shared.cfg.path.clone());
        }
        return Err(e);
    }
    res?;
    if let Some(e) = stop_err {
        return Err(e);
    }
    Ok(shared.cfg.path.clone())
}

// ───────────────────────── 定时合成线程 ─────────────────────────

/// 箭头杆的粗细（逻辑像素）
pub const ARROW_W: f32 = 6.0;
pub const ZOOM_FOLLOW: u8 = 1;
pub const ZOOM_CORNER: u8 = 2;
/// 按键提示条距画面底边（逻辑像素）
pub const KEYS_MARGIN: f32 = 32.0;

fn window_origin(hwnd: isize) -> Option<(i32, i32)> {
    let mut rc = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            HWND(hwnd as *mut c_void),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rc as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    Some((rc.left, rc.top))
}

struct Pacer {
    timer: Option<HANDLE>,
}

impl Pacer {
    fn new() -> Self {
        let timer = unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok()
        };
        Self { timer }
    }
    /// 睡到 deadline（高精度定时器，无需 timeBeginPeriod）
    fn sleep_until(&self, deadline: Instant) {
        let now = Instant::now();
        if deadline <= now {
            return;
        }
        let dur = deadline - now;
        match self.timer {
            Some(t) => unsafe {
                let due = -((dur.as_nanos() / 100) as i64).max(1);
                if SetWaitableTimer(t, &due, 0, None, None, false).is_ok() {
                    WaitForSingleObject(t, INFINITE);
                } else {
                    std::thread::sleep(dur);
                }
            },
            None => std::thread::sleep(dur),
        }
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        if let Some(t) = self.timer {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(t);
            }
        }
    }
}

fn run_pacer(shared: Arc<Shared>, enc: VideoEncoder) -> Result<(), String> {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    // 视频合成线程与音频线程共用编码器：各自短暂加锁送数据
    let enc = Arc::new(Mutex::new(enc));
    let video_t0: Arc<OnceLock<Instant>> = Arc::new(OnceLock::new());
    let want_audio = shared.audio_active.load(Ordering::Relaxed) || shared.mic_active.load(Ordering::Relaxed);
    let audio_thread = want_audio.then(|| {
        let (s, e, t0) = (shared.clone(), enc.clone(), video_t0.clone());
        std::thread::Builder::new().name("jsrec-audio".into()).spawn(move || run_audio(s, e, t0))
    });
    let cfg = &shared.cfg;
    let (ow, oh) = (cfg.out_w as usize, cfg.out_h as usize);
    let mut out = vec![0u8; ow * oh * 4];
    let pacer = Pacer::new();
    let frame_dur = std::time::Duration::from_secs_f64(1.0 / cfg.fps as f64);
    let start = Instant::now();
    let mut n: u64 = 0;
    let mut ripples: Vec<(f32, f32, u8, Instant)> = Vec::new();
    let mut result: Result<(), String> = Ok(());
    let mut zoom = Zoom::default();

    while !shared.stop.load(Ordering::Relaxed) {
        n += 1;
        pacer.sleep_until(start + frame_dur * n as u32);
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }

        let origin = match cfg.source {
            Source::Region { origin, .. } => {
                let (dx, dy) = *lock(&shared.offset);
                Some((origin.0 + dx, origin.1 + dy))
            }
            Source::Window { hwnd } => window_origin(hwnd),
        };
        let mut p = POINT::default();
        let pointer = unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y));
        let drawing = shared.drawing.load(Ordering::Relaxed);

        // ── 1) 取最新帧，缩放/拷贝到输出缓冲（自下而上）
        let (sw, sh, dw, dh, dx0, dy0, view);
        {
            let lat = lock(&shared.latest);
            if !lat.has {
                continue;
            }
            sw = lat.w as usize;
            sh = lat.h as usize;
            if sw == ow && sh == oh {
                dw = ow;
                dh = oh;
                dx0 = 0;
                dy0 = 0;
            } else {
                // 等比缩放 + 黑边（窗口被拖动改变大小时保持画面不变形）
                let s = (ow as f32 / sw as f32).min(oh as f32 / sh as f32);
                dw = ((sw as f32 * s) as usize).clamp(1, ow);
                dh = ((sh as f32 * s) as usize).clamp(1, oh);
                dx0 = (ow - dw) / 2;
                dy0 = (oh - dh) / 2;
                out.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]);
            }
            let local = origin.zip(pointer).and_then(|((ox, oy), (x, y))| {
                let (lx, ly) = (x - ox, y - oy);
                (lx >= 0 && ly >= 0 && (lx as usize) < sw && (ly as usize) < sh).then_some((lx as f32, ly as f32))
            });
            let on = shared.zoom.load(Ordering::Relaxed);
            // 左上角方式：锚点固定在 (0, 0)，画面向右下方放大，标注时也不需要冻结
            let corner = on == ZOOM_CORNER;
            let target = if corner { Some((0.0, 0.0)) } else { local };
            zoom.step(on != 0, drawing && !corner, target, (sw as f32, sh as f32), frame_dur.as_secs_f32());
            view = zoom.view(sw as f32, sh as f32);
            if zoom.active() {
                annotate::blit_zoomed(&lat.data, (sw, sh), view, &mut out, (ow, oh), (dx0, dy0, dw, dh));
            } else {
                for y in 0..dh {
                    let sy = y * sh / dh;
                    let srow = &lat.data[sy * sw * 4..(sy + 1) * sw * 4];
                    let orow = oh - 1 - (dy0 + y);
                    let dst = &mut out[(orow * ow + dx0) * 4..(orow * ow + dx0 + dw) * 4];
                    if dw == sw {
                        dst.copy_from_slice(srow);
                    } else {
                        for x in 0..dw {
                            let sx = x * sw / dw;
                            dst[x * 4..x * 4 + 4].copy_from_slice(&srow[sx * 4..sx * 4 + 4]);
                        }
                    }
                }
            }
        }
        *lock(&shared.view) = origin.filter(|_| zoom.active()).map(|(ox, oy)| {
            (ox + view.0.round() as i32, oy + view.1.round() as i32, view.2.round() as i32, view.3.round() as i32)
        });

        // ── 2) 箭头 + 鼠标高亮 + 点击效果
        if let Some((ox, oy)) = origin {
            let (vx, vy, vw, _) = view;
            let scale = dw as f32 / vw;
            // 屏幕坐标 → 输出画布坐标（可能落在画面外）
            let project = |sx: f32, sy: f32| {
                (dx0 as f32 + (sx - ox as f32 - vx) * scale, dy0 as f32 + (sy - oy as f32 - vy) * scale)
            };
            let map = |sx: i32, sy: i32| -> Option<(f32, f32)> {
                let (x, y) = project(sx as f32, sy as f32);
                (x >= dx0 as f32 && y >= dy0 as f32 && x < (dx0 + dw) as f32 && y < (dy0 + dh) as f32).then_some((x, y))
            };
            let mut canvas = Canvas { buf: &mut out, w: ow as i32, h: oh as i32 };
            for s in lock(&cfg.marks).iter() {
                let s = Shape { from: project(s.from.0, s.from.1), to: project(s.to.0, s.to.1), ..s.clone() };
                s.rasterize(ARROW_W * cfg.ui_scale * scale, scale, (ow as i32, oh as i32), |x, y, rgb, alpha| {
                    canvas.blend(x, y, rgb, alpha)
                });
            }
            // 新点击 → 涟漪（画箭头时的点击不算）
            for ev in lock(&EVENTS).drain(..) {
                if cfg.click_fx && !drawing {
                    ripples.push((ev.x as f32, ev.y as f32, ev.button, Instant::now()));
                }
            }
            ripples.retain(|r| r.3.elapsed().as_secs_f32() < RIPPLE_SECS);
            if cfg.highlight || cfg.click_fx {
                let active: Vec<Ripple> = ripples
                    .iter()
                    .filter_map(|&(x, y, button, t0)| {
                        map(x as i32, y as i32).map(|(x, y)| Ripple { x, y, button, age: t0.elapsed().as_secs_f32() })
                    })
                    .collect();
                effects::draw(
                    &mut canvas,
                    pointer.and_then(|(x, y)| map(x, y)),
                    if drawing { 0 } else { PRESSED.load(Ordering::Relaxed) },
                    &active,
                    cfg.ui_scale * scale.max(0.5),
                    cfg.highlight,
                    cfg.click_fx,
                );
            }
        }

        // 按键提示条：固定在画面底部居中，不随放大移动
        if let Some(m) = lock(&shared.keys).clone() {
            let k = dw as f32 / sw as f32;
            let pos = ((dx0 + dw / 2) as f32, (dy0 + dh) as f32 - KEYS_MARGIN * cfg.ui_scale * k);
            let mut canvas = Canvas { buf: &mut out, w: ow as i32, h: oh as i32 };
            annotate::draw_label(&m, pos, k, (ow as i32, oh as i32), |x, y, rgb, a| canvas.blend(x, y, rgb, a));
        }

        // ── 3) 送入编码器（时间戳单位 100ns，使用真实流逝时间）
        let ts = (start.elapsed().as_nanos() / 100) as i64;
        video_t0.get_or_init(Instant::now); // 第一帧视频发出的时刻 = 音频时间线的零点
        let sent = lock(&enc).send_frame_buffer(&out, ts);
        if let Err(e) = sent {
            let msg = format!("编码失败：{e}");
            shared.fail(msg.clone());
            result = Err(msg);
            break;
        }
    }

    // 先让音频线程退出，再独占编码器收尾
    shared.stop.store(true, Ordering::SeqCst);
    if let Some(Ok(h)) = audio_thread {
        let _ = h.join();
    }
    let enc = match Arc::try_unwrap(enc) {
        Ok(m) => m.into_inner().unwrap_or_else(|e| e.into_inner()),
        Err(_) => return result.and(Err("内部错误：编码器仍被占用".into())),
    };
    match enc.finish() {
        Ok(()) => result,
        Err(e) => result.and(Err(format!("写入视频文件失败：{e}"))),
    }
}

// ───────────────────────── 音频采集（WASAPI：系统声音环回 + 麦克风） ─────────────────────────

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    conv: crate::audio::Converter,
    bytes_per_frame: usize,
}

/// 打开音频采集流。`loopback = true`：默认播放设备的环回（"你听到的声音"）；`false`：默认麦克风。
unsafe fn open_stream(loopback: bool) -> windows::core::Result<Stream> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let pwfx = client.GetMixFormat()?;
        // WAVEFORMATEX 是 packed 结构，按未对齐读取
        let channels = std::ptr::addr_of!((*pwfx).nChannels).read_unaligned() as usize;
        let rate = std::ptr::addr_of!((*pwfx).nSamplesPerSec).read_unaligned();
        let bits = std::ptr::addr_of!((*pwfx).wBitsPerSample).read_unaligned();
        let tag = std::ptr::addr_of!((*pwfx).wFormatTag).read_unaligned();
        // 共享模式混音格式几乎总是 float32；EXTENSIBLE(0xFFFE) 的子格式 GUID.Data1 == 3 表示 IEEE float
        let is_float = match tag {
            3 => true,
            0xFFFE => ((pwfx as *const u8).add(24) as *const u32).read_unaligned() == 3,
            _ => false,
        };
        let flags = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
        let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 10_000_000, 0, pwfx, None);
        CoTaskMemFree(Some(pwfx as *const c_void));
        init?; // 麦克风被系统隐私设置禁止时，这里（或上面的 Activate）会返回"拒绝访问"
        let capture: IAudioCaptureClient = client.GetService()?;
        let bytes_per_frame = channels * if is_float { 4 } else { (bits as usize / 8).max(1) };
        Ok(Stream { client, capture, conv: crate::audio::Converter::new(rate, channels, is_float), bytes_per_frame })
    }
}

/// 该音频来源当前是否可用（只探测，不开始采集）。
fn probe_stream(loopback: bool) -> bool {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        open_stream(loopback).is_ok()
    }
}

/// 一路音频来源：已转成 48k 立体声 16 位、等待混音的样本缓冲。
struct AudioSource {
    stream: Option<Stream>,
    pending: Vec<i16>,
}

impl AudioSource {
    fn open(loopback: bool) -> Self {
        let mut stream = unsafe { open_stream(loopback).ok() };
        if let Some(s) = &stream
            && unsafe { s.client.Start() }.is_err()
        {
            stream = None; // 启动失败：退化为静音来源，保证编码流程不卡住
        }
        Self { stream, pending: Vec::new() }
    }

    /// 取走设备里已有的数据。`keep = false`（视频还没开始）时直接丢弃，保证与视频同时起步。
    fn drain(&mut self, keep: bool) {
        let Some(s) = &mut self.stream else { return };
        let mut failed = false;
        unsafe {
            loop {
                match s.capture.GetNextPacketSize() {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let (mut frames, mut flags) = (0u32, 0u32);
                if s.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    failed = true;
                    break;
                }
                // AUDCLNT_BUFFERFLAGS_SILENT（flags & 2）的包不含有效数据，跳过即可，之后按墙钟补静音
                if keep && flags & 2 == 0 && !data.is_null() {
                    let bytes = std::slice::from_raw_parts(data, frames as usize * s.bytes_per_frame);
                    s.conv.push(bytes, &mut self.pending);
                }
                let _ = s.capture.ReleaseBuffer(frames);
            }
        }
        if failed {
            self.stream = None; // 设备被拔掉等：之后只补静音
        }
    }

    fn stop(&self) {
        if let Some(s) = &self.stream {
            unsafe {
                let _ = s.client.Stop();
            }
        }
    }
}

/// 音频线程：采集系统声音 / 麦克风，转成 48k 立体声 16 位，混音后送入编码器。
/// 设备没有数据时（例如没有声音在播放）按墙钟补静音，保证音频时间线连续、与视频对齐；
/// 多路来源各自补齐到同一时间线，再逐采样相加（饱和）。
fn run_audio(shared: Arc<Shared>, enc: Arc<Mutex<VideoEncoder>>, video_t0: Arc<OnceLock<Instant>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut sources: Vec<AudioSource> = Vec::new();
    if shared.audio_active.load(Ordering::Relaxed) {
        sources.push(AudioSource::open(true));
    }
    if shared.mic_active.load(Ordering::Relaxed) {
        sources.push(AudioSource::open(false));
    }
    if sources.is_empty() {
        return;
    }
    let rate = crate::audio::OUT_RATE as u64;
    let mut sent_frames: u64 = 0;
    while !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let started = video_t0.get().copied();
        for s in &mut sources {
            s.drain(started.is_some());
        }
        let Some(t0) = started else { continue };
        // 按墙钟补静音，使每一路的总帧数都跟上视频时间线；某一路跑得太靠前（超过 2 秒）则丢弃多余的旧数据
        let target = (t0.elapsed().as_secs_f64() * rate as f64) as u64;
        for s in &mut sources {
            let have = sent_frames + (s.pending.len() / 2) as u64;
            if target > have {
                s.pending.extend(std::iter::repeat_n(0i16, ((target - have) as usize) * 2));
            } else if have - target > 2 * rate {
                let excess = (have - target - rate) as usize * 2;
                s.pending.drain(..excess.min(s.pending.len()));
            }
        }
        // 送出所有来源都已具备的那一段
        let n = sources.iter().map(|s| s.pending.len()).min().unwrap_or(0) & !1;
        if n == 0 {
            continue;
        }
        let mut mixed = sources[0].pending[..n].to_vec();
        for s in &sources[1..] {
            crate::audio::mix_into(&mut mixed, &s.pending[..n]);
        }
        for s in &mut sources {
            s.pending.drain(..n);
        }
        sent_frames += (n / 2) as u64;
        let bytes: Vec<u8> = mixed.iter().flat_map(|v| v.to_le_bytes()).collect();
        if lock(&enc).send_audio_buffer(&bytes, 0).is_err() {
            break;
        }
    }
    for s in &sources {
        s.stop();
    }
}
