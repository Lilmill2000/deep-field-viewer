//! Radiance HDR: imagecodecs' `rgbe_decode` (its fork of Bruce Walter's
//! rgbe.c; the header rules pinned by probing the .venv's imagecodecs
//! 2026.11.11, 2026-12-21) and `_codec_rgbe`'s orientation rule
//! (formats.py:697-708).
//!
//! The header: an optional `#?PROGRAM` line, then lines up to a blank one,
//! one of which must be exactly `FORMAT=32-bit_rle_rgbe` (or `_xyze`); a
//! blank line before it is RGBE_FORMAT_ERROR, the end of the data before
//! the blank line RGBE_READ_ERROR. Then the resolution line: `-Y h +X w` or
//! any of the eight orders and signs (sscanf's `%d`, more than 0). The
//! pixels: rgbe.c's `RGBE_ReadPixels_RLE` (flat scanlines below 8 or above
//! 32,767 wide, or from a first pixel that is no run marker on), each
//! `v * 2^(e - 136)` in float32; data left over is "not all input decoded".

use super::{check_room, slurp_room, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::small::said;

const FORMAT_ERROR: &str = "RGBE_FORMAT_ERROR";
const READ_ERROR: &str = "RGBE_READ_ERROR";

fn header_error(code: &str) -> crate::small::Refused {
    said(format!("RGBE_ReadHeader returned {code}"))
}

fn pixels_error(code: &str) -> crate::small::Refused {
    said(format!("RGBE_ReadPixels_RLE returned {code}"))
}

/// The header's facts: (scanlines, pixels a scanline, orientation bits
/// (1: right to left, 2: bottom to top, 4: column by column), where the pixels start).
pub fn header(data: &[u8]) -> Result<(usize, usize, u8, usize), &'static str> {
    let mut at = 0;
    // One line, with its \n (None: the data ends first, as fgets would).
    let line = |at: &mut usize| -> Option<&[u8]> {
        if *at >= data.len() {
            return None;
        }
        let end = data[*at..].iter().position(|&c| c == b'\n').map_or(data.len(), |i| *at + i + 1);
        let l = &data[*at..end];
        *at = end;
        Some(l)
    };
    let mut buf = line(&mut at).ok_or(READ_ERROR)?;
    if buf.starts_with(b"#?") {
        buf = line(&mut at).ok_or(READ_ERROR)?;
    }
    let mut found = false;
    loop {
        if buf.is_empty() || buf[0] == b'\n' || buf[0] == 0 {
            if found {
                break;
            }
            return Err(FORMAT_ERROR);
        }
        if buf == b"FORMAT=32-bit_rle_rgbe\n" || buf == b"FORMAT=32-bit_rle_xyze\n" {
            found = true;
        }
        buf = line(&mut at).ok_or(READ_ERROR)?;
    }
    let size = line(&mut at).ok_or(READ_ERROR)?;
    let (first, second, turn) = resolution(size).ok_or(FORMAT_ERROR)?;
    Ok((first, second, turn, at))
}

/// sscanf's whitespace: space, \t, \n, \v, \f, \r.
fn space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `%d`: whitespace, an optional sign, digits; a number of 1 or more that fits an int.
fn number(s: &[u8], at: &mut usize) -> Option<usize> {
    while s.get(*at).is_some_and(|&c| space(c)) {
        *at += 1;
    }
    let neg = match s.get(*at) {
        Some(b'-') => {
            *at += 1;
            true
        }
        Some(b'+') => {
            *at += 1;
            false
        }
        _ => false,
    };
    let start = *at;
    let mut v: i64 = 0;
    while let Some(&c) = s.get(*at).filter(|c| c.is_ascii_digit()) {
        v = (v * 10 + (c - b'0') as i64).min(1 << 40);
        *at += 1;
    }
    if *at == start || neg || v < 1 || v > i32::MAX as i64 {
        return None;
    }
    Some(v as usize)
}

/// The resolution line: (first count, second count, orientation bits).
fn resolution(s: &[u8]) -> Option<(usize, usize, u8)> {
    let mut at = 0;
    let axis = |at: &mut usize| -> Option<(u8, u8)> {
        while s.get(*at).is_some_and(|&c| space(c)) {
            *at += 1;
        }
        let sign = *s.get(*at).filter(|c| matches!(c, b'+' | b'-'))?;
        let name = *s.get(*at + 1).filter(|c| matches!(c, b'X' | b'Y'))?;
        *at += 2;
        Some((sign, name))
    };
    let (s1, a1) = axis(&mut at)?;
    let first = number(s, &mut at)?;
    let (s2, a2) = axis(&mut at)?;
    let second = number(s, &mut at)?;
    if a1 == a2 {
        return None;
    }
    let (x_sign, y_sign) = if a1 == b'Y' { (s2, s1) } else { (s1, s2) };
    let turn = (x_sign == b'-') as u8 | ((y_sign == b'+') as u8) << 1 | ((a1 == b'X') as u8) << 2;
    Some((first, second, turn))
}

/// 2 to the power of `e - 136`, put together bit by bit (`powi` for every
/// pixel took long).
fn two_to(e: u8) -> f32 {
    f32::from_bits(if e >= 10 { (e as u32 - 9) << 23 } else { 1 << (e + 13) })
}

/// rgbe2float, in float32.
pub(super) fn to_float(p: [u8; 4], out: &mut [f32]) {
    if p[3] == 0 {
        out[..3].fill(0.0);
        return;
    }
    let f = two_to(p[3]);
    for k in 0..3 {
        out[k] = p[k] as f32 * f;
    }
}

/// Whether rows of this width may be run-length packed.
pub(crate) fn packs(width: usize) -> bool {
    (8..=0x7fff).contains(&width)
}

/// Where the packed row at `at` ends; `Some(None)`: it isn't one, and so none
/// after it is; None: its data ends before, or makes no sense.
pub(crate) fn row_end(data: &[u8], mut at: usize, width: usize) -> Option<Option<usize>> {
    let p = data.get(at..at + 4)?;
    at += 4;
    if p[0] != 2 || p[1] != 2 || p[2] & 0x80 != 0 {
        return Some(None);
    }
    for _ in 0..4 {
        let mut left = width;
        while left > 0 {
            let b = *data.get(at)? as usize;
            let (count, bytes) = if b > 128 { (b - 128, 2) } else { (b, b + 1) };
            if count == 0 || count > left {
                return None;
            }
            (left, at) = (left - count, at + bytes);
        }
    }
    Some(Some(at))
}

/// `RGBE_ReadPixels_RLE(data, width, lines)` from `at`: the floats, and where the data was left.
/// `is_flat`: the rows aren't packed (any more).
pub(crate) fn pixels(data: &[u8], mut at: usize, is_flat: &mut bool, width: usize, lines: usize, out: &mut [f32]) -> Result<usize, &'static str> {
    let flat = |at: usize, from: usize, out: &mut [f32]| -> Result<usize, &'static str> {
        let count = out.len() / 3 - from;
        let need = count * 4;
        let src = data.get(at..at + need).ok_or(READ_ERROR)?;
        for (i, p) in src.chunks_exact(4).enumerate() {
            to_float([p[0], p[1], p[2], p[3]], &mut out[(from + i) * 3..]);
        }
        Ok(at + need)
    };
    if *is_flat {
        return flat(at, 0, out);
    }
    let mut scan = vec![0u8; width * 4];
    for y in 0..lines {
        let p = data.get(at..at + 4).ok_or(READ_ERROR)?;
        at += 4;
        if p[0] != 2 || p[1] != 2 || p[2] & 0x80 != 0 {
            // this file is not run-length encoded: the rest is flat
            *is_flat = true;
            to_float([p[0], p[1], p[2], p[3]], &mut out[y * width * 3..]);
            return flat(at, y * width + 1, out);
        }
        if ((p[2] as usize) << 8 | p[3] as usize) != width {
            return Err(FORMAT_ERROR);
        }
        let mut ptr = 0;
        for i in 0..4 {
            let end = (i + 1) * width;
            while ptr < end {
                let b = data.get(at..at + 2).ok_or(READ_ERROR)?;
                at += 2;
                if b[0] > 128 {
                    let count = (b[0] - 128) as usize;
                    if count > end - ptr {
                        return Err(FORMAT_ERROR);
                    }
                    scan[ptr..ptr + count].fill(b[1]);
                    ptr += count;
                } else {
                    let count = b[0] as usize;
                    if count == 0 || count > end - ptr {
                        return Err(FORMAT_ERROR);
                    }
                    scan[ptr] = b[1];
                    ptr += 1;
                    if count > 1 {
                        let rest = data.get(at..at + count - 1).ok_or(READ_ERROR)?;
                        scan[ptr..ptr + count - 1].copy_from_slice(rest);
                        ptr += count - 1;
                        at += count - 1;
                    }
                }
            }
        }
        for x in 0..width {
            let p = [scan[x], scan[x + width], scan[x + 2 * width], scan[x + 3 * width]];
            to_float(p, &mut out[(y * width + x) * 3..]);
        }
    }
    Ok(at)
}

/// `_read_codec("rgbe")`: the file slurped, the header's size checked
/// (`_check_room`, 12 bytes a pixel), the pixels decoded and turned upright.
pub fn read(data: &[u8], budget: Budget) -> Read {
    slurp_room(data, budget, "Radiance HDR")?;
    let (first, second, turn, start) = header(data).map_err(header_error)?;
    check_room(second, first, 12, budget, "Radiance HDR")?;
    let mut stored = super::zeroed::<f32>(first * second * 3)?;
    let end = pixels(data, start, &mut !packs(second), second, first, &mut stored).map_err(pixels_error)?;
    if end != data.len() {
        return Err(said("not all input decoded"));
    }
    // `_codec_rgbe`: transposed when stored column by column, then flipped.
    let (height, width) = if turn & 4 != 0 { (second, first) } else { (first, second) };
    let values = if turn == 0 {
        stored
    } else {
        let mut out = super::zeroed::<f32>(first * second * 3)?;
        for y in 0..height {
            for x in 0..width {
                let (mut sy, mut sx) = (y, x);
                if turn & 2 != 0 {
                    sy = height - 1 - sy;
                }
                if turn & 1 != 0 {
                    sx = width - 1 - sx;
                }
                // (stored rows `first` long when transposed: picture (y, x) is stored (x, y))
                let s = if turn & 4 != 0 { sx * second + sy } else { sy * second + sx };
                out[(y * width + x) * 3..(y * width + x) * 3 + 3].copy_from_slice(&stored[s * 3..s * 3 + 3]);
            }
        }
        out
    };
    Ok(Got::new(Array { width, height, channels: 3, values: Values::F32(values) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powers_of_two_are_powis() {
        assert!((1..=255).all(|e| two_to(e) == 2f64.powi(e as i32 - 136) as f32));
    }

    #[test]
    fn resolution_lines_as_imagecodecs_reads_them() {
        assert_eq!(resolution(b"-Y 7 +X 9\n"), Some((7, 9, 0)));
        assert_eq!(resolution(b"-Y 7 -X 9\n"), Some((7, 9, 1)));
        assert_eq!(resolution(b"+Y 7 +X 9\n"), Some((7, 9, 2)));
        assert_eq!(resolution(b"+X 9 +Y 7\n"), Some((9, 7, 6)));
        assert_eq!(resolution(b"+X 9 -Y 7\n"), Some((9, 7, 4)));
        assert_eq!(resolution(b"-X 9 -Y 7\n"), Some((9, 7, 5)));
        assert_eq!(resolution(b"-Y7 +X9 junk"), Some((7, 9, 0)));
        assert_eq!(resolution(b"-Y +7 +X 9\n"), Some((7, 9, 0)));
        assert_eq!(resolution(b"-Y 7 +Y 9\n"), None);
        assert_eq!(resolution(b"-y 7 +x 9\n"), None);
        assert_eq!(resolution(b"-Y 0 +X 9\n"), None);
        assert_eq!(resolution(b"-Y -7 +X 9\n"), None);
        assert_eq!(resolution(b"-Y 4000000000 +X 9\n"), None);
    }

    #[test]
    fn header_lines() {
        let f = b"FORMAT=32-bit_rle_rgbe\n";
        let ok = [b"#?RADIANCE\n".to_vec(), f.to_vec(), b"\n-Y 1 +X 1\n".to_vec()].concat();
        assert_eq!(header(&ok), Ok((1, 1, 0, ok.len())));
        assert_eq!(header(b"#?RADIANCE\n"), Err(READ_ERROR));
        assert_eq!(header(b"#?RADIANCE\nEXPOSURE=1\n\nFORMAT=32-bit_rle_rgbe\n"), Err(FORMAT_ERROR));
        assert_eq!(header(b"#?RADIANCE\r\nFORMAT=32-bit_rle_rgbe\r\n\r\n-Y 1 +X 1\r\n"), Err(READ_ERROR));
    }
}
