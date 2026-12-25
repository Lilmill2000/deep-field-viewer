//! `formats.to_rgb8` whole (formats.py:306-432): any of the sample types the
//! rare readers hand back (8, 16 and 32-bit whole numbers, half and single
//! floats), with a file's bit depth, premultiplied alpha and the linear-light
//! rule, brought to 8-bit RGB on PAGE. And `_inks_to_rgb8` (formats.py:435-452)
//! for CMYK. Each step is numpy's, in numpy's number types: float32 sums stay
//! float32 (NEP 50), tables are worked out in float64 as Python's are.

use std::sync::OnceLock;

use crate::PAGE;

/// Samples as a reader hands them back, `channels` to a pixel.
pub enum Values {
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    /// IEEE half floats, as their bits.
    F16(Vec<u16>),
    F32(Vec<f32>),
}

/// A decoded picture: (rows, columns, channels) with 1 to 4 channels, a
/// second or fourth being transparency (`formats.Decoded.pixels`).
pub struct Array {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub values: Values,
}

/// `to_rgb8`'s settings from the reader (`Decoded.depth`, `.premultiplied`, `.linear`).
#[derive(Clone, Copy, Default)]
pub struct Tone {
    pub depth: Option<u32>,
    pub premultiplied: bool,
    /// None: floats count light, whole numbers don't.
    pub linear: Option<bool>,
    /// 16 bits are rounded to 8, not cut.
    pub rounded: bool,
}

/// `srgb_curve` for one value (float64, numpy's `**`).
pub fn srgb_curve(x: f64) -> f64 {
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.max(0.0031308).powf(1.0 / 2.4) - 0.055
    }
}

/// `_bytes_of`: floor(x * 255 + 0.5) as uint8 (numpy's cast: wraps, but x is 0..1 here).
fn byte_of(x: f64) -> u8 {
    (x * 255.0 + 0.5).floor() as i64 as u8
}

/// A half float's value (exact in f64).
pub fn half_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as i32;
    let frac = (h & 0x3ff) as f64;
    match exp {
        0 => sign * frac * 2f64.powi(-24),
        31 if frac == 0.0 => sign * f64::INFINITY,
        31 => f64::NAN,
        e => sign * (1.0 + frac / 1024.0) * 2f64.powi(e - 15),
    }
}

/// `_half_table(linear)`.
fn half_table(linear: bool) -> &'static [u8] {
    static PLAIN: OnceLock<Vec<u8>> = OnceLock::new();
    static LIGHT: OnceLock<Vec<u8>> = OnceLock::new();
    let build = move || {
        (0..=u16::MAX)
            .map(|h| {
                let v = half_to_f64(h);
                // nan_to_num(nan=0, posinf=1, neginf=0), then clip(0, 1)
                let v = if v.is_nan() { 0.0 } else if v == f64::INFINITY { 1.0 } else if v == f64::NEG_INFINITY { 0.0 } else { v };
                let v = v.clamp(0.0, 1.0);
                byte_of(if linear { srgb_curve(v) } else { v })
            })
            .collect()
    };
    if linear {
        LIGHT.get_or_init(build)
    } else {
        PLAIN.get_or_init(build)
    }
}

/// The "unit" table: 65,536 steps of linear light to display bytes.
fn unit_table() -> &'static [u8] {
    static T: OnceLock<Vec<u8>> = OnceLock::new();
    T.get_or_init(|| (0..65536u32).map(|i| byte_of(srgb_curve(i as f64 / 65535.0))).collect())
}

/// The "linear" table for whole numbers of `full` bits using `bits` of them.
fn linear_table(full: u32, bits: u32) -> Vec<u8> {
    let most = ((1u64 << bits) - 1) as f64;
    (0..1u64 << full).map(|i| byte_of(srgb_curve((i as f64).min(most) / most))).collect()
}

/// float32 0..1 (not-a-number 0) times `scale`, plus a half, as numpy does in float32.
fn f32_scaled(x: f32, scale: f32) -> f32 {
    x.max(0.0).min(1.0) * scale + 0.5
}

/// A float's display byte; `light`: it counts light.
pub(crate) fn float_byte(v: f32, light: bool) -> u8 {
    if light { To8::F32Light } else { To8::F32Plain }.f(v)
}

/// One sample to a display byte: `_to8(dtype, depth, linear)`'s function.
enum To8 {
    Same,
    Table(Vec<u8>),
    StaticTable(&'static [u8]),
    Shift(u32),
    ShiftClip(u32),
    /// 1 to 7 bits (or a narrow depth in 32 bits): min(a, most) * 255 // most.
    Spread(u64),
    F32Plain,
    F32Light,
    /// A whole type's range, black to white (uint32 using all 32 bits).
    Range32,
    Rounded16,
}

impl To8 {
    fn u(&self, v: u32) -> u8 {
        match self {
            To8::Same => v as u8,
            To8::Table(t) => t[v as usize],
            To8::StaticTable(t) => t[v as usize],
            To8::Shift(s) => (v >> s) as u8,
            To8::ShiftClip(s) => (v >> s).min(255) as u8,
            To8::Spread(most) => ((v as u64).min(*most) * 255 / most) as u8,
            To8::Rounded16 => ((v * 255 + 32767) / 65535) as u8,
            To8::Range32 => (v as f64 * (255.0 / 4294967295.0)) as u8,
            To8::F32Plain | To8::F32Light => unreachable!("whole numbers"),
        }
    }

    fn f(&self, v: f32) -> u8 {
        match self {
            To8::F32Plain => f32_scaled(v, 255.0) as u8,
            To8::F32Light => unit_table()[f32_scaled(v, 65535.0) as u16 as usize],
            _ => unreachable!("floats"),
        }
    }
}

/// `_to8(dtype, depth, linear)`: the function and the bits per sample to report.
fn to8(values: &Values, depth: Option<u32>, linear: bool) -> (To8, u8) {
    match values {
        Values::F16(_) => (To8::StaticTable(half_table(linear)), 16),
        Values::F32(_) => (if linear { To8::F32Light } else { To8::F32Plain }, 32),
        Values::U8(_) | Values::U16(_) => {
            let full = if matches!(values, Values::U8(_)) { 8 } else { 16 };
            let bits = match depth {
                Some(d) if full - 8 < d && d < full => d,
                _ => full,
            };
            let most = (1u64 << bits) - 1;
            if linear {
                (To8::Table(linear_table(full, bits)), bits as u8)
            } else if bits == 8 {
                (To8::Same, 8)
            } else if bits < 8 {
                (To8::Spread(most), bits as u8)
            } else if bits == 16 {
                (To8::Shift(8), 16)
            } else {
                (To8::ShiftClip(bits - 8), bits as u8)
            }
        }
        Values::U32(_) => match depth {
            Some(d) if d > 0 && d < 32 => {
                if d > 8 {
                    (To8::ShiftClip(d - 8), d as u8)
                } else {
                    (To8::Spread((1u64 << d) - 1), d as u8)
                }
            }
            _ => (To8::Range32, 32),
        },
    }
}

/// Sample `i` through `f`.
fn get(values: &Values, f: &To8, i: usize) -> u8 {
    match values {
        Values::U8(v) => f.u(v[i] as u32),
        Values::U16(v) | Values::F16(v) => f.u(v[i] as u32),
        Values::U32(v) => f.u(v[i]),
        Values::F32(v) => f.f(v[i]),
    }
}

/// Sample `i` as float32 (in_light): numpy's `astype(np.float32)`.
fn as_f32(values: &Values, i: usize) -> f32 {
    match values {
        Values::F16(v) => half_to_f64(v[i]) as f32,
        Values::F32(v) => v[i],
        Values::U8(v) => v[i] as f32,
        Values::U16(v) => v[i] as f32,
        Values::U32(v) => v[i] as f32,
    }
}

/// `np.nan_to_num` for float32.
fn nan_to_num(x: f32) -> f32 {
    if x.is_nan() {
        0.0
    } else if x == f32::INFINITY {
        f32::MAX
    } else if x == f32::NEG_INFINITY {
        f32::MIN
    } else {
        x
    }
}

/// `to_rgb8(arr, depth, premultiplied, linear)`: 8-bit RGB, and the bits per
/// sample of the source. `a.channels` is 1 to 4.
pub fn to_rgb8(a: &Array, t: Tone) -> (Vec<u8>, u8) {
    let mut out = vec![0u8; a.width * a.height * 3];
    let (bits, _) = to_rgb8_into(a, t, &mut out, a.width * 3);
    (out, bits)
}

/// The bits per sample `to_rgb8` reports for `a`.
pub fn bits_of(a: &Array, t: Tone) -> u8 {
    let is_float = matches!(a.values, Values::F16(_) | Values::F32(_));
    to8(&a.values, t.depth, t.linear.unwrap_or(is_float)).1
}

/// `to_rgb8` into `out`: row `y` at `out[y * stride..]`, `width * 3` bytes
/// of it (the frame's own rows); the bits per sample, and whether the page can be
/// seen anywhere.
pub fn to_rgb8_into(a: &Array, t: Tone, out: &mut [u8], stride: usize) -> (u8, bool) {
    rows_to_rgb8(a, t, 0, out, stride)
}

/// `to_rgb8_into` for the rows from `y0` on that `out` has room for.
pub(crate) fn rows_to_rgb8(a: &Array, t: Tone, y0: usize, out: &mut [u8], stride: usize) -> (u8, bool) {
    let w = a.width;
    let c = a.channels;
    let is_float = matches!(a.values, Values::F16(_) | Values::F32(_));
    let linear = t.linear.unwrap_or(is_float);
    let (mut colour, bits) = to8(&a.values, t.depth, linear);
    if t.rounded && bits == 16 {
        colour = To8::Rounded16;
    }
    let alpha = c == 2 || c == 4;
    let colours = if alpha { c - 1 } else { c };
    if let (Values::U8(v), To8::Same, 3) = (&a.values, &colour, c) {
        for (row, from) in out.chunks_mut(stride).zip(v[y0 * w * 3..].chunks_exact(w * 3)) {
            row[..w * 3].copy_from_slice(from);
        }
        return (bits, false);
    }
    let cover = if alpha { Some(to8(&a.values, t.depth, false).0) } else { None };
    let in_light = alpha && t.premultiplied && linear && is_float;
    let mut through = false;
    if let (Values::U8(v), To8::Same, Some(To8::Same)) = (&a.values, &colour, &cover) {
        // Bytes with an alpha: the same as below, without asking what each one is.
        for (row, from) in out.chunks_mut(stride).zip(v[y0 * w * c..].chunks_exact(w * c)) {
            for (px, from) in row.chunks_exact_mut(3).zip(from.chunks_exact(c)) {
                let al = from[c - 1];
                let ink = if c == 4 { [from[0], from[1], from[2]] } else { [from[0]; 3] };
                through |= al < 255;
                px.copy_from_slice(&if al == 255 { ink } else { [0, 1, 2].map(|k| on_page(ink[k], al, k, t.premultiplied)) });
            }
        }
        return (bits, through);
    }
    for p in 0..w * (a.height - y0).min(out.len().div_ceil(stride)) {
        let base = (y0 * w + p) * c;
        let at = (p / w) * stride + (p % w) * 3;
        let px = &mut out[at..at + 3];
        if in_light {
            // The page added in light before the curve (OpenEXR's premultiplied colour).
            let al = nan_to_num(as_f32(&a.values, base + c - 1)).clamp(0.0, 1.0);
            let rest = 1.0f32 - al; // (page_light is 1.0 for the white page)
            through |= rest > 0.0;
            for (k, o) in px.iter_mut().enumerate() {
                let ink = nan_to_num(as_f32(&a.values, base + if colours == 1 { 0 } else { k })) + rest * page_light(k);
                *o = To8::F32Light.f(ink);
            }
            continue;
        }
        for (k, o) in px.iter_mut().enumerate() {
            *o = get(&a.values, &colour, base + if colours == 1 { 0 } else { k });
        }
        if let Some(cover) = &cover {
            let al = get(&a.values, cover, base + c - 1);
            if al < 255 {
                through = true;
                for (k, o) in px.iter_mut().enumerate() {
                    *o = on_page(*o, al, k, t.premultiplied);
                }
            }
        }
    }
    (bits, through)
}

/// `ink` of opacity `al` on the page, for colour `k`.
#[inline(always)]
fn on_page(ink: u8, al: u8, k: usize, premultiplied: bool) -> u8 {
    let al = al as u32;
    let ink = if premultiplied { (ink as u32).min(al) * 255 } else { ink as u32 * al };
    ((ink + PAGE[k] as u32 * (255 - al) + 127) / 255) as u8
}

/// The page colour in linear light, as float32 (formats.py:404-405).
fn page_light(k: usize) -> f32 {
    let c = PAGE[k] as f64 / 255.0;
    (if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }) as f32
}

/// `_inks_to_rgb8(arr, depth, inverted)`: cyan, magenta, yellow and black
/// (the first four of `channels`) as 8-bit RGB, the plain way. `inverted`:
/// the file stores paper, not ink (Photoshop's way).
pub fn inks_to_rgb8(
    width: usize,
    height: usize,
    channels: usize,
    values: &Values,
    depth: u32,
    inverted: bool,
) -> Result<Vec<u8>, crate::small::Refused> {
    let n = width * height;
    let most = (1u64 << depth) - 1;
    let mut out = super::zeroed::<u8>(n * 3)?;
    let sample = |i: usize| -> u64 {
        match values {
            Values::U8(v) => v[i] as u64,
            Values::U16(v) => v[i] as u64,
            _ => unreachable!("8 or 16-bit inks"),
        }
    };
    for p in 0..n {
        let base = p * channels;
        let paper = |k: usize| if inverted { sample(base + k) } else { most - sample(base + k) };
        let black = paper(3);
        for k in 0..3 {
            let v = (paper(k) * black + most / 2) / most;
            out[p * 3 + k] = if depth <= 8 { v as u8 } else { (v >> (depth - 8)) as u8 };
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arr(width: usize, channels: usize, values: Values) -> Array {
        Array { width, height: 1, channels, values }
    }

    #[test]
    fn halves_read_as_numpy_does() {
        assert_eq!(half_to_f64(0x3c00), 1.0);
        assert_eq!(half_to_f64(0xc000), -2.0);
        assert_eq!(half_to_f64(0x0001), 2f64.powi(-24));
        assert_eq!(half_to_f64(0x7bff), 65504.0);
        assert!(half_to_f64(0x7e00).is_nan());
        assert_eq!(half_table(false)[0x3800], 128); // 0.5 -> floor(128.0)
        assert_eq!(half_table(true)[0x7c00], 255); // +inf is white
        assert_eq!(half_table(true)[0x7e00], 0); // not-a-number is black
    }

    #[test]
    fn floats_through_the_curve() {
        // 0.5 linear -> 0.7354 display -> 188
        let (rgb, bits) = to_rgb8(&arr(1, 1, Values::F32(vec![0.5])), Tone::default());
        assert_eq!((rgb, bits), (vec![188, 188, 188], 32));
        let (rgb, _) = to_rgb8(&arr(1, 1, Values::F32(vec![0.5])), Tone { linear: Some(false), ..Tone::default() });
        assert_eq!(rgb, vec![128, 128, 128]);
        let (rgb, _) = to_rgb8(&arr(2, 1, Values::F32(vec![f32::NAN, 7.0])), Tone::default());
        assert_eq!(rgb, vec![0, 0, 0, 255, 255, 255]);
    }

    #[test]
    fn depths_as_to8() {
        let (rgb, bits) = to_rgb8(&arr(1, 1, Values::U16(vec![4095])), Tone { depth: Some(12), ..Tone::default() });
        assert_eq!((rgb[0], bits), (255, 12));
        let (rgb, bits) = to_rgb8(&arr(1, 1, Values::U8(vec![3])), Tone { depth: Some(2), ..Tone::default() });
        assert_eq!((rgb[0], bits), (255, 2));
        let (rgb, bits) = to_rgb8(&arr(1, 1, Values::U32(vec![u32::MAX])), Tone::default());
        assert_eq!((rgb[0], bits), (255, 32));
    }

    #[test]
    fn bytes_with_an_alpha_are_as_any_samples() {
        for (c, premultiplied) in [(2, false), (2, true), (4, false), (4, true)] {
            let v: Vec<u8> = (0..256 * 256 * c).map(|i| if i % c == c - 1 { (i / c / 256) as u8 } else { (i / c + i % c * 5) as u8 }).collect();
            let t = Tone { premultiplied, ..Tone::default() };
            let bytes = to_rgb8(&arr(256 * 256, c, Values::U8(v.clone())), t);
            // (Of 16 bits, by the loop for all kinds.)
            let words = to_rgb8(&arr(256 * 256, c, Values::U16(v.iter().map(|&b| b as u16 * 257).collect())), t);
            assert!(bytes.0 == words.0, "{c} channels, {premultiplied}");
            assert_eq!((bytes.1, words.1), (8, 16));
        }
    }

    #[test]
    fn premultiplied_light_lays_the_page_in_light() {
        // colour 0, alpha 0.5: ink = 0 + 0.5 * 1.0 -> 0.5 linear -> 188
        let (rgb, _) = to_rgb8(&arr(1, 2, Values::F32(vec![0.0, 0.5])), Tone { premultiplied: true, ..Tone::default() });
        assert_eq!(rgb, vec![188, 188, 188]);
    }

    #[test]
    fn inks_the_plain_way() {
        // no ink at all is white; full black is black
        assert_eq!(inks_to_rgb8(2, 1, 4, &Values::U8(vec![0, 0, 0, 0, 0, 0, 0, 255]), 8, false).ok().unwrap(), vec![255, 255, 255, 0, 0, 0]);
        assert_eq!(inks_to_rgb8(1, 1, 4, &Values::U8(vec![255, 255, 255, 255]), 8, true).ok().unwrap(), vec![255, 255, 255]);
    }
}
