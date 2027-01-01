//! XPM, the colour icons of X11, which are C source: after Pillow's
//! `XpmImagePlugin`, and beyond it: colours by name, for every kind of screen (c,
//! g, g4, m), with 3, 9 or 12 digits, up to 8 letters for a pixel, comments
//! anywhere, and XPM 2, the same lines without the C around them. (Pillow takes
//! `#rgb` for `#000rgb`: GATE1 1.4 item 46.)

use std::path::Path;
use std::sync::OnceLock;

use super::super::{incomplete, zeroed, Read};
use super::rows::Page;
use crate::budget::Budget;
use crate::small::said;
use crate::PAGE;

pub const READY: bool = true;

/// What an XPM begins with, and an XPM 2.
pub const MAGICS: [&[u8]; 2] = [b"/* XPM */", b"! XPM2"];

/// X11's colours (its rgb.txt), and a few that only the web has, by the alphabet:
/// a name and its six digits, or thirty, where the name also goes with 1 to 4
/// behind it. (`gray0` to `gray100` are worked out.)
const NAMED: &str = include_str!("x11_colours.txt");

/// What is looked at of a colour's line: no real one is as long.
const LOOKS: usize = 1000;

/// The strings of the C source, or the lines of an XPM 2.
struct Strings<'a> {
    left: &'a [u8],
    plain: bool,
}

impl<'a> Strings<'a> {
    /// The next one. Its first `fixed` bytes may be anything.
    fn next(&mut self, fixed: usize) -> Option<&'a [u8]> {
        let next = self.find(fixed);
        if next.is_none() {
            // (Nor is there one after it: the rest isn't searched for each.)
            self.left = &[];
        }
        next
    }

    fn find(&mut self, fixed: usize) -> Option<&'a [u8]> {
        while !self.plain {
            let at = self.left.iter().position(|&b| b == b'"' || b == b'/')?;
            let quote = self.left[at] == b'"';
            self.left = &self.left[at + 1..];
            if quote {
                break;
            }
            if self.left.starts_with(b"*") {
                let end = self.left.windows(2).skip(1).position(|w| w == b"*/")?;
                self.left = &self.left[end + 3..];
            }
        }
        let ends: &[u8] = if self.plain { b"\r\n" } else { b"\"" };
        let (text, plain) = (self.left, self.plain);
        let end = fixed + text.get(fixed..)?.iter().position(|b| ends.contains(b)).unwrap_or(text.len() - fixed);
        let between = text[end..].iter().take_while(|b| ends.contains(b)).count();
        self.left = &text[end + if plain { between } else { between.min(1) }..];
        Some(&text[..end])
    }
}

pub fn read(_file: &Path, data: &[u8], budget: Budget) -> Read {
    let plain = data.starts_with(MAGICS[1]);
    let mut strings = Strings { left: data, plain };
    if plain {
        strings.next(0);
    }
    let cut = |need: u128| incomplete("XPM", data.len() as u64, need);
    let head = strings.next(0).ok_or_else(|| cut(data.len() as u128 + 1))?;
    let mut numbers = head.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty()).map(|w| std::str::from_utf8(w).ok()?.parse::<u32>().ok());
    let mut number = || numbers.next().flatten().map(|n| n as usize).ok_or_else(|| said("its first line isn't four numbers"));
    let (w, h, colours, letters) = (number()?, number()?, number()?, number()?);
    if !(1..=8).contains(&letters) {
        return Err(said(format!("{letters} letters for a pixel")));
    }
    // (The least that a colour's line has: its letters, "c red" and the line's end.)
    let need = w as u128 * h as u128 * letters as u128 + colours as u128 * (letters as u128 + 6);
    if need > data.len() as u128 {
        return Err(cut(need));
    }
    let key = |k: &[u8]| k.iter().fold(0u64, |n, &b| n << 8 | b as u64);
    let mut known = zeroed::<(u64, u32, [u8; 3])>(colours)?;
    for (known, n) in known.iter_mut().zip(0..) {
        let line = strings.next(letters).ok_or_else(|| cut(data.len() as u128 + 1))?;
        let (letters, looks) = line.split_at(letters);
        let looks = &looks[..looks.len().min(LOOKS)];
        *known = (key(letters), n, colour(looks).ok_or_else(|| said(format!("no colour that is known: {}", looks.escape_ascii())))?);
    }
    // (Of two for the same letters, the last one.)
    known.sort_unstable();
    let mut last = None;
    Page::new(w, h, 3, budget, "XPM", data.len(), need)?.rows_in_order(&mut |_, out| {
        let Some(row) = strings.next(w * letters) else { return false };
        let mut whole = true;
        for (px, letters) in out.chunks_exact_mut(3).zip(row.chunks_exact(letters)) {
            let k = key(letters);
            if last.is_none_or(|l: (u64, u32, [u8; 3])| l.0 != k) {
                let at = known.partition_point(|have| have.0 <= k);
                last = at.checked_sub(1).map(|i| known[i]).filter(|have| have.0 == k);
            }
            px.copy_from_slice(&last.map_or([0; 3], |l| l.2));
            whole &= last.is_some();
        }
        whole
    })
}

/// What a line has for a screen of the most colours it has something for: `c`,
/// then `g`, `g4` and `m`. (`s` is only a name for the programmer.)
fn colour(looks: &[u8]) -> Option<[u8; 3]> {
    let looks = String::from_utf8_lossy(looks).to_ascii_lowercase();
    let (mut has, mut now) = (<[String; 5]>::default(), None::<usize>);
    for word in looks.split_ascii_whitespace() {
        let screen = ["c", "g", "g4", "m", "s"].iter().position(|s| *s == word);
        match now {
            // (A name may be of several words.)
            Some(i) if screen.is_none() || has[i].is_empty() => has[i] += word,
            _ => now = screen,
        }
    }
    has[..4].iter().find_map(|name| rgb(name))
}

/// A colour by its digits (as many for each part: the most of them is all of it)
/// or its name.
fn rgb(name: &str) -> Option<[u8; 3]> {
    if name == "none" {
        return Some(PAGE);
    }
    if let Some(digits) = name.strip_prefix('#') {
        let n = digits.len() / 3;
        let most = (1u32 << (4 * n.min(4))) - 1;
        let part = |k: usize| u32::from_str_radix(digits.get(k * n..(k + 1) * n)?, 16).ok().map(|v| ((v * 255 + most / 2) / most) as u8);
        return if digits.len() == 3 * n && n <= 4 { Some([part(0)?, part(1)?, part(2)?]) } else { None };
    }
    let name = name.replace("grey", "gray");
    if let Some(Ok(percent @ 0..=100)) = name.strip_prefix("gray").map(str::parse::<u8>) {
        return Some([(percent as f64 * 2.55 + 0.5) as u8; 3]);
    }
    let (known, n) = match name.as_bytes() {
        [.., n @ b'1'..=b'4'] => (&name[..name.len() - 1], (n - b'0') as usize),
        _ => (&name[..], 0),
    };
    let named = named();
    let digits = named[named.binary_search_by_key(&known, |c| c.0).ok()?].1;
    rgb(&["#", digits.get(n * 6..n * 6 + 6)?].concat())
}

/// `NAMED` in pairs.
fn named() -> &'static [(&'static str, &'static str)] {
    static PAIRS: OnceLock<Vec<(&str, &str)>> = OnceLock::new();
    PAIRS.get_or_init(|| {
        let mut words = NAMED.split_ascii_whitespace();
        std::iter::from_fn(|| words.next().zip(words.next())).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_by_name_and_by_digits() {
        assert!(named().len() == 146 && named().is_sorted_by(|a, b| a.0 < b.0));
        assert!(named().iter().all(|c| matches!(c.1.len(), 6 | 30) && rgb(c.0).is_some()));
        for (name, want) in [
            ("none", Some(PAGE)), ("#f80", Some([255, 136, 0])), ("#0a0b0c", Some([10, 11, 12])), ("#fff800000", Some([255, 128, 0])),
            ("#ffff80800000", Some([255, 128, 0])), ("#ffff8", None), ("#", None), ("", None), ("#xyz", None), ("red", Some([255, 0, 0])),
            ("red3", Some([205, 0, 0])), ("red5", None), ("black1", None), ("grey", Some([190; 3])), ("grey50", Some([127; 3])),
            ("gray100", Some([255; 3])), ("gray101", None), ("lightslategrey", Some([119, 136, 153])), ("yellowgreen", Some([154, 205, 50])),
        ] {
            assert_eq!(rgb(name), want, "{name}");
        }
        assert_eq!(colour(b"\tc light goldenrod\tm black"), Some([238, 221, 130]));
        assert_eq!(colour(b" s c m white g4 gray50"), Some([127; 3]));
        assert_eq!(colour(b" s mask"), None);
        assert_eq!(colour(b" g #888 C None s bg"), Some(PAGE));
    }
}
