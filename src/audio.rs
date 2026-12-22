//! 音频格式转换：把 WASAPI 环回（系统声音）的混音格式转成编码器需要的 48kHz / 立体声 / 16 位。
//! 纯计算，不依赖 Win32，可单元测试。

pub const OUT_RATE: u32 = 48_000;

pub struct Converter {
    in_rate: u32,
    in_ch: usize,
    is_float: bool,
    /// 下一个输出采样在"输入帧"坐标里的位置（相对于 prev 帧），线性插值重采样用
    t: f64,
    prev: (f32, f32),
}

impl Converter {
    pub fn new(in_rate: u32, in_ch: usize, is_float: bool) -> Self {
        Self { in_rate: in_rate.max(1), in_ch: in_ch.max(1), is_float, t: 0.0, prev: (0.0, 0.0) }
    }

    fn sample(&self, bytes: &[u8], idx: usize) -> f32 {
        if self.is_float {
            let b = &bytes[idx * 4..idx * 4 + 4];
            f32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            let b = &bytes[idx * 2..idx * 2 + 2];
            i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0
        }
    }

    /// 解码一帧并混成立体声
    fn frame(&self, bytes: &[u8], n: usize) -> (f32, f32) {
        let base = n * self.in_ch;
        let s = |c: usize| self.sample(bytes, base + c);
        match self.in_ch {
            1 => {
                let v = s(0);
                (v, v)
            }
            2 => (s(0), s(1)),
            // 5.1 / 7.1：L R C LFE SL SR (SBL SBR)，按常见下混系数
            c if c >= 6 => {
                let k = 0.707;
                let (l, r, ce, sl, sr) = (s(0), s(1), s(2), s(4), s(5));
                ((l + k * ce + k * sl).clamp(-1.0, 1.0), (r + k * ce + k * sr).clamp(-1.0, 1.0))
            }
            _ => (s(0), s(1)),
        }
    }

    /// 输入一段交错 PCM 字节（float32 或 int16），把转换后的立体声 48k int16 交错样本追加到 out。
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<i16>) {
        let bps = if self.is_float { 4 } else { 2 };
        let frames = bytes.len() / (bps * self.in_ch);
        if frames == 0 {
            return;
        }
        let to_i16 = |v: f32| (v * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        if self.in_rate == OUT_RATE {
            out.reserve(frames * 2);
            for n in 0..frames {
                let (l, r) = self.frame(bytes, n);
                out.push(to_i16(l));
                out.push(to_i16(r));
            }
            return;
        }
        // 线性插值重采样：ext[0] = 上一块的最后一帧，ext[1..=frames] = 本块
        let ratio = self.in_rate as f64 / OUT_RATE as f64;
        let get = |i: usize, this: &Self| if i == 0 { this.prev } else { this.frame(bytes, i - 1) };
        while (self.t.floor() as usize) < frames {
            let i0 = self.t.floor() as usize;
            let f = (self.t - i0 as f64) as f32;
            let (a, b) = (get(i0, self), get(i0 + 1, self));
            out.push(to_i16(a.0 * (1.0 - f) + b.0 * f));
            out.push(to_i16(a.1 * (1.0 - f) + b.1 * f));
            self.t += ratio;
        }
        self.prev = self.frame(bytes, frames - 1);
        self.t -= frames as f64;
    }
}

/// 把 src 混入 dst（逐采样饱和相加，不会回绕）。两者按较短的长度处理。
pub fn mix_into(dst: &mut [i16], src: &[i16]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d = d.saturating_add(*s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_bytes(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn float_stereo_passthrough_at_48k() {
        let mut c = Converter::new(48_000, 2, true);
        let mut out = vec![];
        c.push(&f32_bytes(&[0.5, -0.5, 1.0, -1.0, 2.0, -2.0]), &mut out);
        assert_eq!(out, vec![16384, -16384, 32767, -32767, 32767, -32768]); // 超出范围被截断，不会回绕
    }

    #[test]
    fn mono_is_duplicated_and_i16_is_decoded() {
        let mut c = Converter::new(48_000, 1, false);
        let mut out = vec![];
        let bytes: Vec<u8> = [16384i16, -16384].iter().flat_map(|x| x.to_le_bytes()).collect();
        c.push(&bytes, &mut out);
        assert_eq!(out, vec![16384, 16384, -16384, -16384]);
    }

    #[test]
    fn resampling_44k1_to_48k_has_right_length_across_chunks() {
        let mut c = Converter::new(44_100, 2, true);
        let mut out = vec![];
        // 1 秒、分成 10ms 一块送入（441 帧）
        for _ in 0..100 {
            let chunk: Vec<f32> = (0..441).flat_map(|_| [0.25f32, -0.25]).collect();
            c.push(&f32_bytes(&chunk), &mut out);
        }
        let frames = out.len() / 2;
        assert!((47_900..=48_100).contains(&frames), "frames = {frames}");
        // 直流信号重采样后仍是直流（跳过第一帧的初始值）
        assert!(out.chunks(2).skip(2).all(|f| (f[0] - 8192).abs() <= 1 && (f[1] + 8192).abs() <= 1));
    }

    #[test]
    fn surround_downmix_does_not_clip() {
        let mut c = Converter::new(48_000, 6, true);
        let mut out = vec![];
        c.push(&f32_bytes(&[1.0; 6]), &mut out);
        assert_eq!(out, vec![32767, 32767]);
    }

    #[test]
    fn mixing_saturates_instead_of_wrapping() {
        let mut a = [1000i16, -1000, 30000, -30000];
        mix_into(&mut a, &[500, 500, 30000, -30000, 777]);
        assert_eq!(a, [1500, -500, i16::MAX, i16::MIN]);
    }

    #[test]
    fn partial_frame_is_ignored() {
        let mut c = Converter::new(48_000, 2, true);
        let mut out = vec![];
        c.push(&f32_bytes(&[0.1, 0.1, 0.1])[..10], &mut out);
        assert_eq!(out.len(), 2);
    }
}
