//! 配置持久化：%APPDATA%\jsrec\config.ini，简单的 key=value 文本。纯逻辑，不依赖 Win32。

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub fps: u32,
    pub highlight: bool,
    pub click_fx: bool,
    /// 录制时在画面底部显示按键
    pub keys: bool,
    /// 画质：0 原画 / 1 高清 / 2 普通
    pub quality: u8,
    /// 编码器：true = GPU（硬件加速，没有硬件编码器时系统自动回退），false = CPU（软件编码）
    pub hardware: bool,
    /// 点关闭按钮时收起到系统托盘而不是退出
    pub tray: bool,
    /// 是否录制系统声音
    pub audio: bool,
    /// 是否录制麦克风
    pub mic: bool,
    /// 全局快捷键：修饰键位掩码（Alt=1 Ctrl=2 Shift=4 Win=8）与虚拟键码
    pub hk_mods: u32,
    pub hk_vk: u32,
    pub save_dir: Option<PathBuf>,
    /// 上次录制框内部区域：(left, top, width, height)
    pub frame: Option<(i32, i32, i32, i32)>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            fps: 30,
            highlight: true,
            click_fx: true,
            keys: false,
            quality: 1,
            hardware: true,
            tray: false,
            audio: true,
            mic: false,
            hk_mods: 3,
            hk_vk: 0x52,
            save_dir: None,
            frame: None,
        }
    }
}

pub const QUALITY_NAMES: [&str; 3] = ["原画", "高清", "普通"];

/// 视频码率（bit/s）：按"每像素每帧多少 bit"换算，屏幕内容不需要太高。
/// 原画 ≈ 0.40，高清 ≈ 0.16，普通 ≈ 0.07 bit/像素/帧（1080p30：约 25 / 10 / 4.4 Mbps）。
pub fn bitrate(quality: u8, w: u32, h: u32, fps: u32) -> u32 {
    let (factor, lo, hi) = match quality {
        0 => (0.40, 8_000_000.0, 150_000_000.0),
        1 => (0.16, 3_000_000.0, 60_000_000.0),
        _ => (0.07, 1_500_000.0, 25_000_000.0),
    };
    (w as f64 * h as f64 * fps as f64 * factor).clamp(lo, hi) as u32
}

impl Config {
    pub fn parse(text: &str) -> Self {
        let mut c = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "fps" => {
                    if let Ok(n) = v.parse::<u32>()
                        && matches!(n, 24 | 30 | 60)
                    {
                        c.fps = n;
                    }
                }
                "highlight" => c.highlight = v == "1",
                "click_fx" => c.click_fx = v == "1",
                "keys" => c.keys = v == "1",
                "hardware" => c.hardware = v != "0",
                "tray" => c.tray = v == "1",
                "audio" => c.audio = v != "0",
                "mic" => c.mic = v == "1",
                "quality" => {
                    if let Ok(q) = v.parse::<u8>()
                        && q <= 2
                    {
                        c.quality = q;
                    }
                }
                "hk_mods" => c.hk_mods = v.parse().unwrap_or(c.hk_mods),
                "hk_vk" => c.hk_vk = v.parse().unwrap_or(c.hk_vk),
                "save_dir" if !v.is_empty() => c.save_dir = Some(PathBuf::from(v)),
                "frame" => {
                    let n: Vec<i32> = v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                    if n.len() == 4 && n[2] > 0 && n[3] > 0 {
                        c.frame = Some((n[0], n[1], n[2], n[3]));
                    }
                }
                _ => {}
            }
        }
        c
    }

    pub fn serialize(&self) -> String {
        let mut s = format!(
            "fps={}\nhighlight={}\nclick_fx={}\nquality={}\nhardware={}\ntray={}\naudio={}\nmic={}\nhk_mods={}\nhk_vk={}\n",
            self.fps,
            self.highlight as u8,
            self.click_fx as u8,
            self.quality,
            self.hardware as u8,
            self.tray as u8,
            self.audio as u8,
            self.mic as u8,
            self.hk_mods,
            self.hk_vk
        );
        s.push_str(&format!("keys={}\n", self.keys as u8));
        if let Some(d) = &self.save_dir {
            s += &format!("save_dir={}\n", d.display());
        }
        if let Some((l, t, w, h)) = self.frame {
            s += &format!("frame={l},{t},{w},{h}\n");
        }
        s
    }

    pub fn path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("jsrec").join("config.ini"))
    }

    pub fn load() -> Self {
        Self::path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(p) = Self::path() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, self.serialize());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let c = Config {
            fps: 60,
            highlight: false,
            click_fx: true,
            keys: true,
            quality: 0,
            hardware: false,
            tray: true,
            audio: false,
            mic: true,
            hk_mods: 6,
            hk_vk: 0x77,
            save_dir: Some(PathBuf::from(r"D:\录屏 视频")),
            frame: Some((-1920, 40, 1280, 720)),
        };
        assert_eq!(Config::parse(&c.serialize()), c);
    }

    #[test]
    fn bitrate_scales_with_quality_and_is_clamped() {
        let (o, h, n) = (bitrate(0, 1920, 1080, 30), bitrate(1, 1920, 1080, 30), bitrate(2, 1920, 1080, 30));
        assert!(o > h && h > n, "{o} {h} {n}");
        assert!((24_000_000..26_000_000).contains(&o));
        assert!((9_500_000..10_500_000).contains(&h));
        assert_eq!(bitrate(2, 64, 64, 24), 1_500_000);
        assert_eq!(bitrate(0, 7680, 4320, 60), 150_000_000);
    }

    #[test]
    fn invalid_quality_ignored() {
        assert_eq!(Config::parse("quality=9\nhardware=0\n").quality, 1);
        assert!(!Config::parse("hardware=0\n").hardware);
    }

    #[test]
    fn garbage_falls_back_to_defaults() {
        let c = Config::parse("fps=999\nframe=1,2,0,5\nnonsense\nhk_vk=abc\n");
        assert_eq!(c, Config::default());
    }
}
