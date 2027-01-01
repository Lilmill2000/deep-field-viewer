//! PFM: `formats._read_pfm` (formats.py:928-950), then Pillow's reader of
//! grey PFM (`small::pnm::read_pf`) through `_read_pillow`.

use std::path::Path;

use super::{check_room, incomplete, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::small::{pnm, said, Refused};

/// Python's `\s` in a bytes pattern.
fn space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// `re.match(rb"(P[Ff])\s+(\d+)\s+(\d+)\s+([-+]?[0-9.]+(?:[eE][-+]?\d+)?)\s", head)`:
/// (colour, width digits, height digits, scale text, end of the match).
fn header(head: &[u8]) -> Option<(bool, &[u8], &[u8], &[u8], usize)> {
    if head.len() < 2 || head[0] != b'P' || !matches!(head[1], b'F' | b'f') {
        return None;
    }
    let mut at = 2;
    let spaces = |at: &mut usize| -> bool {
        let n = head[*at..].iter().take_while(|&&c| space(c)).count();
        *at += n;
        n > 0
    };
    let digits = |at: &mut usize| -> Option<(usize, usize)> {
        let n = head[*at..].iter().take_while(|c| c.is_ascii_digit()).count();
        let start = *at;
        *at += n;
        (n > 0).then_some((start, *at))
    };
    if !spaces(&mut at) {
        return None;
    }
    let (w0, w1) = digits(&mut at)?;
    if !spaces(&mut at) {
        return None;
    }
    let (h0, h1) = digits(&mut at)?;
    if !spaces(&mut at) {
        return None;
    }
    // [-+]?[0-9.]+ then an optional exponent, then one whitespace: the
    // regex backtracks over the exponent when no whitespace follows it.
    let s0 = at;
    if matches!(head.get(at), Some(b'-' | b'+')) {
        at += 1;
    }
    let n = head[at..].iter().take_while(|&&c| c.is_ascii_digit() || c == b'.').count();
    if n == 0 {
        return None;
    }
    at += n;
    let mut end = at;
    if matches!(head.get(at), Some(b'e' | b'E')) {
        let mut e = at + 1;
        if matches!(head.get(e), Some(b'-' | b'+')) {
            e += 1;
        }
        let k = head[e..].iter().take_while(|c| c.is_ascii_digit()).count();
        if k > 0 && head.get(e + k).is_some_and(|&c| space(c)) {
            end = e + k;
        }
    }
    if !head.get(end).is_some_and(|&c| space(c)) {
        return None;
    }
    Some((head[1] == b'F', &head[w0..w1], &head[h0..h1], &head[s0..end], end + 1))
}

/// A run of digits as a number (Python's `int`; past u64 it is as good as endless).
fn number(d: &[u8]) -> u64 {
    d.iter().fold(0u64, |v, &c| v.saturating_mul(10).saturating_add((c - b'0') as u64))
}

/// What the text at the start of a PFM says.
pub(crate) struct Head {
    pub colour: bool,
    pub width: usize,
    pub height: usize,
    scale: Vec<u8>,
    /// Where the samples start.
    pub start: usize,
}

impl Head {
    /// The text for `rows` of this picture's rows.
    pub fn text(&self, rows: usize) -> Vec<u8> {
        let mut text = format!("P{}\n{} {rows}\n", if self.colour { 'F' } else { 'f' }, self.width).into_bytes();
        text.extend_from_slice(&self.scale);
        text.push(b'\n');
        text
    }
}

pub(crate) fn head(data: &[u8]) -> Option<Head> {
    let (colour, w, h, scale, start) = header(&data[..data.len().min(512)])?;
    let side = |d: &[u8]| usize::try_from(number(d)).ok().filter(|&n| n < 1 << 31);
    Some(Head { colour, width: side(w)?, height: side(h)?, scale: scale.to_vec(), start })
}

/// `_read_pfm`: three words of text (PF for colour, Pf for grey, the size, a
/// scale whose sign gives the byte order), then rows of 32-bit floats, the
/// bottom row first; shown in linear light.
pub fn read(data: &[u8], budget: Budget) -> Read {
    let head = &data[..data.len().min(512)];
    let Some((colour, w, h, scale, end)) = header(head) else { return Err(said("not a PFM file")) };
    let (width, height, channels) = (number(w), number(h), if colour { 3 } else { 1 });
    if width < 1 || height < 1 {
        return Err(said("the picture has no pixels"));
    }
    check_room(width as usize, height as usize, channels * 4, budget, "PFM")?;
    let need = end as u128 + width as u128 * height as u128 * channels as u128 * 4;
    if need > data.len() as u128 {
        return Err(incomplete("PFM", data.len() as u64, need));
    }
    // (the scale is read last, as `np.fromfile`'s byte order)
    let text = String::from_utf8_lossy(scale);
    let negative = crate::text::py_float(&text)
        .ok_or_else(|| said(format!("could not convert string to float: {}", pnm::bytes_repr(scale))))?
        < 0.0;
    let (width, height) = (width as usize, height as usize);
    let row = width * channels;
    let raster = &data[end..end + row * height * 4];
    let mut values = super::zeroed::<f32>(row * height)?;
    for y in 0..height {
        // the bottom row first
        let src = &raster[(height - 1 - y) * row * 4..(height - y) * row * 4];
        for (v, b) in values[y * row..(y + 1) * row].iter_mut().zip(src.chunks_exact(4)) {
            let b = [b[0], b[1], b[2], b[3]];
            *v = if negative { f32::from_le_bytes(b) } else { f32::from_be_bytes(b) };
        }
    }
    let mut got = Got::new(Array { width, height, channels, values: Values::F32(values) });
    got.kind = Some("PFM".into());
    Ok(got)
}

/// Pillow's reading of a grey PFM, as `_read_pillow` hands it on: mode "F"
/// stretched from its darkest to its brightest value over 16 bits.
pub fn read_pillow(file: &Path, data: &[u8], budget: Budget) -> Read {
    let (width, height, values) = match pnm::read_pf(data, budget) {
        Ok(got) => got,
        Err(Refused::Unidentified) => return Err(said(crate::small::pil::cannot_identify(file))),
        Err(e) => return Err(e),
    };
    // np.nanmin, np.nanmax (float32 to float)
    let (mut lo, mut hi) = (f32::NAN, f32::NAN);
    for &v in &values {
        if !v.is_nan() {
            lo = if lo.is_nan() { v } else { lo.min(v) };
            hi = if hi.is_nan() { v } else { hi.max(v) };
        }
    }
    let (lo, hi) = (lo as f64, hi as f64);
    let k = (65535.0 / (hi - lo).max(1e-12)) as f32;
    let lo32 = lo as f32;
    // ((arr - lo) * k).astype(np.uint16) in float32; numpy's cast of what is out of range wraps
    let out = crate::room::collected(values.len(), values.iter().map(|&v| cast_u16((v - lo32) * k)))?;
    let mut got = Got::new(Array { width, height, channels: 1, values: Values::U16(out) });
    got.kind = Some("PPM".into());
    Ok(got)
}

/// numpy's float32 to uint16 cast on x86: through a 32-bit integer, kept to 16 bits.
fn cast_u16(v: f32) -> u16 {
    if v.is_nan() || v.is_infinite() || v.abs() >= 2147483648.0 {
        0
    } else {
        (v as i32) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_as_the_regex() {
        let (c, w, h, s, end) = header(b"PF\n3 2\n-1.0\nrest").unwrap();
        assert!(c);
        assert_eq!((w, h, s, end), (&b"3"[..], &b"2"[..], &b"-1.0"[..], 12));
        // the exponent is taken back when no whitespace follows it
        assert!(header(b"Pf 1 1 1e5x").is_none());
        assert_eq!(header(b"Pf 1 1 1e5 ").unwrap().3, b"1e5");
        assert!(header(b"Pf 1 1 1.0").is_none());
        assert!(header(b"PF# 1 1 1.0 ").is_none());
    }
}
