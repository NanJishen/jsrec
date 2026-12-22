//! 极简 .ico 解析：从内嵌的图标数据里挑出最合适尺寸的一帧。
//! 当 exe 里的图标资源加载失败（例如构建环境没有 rc.exe）时，用它兜底，避免托盘 / 窗口图标变成空白。
//! 纯计算，不依赖 Win32，可单元测试。

/// 在 .ico 数据中挑选最适合 `want` 像素的一帧，返回该帧的原始字节（BMP 的 DIB 数据或 PNG）。
/// 规则：优先选不小于 want 的最小帧；没有则选最大的帧。
pub fn pick(data: &[u8], want: u32) -> Option<&[u8]> {
    if data.len() < 6 || data[0..2] != [0, 0] || u16::from_le_bytes([data[2], data[3]]) != 1 {
        return None;
    }
    let count = u16::from_le_bytes([data[4], data[5]]) as usize;
    let mut best: Option<(u32, &[u8])> = None;
    for i in 0..count {
        let e = data.get(6 + 16 * i..6 + 16 * i + 16)?;
        let w = if e[0] == 0 { 256 } else { e[0] as u32 };
        let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let Some(img) = data.get(off..off.checked_add(len)?) else { continue };
        let better = match best {
            None => true,
            Some((bw, _)) => {
                if bw >= want {
                    w >= want && w < bw // 已有足够大的：只接受"更接近 want"的
                } else {
                    w > bw // 已有的还不够大：接受更大的
                }
            }
        };
        if better {
            best = Some((w, img));
        }
    }
    best.map(|(_, img)| img)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICO: &[u8] = include_bytes!("../assets/jsrec.ico");

    fn frame_width(img: &[u8]) -> u32 {
        if img.starts_with(b"\x89PNG") {
            u32::from_be_bytes([img[16], img[17], img[18], img[19]])
        } else {
            u32::from_le_bytes([img[4], img[5], img[6], img[7]]) // BITMAPINFOHEADER.biWidth
        }
    }

    #[test]
    fn picks_closest_not_smaller() {
        assert_eq!(frame_width(pick(ICO, 16).unwrap()), 16);
        assert_eq!(frame_width(pick(ICO, 32).unwrap()), 32);
        assert_eq!(frame_width(pick(ICO, 30).unwrap()), 32);
        assert_eq!(frame_width(pick(ICO, 256).unwrap()), 256);
        assert_eq!(frame_width(pick(ICO, 1000).unwrap()), 256); // 没有更大的 → 取最大
    }

    #[test]
    fn small_frames_are_bmp_not_png() {
        // 回归测试：小尺寸帧若是 PNG，Windows 托盘会显示空白
        for want in [16, 20, 24, 32, 48] {
            assert!(!pick(ICO, want).unwrap().starts_with(b"\x89PNG"), "{want}px 帧不应是 PNG");
        }
        assert!(pick(ICO, 256).unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn rejects_garbage() {
        assert!(pick(&[], 16).is_none());
        assert!(pick(&[1, 2, 3, 4, 5, 6, 7], 16).is_none());
        let mut bad = ICO[..40].to_vec(); // 截断：条目指向文件之外
        bad[4] = 9;
        assert!(pick(&bad, 16).is_none());
    }
}
