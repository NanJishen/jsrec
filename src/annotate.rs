//! 画面标注：鼠标处放大、箭头 / 方框 / 文字、按键提示条。纯计算，不依赖 Win32。

use std::sync::Arc;

/// 放大倍数
pub const ZOOM: f32 = 2.0;
/// 放大 / 还原的过渡时长（秒）
const ZOOM_SECS: f32 = 0.25;
/// 放大后画面跟随鼠标的快慢（越大越跟手）
const FOLLOW: f32 = 12.0;

/// 箭头颜色与描边
const ARROW: (u8, u8, u8) = (255, 175, 120); // #ffaf78
const EDGE: (u8, u8, u8) = (0, 0, 0);

/// 缩放状态。`anchor` 是被放大的那一点（源画面坐标）：它在放大前后的相对位置保持不变。
#[derive(Default)]
pub struct Zoom {
    t: f32,
    anchor: (f32, f32),
}

impl Zoom {
    /// 推进一帧。`cursor` 为 None（鼠标在录制范围外）或 `frozen`（正在画箭头）时画面不跟随。
    pub fn step(&mut self, on: bool, frozen: bool, cursor: Option<(f32, f32)>, size: (f32, f32), dt: f32) {
        if on && self.t <= 0.0 {
            self.anchor = cursor.unwrap_or((size.0 / 2.0, size.1 / 2.0));
        } else if on
            && !frozen
            && let Some((x, y)) = cursor
        {
            let k = 1.0 - (-FOLLOW * dt).exp();
            self.anchor.0 += (x - self.anchor.0) * k;
            self.anchor.1 += (y - self.anchor.1) * k;
        }
        let d = dt / ZOOM_SECS;
        self.t = if on { (self.t + d).min(1.0) } else { (self.t - d).max(0.0) };
    }

    pub fn active(&self) -> bool {
        self.t > 0.0
    }

    /// 当前可见范围 (x, y, w, h)，单位为源画面像素。
    pub fn view(&self, sw: f32, sh: f32) -> (f32, f32, f32, f32) {
        let ease = self.t * self.t * (3.0 - 2.0 * self.t);
        let k = 1.0 - 1.0 / (1.0 + (ZOOM - 1.0) * ease);
        let ax = self.anchor.0.clamp(0.0, sw);
        let ay = self.anchor.1.clamp(0.0, sh);
        (ax * k, ay * k, sw * (1.0 - k), sh * (1.0 - k))
    }
}

/// 把源画面的 `view` 范围双线性放大到输出缓冲（自下而上）中的 `dst` = (x, y, w, h) 区域。
pub fn blit_zoomed(
    src: &[u8],
    (sw, sh): (usize, usize),
    view: (f32, f32, f32, f32),
    out: &mut [u8],
    (ow, oh): (usize, usize),
    (dx, dy, dw, dh): (usize, usize, usize, usize),
) {
    // 采样点：左 / 上邻居下标，以及右 / 下邻居的权重（0..=256）
    let sample = |i: usize, start: f32, span: f32, n: usize, len: usize| {
        let p = (start + (i as f32 + 0.5) * span / n as f32 - 0.5).clamp(0.0, (len - 1) as f32);
        let a = p as usize;
        (a, (a + 1).min(len - 1), ((p - a as f32) * 256.0) as u32)
    };
    let cols: Vec<_> = (0..dw).map(|x| sample(x, view.0, view.2, dw, sw)).collect();
    for y in 0..dh {
        let (y0, y1, fy) = sample(y, view.1, view.3, dh, sh);
        let (top, bot) = (&src[y0 * sw * 4..(y0 + 1) * sw * 4], &src[y1 * sw * 4..(y1 + 1) * sw * 4]);
        let row = (oh - 1 - (dy + y)) * ow + dx;
        for (px, &(x0, x1, fx)) in out[row * 4..(row + dw) * 4].as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
            for c in 0..3 {
                let a = top[x0 * 4 + c] as u32 * (256 - fx) + top[x1 * 4 + c] as u32 * fx;
                let b = bot[x0 * 4 + c] as u32 * (256 - fx) + bot[x1 * 4 + c] as u32 * fx;
                px[c] = ((a * (256 - fy) + b * fy) >> 16) as u8;
            }
            px[3] = 255;
        }
    }
}

/// GDI 渲染好的文字：`fill` 为字形覆盖度，`edge` 为加粗后的描边覆盖度
pub struct Mask {
    pub w: i32,
    pub h: i32,
    pub fill: Vec<u8>,
    pub edge: Vec<u8>,
}

impl Mask {
    fn at(&self, data: &[u8], x: f32, y: f32) -> f32 {
        if x < 0.0 || y < 0.0 || x >= self.w as f32 || y >= self.h as f32 {
            return 0.0;
        }
        f32::from(data[(y as i32 * self.w + x as i32) as usize]) / 255.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Tool {
    #[default]
    Arrow,
    Rect,
    Text,
}

/// 一个标注。文字只用 `from`（左上角）和 `mask`。
#[derive(Clone)]
pub struct Shape {
    pub tool: Tool,
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub mask: Option<Arc<Mask>>,
}

/// 按键提示条：深色圆角底 + 白字，水平居中于 `cx`，底边在 `bottom`，整体缩放 `k`。
pub fn draw_label(
    m: &Mask,
    (cx, bottom): (f32, f32),
    k: f32,
    (w, h): (i32, i32),
    mut plot: impl FnMut(i32, i32, (u8, u8, u8), f32),
) {
    let (mw, mh) = (m.w as f32 * k, m.h as f32 * k);
    let r = mh / 2.0;
    let (l, t) = (cx - mw / 2.0 - r, bottom - mh);
    for y in (t as i32).max(0)..(bottom.ceil() as i32).min(h) {
        for x in (l as i32).max(0)..((l + mw + 2.0 * r).ceil() as i32).min(w) {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let dx = px - px.clamp(l + r, l + r + mw);
            let cover = (r + 0.5 - dx.hypot(py - t - r)).clamp(0.0, 1.0);
            if cover > 0.0 {
                plot(x, y, (28, 28, 32), cover * 0.85);
                let text = m.at(&m.fill, (px - l - r) / k, (py - t) / k);
                if text > 0.0 {
                    plot(x, y, (255, 255, 255), text);
                }
            }
        }
    }
}

impl Shape {
    pub fn len(&self) -> f32 {
        (self.to.0 - self.from.0).hypot(self.to.1 - self.from.1)
    }

    /// 后掠式箭头：尖细的尾部逐渐加粗，两翼向后收
    fn polygon(&self, width: f32) -> Option<[(f32, f32); 7]> {
        let len = self.len();
        if len < 1.0 {
            return None;
        }
        let (ux, uy) = ((self.to.0 - self.from.0) / len, (self.to.1 - self.from.1) / len);
        let head = (width * 4.5).min(len * 0.7);
        let (wing, half) = (head * 0.55, (width * 0.75).min(head * 0.25));
        // (沿箭头方向的距离, 垂直方向偏移)
        let at = |d: f32, n: f32| (self.from.0 + ux * d - uy * n, self.from.1 + uy * d + ux * n);
        let (back, neck) = (len - head, len - head * 0.7);
        Some([
            at(0.0, half * 0.15),
            at(neck, half),
            at(back, wing),
            at(len, 0.0),
            at(back, -wing),
            at(neck, -half),
            at(0.0, -half * 0.15),
        ])
    }

    /// 抗锯齿光栅化（带黑色细描边）。`width` 为线宽，`k` 为文字缩放；`plot` 按从底到顶的顺序调用。
    pub fn rasterize(&self, width: f32, k: f32, (w, h): (i32, i32), mut plot: impl FnMut(i32, i32, (u8, u8, u8), f32)) {
        let edge = (width * 0.15).max(1.0);
        let (a, b) = (self.from, self.to);
        let poly = match self.tool {
            Tool::Arrow => match self.polygon(width) {
                Some(p) => p.to_vec(),
                None => return,
            },
            Tool::Rect => vec![a, (b.0, a.1), b, (a.0, b.1)],
            Tool::Text => match &self.mask {
                Some(m) => vec![a, (a.0 + m.w as f32 * k, a.1 + m.h as f32 * k)],
                None => return,
            },
        };
        let pad = edge + width + 1.0;
        let (mut l, mut t, mut r, mut bt) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (x, y) in &poly {
            (l, t, r, bt) = (l.min(*x), t.min(*y), r.max(*x), bt.max(*y));
        }
        for y in ((t - pad).floor() as i32).max(0)..((bt + pad).ceil() as i32).min(h) {
            for x in ((l - pad).floor() as i32).max(0)..((r + pad).ceil() as i32).min(w) {
                let p = (x as f32 + 0.5, y as f32 + 0.5);
                let (outer, inner) = if let (Tool::Text, Some(m)) = (self.tool, &self.mask) {
                    let (mx, my) = ((p.0 - a.0) / k, (p.1 - a.1) / k);
                    (m.at(&m.edge, mx, my), m.at(&m.fill, mx, my))
                } else {
                    let mut d = signed_distance(&poly, p);
                    if self.tool == Tool::Rect {
                        d = d.abs() - width / 2.0;
                    }
                    ((edge + 0.5 - d).clamp(0.0, 1.0), (0.5 - d).clamp(0.0, 1.0))
                };
                if outer > 0.0 {
                    plot(x, y, EDGE, outer);
                }
                if inner > 0.0 {
                    plot(x, y, ARROW, inner);
                }
            }
        }
    }
}

/// 点到多边形边界的距离，内部为负。
fn signed_distance(poly: &[(f32, f32)], p: (f32, f32)) -> f32 {
    let mut best = f32::MAX;
    let mut inside = false;
    let mut a = poly[poly.len() - 1];
    for &b in poly {
        let (ex, ey) = (b.0 - a.0, b.1 - a.1);
        let (px, py) = (p.0 - a.0, p.1 - a.1);
        let k = ((px * ex + py * ey) / (ex * ex + ey * ey).max(1e-6)).clamp(0.0, 1.0);
        best = best.min((px - ex * k).hypot(py - ey * k));
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + (p.1 - a.1) / ey * ex {
            inside = !inside;
        }
        a = b;
    }
    if inside { -best } else { best }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_keeps_anchor_in_place_and_restores() {
        let mut z = Zoom::default();
        z.step(true, false, Some((200.0, 100.0)), (800.0, 600.0), 1.0);
        let (x, y, w, h) = z.view(800.0, 600.0);
        assert_eq!((w, h), (400.0, 300.0));
        // 光标在视图中的相对位置与放大前相同
        assert_eq!(((200.0 - x) / w, (100.0 - y) / h), (0.25, 100.0 / 600.0));
        z.step(false, false, None, (800.0, 600.0), 1.0);
        assert!(!z.active());
        assert_eq!(z.view(800.0, 600.0), (0.0, 0.0, 800.0, 600.0));
    }

    #[test]
    fn zoom_follows_cursor_unless_frozen() {
        let mut z = Zoom::default();
        let size = (800.0, 600.0);
        z.step(true, false, Some((0.0, 0.0)), size, 1.0);
        z.step(true, true, Some((800.0, 600.0)), size, 1.0);
        assert_eq!(z.view(800.0, 600.0).0, 0.0);
        z.step(true, false, Some((800.0, 600.0)), size, 1.0);
        assert!(z.view(800.0, 600.0).0 > 399.0);
    }

    #[test]
    fn blit_magnifies_the_viewed_quadrant() {
        // 4×4，只有左上 2×2 是白色
        let mut src = vec![0u8; 64];
        for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            src[(y * 4 + x) * 4..(y * 4 + x) * 4 + 3].fill(255);
        }
        let mut out = vec![0u8; 64];
        blit_zoomed(&src, (4, 4), (0.0, 0.0, 2.0, 2.0), &mut out, (4, 4), (0, 0, 4, 4));
        assert!(out.as_chunks::<4>().0.iter().all(|p| p[0] > 100 && p[3] == 255));
    }

    #[test]
    fn arrow_covers_tip_and_stays_in_bounds() {
        let arrow = |from, to| Shape { tool: Tool::Arrow, from, to, mask: None };
        let a = arrow((10.0, 50.0), (90.0, 50.0));
        let mut red = Vec::new();
        a.rasterize(6.0, 1.0, (60, 100), |x, y, c, _| {
            assert!((0..60).contains(&x) && (0..100).contains(&y));
            if c == ARROW {
                red.push((x, y));
            }
        });
        assert!(red.contains(&(30, 50)));
        assert!(!red.contains(&(30, 70)));
        arrow((5.0, 5.0), (5.0, 5.0)).rasterize(6.0, 1.0, (60, 100), |_, _, _, _| panic!("零长度不绘制"));
    }
}
