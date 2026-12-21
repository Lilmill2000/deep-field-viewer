//! Tone mapping of floating-point and wide whole-number TIFFs (T15; design
//! Appendix A.5): `formats.tiff_stretch`, `_black_white`, `_tone`, `_curve`
//! and `_mtf` (formats.py:1754-1903), with numpy's arithmetic: percentiles
//! by numpy's "linear" rule (and its `_lerp`), medians as numpy's mean of the
//! middle two, and the curve in float32 where Python's is.

use super::samples::{Dtype, Num};

/// numpy's `np.percentile(v, q)` (method "linear"), `v` reordered.
fn percentile(v: &mut [f64], q: f64) -> f64 {
    let n = v.len();
    let qf = q / 100.0;
    let virtual_index = (n - 1) as f64 * qf;
    if virtual_index >= (n - 1) as f64 {
        return kth(v, n - 1);
    }
    let prev = virtual_index.floor();
    let (a, b) = (kth(v, prev as usize), kth(v, prev as usize + 1));
    let gamma = virtual_index - prev;
    // _lerp: a + (b-a)*t, or b - (b-a)*(1-t) where t >= 0.5.
    let diff = b - a;
    if gamma >= 0.5 {
        b - diff * (1.0 - gamma)
    } else {
        a + diff * gamma
    }
}

/// The k-th smallest of `v` (reordering it).
fn kth(v: &mut [f64], k: usize) -> f64 {
    *v.select_nth_unstable_by(k, |a, b| a.total_cmp(b)).1
}

/// numpy's `np.median`: the middle value, or the mean of the middle two.
fn median(v: &mut [f64]) -> f64 {
    let n = v.len();
    if n % 2 == 1 {
        kth(v, n / 2)
    } else {
        let a = kth(v, n / 2 - 1);
        let b = kth(v, n / 2);
        (a + b) / 2.0
    }
}

/// `_mtf(m, x)`: 0 -> 0, m -> 0.5, 1 -> 1.
fn mtf(m: f64, x: f64) -> f64 {
    (m - 1.0) * x / ((2.0 * m - 1.0) * x - m)
}

fn mtf32(m: f32, x: f32) -> f32 {
    (m - 1.0) * x / ((2.0 * m - 1.0) * x - m)
}

/// `_black_white(sample)`: (black, white) of finite values, at least one.
pub fn black_white(sample: &mut [f64]) -> (f64, f64) {
    let mut low = sample.iter().copied().fold(f64::INFINITY, f64::min);
    let dark = percentile(sample, 0.1);
    let middle = percentile(sample, 50.0);
    let bright = percentile(sample, 99.995);
    if dark - low > 0.01 * (bright - dark) {
        let mut dev: Vec<f64> = sample.iter().map(|&s| (s - middle).abs()).collect();
        let spread = 1.4826 * median(&mut dev);
        if middle - low > 100.0 * spread {
            low = dark;
        }
    }
    (low, bright)
}

/// `_tone(sample, lo, hi)`: (c0, m) of the midtones curve.
pub fn tone(sample: &[f64], lo: f64, hi: f64) -> (f64, f64) {
    let span = hi - lo;
    let mut x: Vec<f64> = sample.iter().map(|&s| ((s - lo) / span).clamp(0.0, 1.0)).collect();
    let med = median(&mut x);
    if med >= 0.1 {
        return (0.0, 0.5);
    }
    for v in x.iter_mut() {
        *v = (*v - med).abs();
    }
    let madn = 1.4826 * median(&mut x);
    let c0 = (med - 2.8 * madn).max(0.0).min(0.999);
    (c0, mtf(0.25, (med - c0).max(1e-6)))
}

/// `_curve(lo, hi, c0, m, wide)`'s function, for one value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stretch {
    pub lo: f64,
    pub hi: f64,
    pub c0: f64,
    pub m: f64,
    /// The working type is float32 (`itemsize <= 2` or float32), else float64.
    pub f32: bool,
}

impl Stretch {
    /// The display byte for raw value `v` (given as float64, exactly as the
    /// type's value converts; float32 holds every value of the narrow types).
    #[inline]
    pub fn byte(&self, v: f64) -> u8 {
        // x = ((values.astype(wide) - lo) / (hi - lo)).astype(float32)
        let x: f32 = if self.f32 {
            (v as f32 - self.lo as f32) / ((self.hi - self.lo) as f32)
        } else {
            ((v - self.lo) / (self.hi - self.lo)) as f32
        };
        // np.nan_to_num, then (x - c0) / (1 - c0), clipped to 0..1
        let x = if x.is_nan() {
            0.0
        } else if x == f32::INFINITY {
            f32::MAX
        } else if x == f32::NEG_INFINITY {
            f32::MIN
        } else {
            x
        };
        let mut x = ((x - self.c0 as f32) / ((1.0 - self.c0) as f32)).clamp(0.0, 1.0);
        if self.m != 0.5 {
            x = mtf32(self.m as f32, x);
        }
        (x * 255.0 + 0.5) as u8
    }
}

/// The numbers that mean white in whole-number pictures (formats.py:1865).
const WHITES: [f64; 4] = [255.0, 65535.0, 4294967295.0, 18446744073709551615.0];

/// `formats.tiff_stretch(sample, dtype)`. `sample`: the values numpy would
/// sample, any order (non-finite ones are left out here).
pub fn tiff_stretch(sample: Vec<f64>, dt: Dtype) -> Stretch {
    let mut sample: Vec<f64> = sample.into_iter().filter(|v| v.is_finite()).collect();
    let (mut lo, mut hi, mut c0, mut m) = (0.0, 1.0, 0.0, 0.5);
    if !sample.is_empty() {
        let (dark, bright) = black_white(&mut sample);
        let (imin, imax) = dt.int_range();
        if dt.num == Num::I && dark < imin / 16.0 {
            (lo, hi) = (imin, imax);
        } else if dt.num == Num::F && bright <= 1.0 {
            (lo, hi) = (dark.min(0.0), 1.0);
        } else {
            lo = if dark < 0.0 { dark } else { 0.0 };
            let mut whites: Vec<f64> = WHITES.to_vec();
            if dt.num == Num::I {
                whites.push(imax);
            }
            whites.sort_by(f64::total_cmp);
            hi = whites.iter().copied().find(|&w| w / 2.0 < bright && bright <= w).unwrap_or(bright);
        }
        if hi <= lo {
            hi = lo + 1.0;
        }
        (c0, m) = tone(&sample, lo, hi);
    }
    Stretch { lo, hi, c0, m, f32: dt.size <= 2 || (dt.num == Num::F && dt.size == 4) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_like_numpy() {
        // np.percentile([1, 2, 3, 4], (0.1, 50, 99.995)) = [1.003, 2.5, 3.99985]
        let mut v = vec![4.0, 1.0, 3.0, 2.0];
        assert_eq!(percentile(&mut v, 0.1), 1.003);
        assert_eq!(percentile(&mut v, 50.0), 2.5);
        assert_eq!(percentile(&mut v, 99.995), 3.99985);
        assert_eq!(percentile(&mut [7.0], 50.0), 7.0);
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&mut [3.0, 1.0, 2.0, 10.0]), 2.5);
    }

    #[test]
    fn display_ready_pictures_are_left_alone() {
        // 0..1 floats with a bright median: lo 0, hi 1, no curve.
        let s = tiff_stretch((0..1000).map(|i| i as f64 / 999.0).collect(), Dtype { num: Num::F, size: 4 });
        assert_eq!((s.lo, s.hi, s.c0, s.m), (0.0, 1.0, 0.0, 0.5));
        assert_eq!(s.byte(1.0), 255);
        assert_eq!(s.byte(0.5), 128);
        assert_eq!(s.byte(f64::NAN), 0);
        assert_eq!(s.byte(f64::INFINITY), 255);
        // uint32 numbers reaching near 2**32 - 1: white is 2**32 - 1.
        let s = tiff_stretch((0..1000).map(|i| i as f64 * 4294967.0).collect(), Dtype { num: Num::U, size: 4 });
        assert_eq!((s.lo, s.hi, s.f32), (0.0, 4294967295.0, false));
        // Signed numbers far below zero: the type's whole range.
        let s = tiff_stretch((0..1000).map(|i| i as f64 * 65.0 - 32768.0).collect(), Dtype { num: Num::I, size: 2 });
        assert_eq!((s.lo, s.hi), (-32768.0, 32767.0));
        // Nothing finite: 0..1.
        let s = tiff_stretch(vec![f64::NAN], Dtype { num: Num::F, size: 8 });
        assert_eq!((s.lo, s.hi, s.c0, s.m), (0.0, 1.0, 0.0, 0.5));
    }
}
