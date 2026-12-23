//! 鼠标高亮 / 点击特效的软件绘制。纯计算，不依赖 Win32。
//! 画布为 BGRA、**自下而上**（与 windows-capture 的 send_frame_buffer 要求一致）。

pub const RIPPLE_SECS: f32 = 0.6;

pub const BTN_LEFT: u8 = 1;
pub const BTN_RIGHT: u8 = 2;
pub const BTN_MIDDLE: u8 = 4;

pub struct Canvas<'a> {
    pub buf: &'a mut [u8],
    pub w: i32,
    pub h: i32,
}

impl Canvas<'_> {
    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, rgb: (u8, u8, u8), a: f32) {
        if a <= 0.0 || x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let i = (((self.h - 1 - y) * self.w + x) * 4) as usize;
        let px = &mut self.buf[i..i + 4];
        let a = a.min(1.0);
        px[0] = (px[0] as f32 + (rgb.2 as f32 - px[0] as f32) * a) as u8;
        px[1] = (px[1] as f32 + (rgb.1 as f32 - px[1] as f32) * a) as u8;
        px[2] = (px[2] as f32 + (rgb.0 as f32 - px[2] as f32) * a) as u8;
        px[3] = 255;
    }

    /// coverage(d) 返回 0..1，d 为到圆心距离
    fn shape(&mut self, cx: f32, cy: f32, reach: f32, rgb: (u8, u8, u8), alpha: f32, cov: impl Fn(f32) -> f32) {
        let x0 = (cx - reach).floor() as i32;
        let x1 = (cx + reach).ceil() as i32;
        let y0 = (cy - reach).floor() as i32;
        let y1 = (cy + reach).ceil() as i32;
        for y in y0.max(0)..=y1.min(self.h - 1) {
            for x in x0.max(0)..=x1.min(self.w - 1) {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let c = cov(d);
                if c > 0.0 {
                    self.blend(x, y, rgb, alpha * c);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: (u8, u8, u8), alpha: f32) {
        self.shape(cx, cy, r + 1.0, rgb, alpha, |d| (r + 0.5 - d).clamp(0.0, 1.0));
    }

    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, rgb: (u8, u8, u8), alpha: f32) {
        let hw = width / 2.0;
        self.shape(cx, cy, r + hw + 1.0, rgb, alpha, move |d| (hw + 0.5 - (d - r).abs()).clamp(0.0, 1.0));
    }
}

fn button_color(button: u8) -> (u8, u8, u8) {
    match button {
        BTN_RIGHT => (64, 156, 255),
        BTN_MIDDLE => (110, 220, 130),
        _ => (255, 87, 51),
    }
}

pub struct Ripple {
    pub x: f32,
    pub y: f32,
    pub button: u8,
    /// 已经过的秒数
    pub age: f32,
}

/// 绘制鼠标高亮、按下状态和点击涟漪。
/// - cursor：输出画布坐标系下的光标位置（None = 不在录制范围内）
/// - pressed：当前按下的按键位掩码
/// - scale：特效整体缩放（DPI × 输出缩放）
pub fn draw(
    canvas: &mut Canvas,
    cursor: Option<(f32, f32)>,
    pressed: u8,
    ripples: &[Ripple],
    scale: f32,
    highlight: bool,
    click_fx: bool,
) {
    for rp in ripples.iter().filter(|_| click_fx) {
        let t = (rp.age / RIPPLE_SECS).clamp(0.0, 1.0);
        if t >= 1.0 {
            continue;
        }
        let ease = 1.0 - (1.0 - t).powi(3);
        let r = (12.0 + 44.0 * ease) * scale;
        let fade = 1.0 - t;
        let col = button_color(rp.button);
        canvas.fill_circle(rp.x, rp.y, r, col, 0.22 * fade);
        canvas.ring(rp.x, rp.y, r, (2.0 + 3.0 * fade) * scale, col, 0.85 * fade);
    }
    if let Some((x, y)) = cursor {
        if pressed != 0 && click_fx {
            let col = button_color(if pressed & BTN_LEFT != 0 {
                BTN_LEFT
            } else if pressed & BTN_RIGHT != 0 {
                BTN_RIGHT
            } else {
                BTN_MIDDLE
            });
            canvas.fill_circle(x, y, 20.0 * scale, col, 0.40);
            canvas.ring(x, y, 20.0 * scale, 2.0 * scale, col, 0.9);
        } else if highlight {
            let col = (255, 214, 10);
            canvas.fill_circle(x, y, 26.0 * scale, col, 0.28);
            canvas.ring(x, y, 26.0 * scale, 2.0 * scale, col, 0.55);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_tints_center_and_leaves_far_pixels() {
        let (w, h) = (100, 100);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let mut c = Canvas { buf: &mut buf, w, h };
        draw(&mut c, Some((50.0, 50.0)), 0, &[], 1.0, true, true);
        let at = |x: i32, y: i32| ((h - 1 - y) * w + x) as usize * 4;
        assert!(buf[at(50, 50) + 2] > 50, "红色通道应被染黄");
        assert_eq!(buf[at(5, 5)], 0);
        assert_eq!(buf[at(5, 5) + 3], 0, "范围外不应写入");
    }

    #[test]
    fn toggles_are_independent() {
        let (w, h) = (100, 100);
        let rip = [Ripple { x: 50.0, y: 50.0, button: BTN_LEFT, age: 0.1 }];
        let mut off = vec![0u8; (w * h * 4) as usize];
        draw(&mut Canvas { buf: &mut off, w, h }, Some((50.0, 50.0)), BTN_LEFT, &rip, 1.0, false, false);
        assert!(off.iter().all(|&b| b == 0), "两个开关都关时不应绘制任何东西");
        let mut hl = vec![0u8; (w * h * 4) as usize];
        draw(&mut Canvas { buf: &mut hl, w, h }, Some((50.0, 50.0)), 0, &rip, 1.0, true, false);
        let at = |x: i32, y: i32| ((h - 1 - y) * w + x) as usize * 4;
        assert!(hl[at(50, 50) + 2] > 50, "只开高亮：光标处应有黄色");
        // 只开高亮时，涟漪半径处不应有颜色（涟漪 r≈12+44*ease，取一个离光标圈外的点）
        assert_eq!(hl[at(50, 50 - 45) + 3], 0);
    }

    #[test]
    fn ripple_expires_and_edges_are_safe() {
        let (w, h) = (40, 40);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let mut c = Canvas { buf: &mut buf, w, h };
        let done = [Ripple { x: 20.0, y: 20.0, button: BTN_LEFT, age: 1.0 }];
        draw(&mut c, None, 0, &done, 1.0, true, true);
        assert!(buf.iter().all(|&b| b == 0));
        let mut c = Canvas { buf: &mut buf, w, h };
        let edge = [Ripple { x: -5.0, y: 45.0, button: BTN_RIGHT, age: 0.1 }];
        draw(&mut c, Some((0.0, 0.0)), BTN_LEFT, &edge, 2.0, true, true); // 不应 panic
    }
}
