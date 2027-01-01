//! HEVC's pixels turned into RGB: NV12 (a plane of luma, a plane of half-size
//! chroma pairs) to packed 8-bit RGB (PHASE5_DESIGN 4.2, P5-2b).
//!
//! Two choices are open here, for HEVC itself is exact:
//!
//! - **Where the chroma lies and how it is enlarged.** Its samples lie where
//!   the file says (`chroma_sample_loc_type`; a file that says nothing means
//!   level with the left luma sample of each pair, midway between the rows)
//!   and are enlarged by linear interpolation between them: the weights
//!   below are the distances, in quarters.
//! - **How the numbers are rounded** ([`Rounding`]). As Windows' own
//!   converters do it, so that a picture looks the same whichever of the two
//!   routes drew it (fitted 2026-12-21): a single picture without a profile
//!   to nearest, all others down in both steps, which leaves a flat colour at
//!   most one level under its exact value (greys are exact with both). Down
//!   is on average about 1.1 levels darker in red and blue, green the same.
//!
//! Three versions give the same pixels: plain, SSE4.1 and AVX2, chosen by
//! dfv_core's CPU level (`DFV_SIM_CPU` caps it). Other processors than Intel's kind get
//! a fourth ([`Look::blocks`]), written so that the compiler makes it their vectors'.

/// The fixed point of the matrix.
const BITS: i32 = 13;

/// How the two steps, the chroma's enlarging and the matrix, are cut to whole
/// numbers (the module docs say which picture gets which).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    Down,
    Nearest,
}

/// The two numbers of a matrix (H.273 table 4), by its code; None for the
/// codes this does not convert (identity, YCgCo, constant luminance ...).
pub(crate) fn kr_kb(matrix: u8) -> Option<(f64, f64)> {
    Some(match matrix {
        1 => (0.2126, 0.0722),
        4 => (0.30, 0.11),
        5 | 6 => (0.299, 0.114),
        7 => (0.212, 0.087),
        9 => (0.2627, 0.0593),
        _ => return None,
    })
}

/// YCbCr to RGB in fixed point: a colour is
/// `(y * luma + u * m[0] + v * m[1] + off) >> BITS`, held to 0..=255.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Matrix {
    luma: i32,
    /// Added to the weighted sum of chroma samples, in sixteenths, before it
    /// is cut to a whole number.
    half: u16,
    /// Per colour: the weights of U and V, and what is added.
    rgb: [([i16; 2], i32); 3],
}

impl Matrix {
    /// The matrix with H.273's code `matrix`, for full or limited range.
    pub fn new(matrix: u8, full_range: bool, rounding: Rounding) -> Option<Matrix> {
        let (kr, kb) = kr_kb(matrix)?;
        let kg = 1.0 - kr - kb;
        let (black, luma, chroma) = if full_range { (0, 1.0, 1.0) } else { (16, 255.0 / 219.0, 255.0 / 224.0) };
        let (half, half_rgb) = match rounding {
            Rounding::Down => (0, 0),
            Rounding::Nearest => (8, 1 << (BITS - 1)),
        };
        let fix = |v: f64| (v * f64::from(1 << BITS)).round() as i32;
        let luma = fix(luma);
        let colour = |u: f64, v: f64| {
            let (u, v) = (fix(u * chroma), fix(v * chroma));
            ([u as i16, v as i16], half_rgb - black * luma - 128 * (u + v))
        };
        Some(Matrix {
            luma,
            half,
            rgb: [
                colour(0.0, 2.0 * (1.0 - kr)),
                colour(-2.0 * (1.0 - kb) * kb / kg, -2.0 * (1.0 - kr) * kr / kg),
                colour(2.0 * (1.0 - kb), 0.0),
            ],
        })
    }
}

/// Where the chroma samples lie between the luma samples, as the weights
/// (in quarters) of the samples around a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Siting {
    /// For the left and the right pixel of a pair: the chroma sample before
    /// the pair's own, its own, and the one after.
    across: [[u16; 3]; 2],
    /// For the upper and the lower row of a pair: likewise.
    down: [[u16; 3]; 2],
}

impl Siting {
    /// `chroma_sample_loc_type` 0 to 5 (H.265 figure E.1).
    pub fn new(loc: u32) -> Option<Siting> {
        // At the first pixel of the pair, midway, at the second.
        const FIRST: [[u16; 3]; 2] = [[0, 4, 0], [0, 2, 2]];
        const MIDWAY: [[u16; 3]; 2] = [[1, 3, 0], [0, 3, 1]];
        const SECOND: [[u16; 3]; 2] = [[2, 2, 0], [0, 4, 0]];
        let (across, down) = match loc {
            0 => (FIRST, MIDWAY),
            1 => (MIDWAY, MIDWAY),
            2 => (FIRST, FIRST),
            3 => (MIDWAY, FIRST),
            4 => (FIRST, SECOND),
            5 => (MIDWAY, SECOND),
            _ => return None,
        };
        Some(Siting { across, down })
    }

    /// The weights across, for the left and the right pixel of a pair.
    pub(crate) fn across(&self) -> [[u16; 3]; 2] {
        self.across
    }

    /// The chroma rows luma row `y` is made from, with their weights: `y / 2`
    /// and the one before or after it.
    pub fn rows(&self, y: usize) -> ((isize, u16), (isize, u16)) {
        let own = (y / 2) as isize;
        let w = self.down[y % 2];
        if w[0] > 0 {
            ((own - 1, w[0]), (own, w[1]))
        } else {
            ((own, w[1]), (own + 1, w[2]))
        }
    }
}

/// `out[i] = a[i] * wa + b[i] * wb`: two chroma rows blended, in quarters.
pub fn blend(a: &[u8], wa: u16, b: &[u8], wb: u16, out: &mut [u16]) {
    for ((o, &a), &b) in out.iter_mut().zip(a).zip(b) {
        *o = u16::from(a) * wa + u16::from(b) * wb;
    }
}

/// How a picture's rows are turned into RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub matrix: Matrix,
    pub siting: Siting,
}

impl Look {
    /// One row of RGB (`3 * y.len()` bytes of `out`) from its luma `y` and
    /// its blended chroma `uv` ([`blend`]): U, V pairs, the sample before the
    /// row's first, then one for every two pixels, then the one after.
    pub fn row(&self, y: &[u8], uv: &[u16], out: &mut [u8]) {
        self.row_at(dfv_core::api::cpu_level(), y, uv, out);
    }

    fn row_at(&self, level: i32, y: &[u8], uv: &[u16], out: &mut [u8]) {
        let w = y.len();
        assert!(w % 2 == 0 || uv.len() >= 2 * (w / 2 + 3));
        assert!(uv.len() >= 2 * (w / 2 + 2) && out.len() >= 3 * w);
        #[cfg(target_arch = "x86_64")]
        let mut x = 0;
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the CPU has the instructions of `level`; the lengths were checked above.
        unsafe {
            if level >= 3 {
                x = self.avx2(y, uv, out);
            }
            if level >= 2 {
                x = self.sse41(x, y, uv, out);
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let (_, x) = (level, self.blocks(y, uv, out));
        self.plain(x, y, uv, out);
    }

    /// Sixteen pixels a step from the row's first; gives where it stopped.
    #[cfg(any(not(target_arch = "x86_64"), test))]
    fn blocks(&self, y: &[u8], uv: &[u16], out: &mut [u8]) -> usize {
        const N: usize = 16;
        let (even, odd) = (self.siting.across[0], self.siting.across[1]);
        let Matrix { luma, half, rgb } = self.matrix;
        let mut done = 0;
        for (k, (y, out)) in y.chunks_exact(N).zip(out.chunks_exact_mut(3 * N)).enumerate() {
            // (U and V of the pair before each, of its own, and of the one after.)
            let c: &[u16; N + 4] = uv[k * N..][..N + 4].try_into().expect("so many");
            let sum = |i: usize, w: [u16; 3]| (c[i] * w[0] + c[i + 2] * w[1] + c[i + 4] * w[2] + half) >> 4;
            let (mut u, mut v) = ([0i32; N], [0i32; N]);
            for i in 0..N / 2 {
                (u[2 * i], v[2 * i]) = (i32::from(sum(2 * i, even)), i32::from(sum(2 * i + 1, even)));
                (u[2 * i + 1], v[2 * i + 1]) = (i32::from(sum(2 * i, odd)), i32::from(sum(2 * i + 1, odd)));
            }
            let mut colours = [[0u8; N]; 3];
            for (to, (m, off)) in colours.iter_mut().zip(rgb) {
                let (mu, mv) = (i32::from(m[0]), i32::from(m[1]));
                for i in 0..N {
                    let sum = i32::from(y[i]) * luma + u[i] * mu + v[i] * mv + off;
                    to[i] = (sum >> BITS).clamp(0, 255) as u8;
                }
            }
            for (i, px) in out.chunks_exact_mut(3).enumerate() {
                px.copy_from_slice(&[colours[0][i], colours[1][i], colours[2][i]]);
            }
            done += N;
        }
        done
    }

    /// Pixels `x..` (even) of the row.
    fn plain(&self, x: usize, y: &[u8], uv: &[u16], out: &mut [u8]) {
        for (x, (&luma, px)) in y.iter().zip(out.chunks_exact_mut(3)).enumerate().skip(x) {
            let w = &self.siting.across[x % 2];
            let at = x / 2 * 2;
            let c = |i: usize| i32::from((uv[at + i] * w[0] + uv[at + 2 + i] * w[1] + uv[at + 4 + i] * w[2] + self.matrix.half) >> 4);
            let (u, v) = (c(0), c(1));
            for (o, (m, off)) in px.iter_mut().zip(&self.matrix.rgb) {
                let sum = i32::from(luma) * self.matrix.luma + u * i32::from(m[0]) + v * i32::from(m[1]) + off;
                *o = (sum >> BITS).clamp(0, 255) as u8;
            }
        }
    }

    /// Eight pixels a step from pixel `x` (even); gives where it stopped.
    /// Reads and writes only bytes of the pixels it converts.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn sse41(&self, mut x: usize, y: &[u8], uv: &[u16], out: &mut [u8]) -> usize {
        use std::arch::x86_64::*;
        let w = y.len();
        let weight = |i: usize, j: usize| _mm_set1_epi16(self.siting.across[i][j] as i16);
        let (e0, e1, e2) = (weight(0, 0), weight(0, 1), weight(0, 2));
        let (o0, o1, o2) = (weight(1, 0), weight(1, 1), weight(1, 2));
        let half = _mm_set1_epi16(self.matrix.half as i16);
        let luma = _mm_set1_epi32(self.matrix.luma);
        let m = self.matrix.rgb.map(|(m, off)| (_mm_set1_epi32(pair(m)), _mm_set1_epi32(off)));
        let zero = _mm_setzero_si128();
        while x + 8 <= w {
            let load = |at: usize| _mm_loadu_si128(uv.as_ptr().add(x + at) as *const __m128i);
            let (before, own, after) = (load(0), load(2), load(4));
            let sum = |a, b, c| {
                let s = _mm_add_epi16(_mm_mullo_epi16(before, a), _mm_mullo_epi16(own, b));
                _mm_srli_epi16::<4>(_mm_add_epi16(_mm_add_epi16(s, _mm_mullo_epi16(after, c)), half))
            };
            let (even, odd) = (sum(e0, e1, e2), sum(o0, o1, o2));
            let c = (_mm_unpacklo_epi32(even, odd), _mm_unpackhi_epi32(even, odd));
            let l = _mm_cvtepu8_epi16(_mm_loadl_epi64(y.as_ptr().add(x) as *const __m128i));
            let l = (_mm_madd_epi16(_mm_unpacklo_epi16(l, zero), luma), _mm_madd_epi16(_mm_unpackhi_epi16(l, zero), luma));
            let colour = |(m, off): (__m128i, __m128i)| {
                let a = _mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(c.0, m), l.0), off);
                let b = _mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(c.1, m), l.1), off);
                _mm_packs_epi32(_mm_srai_epi32::<BITS>(a), _mm_srai_epi32::<BITS>(b))
            };
            let rg = _mm_packus_epi16(colour(m[0]), colour(m[1]));
            let b = _mm_packus_epi16(colour(m[2]), zero);
            pack8(rg, b, out.as_mut_ptr().add(3 * x));
            x += 8;
        }
        x
    }

    /// Sixteen pixels a step from the row's first; gives where it stopped.
    /// Each half of a register holds what `sse41`'s registers hold.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn avx2(&self, y: &[u8], uv: &[u16], out: &mut [u8]) -> usize {
        use std::arch::x86_64::*;
        let w = y.len();
        let weight = |i: usize, j: usize| _mm256_set1_epi16(self.siting.across[i][j] as i16);
        let (e0, e1, e2) = (weight(0, 0), weight(0, 1), weight(0, 2));
        let (o0, o1, o2) = (weight(1, 0), weight(1, 1), weight(1, 2));
        let half = _mm256_set1_epi16(self.matrix.half as i16);
        let luma = _mm256_set1_epi32(self.matrix.luma);
        let m = self.matrix.rgb.map(|(m, off)| (_mm256_set1_epi32(pair(m)), _mm256_set1_epi32(off)));
        let zero = _mm256_setzero_si256();
        let mut x = 0;
        while x + 16 <= w {
            let load = |at: usize| _mm256_loadu_si256(uv.as_ptr().add(x + at) as *const __m256i);
            let (before, own, after) = (load(0), load(2), load(4));
            let sum = |a, b, c| {
                let s = _mm256_add_epi16(_mm256_mullo_epi16(before, a), _mm256_mullo_epi16(own, b));
                _mm256_srli_epi16::<4>(_mm256_add_epi16(_mm256_add_epi16(s, _mm256_mullo_epi16(after, c)), half))
            };
            let (even, odd) = (sum(e0, e1, e2), sum(o0, o1, o2));
            let c = (_mm256_unpacklo_epi32(even, odd), _mm256_unpackhi_epi32(even, odd));
            let l = _mm256_cvtepu8_epi16(_mm_loadu_si128(y.as_ptr().add(x) as *const __m128i));
            let l = (_mm256_madd_epi16(_mm256_unpacklo_epi16(l, zero), luma), _mm256_madd_epi16(_mm256_unpackhi_epi16(l, zero), luma));
            let colour = |(m, off): (__m256i, __m256i)| {
                let a = _mm256_add_epi32(_mm256_add_epi32(_mm256_madd_epi16(c.0, m), l.0), off);
                let b = _mm256_add_epi32(_mm256_add_epi32(_mm256_madd_epi16(c.1, m), l.1), off);
                _mm256_packs_epi32(_mm256_srai_epi32::<BITS>(a), _mm256_srai_epi32::<BITS>(b))
            };
            let rg = _mm256_packus_epi16(colour(m[0]), colour(m[1]));
            let b = _mm256_packus_epi16(colour(m[2]), zero);
            pack16(rg, b, out.as_mut_ptr().add(3 * x));
            x += 16;
        }
        x
    }
}

/// Eight pixels as 24 bytes of RGB at `to`: `rg` holds their reds, then
/// their greens; `b` their blues in its lower half.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "ssse3")]
pub(crate) unsafe fn pack8(rg: std::arch::x86_64::__m128i, b: std::arch::x86_64::__m128i, to: *mut u8) {
    use std::arch::x86_64::*;
    let (rg0, b0, rg1, b1) = (
        _mm_setr_epi8(0, 8, -1, 1, 9, -1, 2, 10, -1, 3, 11, -1, 4, 12, -1, 5),
        _mm_setr_epi8(-1, -1, 0, -1, -1, 1, -1, -1, 2, -1, -1, 3, -1, -1, 4, -1),
        _mm_setr_epi8(13, -1, 6, 14, -1, 7, 15, -1, -1, -1, -1, -1, -1, -1, -1, -1),
        _mm_setr_epi8(-1, 5, -1, -1, 6, -1, -1, 7, -1, -1, -1, -1, -1, -1, -1, -1),
    );
    _mm_storeu_si128(to as *mut __m128i, _mm_or_si128(_mm_shuffle_epi8(rg, rg0), _mm_shuffle_epi8(b, b0)));
    _mm_storel_epi64(to.add(16) as *mut __m128i, _mm_or_si128(_mm_shuffle_epi8(rg, rg1), _mm_shuffle_epi8(b, b1)));
}

/// [`pack8`] for sixteen pixels, 48 bytes: each half holds eight.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn pack16(rg: std::arch::x86_64::__m256i, b: std::arch::x86_64::__m256i, to: *mut u8) {
    use std::arch::x86_64::*;
    pack8(_mm256_castsi256_si128(rg), _mm256_castsi256_si128(b), to);
    pack8(_mm256_extracti128_si256::<1>(rg), _mm256_extracti128_si256::<1>(b), to.add(24));
}

/// Two 16-bit weights in one 32-bit lane, the first in its low half.
#[cfg(target_arch = "x86_64")]
pub(crate) fn pair(m: [i16; 2]) -> i32 {
    (m[0] as u16 as u32 | (m[1] as u16 as u32) << 16) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    const MATRICES: [u8; 6] = [1, 4, 5, 6, 7, 9];

    /// One pixel's RGB from flat chroma.
    fn flat(m: Matrix, y: u8, u: u8, v: u8) -> [u8; 3] {
        let look = Look { matrix: m, siting: Siting::new(0).unwrap() };
        let uv: Vec<u16> = [u16::from(u) * 4, u16::from(v) * 4].repeat(3);
        let mut out = [0; 6];
        look.row(&[y; 2], &uv, &mut out);
        assert_eq!(out[..3], out[3..]);
        [out[0], out[1], out[2]]
    }

    #[test]
    fn known_colours_come_back() {
        // Every matrix and range: a colour turned into YCbCr by the standard's
        // own equations (H.273 8.3) and rounded to 8 bits comes back within the
        // error that rounding makes (a level and a half in blue) and the one
        // level of rounding down, or the half of rounding to nearest.
        for (matrix, rounding) in MATRICES.into_iter().flat_map(|m| [(m, Rounding::Down), (m, Rounding::Nearest)]) {
            let (kr, kb) = kr_kb(matrix).unwrap();
            let off = if rounding == Rounding::Down { -1.05..=0.05 } else { -0.55..=0.55 };
            for full in [true, false] {
                let m = Matrix::new(matrix, full, rounding).unwrap();
                let (ys, cs, yo) = if full { (1.0, 1.0, 0.0) } else { (219.0 / 255.0, 224.0 / 255.0, 16.0) };
                for r in (0..=255).step_by(15) {
                    for g in (0..=255).step_by(15) {
                        for b in (0..=255).step_by(15) {
                            let (rf, gf, bf) = (f64::from(r), f64::from(g), f64::from(b));
                            let y = kr * rf + (1.0 - kr - kb) * gf + kb * bf;
                            let u = (bf - y) / (2.0 * (1.0 - kb));
                            let v = (rf - y) / (2.0 * (1.0 - kr));
                            let q = |x: f64| x.round().clamp(0.0, 255.0) as u8;
                            let (yq, uq, vq) = (q(y * ys + yo), q(u * cs + 128.0), q(v * cs + 128.0));
                            // What those 8-bit numbers stand for, exactly.
                            let (ye, ue, ve) =
                                ((f64::from(yq) - yo) / ys, (f64::from(uq) - 128.0) / cs, (f64::from(vq) - 128.0) / cs);
                            let exact = [
                                ye + 2.0 * (1.0 - kr) * ve,
                                ye - (2.0 * (1.0 - kb) * kb * ue + 2.0 * (1.0 - kr) * kr * ve) / (1.0 - kr - kb),
                                ye + 2.0 * (1.0 - kb) * ue,
                            ];
                            let got = flat(m, yq, uq, vq);
                            for (i, e) in exact.into_iter().enumerate() {
                                let e = e.clamp(0.0, 255.0);
                                let d = f64::from(got[i]) - e;
                                assert!(off.contains(&d), "matrix {matrix} {rounding:?} full {full} ({r},{g},{b}) channel {i}: {} for {e}", got[i]);
                            }
                            for (got, want) in got.into_iter().zip([r, g, b]) {
                                let near = if full { 2 } else { 3 };
                                assert!((i32::from(got) - want).abs() <= near, "matrix {matrix} full {full}: {got} for {want}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn greys_are_exact() {
        for (matrix, rounding) in MATRICES.into_iter().flat_map(|m| [(m, Rounding::Down), (m, Rounding::Nearest)]) {
            let full = Matrix::new(matrix, true, rounding).unwrap();
            let limited = Matrix::new(matrix, false, rounding).unwrap();
            let up = if rounding == Rounding::Down { 0.0 } else { 0.5 };
            for y in 0..=255u8 {
                assert_eq!(flat(full, y, 128, 128), [y; 3]);
                let e = ((f64::from(y) - 16.0) * 255.0 / 219.0).clamp(0.0, 255.0);
                let [r, g, b] = flat(limited, y, 128, 128);
                assert!(r == g && g == b && f64::from(r) <= e + up + 0.05 && f64::from(r) > e + up - 1.05, "{y}: {r} for {e}");
            }
            assert_eq!((flat(limited, 16, 128, 128), flat(limited, 235, 128, 128)), ([0; 3], [255; 3]));
        }
        assert!([0, 2, 8].into_iter().all(|m| Matrix::new(m, true, Rounding::Down).is_none()));
    }

    #[test]
    fn the_chroma_lies_where_the_file_says() {
        // The weights are linear interpolation: the place they stand for, in
        // luma samples from the pair's first, is the pixel's own.
        for loc in 0..=5 {
            let s = Siting::new(loc).unwrap();
            let first = |second: bool, midway: bool| if midway { 0.5 } else if second { 1.0 } else { 0.0 };
            let across = first(false, loc % 2 == 1);
            let down = first(loc >= 4, loc < 2);
            for (weights, at) in [(s.across, across), (s.down, down)] {
                for (i, w) in weights.iter().enumerate() {
                    assert_eq!(w.iter().sum::<u16>(), 4);
                    let place: f64 = (0..3).map(|j| (at + 2.0 * (j as f64 - 1.0)) * f64::from(w[j]) / 4.0).sum();
                    assert_eq!(place, i as f64, "type {loc}");
                }
            }
        }
        assert!(Siting::new(6).is_none());
        let s = Siting::new(0).unwrap();
        assert_eq!((s.rows(4), s.rows(5)), (((1, 1), (2, 3)), ((2, 3), (3, 1))));
        assert_eq!(s.rows(0), ((-1, 1), (0, 3)));
        assert_eq!(Siting::new(2).unwrap().rows(6), ((3, 4), (4, 0)));
        assert_eq!(Siting::new(4).unwrap().rows(6), ((2, 2), (3, 2)));
    }

    #[test]
    fn every_cpu_level_gives_the_same_pixels() {
        let level = dfv_core::api::cpu_level();
        let mut n = 12345u32;
        let mut random = || {
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
            // Whole range, often at its ends.
            match n >> 16 & 7 {
                0 => 0,
                1 => 255,
                _ => (n >> 20) as u8,
            }
        };
        for matrix in MATRICES {
            for loc in 0..=5 {
                for w in (0..70).chain([511, 512, 1001]) {
                    let rounding = if w % 3 == 0 { Rounding::Nearest } else { Rounding::Down };
                    let look = Look { matrix: Matrix::new(matrix, w % 2 == 0, rounding).unwrap(), siting: Siting::new(loc).unwrap() };
                    let y: Vec<u8> = (0..w).map(|_| random()).collect();
                    let c = 2 * (w / 2 + 3);
                    let (a, b): (Vec<u8>, Vec<u8>) = (0..c).map(|_| (random(), random())).unzip();
                    let mut uv = vec![0; c];
                    let ((_, wa), (_, wb)) = look.siting.rows(w);
                    blend(&a, wa, &b, wb, &mut uv);
                    let mut plain = vec![7u8; 3 * w + 2];
                    look.row_at(1, &y, &uv, &mut plain);
                    assert_eq!(plain[3 * w..], [7, 7], "nothing past the row");
                    let mut got = vec![7u8; 3 * w + 2];
                    let x = look.blocks(&y, &uv, &mut got);
                    look.plain(x, &y, &uv, &mut got);
                    assert!(got == plain && x + 16 > w, "in blocks, matrix {matrix}, type {loc}, {w} pixels");
                    look.plain(0, &y, &uv, &mut got);
                    assert!(got == plain, "plain, matrix {matrix}, type {loc}, {w} pixels");
                    for l in 2..=level {
                        let mut got = vec![7u8; 3 * w + 2];
                        look.row_at(l, &y, &uv, &mut got);
                        assert!(got == plain, "level {l}, matrix {matrix}, type {loc}, {w} pixels");
                    }
                }
            }
        }
    }
}
