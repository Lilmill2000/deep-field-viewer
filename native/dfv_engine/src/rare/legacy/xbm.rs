//! XBM, the bitmaps of X11, which are C source: Pillow's `XbmImagePlugin` and
//! `XbmDecode.c`, and those of X10 (16-bit numbers). A bit that is set is black
//! here, as X11 and every other viewer draw it; Pillow draws it white (GATE1 1.4
//! item 42).

use std::path::Path;

use super::super::Read;
use super::rows::{indexed, Page, BLACK_WHITE};
use crate::budget::Budget;
use crate::small::said;

pub const READY: bool = true;

/// The size of the picture `data` begins with, whether its numbers have 16
/// bits, and the source from the first of them on.
///
/// Before them there are only comments, blank lines and those that begin with a
/// `#`, the width and the height among them, and the line that names the bits: an
/// array of one dimension, whose name ends in "bits" as X11 wants it, of `char` or
/// `short`, or what a program calls these. (Any other array is some C source.)
pub fn head(data: &[u8]) -> Option<(usize, usize, bool, &[u8])> {
    let (mut left, mut size) = (data, [None; 2]);
    loop {
        left = past_comments(left);
        if !left.starts_with(b"#") {
            break;
        }
        let (line, after) = left.split_at(left.iter().position(|&b| b == b'\n' || b == b'\r')?);
        left = after;
        let mut words = line.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty());
        let (Some(b"#define"), Some(name), Some(value)) = (words.next(), words.next(), words.next()) else { continue };
        for (size, what) in size.iter_mut().zip([&b"width"[..], b"height"]) {
            if name == what || name.strip_suffix(what).is_some_and(|n| n.ends_with(b"_")) {
                *size = Some(std::str::from_utf8(value).ok()?.parse().ok()?);
            }
        }
    }
    let (line, numbers) = left.split_at(left.iter().take(200).position(|&b| b == b'{')?);
    let (before, after) = line.split_at(line.iter().position(|&b| b == b'[')?);
    let before = before.trim_ascii_end();
    let (kind, name) = before.split_at(before.iter().rposition(u8::is_ascii_whitespace)?);
    if !name.ends_with(b"bits") || before.contains(&b'*') || after[1..].iter().any(|b| b"[;".contains(b)) {
        return None;
    }
    let kind = kind.to_ascii_lowercase();
    let is = |names: &[&[u8]]| names.iter().any(|n| kind.windows(n.len()).any(|w| w == *n));
    let short = is(&[b"short", b"int16", b"u16"]);
    (short || is(&[b"char", b"byte", b"int8", b"u8"])).then_some((size[0]?, size[1]?, short, &numbers[1..]))
}

/// `text` from the first thing on that is no comment; nothing when one doesn't end.
fn past_comments(mut text: &[u8]) -> &[u8] {
    loop {
        text = text.trim_ascii_start();
        let end = match text {
            [b'/', b'*', ..] => text.windows(2).skip(2).position(|w| w == b"*/").map(|n| n + 4),
            [b'/', b'/', ..] => text.iter().position(|&b| b == b'\n' || b == b'\r'),
            _ => return text,
        };
        text = &text[end.unwrap_or(text.len())..];
    }
}

/// The numbers from here to the `}`. What stands between them is passed over:
/// commas, comments, and words, as in `(char)0xff`.
fn numbers(mut left: &[u8]) -> impl Iterator<Item = u16> + '_ {
    std::iter::from_fn(move || {
        let mut minus = false;
        loop {
            left = past_comments(left);
            let n = left.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_').count();
            let (word, after) = left.split_at(n);
            left = after;
            let (base, digits) = match word {
                [] => match left {
                    [] | [b'}', ..] => {
                        left = &[];
                        return None;
                    }
                    [sign, after @ ..] => {
                        (minus, left) = (*sign == b'-', after);
                        continue;
                    }
                },
                [b'0', b'x' | b'X', digits @ ..] => (16, digits),
                [b'0', digits @ ..] => (8, digits),
                [b'1'..=b'9', ..] => (10, word),
                _ => continue,
            };
            // (A letter behind them, as in `0xffU`, ends them. Of too many the last count, as in C.)
            let digits = digits.iter().map_while(|&d| (d as char).to_digit(base));
            let value = digits.fold(0u16, |v, d| v.wrapping_mul(base as u16).wrapping_add(d as u16));
            return Some(if minus { value.wrapping_neg() } else { value });
        }
    })
}

pub fn read(_file: &Path, data: &[u8], budget: Budget) -> Read {
    let (w, h, short, left) = head(data).ok_or_else(|| said("it doesn't begin as an XBM does"))?;
    // X10 fills its rows up to whole 16-bit numbers, the low byte first.
    let line = if short { w.div_ceil(16) * 2 } else { w.div_ceil(8) };
    // (A number is two characters or more, with the comma.)
    let page = Page::new(w, h, 3, budget, "XBM", left.len() + 1, line as u128 * h as u128 * if short { 1 } else { 2 })?;
    let mut numbers = numbers(left);
    let mut row = Vec::with_capacity(line);
    page.rows_in_order(&mut |_, out| {
        row.clear();
        while row.len() < line {
            let Some(n) = numbers.next() else { break };
            let bytes = n.to_le_bytes().map(u8::reverse_bits);
            row.extend(&bytes[..1 + short as usize]);
        }
        indexed(&row, 1, &[BLACK_WHITE[1], BLACK_WHITE[0]], out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_a_bitmap_and_what_is_other_source() {
        let head = |lines: &str| super::head(format!("#define a_width 9\n#define a_height 2\n{lines}").as_bytes()).map(|h| h.2);
        for (short, line) in [
            (false, "static unsigned char a_bits[] = {"), (false, "const unsigned char a_bits[] PROGMEM = {"), (false, "char bits [4]={"),
            (false, "static char shortcut_bits[] = {"), (false, "static const uint8_t U8X8_PROGMEM u16_bits[]\n=\n{"), (false, "BYTE a_bits[] = {"),
            (false, "#ifdef X\n// one\n/* two */ static char a_bits[] = /* three */ {"), (true, "static short a_bits[] = {"),
            (true, "const unsigned short int U8X8_PROGMEM char_bits[] = {"), (true, "uint16_t a_bits[] = {"),
        ] {
            assert_eq!(head(line), Some(short), "{line}");
        }
        for line in [
            "static const unsigned char font[256][16] = {", "static const char font_bits[256][16] = {", "static int table[4] = {",
            "static struct win w[] = {", "static struct bits a_bits[] = {", "extern char a_bits[]; static int b[] = {", "int main() {",
            "static char *a_bits[] = {", "a_bits[] = {", "/* {", "// {", "",
        ] {
            assert_eq!(head(line), None, "{line}");
        }
    }

    #[test]
    fn numbers_and_what_is_between_them() {
        let all = |text: &str| numbers(text.as_bytes()).collect::<Vec<_>>();
        assert_eq!(all("0x01, 0XFf,3 , 0x1234,\n}; 5"), [1, 255, 3, 0x1234]);
        assert_eq!(all("/* 0x07, 8 */ 0x01, // 9\n 2 /**/, (unsigned char)0x03, (uint8_t) 4, 0xffU, 0x12345"), [1, 2, 3, 4, 255, 0x2345]);
        assert_eq!(all("0, 017, -1, - 2"), [0, 15, 0xFFFF, 0xFFFE]);
        assert_eq!(all("1, /* 2, 3"), [1]);
        assert_eq!(all("1, // 2, 3"), [1]);
        let mut ended = numbers(b"1 } 2");
        assert_eq!([ended.next(), ended.next(), ended.next()], [Some(1), None, None]);
    }
}
