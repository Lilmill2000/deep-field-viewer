//! PNM (P1-P6), as Python reads it: Pillow's PpmImagePlugin (Pillow 13.0,
//! the app's) through `_read_pillow` (formats.py:1156-1200).
//!
//! - The header: Pillow's magic and tokens (whitespace, `#` comments to the
//!   end of the line, at most 10 characters a token, `int()` of each).
//! - P4, P5 and P6 with maxval 255 (and P5 with 65535): Pillow's raw
//!   decoder; other maxvals: its `PpmDecoder` (`round(v / maxval * 255)`,
//!   or `* 65535` for grey above 255, which Pillow holds as mode "I").
//! - P1, P2, P3: its `PpmPlainDecoder`, a megabyte block at a time, with its
//!   comment handling and its checks, quirks included.
//! - Then as `_read_pillow` hands them on: bitmaps ("1") as RGB, grey as
//!   grey, mode "I" as 16-bit.
//!
//! Wherever Pillow raises (a cut file, a bad token), its words are Python's
//! (`Refused::Said`, as `plain` gives them; a message Pillow makes of bytes
//! is their `repr`); a header Pillow's reader declines (a size of 0) is
//! "cannot identify image file" (`Refused::Unidentified`). libvips, tried
//! after, reads no PNM in the app's build.

use super::{decodes, fits_need, said, Decoded, Read, Refused, Samples};
use crate::budget::Budget;
use crate::room;

const SAFEBLOCK: usize = 1024 * 1024;

/// `b_whitespace` (and `bytes.isspace()`): space, \t, \n, \x0b, \x0c, \r.
fn ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// Python's `int(token)` for bytes: an optional sign, then digits with single
/// underscores between them. None where it raises.
pub(crate) fn py_int(t: &[u8]) -> Option<i64> {
    let (neg, d) = match t.first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    if d.is_empty() || !d[0].is_ascii_digit() || !d[d.len() - 1].is_ascii_digit() {
        return None;
    }
    let mut v: i64 = 0;
    let mut last_us = false;
    for &c in d {
        if c == b'_' {
            if last_us {
                return None;
            }
            last_us = true;
            continue;
        }
        if !c.is_ascii_digit() {
            return None;
        }
        last_us = false;
        v = v.checked_mul(10)?.checked_add((c - b'0') as i64)?;
    }
    Some(if neg { -v } else { v })
}

/// Python's `repr` of bytes: `b'...'`, the quote `"` when the bytes hold a
/// `'` and no `"`.
pub(crate) fn bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') { '"' } else { '\'' };
    let mut out = format!("b{quote}");
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            c if c as char == quote => {
                out.push('\\');
                out.push(quote);
            }
            0x20..=0x7e => out.push(c as char),
            c => out.push_str(&format!("\\x{c:02x}")),
        }
    }
    out.push(quote);
    out
}

/// `int(token)`'s ValueError.
fn not_an_int(t: &[u8]) -> Refused {
    said(format!("invalid literal for int() with base 10: {}", bytes_repr(t)))
}

/// A ValueError Pillow raises with a message of bytes: its `str` is their `repr`.
fn bytes_said(msg: &[u8]) -> Refused {
    said(bytes_repr(msg))
}

/// The file read as Pillow's `fp`: a position that moves on.
struct Fp<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Fp<'_> {
    fn read(&mut self, n: usize) -> &[u8] {
        let end = self.pos.saturating_add(n).min(self.data.len());
        let s = &self.data[self.pos.min(end)..end];
        self.pos = end;
        s
    }

    /// `_read_magic`: up to 6 bytes, to the first whitespace.
    fn magic(&mut self) -> Vec<u8> {
        let mut m = Vec::new();
        for _ in 0..6 {
            let c = self.read(1);
            if c.is_empty() || ws(c[0]) {
                break;
            }
            m.push(c[0]);
        }
        m
    }

    /// `_read_token`.
    fn token(&mut self) -> Result<Vec<u8>, Refused> {
        let mut token = Vec::new();
        while token.len() <= 10 {
            let c = self.read(1);
            if c.is_empty() {
                break;
            }
            let c = c[0];
            if ws(c) {
                if token.is_empty() {
                    continue;
                }
                break;
            } else if c == b'#' {
                // the rest of the line: stops at CR, LF or the end
                loop {
                    let d = self.read(1);
                    if d.is_empty() || d[0] == b'\r' || d[0] == b'\n' {
                        break;
                    }
                }
                continue;
            }
            token.push(c);
        }
        if token.is_empty() {
            return Err(said("Reached EOF while reading header"));
        }
        if token.len() > 10 {
            return Err(bytes_said(&[&b"Token too long in file header: "[..], &token].concat()));
        }
        Ok(token)
    }
}

/// `PpmPlainDecoder`: blocks of the file from the pixels on.
struct Plain<'a> {
    fp: Fp<'a>,
    spans: bool,
}

fn find(block: &[u8], c: u8, start: usize) -> i64 {
    block.get(start..).and_then(|b| b.iter().position(|&x| x == c)).map_or(-1, |i| (i + start) as i64)
}

/// `_find_comment_end`, its sign trick included.
fn comment_end(block: &[u8], start: usize) -> i64 {
    let (a, b) = (find(block, b'\n', start), find(block, b'\r', start));
    if a * b > 0 {
        a.min(b)
    } else {
        a.max(b)
    }
}

impl Plain<'_> {
    fn block(&mut self) -> Vec<u8> {
        self.fp.read(SAFEBLOCK).to_vec()
    }

    /// How many values there are at most: a character each, and one between them.
    fn left(&self) -> usize {
        self.fp.data.len().saturating_sub(self.fp.pos) / 2 + 2
    }

    fn ignore_comments(&mut self, mut block: Vec<u8>) -> Vec<u8> {
        if self.spans {
            while !block.is_empty() {
                let end = comment_end(&block, 0);
                if end != -1 {
                    block = block[end as usize + 1..].to_vec();
                    break;
                }
                block = self.block();
            }
        }
        self.spans = false;
        while let Some(start) = block.iter().position(|&c| c == b'#') {
            let end = comment_end(&block, start);
            if end != -1 {
                let mut b = block[..start].to_vec();
                b.extend_from_slice(&block[end as usize + 1..]);
                block = b;
            } else {
                block.truncate(start);
                self.spans = true;
                break;
            }
        }
        block
    }

    /// `_decode_bitonal`: bytes 255 (a 0) and 0 (a 1).
    fn bitonal(&mut self, total: usize) -> Result<Vec<u8>, Refused> {
        let mut data: Vec<u8> = Vec::new();
        room::more(&mut data, total.min(2 * self.left()))?;
        while data.len() != total {
            let block = self.block();
            if block.is_empty() {
                break;
            }
            let block = self.ignore_comments(block);
            let tokens = || block.iter().copied().filter(|&c| !ws(c));
            if let Some(t) = tokens().find(|&t| t != b'0' && t != b'1') {
                return Err(bytes_said(&[&b"Invalid token for this mode: "[..], &[t]].concat()));
            }
            data.extend(tokens().take(total - data.len()));
        }
        data.iter_mut().for_each(|c| *c = if *c == b'0' { 0xff } else { 0x00 });
        Ok(data)
    }

    /// `_decode_blocks`: values brought to 0..out_max.
    fn values(&mut self, total: usize, maxval: i64, out_max: f64) -> Result<Vec<u32>, Refused> {
        let mut data: Vec<u32> = Vec::new();
        let mut half: Vec<u8> = Vec::new();
        room::more(&mut data, total.min(self.left()))?;
        while data.len() != total {
            let mut block = self.block();
            if block.is_empty() {
                if half.is_empty() {
                    break;
                }
                block = b" ".to_vec();
            }
            let mut block = self.ignore_comments(block);
            if !half.is_empty() {
                let mut b = std::mem::take(&mut half);
                room::more(&mut b, block.len())?;
                b.extend_from_slice(&block);
                block = b;
            }
            // (What follows the last space may go on in the next block.)
            let (whole, rest) = block.split_at(block.iter().rposition(|&c| ws(c)).map_or(0, |at| at + 1));
            if rest.len() > 10 {
                return Err(bytes_said(&[&b"Token too long found in data: "[..], &rest[..11]].concat()));
            }
            half = rest.to_vec();
            for token in whole.split(|&c| ws(c)).filter(|t| !t.is_empty()) {
                if token.len() > 10 {
                    return Err(bytes_said(&[&b"Token too long found in data: "[..], &token[..11]].concat()));
                }
                let Some(value) = py_int(token) else { return Err(not_an_int(token)) };
                if value < 0 {
                    return Err(said(format!("Channel value is negative: {value}")));
                }
                if value > maxval {
                    return Err(said(format!("Channel value too large for this mode: {value}")));
                }
                data.push((value as f64 / maxval as f64 * out_max).round_ties_even() as u32);
                if data.len() == total {
                    break;
                }
            }
        }
        Ok(data)
    }
}

/// What the text at the start of a PNM says.
pub(crate) struct Head {
    /// The samples are text (P1, P2, P3).
    pub plain: bool,
    /// Pillow's: '1', 'L' or 'R' (RGB).
    pub mode: char,
    pub w: usize,
    pub h: usize,
    pub maxval: i64,
    /// Where the samples start.
    pub start: usize,
}

impl Head {
    fn bands(&self) -> usize {
        if self.mode == 'R' { 3 } else { 1 }
    }

    /// The bytes of a row (of samples that aren't text).
    pub fn row(&self) -> usize {
        if self.mode == '1' { self.w.div_ceil(8) } else { self.w * self.bands() * if self.maxval > 255 { 2 } else { 1 } }
    }

    /// The text for `rows` of this picture's rows.
    pub fn text(&self, rows: usize) -> String {
        let magic = (if self.plain { 1 } else { 4 }) + "1LR".find(self.mode).unwrap_or(0);
        let most = if self.mode == '1' { String::new() } else { format!("{}\n", self.maxval) };
        format!("P{magic}\n{} {rows}\n{most}", self.w)
    }

    /// Where the text of `rows` more rows ends that begins at `at`; None: the
    /// file ends before. (As `Plain` reads it: a comment ends no number.)
    pub fn text_end(&self, data: &[u8], mut at: usize, rows: usize) -> Option<usize> {
        let mut left = rows * self.w * self.bands();
        let mut inside = false;
        while let Some(&c) = data.get(at) {
            at += 1;
            if c == b'#' {
                at += data[at..].iter().position(|&c| matches!(c, b'\n' | b'\r'))? + 1;
            } else if self.mode == '1' && !ws(c) {
                left -= 1;
            } else if ws(c) && inside {
                (left, inside) = (left - 1, false);
            } else {
                inside = !ws(c);
            }
            if left == 0 {
                return Some(at);
            }
        }
        (inside && left == 1).then_some(at)
    }
}

pub(crate) fn head(data: &[u8]) -> Result<Head, Refused> {
    let mut fp = Fp { data, pos: 0 };
    let magic = fp.magic();
    let (plain, mode) = match magic.as_slice() {
        b"P1" => (true, '1'),
        b"P2" => (true, 'L'),
        b"P3" => (true, 'R'),
        b"P4" => (false, '1'),
        b"P5" => (false, 'L'),
        b"P6" => (false, 'R'),
        // "not a PPM file": Pillow's other readers take none of these.
        _ => return Err(Refused::Unidentified),
    };
    let int = |t: Vec<u8>| py_int(&t).ok_or_else(|| not_an_int(&t));
    let w = int(fp.token()?)?;
    let h = int(fp.token()?)?;
    let maxval = if mode == '1' {
        1
    } else {
        let m = int(fp.token()?)?;
        if !(0 < m && m < 65536) {
            return Err(said("maxval must be greater than 0 and less than 65536"));
        }
        m
    };
    if w <= 0 || h <= 0 {
        // "not identified by this driver", and no other reader takes it
        return Err(Refused::Unidentified);
    }
    Ok(Head { plain, mode, w: w as usize, h: h as usize, maxval, start: fp.pos })
}

/// Pillow's PPM reading, then `_read_pillow`.
pub fn read(data: &[u8], budget: Budget) -> Read {
    let head = head(data)?;
    let bands = head.bands();
    let Head { plain, mode, w, h, maxval, start } = head;
    // Pillow's mode "I": grey with more than 8 bits.
    let wide = mode == 'L' && maxval > 255;
    // Pillow brings a colour picture with more than 8 bits to 8. Here a save can
    // have them all (`rare::with_more`), and the frame has Pillow's numbers.
    let deep = maxval > 255;
    // _check_need(w, h, per_pixel, budget, kind, per_row=16), as _read_pillow works it out.
    let per_pixel = match (mode, wide) {
        ('1', _) => 1 + 3,
        ('L', false) => 1 + 1 + 3,
        ('L', true) => 4 + 4 + 3 + 6,
        _ => 4 + 4,
    };
    let n = w * h;
    fits_need(w, h, per_pixel, 16, budget, "PPM")?;
    let channels = if mode == 'L' { 1 } else { 3 };
    // What this reader takes: the samples and the frame, or the numbers read,
    // four bytes each, in a list that doubles as it grows.
    let each = if plain && mode != '1' { bands * 13 } else { channels * if deep { 2 } else { 1 } };
    decodes(w, h, n as u128 * (each + 3) as u128)?;
    // set_as_raw of too little; the raw decoder's words for a file that
    // ends part-way (what it had not taken: the start of a line).
    let cut = || said("not enough image data");
    let avail = data.len() - start;
    let truncated = |line: usize| said(format!("image file is truncated ({} bytes not processed)", avail % line.max(1)));
    let samples: Samples = if plain {
        let mut dec = Plain { fp: Fp { data, pos: start }, spans: false };
        if mode == '1' {
            let bytes = dec.bitonal(n)?;
            if bytes.len() < n {
                return Err(cut());
            }
            Samples::U8(room::collected(3 * n, bytes.iter().flat_map(|&b| [if b != 0 { 255 } else { 0 }; 3]))?)
        } else {
            let out_max = if deep { 65535.0 } else { 255.0 };
            let values = dec.values(n * bands, maxval, out_max)?;
            if values.len() < n * bands {
                return Err(cut());
            }
            if deep {
                Samples::U16(room::collected(n * bands, values.iter().map(|&v| v as u16))?)
            } else {
                Samples::U8(room::collected(n * bands, values.iter().map(|&v| v as u8))?)
            }
        }
    } else if mode == '1' {
        // raw "1;I": rows of bits padded to a byte, a set bit black
        let row = w.div_ceil(8);
        let raster = data.get(start..start + row * h).ok_or_else(|| truncated(row))?;
        let mut out = Vec::new();
        room::more(&mut out, n * 3)?;
        for y in 0..h {
            for x in 0..w {
                let bit = (raster[y * row + x / 8] >> (7 - x % 8)) & 1;
                let v = if bit == 1 { 0 } else { 255 };
                out.extend_from_slice(&[v, v, v]);
            }
        }
        Samples::U8(out)
    } else if maxval == 255 || maxval == 65535 {
        let size = if deep { 2 } else { 1 };
        let raster = data.get(start..start + n * bands * size).ok_or_else(|| truncated(w * bands * size))?;
        if deep {
            Samples::U16(room::collected(n * bands, raster.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])))?)
        } else {
            let mut all = Vec::new();
            room::more(&mut all, raster.len())?;
            all.extend_from_slice(raster);
            Samples::U8(all)
        }
    } else {
        // PpmDecoder: 1 or 2 bytes a value, min(out_max, round(v / maxval * out_max))
        let size = if maxval < 256 { 1 } else { 2 };
        let out_max = if deep { 65535.0 } else { 255.0 };
        let raster = data.get(start..start + n * bands * size).ok_or_else(cut)?;
        let scaled = raster.chunks_exact(size).map(|b| {
            let v = if size == 1 { b[0] as f64 } else { u16::from_be_bytes([b[0], b[1]]) as f64 };
            (v / maxval as f64 * out_max).round_ties_even().min(out_max) as u32
        });
        if deep {
            Samples::U16(room::collected(n * bands, scaled.map(|v| v as u16))?)
        } else {
            Samples::U8(room::collected(n * bands, scaled.map(|v| v as u8))?)
        }
    };
    Ok(Decoded { width: w, height: h, channels, samples, warning: None })
}

/// Pillow's PpmImagePlugin for a grey PFM (`Pf`, mode "F"; Pillow reads no
/// colour `PF`), as `_read_pillow` sees it: the size, and the floats with
/// the bottom row first turned the right way up. Err: Pillow's words, or
/// `_read_pillow`'s memory check (17 bytes a pixel and 16 a row, kind "PPM").
pub(crate) fn read_pf(data: &[u8], budget: Budget) -> Result<(usize, usize, Vec<f32>), Refused> {
    let mut fp = Fp { data, pos: 0 };
    if fp.magic() != b"Pf" {
        return Err(Refused::Unidentified); // "not a PPM file", and no other reader takes it
    }
    let int = |t: Vec<u8>| py_int(&t).ok_or_else(|| not_an_int(&t));
    let w = int(fp.token()?)?;
    let h = int(fp.token()?)?;
    let token = fp.token()?;
    let text = String::from_utf8_lossy(&token).into_owned();
    let scale: f64 = crate::text::py_float(&text).ok_or_else(|| said(format!("could not convert string to float: {}", bytes_repr(&token))))?;
    if scale == 0.0 || !scale.is_finite() {
        return Err(said("scale must be finite and non-zero"));
    }
    if w <= 0 || h <= 0 {
        return Err(Refused::Unidentified);
    }
    let (w, h) = (w as usize, h as usize);
    fits_need(w, h, 4 + 4 + 3 + 6, 16, budget, "PPM")?;
    decodes(w, h, w as u128 * h as u128 * 8)?;
    let start = fp.pos;
    let line = w * 4;
    let avail = data.len() - start;
    let raster = data
        .get(start..start + line * h)
        .ok_or_else(|| said(format!("image file is truncated ({} bytes not processed)", avail % line.max(1))))?;
    let mut out = Vec::new();
    room::more(&mut out, w * h)?;
    for y in (0..h).rev() {
        for b in raster[y * line..(y + 1) * line].chunks_exact(4) {
            let b = [b[0], b[1], b[2], b[3]];
            out.push(if scale < 0.0 { f32::from_le_bytes(b) } else { f32::from_be_bytes(b) });
        }
    }
    Ok((w, h, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_ints_of_bytes() {
        assert_eq!(py_int(b"12"), Some(12));
        assert_eq!(py_int(b"+12"), Some(12));
        assert_eq!(py_int(b"-3"), Some(-3));
        assert_eq!(py_int(b"1_000"), Some(1000));
        assert_eq!(py_int(b"1__0"), None);
        assert_eq!(py_int(b"_1"), None);
        assert_eq!(py_int(b"0x1"), None);
        assert_eq!(py_int(b""), None);
    }

    #[test]
    fn comment_ends_with_pillows_sign_trick() {
        assert_eq!(comment_end(b"#a\nb\r", 0), 2);
        assert_eq!(comment_end(b"#ab", 0), -1);
        assert_eq!(comment_end(b"\nab\r", 0), 3); // a = 0: max(a, b)
    }
}
