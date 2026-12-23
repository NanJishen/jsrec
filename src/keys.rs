//! 实时按键显示：把按键事件整理成一行文字。纯逻辑，不依赖 Win32。

use std::time::{Duration, Instant};

pub const CTRL: u8 = 1;
pub const ALT: u8 = 2;
pub const SHIFT: u8 = 4;
pub const WIN: u8 = 8;
/// 停止输入多久后收起
pub const HOLD: Duration = Duration::from_millis(1800);
const MAX_TYPED: usize = 24;

#[derive(Default)]
pub struct KeyCast {
    pub text: String,
    last: Option<Instant>,
    /// 当前显示的是连续输入的字符（可继续追加）
    typing: bool,
    combo: String,
    count: u32,
}

fn name(vk: u32, shift: bool) -> Option<String> {
    let s = match vk {
        0x30..=0x39 if shift => ")!@#$%^&*(".chars().nth(vk as usize - 0x30)?.to_string(),
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
        0x60..=0x69 => (vk - 0x60).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0xBA..=0xC0 | 0xDB..=0xDE => {
            let (keys, i) =
                if vk <= 0xC0 { ([";=,-./`", ":+<_>?~"], vk - 0xBA) } else { (["[\\]'", "{|}\""], vk - 0xDB) };
            keys[usize::from(shift)].chars().nth(i as usize)?.to_string()
        }
        _ => {
            const NAMED: &[(u32, &str)] = &[
                (0x08, "Backspace"),
                (0x09, "Tab"),
                (0x0D, "Enter"),
                (0x14, "CapsLock"),
                (0x1B, "Esc"),
                (0x20, "Space"),
                (0x21, "PageUp"),
                (0x22, "PageDown"),
                (0x23, "End"),
                (0x24, "Home"),
                (0x25, "←"),
                (0x26, "↑"),
                (0x27, "→"),
                (0x28, "↓"),
                (0x2C, "PrtSc"),
                (0x2D, "Insert"),
                (0x2E, "Delete"),
                (0x6A, "*"),
                (0x6B, "+"),
                (0x6D, "-"),
                (0x6E, "."),
                (0x6F, "/"),
            ];
            NAMED.iter().find(|k| k.0 == vk)?.1.to_string()
        }
    };
    Some(s)
}

impl KeyCast {
    /// 记录一次按下。返回显示内容是否变化。
    pub fn press(&mut self, vk: u32, mods: u8, caps: bool, now: Instant) -> bool {
        let fresh = self.last.is_none_or(|t| now.duration_since(t) > HOLD);
        let modifier = match vk {
            0x10 | 0xA0 | 0xA1 => Some("Shift"),
            0x11 | 0xA2 | 0xA3 => Some("Ctrl"),
            0x12 | 0xA4 | 0xA5 => Some("Alt"),
            0x5B | 0x5C => Some("Win"),
            _ => None,
        };
        // 单按 Shift 多半是为了输入大写，不单独显示
        if modifier == Some("Shift") {
            return false;
        }
        let printable = matches!(vk, 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDE);
        if modifier.is_none() && printable && mods & (CTRL | ALT | WIN) == 0 {
            let shift = mods & SHIFT != 0;
            let Some(mut c) = name(vk, shift) else { return false };
            if (0x41..=0x5A).contains(&vk) && shift == caps {
                c = c.to_lowercase();
            }
            if fresh || !self.typing {
                self.text.clear();
            }
            self.text.push_str(&c);
            let extra = self.text.chars().count().saturating_sub(MAX_TYPED);
            self.text = self.text.chars().skip(extra).collect();
            self.typing = true;
            self.combo.clear();
        } else {
            let mut parts: Vec<String> = [(CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift"), (WIN, "Win")]
                .iter()
                .filter(|(m, n)| mods & m != 0 && modifier != Some(*n))
                .map(|(_, n)| n.to_string())
                .collect();
            let Some(key) = modifier.map(str::to_string).or_else(|| name(vk, false)) else { return false };
            parts.push(key);
            let combo = parts.join(" + ");
            self.count = if !fresh && combo == self.combo { self.count + 1 } else { 1 };
            self.text =
                if self.count > 1 && modifier.is_none() { format!("{combo} ×{}", self.count) } else { combo.clone() };
            self.combo = combo;
            self.typing = false;
        }
        self.last = Some(now);
        true
    }

    /// 超时则清空；返回是否刚刚清空。
    pub fn expire(&mut self, now: Instant) -> bool {
        let done = !self.text.is_empty() && self.last.is_some_and(|t| now.duration_since(t) > HOLD);
        if done {
            self.text.clear();
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_combos_and_expiry() {
        let (mut k, t) = (KeyCast::default(), Instant::now());
        k.press(0x48, SHIFT, false, t);
        k.press(0x49, 0, false, t);
        assert_eq!(k.text, "Hi");
        k.press(0x5A, CTRL, false, t);
        k.press(0x5A, CTRL, false, t);
        assert_eq!(k.text, "Ctrl + Z ×2");
        assert!(k.expire(t + HOLD * 2) && k.text.is_empty());
    }
}
