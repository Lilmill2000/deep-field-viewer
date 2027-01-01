//! Pictures that are decoded when they are opened, on the rich road (P6-E5):
//! PFM, PAM, OpenEXR, Radiance HDR, Photoshop, DDS, JPEG XR and icons, and the
//! TGA, QOI, BMP, PPM and PGM that have more than 8-bit RGB. Their readers hold
//! them as `rare::tone::Array`, which a load brings to 8-bit RGB; here they
//! come with their transparency and all their bits.
//!
//! What comes of them, as `rare::tone::to_rgb8` takes them:
//! - 8 bits with opacity: 8; without: nothing. 9 bits and more: 16;
//! - floats count light. For a target of floats they come as they are, on
//!   white 1.0; else brought to display values of 16 bits by sRGB's curve;
//! - opacity that the colours were multiplied by is undone; grey is R = G = B.
//!   (`Got::mixes_light`: they were light then.)

use std::sync::atomic::AtomicI32;

use super::change::{by_rows, Row};
use super::read::{room, Got, More};
use super::resize::to_srgb16;
use super::{Picture, Samples};
use crate::budget::Budget;
use crate::error::Error;
use crate::rare::tone::{half_to_f64, Array, Tone, Values};

/// What `picture` gives of `a`.
pub(crate) fn more(a: &Array) -> Option<More> {
    let alpha = matches!(a.channels, 2 | 4);
    let bits = match a.values {
        Values::U8(_) => 8,
        Values::U16(_) | Values::U32(_) => 16,
        Values::F16(_) | Values::F32(_) => 32,
    };
    (alpha || bits > 8).then_some(More { alpha, bits, brightened: false, measured: Some(false) })
}

/// The picture of `array`, which is used up; None (and it is still there) when
/// that is no more than a load gives, or there is none.
pub(crate) fn picture(array: &mut Option<Array>, tone: Tone, floats: bool, budget: Budget, cancel: &AtomicI32) -> Result<Option<Got>, Error> {
    let Some(a) = array.as_mut() else { return Ok(None) };
    let (Some(more), None) = (more(a), tone.linear) else { return Ok(None) };
    let (w, h) = (a.width as u32, a.height as u32);
    let light = more.bits == 32;
    // As they are: not held twice.
    if let (Values::F32(v), 3, true) | (Values::F32(v), 4, true) = (&mut a.values, a.channels, floats && !tone.premultiplied) {
        let samples = Samples::F32(std::mem::take(v));
        *array = None;
        return Ok(Some(Got { picture: Picture { width: w, height: h, alpha: more.alpha, samples }, light, mixes_light: false }));
    }
    let bits = if light && !floats { 16 } else { more.bits };
    let mut picture = room("picture", (w, h), more.alpha, bits, 0, budget)?;
    let (c, px, undo) = (a.channels, picture.channels(), more.alpha && tone.premultiplied);
    // Whole numbers: the greatest there is, in the file and in the picture.
    let full = match a.values {
        Values::U8(_) => 8,
        Values::U16(_) => 16,
        _ => 32,
    };
    let (most, top) = (narrow(tone.depth, full), if bits == 8 { 255 } else { 65535 });
    let wide = a.width;
    by_rows(&mut picture.samples, 0..h, wide * px, budget.workers, cancel, &|y, mut row| {
        for x in (0..wide).step_by(SOME) {
            let some = SOME.min(wide - x);
            let (from, to) = ((y * wide + x) * c, x * px..(x + some) * px);
            let from = from..from + some * c;
            if light {
                let (mut line, mut made) = ([0f32; SOME * 4], [0f32; SOME * 4]);
                let (line, made) = (&mut line[..some * c], &mut made[..some * px]);
                match &a.values {
                    Values::F16(v) => line.iter_mut().zip(&v[from]).for_each(|(d, s)| *d = half_to_f64(*s) as f32),
                    Values::F32(v) => line.copy_from_slice(&v[from]),
                    _ => {}
                }
                // (Divided first, as light. An opacity over 1, as lossy files have it, is
                // whole, also on the plain road.)
                arrange(line, c, made, px, undo.then_some(|v: f32, a: f32| if a > 0.0 { v / a.min(1.0) } else { 0.0 }));
                match &mut row {
                    Row::F32(d) => d[to].copy_from_slice(made),
                    Row::U16(d) => to_srgb16(made, more.alpha, &mut d[to]),
                    Row::U8(_) => {}
                }
                continue;
            }
            let (mut line, mut made) = ([0u32; SOME * 4], [0u32; SOME * 4]);
            let (line, made) = (&mut line[..some * c], &mut made[..some * px]);
            match &a.values {
                Values::U8(v) => {
                    line.iter_mut().zip(&v[from]).for_each(|(d, s)| *d = *s as u32);
                    if most < 255 {
                        line.iter_mut().for_each(|v| *v = (*v).min(most) * 255 / most);
                    }
                }
                Values::U16(v) => {
                    line.iter_mut().zip(&v[from]).for_each(|(d, s)| *d = *s as u32);
                    if most < 65535 {
                        line.iter_mut().for_each(|v| *v = ((*v).min(most) * 65535 + most / 2) / most);
                    }
                }
                Values::U32(v) => {
                    let most = most as f64;
                    line.iter_mut().zip(&v[from]).for_each(|(d, s)| *d = ((*s as f64).min(most) * (65535.0 / most) + 0.5) as u32);
                }
                _ => {}
            }
            // (Of 16 bits this just fits.)
            arrange(line, c, made, px, undo.then_some(|v: u32, a: u32| (v.min(a) * top + a / 2) / a.max(1)));
            match &mut row {
                Row::U8(d) => d[to].iter_mut().zip(made).for_each(|(d, s)| *d = *s as u8),
                Row::U16(d) => d[to].iter_mut().zip(made).for_each(|(d, s)| *d = *s as u16),
                Row::F32(_) => {}
            }
        }
    })?;
    *array = None;
    Ok(Some(Got { picture, light: light && floats, mixes_light: light && undo }))
}

/// Pixels that are gone through at a time.
const SOME: usize = 256;

/// The greatest value of a sample of `full` bits that uses `depth` of them.
fn narrow(depth: Option<u32>, full: u32) -> u32 {
    let least = if full == 32 { 0 } else { full - 8 };
    u32::MAX >> (32 - depth.filter(|&d| least < d && d < full).unwrap_or(full))
}

/// Pixels of `c` samples each to RGB or RGBA (`px` 3 or 4); `undo`: a colour
/// that was multiplied by the opacity, before that.
#[inline(always)]
fn arrange<T: Copy>(from: &[T], c: usize, to: &mut [T], px: usize, undo: Option<impl Fn(T, T) -> T>) {
    for (s, d) in from.chunks_exact(c).zip(to.chunks_exact_mut(px)) {
        let colours = if c <= 2 { [s[0]; 3] } else { [s[0], s[1], s[2]] };
        d[..3].copy_from_slice(&colours);
        if px == 4 {
            d[3] = s[c - 1];
        }
    }
    if let Some(undo) = undo {
        for d in to.chunks_exact_mut(4) {
            let a = d[3];
            d[..3].iter_mut().for_each(|v| *v = undo(*v, a));
        }
    }
}
