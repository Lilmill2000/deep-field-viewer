//! How much a JPEG of a quality loses of a picture (`formats.jp2_level`):
//! what JPEG 2000 aims at. Python writes nine tiles as JPEG and reads them
//! back; here only what loses something is done: the colours, the cosine
//! transform and the quantiser.

use super::Area;
use crate::export::geometry::View;
use crate::export::jpeg::{quant_tables, NATURAL_ORDER};
use crate::export::parts::Crop;

/// The side of a tile that is tried.
const SIDE: u32 = 768;

/// Where nine tiles lie that are spread over a picture; fewer of one that isn't
/// larger.
pub fn places((w, h): (u32, u32)) -> Vec<Crop> {
    let at = |n: u32, k: u32| (n.saturating_sub(SIDE) as u64 * k as u64 / 2) as u32;
    let (across, down) = (if w > SIDE { 3 } else { 1 }, if h > SIDE { 3 } else { 1 });
    (0..across * down).map(|k| (at(w, k % across), at(h, k / across), w.min(SIDE), h.min(SIDE))).collect()
}

/// These tiles.
pub fn tiles<'a>(view: &Area<'a>) -> Vec<Area<'a>> {
    places((view.w, view.h)).into_iter().map(|(x, y, w, h)| view.crop(x, y, w, h)).collect()
}

/// A number of each of 8 blocks that are worked on at the same time.
type Eight = [f32; 8];
/// One colour of 8 blocks.
type Blocks = [Eight; 64];

/// The cosine transform's matrix, its even and its odd rows: the other half
/// of each is the same backwards, the odd ones' with the other sign.
fn cosines() -> [[[f32; 4]; 4]; 2] {
    [0, 1].map(|odd| {
        std::array::from_fn(|k| {
            let k = 2 * k + odd;
            let size = if k == 0 { 0.125f64.sqrt() } else { 0.5 };
            std::array::from_fn(|n| (size * ((2 * n + 1) as f64 * k as f64 * std::f64::consts::PI / 16.0).cos()) as f32)
        })
    })
}

/// `to += by * from`
#[inline(always)]
fn add(to: &mut Eight, by: f32, from: &Eight) {
    for (to, from) in to.iter_mut().zip(from) {
        *to += by * from;
    }
}

/// The transform of rows (`next` 1, `line` 8) or columns (8 and 1).
#[inline(always)]
fn forward(v: &mut Blocks, m: &[[[f32; 4]; 4]; 2], next: usize, line: usize) {
    for first in (0..8).map(|l| l * line) {
        let mut out = [[0.0; 8]; 8];
        for n in 0..4 {
            let (a, b) = (v[first + n * next], v[first + (7 - n) * next]);
            let (mut sum, mut difference) = (a, a);
            add(&mut sum, 1.0, &b);
            add(&mut difference, -1.0, &b);
            for k in 0..4 {
                add(&mut out[2 * k], m[0][k][n], &sum);
                add(&mut out[2 * k + 1], m[1][k][n], &difference);
            }
        }
        for (k, out) in out.iter().enumerate() {
            v[first + k * next] = *out;
        }
    }
}

/// The way back.
#[inline(always)]
fn backward(v: &mut Blocks, m: &[[[f32; 4]; 4]; 2], next: usize, line: usize) {
    for first in (0..8).map(|l| l * line) {
        let from: [Eight; 8] = std::array::from_fn(|k| v[first + k * next]);
        for n in 0..4 {
            let (mut even, mut odd) = ([0.0; 8], [0.0; 8]);
            for k in 0..4 {
                add(&mut even, m[0][k][n], &from[2 * k]);
                add(&mut odd, m[1][k][n], &from[2 * k + 1]);
            }
            let (mut a, mut b) = (even, even);
            add(&mut a, 1.0, &odd);
            add(&mut b, -1.0, &odd);
            (v[first + n * next], v[first + (7 - n) * next]) = (a, b);
        }
    }
}

/// To the nearest whole number, for what is no less than 0.
#[inline(always)]
fn nearest(v: f32) -> f32 {
    // SAFETY: colours and coefficients, all far below 2^31.
    unsafe { (v + 0.5).to_int_unchecked::<i32>() as f32 }
}

newer!(squares, squares_newer, squares_any, <>, (tile: &View, quality: i64) -> f64);

/// The mean squared error of a JPEG (4:4:4) of `tile`.
pub fn jpeg_error(tile: &View, quality: i64) -> f64 {
    squares(tile, quality) / (tile.w as f64 * tile.h as f64 * 3.0)
}

#[inline(always)]
fn squares_any(tile: &View, quality: i64) -> f64 {
    let (w, h) = (tile.w as usize, tile.h as usize);
    let m = cosines();
    let mut quant = [[0.0f32; 64]; 2];
    for (k, &q) in quant_tables(quality).iter().enumerate() {
        quant[k / 64][NATURAL_ORDER[k % 64]] = q as f32;
    }
    let mut sum = 0.0;
    let mut rgb: [Blocks; 3] = [[[0.0; 8]; 64]; 3];
    for y0 in (0..h).step_by(8) {
        for x0 in (0..w).step_by(64) {
            // (A block at the edge goes on with the last pixels.)
            let mut padded = [0u8; 192];
            for y in 0..8 {
                let row = &tile.data[(y0 + y).min(h - 1) * tile.stride..][x0 * 3..w * 3];
                let row: &[u8; 192] = row.first_chunk().unwrap_or_else(|| {
                    for (to, x) in padded.as_chunks_mut::<3>().0.iter_mut().zip(0..) {
                        to.copy_from_slice(&row[(x * 3).min(row.len() - 3)..][..3]);
                    }
                    &padded
                });
                for x in 0..8 {
                    for (c, rgb) in rgb.iter_mut().enumerate() {
                        let to = &mut rgb[y * 8 + x];
                        for b in 0..8 {
                            to[b] = row[(b * 8 + x) * 3 + c] as f32;
                        }
                    }
                }
            }
            let [r, g, b] = &rgb;
            let mut colours: [Blocks; 3] = [[[0.0; 8]; 64]; 3];
            let [l, u, v] = &mut colours;
            for i in 0..64 {
                for k in 0..8 {
                    let (r, g, b) = (r[i][k], g[i][k], b[i][k]);
                    l[i][k] = nearest(0.299 * r + 0.587 * g + 0.114 * b) - 128.0;
                    u[i][k] = nearest(-0.168_736 * r - 0.331_264 * g + 0.5 * b + 128.0) - 128.0;
                    v[i][k] = nearest(0.5 * r - 0.418_688 * g - 0.081_312 * b + 128.0) - 128.0;
                }
            }
            for (c, v) in colours.iter_mut().enumerate() {
                forward(v, &m, 1, 8);
                forward(v, &m, 8, 1);
                for (v, q) in v.iter_mut().zip(&quant[c.min(1)]) {
                    for v in v {
                        *v = (nearest(v.abs() / q) * q).copysign(*v);
                    }
                }
                backward(v, &m, 8, 1);
                backward(v, &m, 1, 8);
                for v in v.iter_mut().flatten() {
                    *v = nearest((*v + 128.0).clamp(0.0, 255.0));
                }
            }
            let [l, u, v] = &colours;
            let (rows, columns) = ((h - y0).min(8), (w - x0).min(64));
            for i in 0..rows * 8 {
                let mut lost = [0.0f32; 8];
                for k in 0..8 {
                    let (l, u, v) = (l[i][k], u[i][k] - 128.0, v[i][k] - 128.0);
                    let off = |shown: f32, was: f32| {
                        let d = nearest(shown.clamp(0.0, 255.0)) - was;
                        d * d
                    };
                    lost[k] = off(l + 1.402 * v, r[i][k]) + off(l - 0.344_136 * u - 0.714_136 * v, g[i][k]) + off(l + 1.772 * u, b[i][k]);
                }
                // (The pixels beyond the edge don't count.)
                let blocks = (columns + 7 - i % 8) / 8;
                sum += lost[..blocks.min(8)].iter().sum::<f32>() as f64;
            }
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg::turbo::{Layout, Turbo};

    /// The same error as that of the file the engine writes, read back by
    /// libjpeg-turbo.
    #[test]
    fn as_a_file_there_and_back() {
        let (w, h) = (155u32, 77u32);
        let mut dice = 7u64;
        let data: Vec<u8> = (0..w * h * 3)
            .map(|k| {
                dice = dice.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                let (x, y, c) = (k / 3 % w, k / 3 / w, k % 3);
                (128.0 + 90.0 * ((x * (c + 1)) as f32 / 17.0).sin() + 25.0 * (y as f32 / 5.0).cos() + (dice >> 60) as f32) as u8
            })
            .collect();
        let view = View { data: &data, stride: w as usize * 3, w, h };
        let path = std::env::temp_dir().join(format!("dfv-jp2-loss-{}.jpg", std::process::id()));
        for quality in [1, 30, 75, 90, 98] {
            crate::export::jpeg::write(&path, &view, quality, (1, 1), None, 0.0, 1, &std::sync::atomic::AtomicI32::new(0)).unwrap();
            let file = std::fs::read(&path).unwrap();
            let mut back = vec![0; data.len()];
            let mut turbo = Turbo::new().unwrap();
            turbo.header(&file).unwrap();
            turbo.decode8(&file, &mut back, w as usize * 3, Layout::Rgb).unwrap();
            let want = data.iter().zip(&back).map(|(a, b)| (a.abs_diff(*b) as f64).powi(2)).sum::<f64>() / data.len() as f64;
            let got = jpeg_error(&view, quality);
            assert!((got / want).log10().abs() * 10.0 < 0.1, "quality {quality}: {got}, a file {want}");
        }
        let _ = std::fs::remove_file(&path);
    }
}
