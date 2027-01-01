//! AV1's pixels turned into RGB: planes of 8, 10 or 12 bits, with chroma for
//! every pixel, every second, every second of every second row, or none, to
//! packed 8-bit RGB (PHASE5_DESIGN 4.3, P5-3).
//!
//! HEIC's converter (`small/nv12.rs`) does what Windows' does, 8-bit NV12
//! cut to whole numbers twice. Here the chroma keeps its fractions and only
//! the result is rounded: to nearest at the file's own depth, then brought to
//! 8 bits by dropping the lower ones, as Python does (`formats._to8`). Where
//! the chroma lies ([`Siting`]) and the matrices' numbers are shared.
//!
//! Three versions give the same pixels: plain, SSE4.1 and AVX2, chosen by
//! dfv_core's CPU level (`DFV_SIM_CPU` caps it).

use crate::small::nv12::{kr_kb, Siting};
use crate::PAGE;

/// The fixed point of the matrix: a luma sample times 8 by 14 bits, a chroma
/// sample in sixteenths by 13.
const BITS: i32 = 17;

/// A plane's sample: a byte, or a 16-bit word for 10 and 12 bits. (From a damaged
/// picture dav1d gives more than so many bits in one now and then: seen on Arm.)
pub(crate) trait Sample: Copy + Send + Sync + 'static {
    fn number(self) -> u16;
    /// The sample `number`, which it can hold.
    fn of(number: u16) -> Self;
}

impl Sample for u8 {
    fn number(self) -> u16 {
        self.into()
    }

    fn of(number: u16) -> u8 {
        number as u8
    }
}

impl Sample for u16 {
    fn number(self) -> u16 {
        self
    }

    fn of(number: u16) -> u16 {
        number
    }
}

/// The two numbers of a matrix made from the primaries (H.273's matrix 12,
/// equations 39 to 44), by the primaries' code. Not said, or none there is:
/// BT.709's.
fn from_primaries(primaries: u16) -> (f64, f64) {
    match primaries {
        4 => (0.2990, 0.1146),
        5 => (0.2220, 0.0713),
        6 | 7 => (0.2124, 0.0866),
        8 => (0.2536, 0.0681),
        9 => (0.2627, 0.0593),
        11 => (0.2095, 0.0689),
        12 => (0.2290, 0.0793),
        22 => (0.2318, 0.0960),
        _ => (0.2126, 0.0722),
    }
}

/// YCbCr to RGB in fixed point: a colour is
/// `(8 * y * luma + u * m[0] + v * m[1] + off) >> shift`, held to 0..=255,
/// with `u` and `v` in sixteenths and centred on 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Matrix {
    luma: i16,
    shift: i32,
    /// Per colour: the weights of U and V.
    rgb: [[i16; 2]; 3],
    off: i32,
}

impl Matrix {
    /// The matrix with H.273's code `matrix` for samples of `bits` bits, of
    /// full or limited range. None for those that are no matrix over Y, U
    /// and V (identity, constant luminance, ICtCp ...).
    pub fn new(matrix: u16, primaries: u16, full_range: bool, bits: u8) -> Option<Matrix> {
        let weights = if matrix == 8 {
            // YCgCo: U is green's share, V orange's.
            [[-1.0, 1.0], [1.0, 0.0], [-1.0, -1.0]]
        } else {
            let (kr, kb) = if matrix == 12 { from_primaries(primaries) } else { kr_kb(u8::try_from(matrix).ok()?)? };
            let kg = 1.0 - kr - kb;
            let (r, b) = (2.0 * (1.0 - kr), 2.0 * (1.0 - kb));
            [[0.0, r], [-b * kb / kg, -r * kr / kg], [b, 0.0]]
        };
        let (max, one) = (f64::from((1 << bits) - 1), f64::from(1 << (bits - 8)));
        let (black, luma, chroma) = if full_range { (0, 1.0, 1.0) } else { (16 << (bits - 8), max / (219.0 * one), max / (224.0 * one)) };
        let luma = (luma * f64::from(1 << (BITS - 3))).round() as i16;
        let fix = |v: f64| (v * chroma * f64::from(1 << (BITS - 4))).round() as i16;
        Some(Matrix {
            luma,
            shift: BITS + i32::from(bits) - 8,
            rgb: weights.map(|w| w.map(fix)),
            off: (1 << (BITS - 1)) - black * 8 * i32::from(luma),
        })
    }
}

/// How a picture's Y, U and V become RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub matrix: Matrix,
    /// The weights, in quarters, of the chroma samples before, at and after a
    /// pair, for its left and right pixel; None: a sample for every pixel.
    across: Option<[[i16; 3]; 2]>,
}

/// Two rows of U and V blended with the weights `w` (4 together), in
/// quarters and centred on 0: pairs. `middle`: the sample that means no colour.
pub(crate) fn blend<T: Sample>(u: [&[T]; 2], v: [&[T]; 2], w: [u16; 2], middle: u16, out: &mut [i16]) {
    let n = out.len() / 2;
    let ([ua, ub], [va, vb]) = (u.map(|r| &r[..n]), v.map(|r| &r[..n]));
    let mix = |a: T, b: T| (a.number() * w[0] + b.number() * w[1]).wrapping_sub(4 * middle) as i16;
    for (i, uv) in out.chunks_exact_mut(2).enumerate() {
        uv[0] = mix(ua[i], ub[i]);
        uv[1] = mix(va[i], vb[i]);
    }
}

impl Look {
    /// `halved`: a chroma sample for two pixels of a row, lying as `siting` says.
    pub fn new(matrix: Matrix, halved: bool, siting: &Siting) -> Look {
        Look { matrix, across: halved.then(|| siting.across().map(|w| w.map(|q| q as i16))) }
    }

    /// One row of RGB (`3 * y.len()` bytes of `out`) from its luma `y`,
    /// starting at an even pixel, and its blended chroma `uv` ([`blend`]):
    /// a pair for every pixel; or, halved, the pair before the row's first,
    /// one for every two pixels, and the one after.
    pub fn row<T: Sample>(&self, y: &[T], uv: &[i16], out: &mut [u8]) {
        self.row_at(dfv_core::api::cpu_level(), y, uv, out);
    }

    fn row_at<T: Sample>(&self, level: i32, y: &[T], uv: &[i16], out: &mut [u8]) {
        let w = y.len();
        assert!(uv.len() >= 2 * if self.across.is_some() { w.div_ceil(2) + 2 } else { w } && out.len() >= 3 * w);
        #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))]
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
        let _ = level;
        self.plain(x, y, uv, out);
    }

    /// The same row at the depth of the file (0 to `most`), its red, green and
    /// blue each in a row of its own.
    pub fn deep_row(&self, y: &[u16], uv: &[i16], most: u16, out: [&mut [u16]; 3]) {
        #[cfg(target_arch = "x86_64")]
        if dfv_core::api::cpu_level() >= 3 {
            #[target_feature(enable = "avx2")]
            unsafe fn newer(look: &Look, y: &[u16], uv: &[i16], most: u16, out: [&mut [u16]; 3]) {
                look.deep_any(y, uv, most, out)
            }
            // SAFETY: the CPU has AVX2.
            return unsafe { newer(self, y, uv, most, out) };
        }
        self.deep_any(y, uv, most, out)
    }

    #[inline(always)]
    fn deep_any(&self, y: &[u16], uv: &[i16], most: u16, mut out: [&mut [u16]; 3]) {
        const SOME: usize = 128;
        let m = &self.matrix;
        for (at, y) in y.chunks(SOME).enumerate().map(|(k, y)| (k * SOME, y)) {
            // The chroma of every pixel, times 4.
            let mut c = [[0i32; SOME]; 2];
            let [cu, cv] = &mut c;
            if let Some(w) = &self.across {
                let w = w.map(|w| w.map(i32::from));
                for ((p, cu), cv) in uv[at..].windows(6).step_by(2).zip(cu.chunks_exact_mut(2)).zip(cv.chunks_exact_mut(2)).take(y.len().div_ceil(2)) {
                    for k in 0..2 {
                        cu[k] = i32::from(p[0]) * w[k][0] + i32::from(p[2]) * w[k][1] + i32::from(p[4]) * w[k][2];
                        cv[k] = i32::from(p[1]) * w[k][0] + i32::from(p[3]) * w[k][1] + i32::from(p[5]) * w[k][2];
                    }
                }
            } else {
                for ((p, cu), cv) in uv[2 * at..].chunks_exact(2).zip(&mut *cu).zip(&mut *cv).take(y.len()) {
                    (*cu, *cv) = (4 * i32::from(p[0]), 4 * i32::from(p[1]));
                }
            }
            for (out, w) in out.iter_mut().zip(&m.rgb) {
                let (luma, wu, wv) = (8 * i32::from(m.luma), i32::from(w[0]), i32::from(w[1]));
                for (((o, &y), &u), &v) in out[at..].iter_mut().zip(y).zip(&*cu).zip(&*cv) {
                    *o = ((i32::from(y) * luma + m.off + u * wu + v * wv) >> BITS).clamp(0, i32::from(most)) as u16;
                }
            }
        }
    }

    /// Pixels `x..` (even) of the row.
    fn plain<T: Sample>(&self, x: usize, y: &[T], uv: &[i16], out: &mut [u8]) {
        let m = &self.matrix;
        for (x, (&luma, px)) in y.iter().zip(out.chunks_exact_mut(3)).enumerate().skip(x) {
            let c = |i: usize| -> i32 {
                match &self.across {
                    Some(w) => (0..3).map(|k| i32::from(uv[x / 2 * 2 + 2 * k + i]) * i32::from(w[x % 2][k])).sum(),
                    None => 4 * i32::from(uv[2 * x + i]),
                }
            };
            let (l, u, v) = (8 * i32::from(luma.number()) * i32::from(m.luma) + m.off, c(0), c(1));
            for (o, w) in px.iter_mut().zip(&m.rgb) {
                *o = ((l + u * i32::from(w[0]) + v * i32::from(w[1])) >> m.shift).clamp(0, 255) as u8;
            }
        }
    }

    /// Eight pixels a step from pixel `x` (even); gives where it stopped.
    /// Reads and writes only what belongs to the pixels it converts.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn sse41<T: Sample>(&self, mut x: usize, y: &[T], uv: &[i16], out: &mut [u8]) -> usize {
        use crate::small::nv12::{pack8, pair};
        use std::arch::x86_64::*;
        let w = y.len();
        let across = self.across.unwrap_or_default().map(|w| w.map(|q| _mm_set1_epi16(q)));
        let luma = _mm_set1_epi32(i32::from(self.matrix.luma));
        let off = _mm_set1_epi32(self.matrix.off);
        let shift = _mm_cvtsi32_si128(self.matrix.shift);
        let m = self.matrix.rgb.map(|m| _mm_set1_epi32(pair(m)));
        let zero = _mm_setzero_si128();
        while x + 8 <= w {
            let load = |at: usize| _mm_loadu_si128(uv.as_ptr().add(at) as *const __m128i);
            let c = if self.across.is_some() {
                let (before, own, after) = (load(x), load(x + 2), load(x + 4));
                let sum = |w: [__m128i; 3]| {
                    _mm_add_epi16(_mm_add_epi16(_mm_mullo_epi16(before, w[0]), _mm_mullo_epi16(own, w[1])), _mm_mullo_epi16(after, w[2]))
                };
                let (even, odd) = (sum(across[0]), sum(across[1]));
                (_mm_unpacklo_epi32(even, odd), _mm_unpackhi_epi32(even, odd))
            } else {
                (_mm_slli_epi16::<2>(load(2 * x)), _mm_slli_epi16::<2>(load(2 * x + 8)))
            };
            let from = y.as_ptr().add(x) as *const __m128i;
            let l = if size_of::<T>() == 1 { _mm_cvtepu8_epi16(_mm_loadl_epi64(from)) } else { _mm_loadu_si128(from) };
            let l = _mm_slli_epi16::<3>(l);
            let wide = |half| _mm_add_epi32(_mm_madd_epi16(half, luma), off);
            let l = (wide(_mm_unpacklo_epi16(l, zero)), wide(_mm_unpackhi_epi16(l, zero)));
            let colour = |m: __m128i| {
                let a = _mm_sra_epi32(_mm_add_epi32(_mm_madd_epi16(c.0, m), l.0), shift);
                let b = _mm_sra_epi32(_mm_add_epi32(_mm_madd_epi16(c.1, m), l.1), shift);
                _mm_packs_epi32(a, b)
            };
            let rg = _mm_packus_epi16(colour(m[0]), colour(m[1]));
            pack8(rg, _mm_packus_epi16(colour(m[2]), zero), out.as_mut_ptr().add(3 * x));
            x += 8;
        }
        x
    }

    /// Sixteen pixels a step from the row's first; gives where it stopped.
    /// Each half of a register holds what `sse41`'s registers hold.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn avx2<T: Sample>(&self, y: &[T], uv: &[i16], out: &mut [u8]) -> usize {
        use crate::small::nv12::{pack16, pair};
        use std::arch::x86_64::*;
        let w = y.len();
        let across = self.across.unwrap_or_default().map(|w| w.map(|q| _mm256_set1_epi16(q)));
        let luma = _mm256_set1_epi32(i32::from(self.matrix.luma));
        let off = _mm256_set1_epi32(self.matrix.off);
        let shift = _mm_cvtsi32_si128(self.matrix.shift);
        let m = self.matrix.rgb.map(|m| _mm256_set1_epi32(pair(m)));
        let zero = _mm256_setzero_si256();
        let mut x = 0;
        while x + 16 <= w {
            let load = |at: usize| _mm256_loadu_si256(uv.as_ptr().add(at) as *const __m256i);
            let c = if self.across.is_some() {
                let (before, own, after) = (load(x), load(x + 2), load(x + 4));
                let sum = |w: [__m256i; 3]| {
                    _mm256_add_epi16(
                        _mm256_add_epi16(_mm256_mullo_epi16(before, w[0]), _mm256_mullo_epi16(own, w[1])),
                        _mm256_mullo_epi16(after, w[2]),
                    )
                };
                let (even, odd) = (sum(across[0]), sum(across[1]));
                (_mm256_unpacklo_epi32(even, odd), _mm256_unpackhi_epi32(even, odd))
            } else {
                let (a, b) = (_mm256_slli_epi16::<2>(load(2 * x)), _mm256_slli_epi16::<2>(load(2 * x + 16)));
                (_mm256_permute2x128_si256::<0x20>(a, b), _mm256_permute2x128_si256::<0x31>(a, b))
            };
            let from = y.as_ptr().add(x);
            let l = if size_of::<T>() == 1 {
                _mm256_cvtepu8_epi16(_mm_loadu_si128(from as *const __m128i))
            } else {
                _mm256_loadu_si256(from as *const __m256i)
            };
            let l = _mm256_slli_epi16::<3>(l);
            let wide = |half| _mm256_add_epi32(_mm256_madd_epi16(half, luma), off);
            let l = (wide(_mm256_unpacklo_epi16(l, zero)), wide(_mm256_unpackhi_epi16(l, zero)));
            let colour = |m: __m256i| {
                let a = _mm256_sra_epi32(_mm256_add_epi32(_mm256_madd_epi16(c.0, m), l.0), shift);
                let b = _mm256_sra_epi32(_mm256_add_epi32(_mm256_madd_epi16(c.1, m), l.1), shift);
                _mm256_packs_epi32(a, b)
            };
            let rg = _mm256_packus_epi16(colour(m[0]), colour(m[1]));
            pack16(rg, _mm256_packus_epi16(colour(m[2]), zero), out.as_mut_ptr().add(3 * x));
            x += 16;
        }
        x
    }
}

/// What each sample of `bits` bits is in 8, for samples that stand alone:
/// grey, transparency, and red, green and blue stored as they are.
pub(crate) fn levels(bits: u8, full_range: bool) -> Vec<u8> {
    let max = (1u32 << bits) - 1;
    let (black, span) = if full_range { (0, max) } else { (16 << (bits - 8), 219 << (bits - 8)) };
    (0..=max).map(|v| ((v.saturating_sub(black) * max + span / 2) / span).min(max) >> (bits - 8)).map(|v| v as u8).collect()
}

/// `levels` as whole numbers up to `top`.
pub(crate) fn deep_levels(bits: u8, full_range: bool, top: u16) -> Vec<u16> {
    let (max, top) = ((1u32 << bits) - 1, u32::from(top));
    let (black, span) = if full_range { (0, max) } else { (16 << (bits - 8), 219 << (bits - 8)) };
    (0..=max).map(|v| ((v.saturating_sub(black) * top + span / 2) / span).min(top) as u16).collect()
}

/// YCgCo-Re (H.273's matrix 16): red, green and blue stored without loss, in
/// two bits more than they have.
pub(crate) fn reversible(y: u16, cg: u16, co: u16, bits: u8) -> [u8; 3] {
    deep_reversible(y, cg, co, bits).map(|v| (v >> (bits - 10)) as u8)
}

/// The same with all of their bits.
pub(crate) fn deep_reversible(y: u16, cg: u16, co: u16, bits: u8) -> [u16; 3] {
    let centred = |c: u16| i32::from(c) - (1 << (bits - 1));
    let (cg, co) = (centred(cg), centred(co));
    let t = i32::from(y) - (cg >> 1);
    let b = t - (co >> 1);
    [co + b, cg + t, b].map(|v| v.clamp(0, (1 << (bits - 2)) - 1) as u16)
}

/// A colour with transparency `a` laid on the page (`formats.to_rgb8`).
/// `premultiplied`: it is multiplied by `a` already.
pub(crate) fn on_page(px: &mut [u8], a: u8, premultiplied: bool) {
    let a = u32::from(a);
    for (c, page) in px.iter_mut().zip(PAGE) {
        let ink = if premultiplied { u32::from(*c).min(a) * 255 } else { u32::from(*c) * a };
        *c = ((ink + u32::from(page) * (255 - a) + 127) / 255) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Random(u32);

    impl Random {
        /// The whole range of `bits` bits, often its ends.
        fn sample(&mut self, bits: u8) -> u16 {
            self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let max = (1u32 << bits) - 1;
            (match self.0 >> 16 & 7 {
                0 => 0,
                1 => max,
                _ => self.0 >> 12 & max,
            }) as u16
        }
    }

    /// Every matrix this turns into RGB, with primaries for the derived one.
    const MATRICES: [(u16, u16); 9] = [(1, 1), (4, 1), (5, 1), (6, 1), (7, 1), (8, 1), (9, 9), (12, 12), (12, 2)];

    #[test]
    fn every_colour_is_the_standards_rounded() {
        // H.273's equations in floating point, rounded to nearest at the
        // file's depth, then cut to 8 bits: the fixed point may round a value
        // near a half the other way, no more.
        let mut random = Random(7);
        for bits in [8u8, 10, 12] {
            for (code, primaries) in MATRICES {
                for full in [true, false] {
                    let matrix = Matrix::new(code, primaries, full, bits).unwrap();
                    let look = Look::new(matrix, false, &Siting::new(1).unwrap());
                    let max = f64::from((1u32 << bits) - 1);
                    let one = f64::from(1u32 << (bits - 8));
                    for _ in 0..4000 {
                        let [y, u, v] = std::array::from_fn(|_| random.sample(bits));
                        let middle = 1u16 << (bits - 1);
                        let mut uv = [0; 2];
                        blend([&[u], &[u]], [&[v], &[v]], [3, 1], middle, &mut uv);
                        let mut px = [0; 3];
                        look.row(&[y], &uv, &mut px);
                        let centred = |c: u16| f64::from(c) - f64::from(middle);
                        let (y, u, v) = if full {
                            (f64::from(y), centred(u), centred(v))
                        } else {
                            ((f64::from(y) - 16.0 * one) * max / (219.0 * one), centred(u) * max / (224.0 * one), centred(v) * max / (224.0 * one))
                        };
                        let exact = if code == 8 {
                            [y - u + v, y + u, y - u - v]
                        } else {
                            let (kr, kb) = if code == 12 { from_primaries(primaries) } else { kr_kb(code as u8).unwrap() };
                            let (r, b) = (y + 2.0 * (1.0 - kr) * v, y + 2.0 * (1.0 - kb) * u);
                            [r, (y - kr * r - kb * b) / (1.0 - kr - kb), b]
                        };
                        for (got, e) in px.into_iter().zip(exact) {
                            let at = |e: f64| (e.round().clamp(0.0, max) as u32 >> (bits - 8)) as u8;
                            let near = 0.03 * one.max(1.0);
                            assert!(
                                got == at(e) || got == at(e - near) || got == at(e + near),
                                "matrix {code} full {full} {bits} bits: {got} for {}",
                                e / one
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn what_is_no_matrix_is_refused() {
        for code in [0, 2, 3, 10, 11, 13, 14, 15, 16, 17, 300] {
            assert_eq!(Matrix::new(code, 1, true, 8), None, "{code}");
        }
    }

    fn same_at_every_level<T: Sample + Default>(bits: u8, make: fn(u16) -> T) {
        let level = dfv_core::api::cpu_level();
        let mut random = Random(12345);
        for (code, primaries) in MATRICES {
            for loc in [None, Some(0), Some(1), Some(2)] {
                for w in (0..70usize).chain([511, 512, 1001]) {
                    let siting = Siting::new(loc.unwrap_or(1)).unwrap();
                    let look = Look::new(Matrix::new(code, primaries, w % 2 == 0, bits).unwrap(), loc.is_some(), &siting);
                    let n = if loc.is_some() { w.div_ceil(2) + 2 } else { w };
                    let mut plane = |n: usize| -> Vec<T> { (0..n).map(|_| make(random.sample(bits))).collect() };
                    let y = plane(w);
                    let [ua, ub, va, vb] = std::array::from_fn(|_| plane(n));
                    let ((_, wa), (_, wb)) = siting.rows(w);
                    let mut uv = vec![0; 2 * n];
                    blend([&ua, &ub], [&va, &vb], [wa, wb], 1 << (bits - 1), &mut uv);
                    for (i, uv) in uv.chunks_exact(2).enumerate() {
                        let mix = |a: T, b: T| i32::from(a.number()) * i32::from(wa) + i32::from(b.number()) * i32::from(wb) - (4 << (bits - 1));
                        assert_eq!((i32::from(uv[0]), i32::from(uv[1])), (mix(ua[i], ub[i]), mix(va[i], vb[i])));
                    }
                    let mut plain = vec![7u8; 3 * w + 2];
                    look.row_at(1, &y, &uv, &mut plain);
                    assert_eq!(plain[3 * w..], [7, 7], "nothing past the row");
                    for l in 2..=level {
                        let mut got = vec![7u8; 3 * w + 2];
                        look.row_at(l, &y, &uv, &mut got);
                        assert!(got == plain, "level {l}, matrix {code}, {bits} bits, {loc:?}, {w} pixels");
                    }
                }
            }
        }
    }

    #[test]
    fn every_cpu_level_gives_the_same_pixels() {
        same_at_every_level::<u8>(8, |v| v as u8);
        same_at_every_level::<u16>(10, |v| v);
        same_at_every_level::<u16>(12, |v| v);
    }

    #[test]
    fn samples_that_stand_alone() {
        assert_eq!(levels(8, true), (0..=255).collect::<Vec<u8>>());
        assert_eq!(levels(10, true), (0..1024).map(|v| (v >> 2) as u8).collect::<Vec<u8>>());
        for bits in [8, 10, 12] {
            // As a grey through a matrix.
            let look = Look::new(Matrix::new(1, 1, false, bits).unwrap(), false, &Siting::new(1).unwrap());
            for (v, want) in levels(bits, false).into_iter().enumerate() {
                let mut px = [0; 3];
                look.row(&[v as u16], &[0; 2], &mut px);
                assert!(px[0] == px[1] && px[1] == px[2] && px[0].abs_diff(want) <= u8::from(bits > 8), "{bits} bits, {v}: {px:?} for {want}");
            }
            let l = levels(bits, false);
            assert_eq!((l[0], l[16 << (bits - 8)], l[235 << (bits - 8)], l[(1 << bits) - 1]), (0, 0, 255, 255));
        }
    }

    #[test]
    fn reversible_colours_come_back_whole() {
        // H.273 equations 60 to 63, forwards.
        for r in (0..=255).step_by(5) {
            for g in (0..=255).step_by(5) {
                for b in (0..=255).step_by(5) {
                    let co = r - b;
                    let t = b + (co >> 1);
                    let cg = g - t;
                    let y = t + (cg >> 1);
                    assert_eq!(reversible(y as u16, (cg + 512) as u16, (co + 512) as u16, 10), [r as u8, g as u8, b as u8]);
                }
            }
        }
    }

    #[test]
    fn transparency_shows_the_page() {
        let laid = |mut px: [u8; 3], a, p| {
            on_page(&mut px, a, p);
            px
        };
        assert_eq!(laid([10, 20, 30], 255, false), [10, 20, 30]);
        assert_eq!(laid([10, 20, 30], 0, false), [255; 3]);
        assert_eq!(laid([0, 100, 255], 51, false), [204, 224, 255]);
        assert_eq!(laid([0, 20, 51], 51, true), [204, 224, 255]);
        assert_eq!(laid([200, 200, 200], 51, true), [255; 3], "brighter than its alpha");
    }
}
