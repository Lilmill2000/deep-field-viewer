//! CIELab pages (P6-F6; PhotometricInterpretation 8, 9 and 10) as sRGB, of 8
//! and 16 bits a sample: the plain road and the rich one by the same numbers.
//!
//! - 8, CIELab: L* from 0 up, a* and b* with a sign, a step of 1 in 8 bits and
//!   of 1/256 in 16. 9, ICCLab: a* and b* from -128 up, and in 16 bits 100 is
//!   0xFF00, as in ICC profiles. 10, ITULab: a* of -85 to 85 and b* of -75 to
//!   125 over the range.
//! - One sample a pixel is L* alone: a grey.
//! - They say how far a colour is from the page's white, which is shown as the
//!   screen's: brought there as ICC profiles do (Bradford). The page may name
//!   its white (WhitePoint); without that it is D50, that of Photoshop and of
//!   ICC profiles. libvips, and so Python, takes D65 for all of them, which
//!   shows saturated colours a little off (2026-12-22).

use std::sync::OnceLock;

use super::ifd::{FileSource, Ifd};
use super::samples::Dtype;
use super::Page;
use crate::rare::tone::srgb_curve;

/// How a page's Lab becomes sRGB.
#[derive(Clone, Debug)]
pub(super) struct Lab {
    /// Bytes a sample, samples a pixel, and which of them is the opacity.
    size: usize,
    spp: usize,
    alpha: Option<usize>,
    /// Of L*, a* and b*: the least, what a step adds, and what to turn round of
    /// a sample's bits first (its sign).
    each: [(f32, f32, u32); 3],
    /// From X, Y and Z, each a share of the page's white, to linear light.
    light: [[f32; 3]; 3],
}

/// Whether the page is one of these.
pub(super) fn is_lab(photometric: u64) -> bool {
    matches!(photometric, 8..=10)
}

type Matrix = [[f64; 3]; 3];

fn times(a: Matrix, b: Matrix) -> Matrix {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

fn onto(a: &Matrix, v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| (0..3).map(|k| a[i][k] * v[k]).sum())
}

/// The matrix that takes X, Y and Z (shares of the white with chromaticity
/// `x`, `y`) to linear sRGB.
fn to_light((x, y): (f64, f64)) -> Matrix {
    const D65: [f64; 3] = [0.3127 / 0.3290, 1.0, (1.0 - 0.3127 - 0.3290) / 0.3290];
    const TO_SRGB: Matrix = [
        [3.2404541621, -1.5371385128, -0.4985314096],
        [-0.9692660305, 1.8760108454, 0.0415560175],
        [0.0556434310, -0.2040259135, 1.0572251882],
    ];
    const CONES: Matrix = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    const BACK: Matrix = [
        [0.9869929054667, -0.1470542564210, 0.1599626516637],
        [0.4323052697234, 0.5183602715368, 0.0492912282129],
        [-0.0085286645752, 0.0400428216541, 0.9684866957875],
    ];
    let white = [x / y, 1.0, (1.0 - x - y) / y];
    let (from, to) = (onto(&CONES, white), onto(&CONES, D65));
    let scale: Matrix = std::array::from_fn(|i| std::array::from_fn(|j| if i == j { to[i] / from[i] } else { 0.0 }));
    let shares: Matrix = std::array::from_fn(|i| std::array::from_fn(|j| if i == j { white[i] } else { 0.0 }));
    let mut all = times(times(TO_SRGB, times(BACK, times(scale, CONES))), shares);
    // White is white, to the last digit.
    for row in &mut all {
        let sum: f64 = row.iter().sum();
        row.iter_mut().for_each(|v| *v /= sum);
    }
    all
}

impl Lab {
    /// The page's, when its samples are 8 or 16 bits, and one or at least three.
    pub(super) fn of(src: &FileSource, ifd: &Ifd, p: &Page, dt: Dtype) -> std::io::Result<Option<Lab>> {
        let size = dt.size;
        let whole = matches!(dt.num, super::Num::U | super::Num::I);
        if !is_lab(p.photometric) || p.bits != Some(size as u64 * 8) || !matches!(size, 1 | 2) || !whole || p.spp == 2 && p.extrasamples.is_empty() {
            return Ok(None);
        }
        let white = ifd.numbers(src, 318)?.floats().filter(|v| v.len() >= 4 && v[1] > 0.0 && v[3] > 0.0).map(|v| (v[0] / v[1], v[2] / v[3]));
        let sound = |&(x, y): &(f64, f64)| (0.2..0.6).contains(&x) && (0.2..0.6).contains(&y) && x + y < 1.0;
        let light = to_light(white.filter(sound).unwrap_or((0.3457, 0.3585)));
        let f = super::facts(p);
        Ok(Some(Lab {
            size,
            spp: p.spp as usize,
            alpha: f.alpha.map(|a| a as usize),
            each: ranges(p.photometric, size),
            light: light.map(|row| row.map(|v| v as f32)),
        }))
    }

    /// Bits a sample, and samples a pixel.
    pub(super) fn bits(&self) -> u8 {
        self.size as u8 * 8
    }

    /// The same for pixels of the first `spp` samples alone.
    pub(super) fn of_samples(self, spp: usize) -> Lab {
        Lab { spp, ..self }
    }

    pub(super) fn grey(&self) -> bool {
        self.spp < 3
    }

    /// Of a row's pixels red, green and blue from 0 to 1, and the opacity's sample.
    #[inline(always)]
    fn each_of(&self, src: &[u8], mut put: impl FnMut([f32; 3], u16)) {
        let curve = curve();
        let shown = |v: f32| {
            let at = v.clamp(0.0, 1.0) * STEPS as f32;
            let i = (at as usize).min(STEPS - 1);
            curve[i] + (at - i as f32) * (curve[i + 1] - curve[i])
        };
        // (6/29, 3 * (6/29)^2 and 4/29.)
        let cube = |t: f32| if t > 0.206_896_55 { t * t * t } else { 0.128_418_55 * (t - 0.137_931_03) };
        let m = &self.light;
        for px in src.chunks_exact(self.spp * self.size) {
            let raw = |k: usize| if self.size == 1 { px[k] as u16 } else { u16::from_le_bytes([px[2 * k], px[2 * k + 1]]) };
            let of = |k: usize| {
                let (least, step, sign) = self.each[k];
                least + (raw(k) as u32 ^ sign) as f32 * step
            };
            let (a, b) = if self.spp < 3 { (0.0, 0.0) } else { (of(1), of(2)) };
            let y = (of(0) + 16.0) / 116.0;
            let [x, y, z] = [cube(y + a / 500.0), cube(y), cube(y - b / 200.0)];
            let light = |r: &[f32; 3]| r[0] * x + r[1] * y + r[2] * z;
            put([shown(light(&m[0])), shown(light(&m[1])), shown(light(&m[2]))], self.alpha.map_or(u16::MAX, raw));
        }
    }

    /// A row in 8 bits, laid on white.
    pub(super) fn flat(&self, src: &[u8], dst: &mut [u8]) {
        let mut dst = dst.chunks_exact_mut(3);
        let most = if self.size == 1 { 255 } else { 65535 };
        self.each_of(src, |rgb, a| {
            let Some(d) = dst.next() else { return };
            let a = if self.alpha.is_some() { a as f32 / most as f32 } else { 1.0 };
            for (d, v) in d.iter_mut().zip(rgb) {
                *d = ((v * a + (1.0 - a)) * 255.0 + 0.5) as u8;
            }
        });
    }

    /// A row in the samples' own bits, with the opacity when there is one.
    pub(super) fn deep(&self, src: &[u8], dst: &mut [u8]) {
        let channels = 3 + self.alpha.is_some() as usize;
        let mut dst = dst.chunks_exact_mut(channels * self.size);
        self.each_of(src, |rgb, a| {
            let Some(d) = dst.next() else { return };
            if self.size == 1 {
                d.iter_mut().zip(rgb).for_each(|(d, v)| *d = (v * 255.0 + 0.5) as u8);
                d[3..].fill(a as u8);
                return;
            }
            let of = rgb.map(|v| (v * 65535.0 + 0.5) as u16);
            d.chunks_exact_mut(2).zip([of[0], of[1], of[2], a]).for_each(|(d, v)| d.copy_from_slice(&v.to_le_bytes()));
        });
    }
}

fn ranges(photometric: u64, size: usize) -> [(f32, f32, u32); 3] {
    let deep = size > 1;
    let most = if deep { 65535.0 } else { 255.0 };
    // (Of 16 bits the upper 8 are whole steps.)
    let step = if deep { 1.0 / 256.0 } else { 1.0 };
    match photometric {
        8 => [(0.0, 100.0 / most, 0), (-128.0, step, if deep { 0x8000 } else { 0x80 }), (-128.0, step, if deep { 0x8000 } else { 0x80 })],
        9 => [(0.0, 100.0 / if deep { 65280.0 } else { 255.0 }, 0), (-128.0, step, 0), (-128.0, step, 0)],
        _ => {
            let from = |range: f32, zero: f32| (-range * zero / 256.0 * (most + 1.0) / most, range / most, 0);
            [(0.0, 100.0 / most, 0), from(170.0, 128.0), from(200.0, 96.0)]
        }
    }
}

const STEPS: usize = 1 << 16;

/// Linear light as sRGB, at `STEPS` steps; between two of them it is as good as straight.
fn curve() -> &'static [f32] {
    static CURVE: OnceLock<Vec<f32>> = OnceLock::new();
    CURVE.get_or_init(|| (0..=STEPS).map(|v| srgb_curve(v as f64 / STEPS as f64) as f32).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lab(photometric: u64, size: usize, white: (f64, f64)) -> Lab {
        Lab { size, spp: 3, alpha: None, each: ranges(photometric, size), light: to_light(white).map(|r| r.map(|v| v as f32)) }
    }

    fn shown(lab: &Lab, px: [u16; 3]) -> [u8; 3] {
        let src: Vec<u8> = px.iter().flat_map(|v| v.to_le_bytes().into_iter().take(lab.size)).collect();
        let mut out = [0; 3];
        lab.flat(&src, &mut out);
        out
    }

    const D50: (f64, f64) = (0.3457, 0.3585);

    #[test]
    fn white_grey_and_black() {
        for white in [D50, (0.3127, 0.3290)] {
            assert_eq!(shown(&lab(8, 1, white), [255, 0, 0]), [255; 3]);
            assert_eq!(shown(&lab(8, 2, white), [65535, 0, 0]), [255; 3]);
            assert_eq!(shown(&lab(9, 1, white), [255, 128, 128]), [255; 3]);
            assert_eq!(shown(&lab(9, 2, white), [0xFF00, 0x8000, 0x8000]), [255; 3]);
            assert_eq!(shown(&lab(10, 1, white), [255, 128, 96]), [255; 3]);
            assert_eq!(shown(&lab(10, 2, white), [65535, 32768, 24576]), [255; 3]);
            for of in [8, 9, 10] {
                let none = [[0, 0, 0], [0, 128, 128], [0, 128, 96]][of as usize - 8];
                assert_eq!(shown(&lab(of, 1, white), none), [0; 3]);
            }
            // L* 50 is a grey of 119 (118.9).
            assert_eq!(shown(&lab(8, 2, white), [32768, 0, 0]), [119; 3]);
        }
    }

    #[test]
    fn colours_as_icc_has_them() {
        // sRGB's red, green and blue in Lab of D50 (Bruce Lindbloom's numbers).
        for (px, want) in [([54.29, 80.80, 69.89], [255, 0, 0]), ([87.82, -79.27, 80.99], [0, 255, 0]), ([29.57, 68.30, -112.03], [0, 0, 255])] {
            let px: [f64; 3] = px;
            let at = [px[0] / 100.0 * 65535.0, px[1] * 256.0, px[2] * 256.0].map(|v| v.round() as i32 as u16);
            let got = shown(&lab(8, 2, D50), at);
            assert!(got.iter().zip(want).all(|(&g, w): (&u8, i32)| (g as i32 - w).abs() <= 1), "{got:?} {want:?}");
        }
        // Both depths say the same.
        let (eight, sixteen) = (lab(8, 1, D50), lab(8, 2, D50));
        for (l, a, b) in [(128u16, 20i8, -30i8), (200, -60, 40), (90, 5, 90)] {
            let wide = [l * 257, (a as i16 * 256) as u16, (b as i16 * 256) as u16];
            assert_eq!(shown(&eight, [l, a as u8 as u16, b as u8 as u16]), shown(&sixteen, wide));
        }
    }
}
