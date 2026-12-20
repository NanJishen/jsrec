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
    MMDeviceEnumerator, eConsole, eRender,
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
    /// true = GPU 硬件编码；false = CPU 软件编码
    pub hardware: bool,
    /// 系统 DPI 缩放（1.0 = 96dpi），用于特效尺寸
    pub ui_scale: f32,
    pub path: PathBuf,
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
        let use_audio = c.audio && probe_loopback();
        shared.audio_active.store(use_audio, Ordering::Relaxed);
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
    let audio_thread = shared.audio_active.load(Ordering::Relaxed).then(|| {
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

    while !shared.stop.load(Ordering::Relaxed) {
        n += 1;
        pacer.sleep_until(start + frame_dur * n as u32);
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }

        // ── 1) 取最新帧，缩放/拷贝到输出缓冲（自下而上）
        let (sw, sh, dw, dh, dx0, dy0);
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

        // ── 2) 鼠标高亮 + 点击效果
        if cfg.highlight || cfg.click_fx {
            let origin = match cfg.source {
                Source::Region { origin, .. } => Some(origin),
                Source::Window { hwnd } => window_origin(hwnd),
            };
            if let Some((ox, oy)) = origin {
                let scale = dw as f32 / sw as f32;
                let map = |sx: i32, sy: i32| -> Option<(f32, f32)> {
                    let (lx, ly) = (sx - ox, sy - oy);
                    (lx >= 0 && ly >= 0 && (lx as usize) < sw && (ly as usize) < sh)
                        .then_some((dx0 as f32 + lx as f32 * scale, dy0 as f32 + ly as f32 * scale))
                };
                // 新点击 → 涟漪
                for ev in lock(&EVENTS).drain(..) {
                    if cfg.click_fx {
                        ripples.push((ev.x as f32, ev.y as f32, ev.button, Instant::now()));
                    }
                }
                ripples.retain(|r| r.3.elapsed().as_secs_f32() < RIPPLE_SECS);
                let active: Vec<Ripple> = ripples
                    .iter()
                    .filter_map(|&(x, y, button, t0)| {
                        map(x as i32, y as i32).map(|(x, y)| Ripple { x, y, button, age: t0.elapsed().as_secs_f32() })
                    })
                    .collect();
                let mut p = POINT::default();
                let cursor = unsafe { GetCursorPos(&mut p) }.ok().and_then(|_| map(p.x, p.y));
                let mut canvas = Canvas { buf: &mut out, w: ow as i32, h: oh as i32 };
                effects::draw(
                    &mut canvas,
                    cursor,
                    PRESSED.load(Ordering::Relaxed),
                    &active,
                    cfg.ui_scale * scale.max(0.5),
                    cfg.highlight,
                    cfg.click_fx,
                );
            }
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

// ───────────────────────── 系统声音（WASAPI 环回） ─────────────────────────

struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    conv: crate::audio::Converter,
    bytes_per_frame: usize,
}

/// 打开默认播放设备的环回采集（采集"你听到的声音"）。
unsafe fn open_loopback() -> windows::core::Result<Loopback> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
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
        let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 10_000_000, 0, pwfx, None);
        CoTaskMemFree(Some(pwfx as *const c_void));
        init?;
        let capture: IAudioCaptureClient = client.GetService()?;
        let bytes_per_frame = channels * if is_float { 4 } else { (bits as usize / 8).max(1) };
        Ok(Loopback { client, capture, conv: crate::audio::Converter::new(rate, channels, is_float), bytes_per_frame })
    }
}

/// 是否有可用的播放设备可供环回（只探测，不开始采集）。
fn probe_loopback() -> bool {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        open_loopback().is_ok()
    }
}

/// 音频线程：把系统声音转成 48k 立体声 16 位送入编码器。
/// 环回在没有声音播放时不产生数据，所以按墙钟补静音，保证音频时间线连续、与视频对齐。
fn run_audio(shared: Arc<Shared>, enc: Arc<Mutex<VideoEncoder>>, video_t0: Arc<OnceLock<Instant>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut lb = unsafe { open_loopback().ok() };
    if let Some(l) = &lb {
        unsafe {
            if l.client.Start().is_err() {
                lb = None; // 采集启动失败：退化为纯静音轨，保证编码流程不卡住
            }
        }
    }
    let mut pending: Vec<i16> = Vec::new();
    let mut sent_frames: u64 = 0;
    while !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(10));
        // 1) 取走设备里已有的数据
        if let Some(l) = &mut lb {
            let mut failed = false;
            unsafe {
                loop {
                    match l.capture.GetNextPacketSize() {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(_) => {
                            failed = true;
                            break;
                        }
                    }
                    let mut data: *mut u8 = std::ptr::null_mut();
                    let (mut frames, mut flags) = (0u32, 0u32);
                    if l.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                        failed = true;
                        break;
                    }
                    if video_t0.get().is_some() {
                        // AUDCLNT_BUFFERFLAGS_SILENT（flags & 2）的包不含有效数据，跳过即可，下面按墙钟补静音
                        if flags & 2 == 0 && !data.is_null() {
                            let bytes = std::slice::from_raw_parts(data, frames as usize * l.bytes_per_frame);
                            l.conv.push(bytes, &mut pending);
                        }
                    } // 视频还没开始：丢弃，保证与视频同时起步
                    let _ = l.capture.ReleaseBuffer(frames);
                }
            }
            if failed {
                lb = None; // 设备被拔掉等：之后只补静音
            }
        }
        // 2) 按墙钟补静音，使音频总帧数始终跟上视频时间线
        let Some(t0) = video_t0.get() else { continue };
        let target = (t0.elapsed().as_secs_f64() * crate::audio::OUT_RATE as f64) as u64;
        let have = sent_frames + (pending.len() / 2) as u64;
        if target > have {
            pending.extend(std::iter::repeat_n(0i16, ((target - have) as usize) * 2));
        }
        // 3) 送入编码器
        if !pending.is_empty() {
            let bytes: Vec<u8> = pending.iter().flat_map(|s| s.to_le_bytes()).collect();
            sent_frames += (pending.len() / 2) as u64;
            pending.clear();
            if lock(&enc).send_audio_buffer(&bytes, 0).is_err() {
                break;
            }
        }
    }
    if let Some(l) = &lb {
        unsafe {
            let _ = l.client.Stop();
        }
    }
}
