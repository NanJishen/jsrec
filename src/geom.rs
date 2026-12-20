//! 选框几何：纯计算，不依赖 Win32。坐标均为物理像素。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rc {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

pub const MIN_SIZE: i32 = 32;

impl Rc {
    pub const fn new(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self { l, t, r, b }
    }
    pub fn w(&self) -> i32 {
        self.r - self.l
    }
    pub fn h(&self) -> i32 {
        self.b - self.t
    }
    pub fn center(&self) -> (i32, i32) {
        ((self.l + self.r) / 2, (self.t + self.b) / 2)
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
    pub fn inflate(&self, d: i32) -> Rc {
        Rc::new(self.l - d, self.t - d, self.r + d, self.b + d)
    }
    pub fn union(&self, o: &Rc) -> Rc {
        Rc::new(self.l.min(o.l), self.t.min(o.t), self.r.max(o.r), self.b.max(o.b))
    }
    pub fn intersect(&self, o: &Rc) -> Option<Rc> {
        let r = Rc::new(self.l.max(o.l), self.t.max(o.t), self.r.min(o.r), self.b.min(o.b));
        (r.r > r.l && r.b > r.t).then_some(r)
    }
    pub fn offset(&self, dx: i32, dy: i32) -> Rc {
        Rc::new(self.l + dx, self.t + dy, self.r + dx, self.b + dy)
    }
}

/// 命中测试结果
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// 手柄方向：hx/hy ∈ {-1,0,1}（-1 左/上，1 右/下，0 居中）
    Handle(i32, i32),
    Inside,
    Outside,
}

pub fn hit_test(sel: Rc, x: i32, y: i32, tol: i32) -> Hit {
    let near = |v: i32, a: i32| (v - a).abs() <= tol;
    let in_x = x >= sel.l - tol && x <= sel.r + tol;
    let in_y = y >= sel.t - tol && y <= sel.b + tol;
    if !(in_x && in_y) {
        return Hit::Outside;
    }
    let cx = (sel.l + sel.r) / 2;
    let cy = (sel.t + sel.b) / 2;
    let hx = if near(x, sel.l) {
        -1
    } else if near(x, sel.r) {
        1
    } else {
        0
    };
    let hy = if near(y, sel.t) {
        -1
    } else if near(y, sel.b) {
        1
    } else {
        0
    };
    // 角
    if hx != 0 && hy != 0 {
        return Hit::Handle(hx, hy);
    }
    // 边：只有靠近边中点附近（或整条边）才算手柄
    if hx != 0 && sel.t <= y && y <= sel.b {
        let _ = cy;
        return Hit::Handle(hx, 0);
    }
    if hy != 0 && sel.l <= x && x <= sel.r {
        let _ = cx;
        return Hit::Handle(0, hy);
    }
    if sel.contains(x, y) { Hit::Inside } else { Hit::Outside }
}

/// 把 (w,h) 等比缩小到能放进 bounds
pub fn fit_size(w: i32, h: i32, bounds: Rc) -> (i32, i32) {
    let (bw, bh) = (bounds.w() as f64, bounds.h() as f64);
    if w as f64 <= bw && h as f64 <= bh {
        return (w, h);
    }
    let s = (bw / w as f64).min(bh / h as f64);
    (((w as f64 * s) as i32).max(MIN_SIZE), ((h as f64 * s) as i32).max(MIN_SIZE))
}

/// 以 (cx,cy) 为中心放置 w×h 并夹在 bounds 内
pub fn centered(cx: i32, cy: i32, w: i32, h: i32, bounds: Rc) -> Rc {
    let (w, h) = fit_size(w, h, bounds);
    let l = (cx - w / 2).clamp(bounds.l, bounds.r - w);
    let t = (cy - h / 2).clamp(bounds.t, bounds.b - h);
    Rc::new(l, t, l + w, t + h)
}

pub fn move_rect(start: Rc, dx: i32, dy: i32, bounds: Rc) -> Rc {
    let w = start.w();
    let h = start.h();
    let l = (start.l + dx).clamp(bounds.l, (bounds.r - w).max(bounds.l));
    let t = (start.t + dy).clamp(bounds.t, (bounds.b - h).max(bounds.t));
    Rc::new(l, t, l + w, t + h)
}

/// 新建选框：anchor 为按下点，pt 为当前点。aspect = Some(w/h) 时等比例。
pub fn new_rect(anchor: (i32, i32), pt: (i32, i32), aspect: Option<f64>, bounds: Rc) -> Rc {
    let dx = pt.0 - anchor.0;
    let dy = pt.1 - anchor.1;
    let sx = if dx < 0 { -1 } else { 1 };
    let sy = if dy < 0 { -1 } else { 1 };
    let mut w = dx.abs() as f64;
    let mut h = dy.abs() as f64;
    let avail_w = if sx > 0 { bounds.r - anchor.0 } else { anchor.0 - bounds.l }.max(0) as f64;
    let avail_h = if sy > 0 { bounds.b - anchor.1 } else { anchor.1 - bounds.t }.max(0) as f64;
    if let Some(ar) = aspect {
        let nw = w.max(h * ar);
        w = nw;
        h = nw / ar;
        let s = (avail_w / w).min(avail_h / h).min(1.0);
        if s.is_finite() {
            w *= s;
            h *= s;
        }
    } else {
        w = w.min(avail_w);
        h = h.min(avail_h);
    }
    let (w, h) = (w.round() as i32, h.round() as i32);
    let (l, r) = if sx > 0 { (anchor.0, anchor.0 + w) } else { (anchor.0 - w, anchor.0) };
    let (t, b) = if sy > 0 { (anchor.1, anchor.1 + h) } else { (anchor.1 - h, anchor.1) };
    Rc::new(l, t, r, b)
}

/// 拖动手柄调整大小。keep_aspect（Shift）= 按拖动开始时的宽高比等比例缩放。
pub fn resize(start: Rc, hx: i32, hy: i32, dx: i32, dy: i32, keep_aspect: bool, bounds: Rc) -> Rc {
    if !keep_aspect {
        let (mut l, mut t, mut r, mut b) = (start.l, start.t, start.r, start.b);
        if hx < 0 {
            l = (start.l + dx).clamp(bounds.l, start.r - MIN_SIZE);
        } else if hx > 0 {
            r = (start.r + dx).clamp(start.l + MIN_SIZE, bounds.r);
        }
        if hy < 0 {
            t = (start.t + dy).clamp(bounds.t, start.b - MIN_SIZE);
        } else if hy > 0 {
            b = (start.b + dy).clamp(start.t + MIN_SIZE, bounds.b);
        }
        return Rc::new(l, t, r, b);
    }

    let w0 = start.w().max(1) as f64;
    let h0 = start.h().max(1) as f64;
    let ar = w0 / h0;
    let (cx, cy) = start.center();
    let mut nw = w0 + (hx * dx) as f64;
    let mut nh = h0 + (hy * dy) as f64;
    if hx != 0 && hy != 0 {
        let sw = nw / w0;
        let sh = nh / h0;
        let s = if (sw - 1.0).abs() >= (sh - 1.0).abs() { sw } else { sh };
        nw = w0 * s;
        nh = h0 * s;
    } else if hx != 0 {
        nh = nw / ar;
    } else {
        nw = nh * ar;
    }
    // 受边界限制
    let avail_w = match hx {
        1 => bounds.r - start.l,
        -1 => start.r - bounds.l,
        _ => 2 * (cx - bounds.l).min(bounds.r - cx),
    } as f64;
    let avail_h = match hy {
        1 => bounds.b - start.t,
        -1 => start.b - bounds.t,
        _ => 2 * (cy - bounds.t).min(bounds.b - cy),
    } as f64;
    let s_max = (avail_w / nw).min(avail_h / nh).min(1.0);
    nw *= s_max;
    nh *= s_max;
    // 最小尺寸
    let s_min = (MIN_SIZE as f64 / nw).max(MIN_SIZE as f64 / nh).max(1.0);
    nw *= s_min;
    nh *= s_min;
    let (nw, nh) = (nw.round() as i32, nh.round() as i32);

    let l = match hx {
        1 => start.l,
        -1 => start.r - nw,
        _ => cx - nw / 2,
    };
    let t = match hy {
        1 => start.t,
        -1 => start.b - nh,
        _ => cy - nh / 2,
    };
    let l = l.clamp(bounds.l, (bounds.r - nw).max(bounds.l));
    let t = t.clamp(bounds.t, (bounds.b - nh).max(bounds.t));
    Rc::new(l, t, l + nw, t + nh)
}

#[cfg(test)]
mod tests {
    use super::*;
    const B: Rc = Rc::new(0, 0, 1920, 1080);

    fn ratio(r: Rc) -> f64 {
        r.w() as f64 / r.h() as f64
    }

    #[test]
    fn free_resize_corner() {
        let s = Rc::new(100, 100, 500, 400);
        let r = resize(s, 1, 1, 50, 20, false, B);
        assert_eq!(r, Rc::new(100, 100, 550, 420));
    }

    #[test]
    fn proportional_corner_keeps_ratio() {
        let s = Rc::new(100, 100, 740, 460); // 640x360
        let r = resize(s, 1, 1, 160, 7, true, B);
        assert!((ratio(r) - 640.0 / 360.0).abs() < 0.01, "{r:?}");
        assert_eq!((r.l, r.t), (100, 100));
        let r = resize(s, -1, -1, -80, -3, true, B);
        assert_eq!((r.r, r.b), (740, 460));
        assert!((ratio(r) - 640.0 / 360.0).abs() < 0.01);
    }

    #[test]
    fn proportional_edge_is_centered_on_other_axis() {
        let s = Rc::new(100, 100, 740, 460);
        let r = resize(s, 1, 0, 80, 0, true, B);
        assert_eq!(r.l, 100);
        assert!((ratio(r) - 640.0 / 360.0).abs() < 0.02);
        assert!((r.center().1 - s.center().1).abs() <= 1);
    }

    #[test]
    fn proportional_respects_bounds() {
        let s = Rc::new(1000, 600, 1500, 900);
        let r = resize(s, 1, 1, 5000, 5000, true, B);
        assert!(r.r <= B.r && r.b <= B.b);
        assert!((ratio(r) - ratio(s)).abs() < 0.02);
    }

    #[test]
    fn min_size() {
        let s = Rc::new(100, 100, 300, 300);
        let r = resize(s, 1, 1, -1000, -1000, true, B);
        assert!(r.w() >= MIN_SIZE && r.h() >= MIN_SIZE);
        let r = resize(s, 1, 1, -1000, -1000, false, B);
        assert!(r.w() >= MIN_SIZE && r.h() >= MIN_SIZE);
    }

    #[test]
    fn new_rect_aspect_and_clamp() {
        let r = new_rect((100, 100), (500, 150), Some(16.0 / 9.0), B);
        assert!((ratio(r) - 16.0 / 9.0).abs() < 0.02);
        let r = new_rect((1900, 1000), (100, 100), None, B);
        assert!(r.l >= 0 && r.t >= 0);
        let r = new_rect((1800, 900), (3000, 3000), Some(16.0 / 9.0), B);
        assert!(r.r <= 1920 && r.b <= 1080);
    }

    #[test]
    fn presets() {
        let r = centered(960, 540, 1280, 720, B);
        assert_eq!((r.w(), r.h()), (1280, 720));
        let small = Rc::new(0, 0, 1366, 768);
        let r = centered(100, 100, 1920, 1080, small);
        assert!(r.w() <= 1366 && r.h() <= 768);
        assert!((ratio(r) - 16.0 / 9.0).abs() < 0.02);
    }

    #[test]
    fn hits() {
        let s = Rc::new(100, 100, 500, 400);
        assert_eq!(hit_test(s, 100, 100, 6), Hit::Handle(-1, -1));
        assert_eq!(hit_test(s, 500, 250, 6), Hit::Handle(1, 0));
        assert_eq!(hit_test(s, 300, 98, 6), Hit::Handle(0, -1));
        assert_eq!(hit_test(s, 300, 250, 6), Hit::Inside);
        assert_eq!(hit_test(s, 700, 700, 6), Hit::Outside);
    }
}
