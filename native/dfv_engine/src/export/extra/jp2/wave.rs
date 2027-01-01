//! The wavelets of JPEG 2000 forwards (T.800, annex F) and the colour
//! transforms before them (annex G), a region of the picture at a time: what
//! a region's coefficients take from beyond its edges is worked out with it,
//! so that no region waits for another of the same level.

use super::block::Encoder;
use crate::export::tiff::Shape;
use crate::rare::jp2::wave::{zeroes, Plain};

/// A region's size, in samples of the level it is cut from: 4 code blocks
/// beside each other in every band, and one below.
pub const REGION_W: usize = 512;
pub const REGION_H: usize = 128;
/// Samples needed beyond its edges (the 9/7 wavelet's 4; an even number).
pub const MARGIN: usize = 4;
/// Rows of a region lie so far apart.
const STRIDE: usize = REGION_W + 2 * MARGIN + 8;
/// A band of a region; its rows lie as far apart as they are long at most.
pub const BAND_W: usize = REGION_W / 2;
pub const BAND_H: usize = REGION_H / 2;

/// What the components are made of the pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum How {
    /// Three, mixed: brightness and two differences of colours.
    Mixed,
    /// Red, green and blue.
    Apart,
    /// One: the opacity.
    Cover,
}

/// One of the wavelets, in the numbers it is worked out in.
pub trait Wavelet: Send + Sync + 'static {
    type Value: Plain;
    /// The components of a row of pixels, without their middle value.
    fn colours(px: &[u8], shape: Shape, how: How, out: [&mut [Self::Value]; 3]);
    /// Rows `STRIDE` apart, the first an even one, made their low and high
    /// halves, each where it was.
    fn down(rows: &mut [Self::Value], count: usize, width: usize);
    /// The same for a row that is split in its even and its odd samples; the
    /// ends, less than `MARGIN / 2` samples, are left undone.
    fn across(low: &mut [Self::Value], high: &mut [Self::Value]);
    /// Hands a block to the encoder.
    fn block(encoder: &mut Encoder, from: &[Self::Value], w: usize, h: usize, scale: f32) -> u32;
}

/// `rows[at]` with the rows above and below it.
#[inline(always)]
fn three<T>(rows: &mut [T], at: usize, width: usize) -> (&[T], &mut [T], &[T]) {
    let (above, rest) = rows.split_at_mut(at * STRIDE);
    let (own, below) = rest.split_at_mut(STRIDE);
    (&above[above.len() - STRIDE..][..width], &mut own[..width], &below[..width])
}

/// `row[k] = f(row[k], above[k], below[k])` for row `at`.
#[inline(always)]
fn step<T: Copy>(rows: &mut [T], at: usize, width: usize, f: impl Fn(T, T, T) -> T) {
    let (above, own, below) = three(rows, at, width);
    for ((v, a), b) in own.iter_mut().zip(above).zip(below) {
        *v = f(*v, *a, *b);
    }
}

/// `to[k] = f(to[k], from[k], from[k + 1])`
#[inline(always)]
fn lift<T: Copy>(to: &mut [T], from: &[T], f: impl Fn(T, T, T) -> T) {
    let n = from.len() - 1;
    for ((v, a), b) in to[..n].iter_mut().zip(&from[..n]).zip(&from[1..]) {
        *v = f(*v, *a, *b);
    }
}

/// The whole numbers of the 5/3 wavelet. (Mixed colours have a bit more than
/// the picture, and no band's numbers are more than 4 times as large as they
/// are: `i16` for 8 bits, `i32` for 16.)
pub trait Whole: Plain {
    /// For 16 bits.
    const DEEP: bool;
    fn high(v: Self, a: Self, b: Self) -> Self;
    fn low(v: Self, a: Self, b: Self) -> Self;
    fn mixed(rgb: [Self; 3]) -> [Self; 3];
    fn apart(v: Self) -> Self;
    fn of(v: u16) -> Self;
    fn size(self) -> u32;
    fn minus(self) -> bool;
}

macro_rules! whole {
    ($t:ty, $deep:literal, $middle:literal) => {
        impl Whole for $t {
            const DEEP: bool = $deep;

            #[inline(always)]
            fn high(v: $t, a: $t, b: $t) -> $t {
                v.wrapping_sub(a.wrapping_add(b) >> 1)
            }

            #[inline(always)]
            fn low(v: $t, a: $t, b: $t) -> $t {
                v.wrapping_add(a.wrapping_add(b).wrapping_add(2) >> 2)
            }

            #[inline(always)]
            fn mixed([r, g, b]: [$t; 3]) -> [$t; 3] {
                [(r + 2 * g + b >> 2) - $middle, b - g, r - g]
            }

            #[inline(always)]
            fn apart(v: $t) -> $t {
                v - $middle
            }

            #[inline(always)]
            fn of(v: u16) -> $t {
                v as $t
            }

            #[inline(always)]
            fn size(self) -> u32 {
                self.unsigned_abs() as u32
            }

            #[inline(always)]
            fn minus(self) -> bool {
                self < 0
            }
        }
    };
}

whole!(i16, false, 128);
whole!(i32, true, 32768);

/// The 5/3 wavelet, exact.
pub struct Exact<T>(std::marker::PhantomData<T>);

/// A row of pixels of `SIZE` bytes; `read` gives a pixel's sample.
#[inline(always)]
fn whole<T: Whole, const SIZE: usize>(px: &[u8], how: How, [x, y, z]: [&mut [T]; 3], read: impl Fn(&[u8; SIZE], usize) -> T) {
    let px = px.as_chunks::<SIZE>().0.iter();
    match how {
        How::Mixed => {
            for (((p, x), y), z) in px.zip(x).zip(y).zip(z) {
                [*x, *y, *z] = T::mixed([read(p, 0), read(p, 1), read(p, 2)]);
            }
        }
        How::Apart => {
            for (((p, x), y), z) in px.zip(x).zip(y).zip(z) {
                [*x, *y, *z] = [T::apart(read(p, 0)), T::apart(read(p, 1)), T::apart(read(p, 2))];
            }
        }
        How::Cover => px.zip(x).for_each(|(p, x)| *x = T::apart(read(p, 3))),
    }
}

#[inline(always)]
pub fn sample16(p: &[u8], c: usize) -> u16 {
    u16::from_ne_bytes([p[2 * c], p[2 * c + 1]])
}

impl<T: Whole> Wavelet for Exact<T> {
    type Value = T;

    #[inline(always)]
    fn colours(px: &[u8], shape: Shape, how: How, out: [&mut [T]; 3]) {
        match (T::DEEP, shape.channels) {
            (false, 3) => whole::<T, 3>(px, how, out, |p, c| T::of(p[c] as u16)),
            (false, _) => whole::<T, 4>(px, how, out, |p, c| T::of(p[c] as u16)),
            (true, 3) => whole::<T, 6>(px, how, out, |p, c| T::of(sample16(p, c))),
            (true, _) => whole::<T, 8>(px, how, out, |p, c| T::of(sample16(p, c))),
        }
    }

    #[inline(always)]
    fn down(rows: &mut [T], count: usize, width: usize) {
        for y in (1..count - 1).step_by(2) {
            step(rows, y, width, T::high);
            if y > 1 {
                step(rows, y - 1, width, T::low);
            }
        }
    }

    #[inline(always)]
    fn across(lows: &mut [T], highs: &mut [T]) {
        lift(highs, lows, T::high);
        lift(&mut lows[1..], highs, T::low);
    }

    #[inline(always)]
    fn block(encoder: &mut Encoder, from: &[T], w: usize, h: usize, _: f32) -> u32 {
        encoder.take_exact(from, BAND_W, w, h)
    }
}

/// The 9/7 wavelet.
pub struct Smooth;

/// Table F.4.
const ALPHA: f32 = -1.586_134_3;
const BETA: f32 = -0.052_980_12;
const GAMMA: f32 = 0.882_911_1;
const DELTA: f32 = 0.443_506_85;
const K: f32 = 1.230_174_1;

#[inline(always)]
fn more(by: f32) -> impl Fn(f32, f32, f32) -> f32 {
    move |v, a, b| v + by * (a + b)
}

/// The mixed colours of a row of pixels of `SIZE` bytes, in levels of 8 bits.
#[inline(always)]
fn floats<const SIZE: usize>(px: &[u8], [y, u, v]: [&mut [f32]; 3], read: impl Fn(&[u8; SIZE], usize) -> f32) {
    for (((p, y), u), v) in px.as_chunks::<SIZE>().0.iter().zip(y).zip(u).zip(v) {
        let (r, g, b) = (read(p, 0), read(p, 1), read(p, 2));
        // (Equation G-9, as OpenJPEG has it.)
        *y = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
        *u = -0.16875 * r - 0.331_260 * g + 0.5 * b;
        *v = 0.5 * r - 0.41869 * g - 0.08131 * b;
    }
}

impl Wavelet for Smooth {
    type Value = f32;

    // (16 bits are counted in 8 bits' levels too, 256 of theirs to each: so are
    // the quantiser's steps, which the file gives as parts of the whole range.)
    #[inline(always)]
    fn colours(px: &[u8], shape: Shape, _: How, out: [&mut [f32]; 3]) {
        match shape.size() {
            3 => floats::<3>(px, out, |p, c| p[c] as i32 as f32),
            4 => floats::<4>(px, out, |p, c| p[c] as i32 as f32),
            6 => floats::<6>(px, out, |p, c| sample16(p, c) as i32 as f32 / 256.0),
            _ => floats::<8>(px, out, |p, c| sample16(p, c) as i32 as f32 / 256.0),
        }
    }

    // (The halves are scaled by `across` and by the quantiser, once for both ways.)
    #[inline(always)]
    fn down(rows: &mut [f32], count: usize, width: usize) {
        for y in (1..count + 3).step_by(2) {
            for (back, by) in [ALPHA, BETA, GAMMA, DELTA].into_iter().enumerate() {
                // (Each step needs the rows around it to have had the one before.)
                if y > 2 * back && y - back < count - 1 {
                    step(rows, y - back, width, more(by));
                }
            }
        }
    }

    #[inline(always)]
    fn across(lows: &mut [f32], highs: &mut [f32]) {
        lift(highs, lows, more(ALPHA));
        lift(&mut lows[1..], highs, more(BETA));
        lift(highs, lows, more(GAMMA));
        lift(&mut lows[1..], highs, more(DELTA));
    }

    #[inline(always)]
    fn block(encoder: &mut Encoder, from: &[f32], w: usize, h: usize, scale: f32) -> u32 {
        encoder.take_smooth(from, BAND_W, w, h, scale)
    }
}

/// What the 9/7 wavelet's bands still have to be multiplied by: LL, HL, LH
/// and HH, where the step into which they are cut is one of OpenJPEG's (the
/// high ones' own gain of 2 is not in it).
pub const SCALES: [f32; 4] = [1.0 / (K * K), 0.5, 0.5, K * K / 4.0];

/// Where a sample beyond the edges is taken from: they are mirrors.
#[inline(always)]
fn mirrored(at: isize, n: usize) -> usize {
    let turn = (2 * n as isize - 2).max(1);
    let at = at.rem_euclid(turn);
    at.min(turn - at) as usize % n
}

/// A part of a level of `whole` = (width, height) samples.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub whole: (usize, usize),
}

/// The samples that a region needs, in rows of `STRIDE`.
pub fn room<T: Plain>() -> Option<Vec<T>> {
    zeroes(STRIDE * (REGION_H + 2 * MARGIN))
}

impl Region {
    /// Fills `rows` (of as many components as `N`) with the region and the
    /// margins around it. `read` is asked for the samples of a row from a
    /// column on, for slices of every component.
    #[inline(always)]
    pub fn fill<T: Plain, const N: usize>(&self, rows: [&mut [T]; N], read: impl Fn(usize, usize, [&mut [T]; N])) {
        let (w, h) = self.whole;
        let (from, to) = (self.x.saturating_sub(MARGIN), (self.x + self.w + MARGIN).min(w));
        let start = from + MARGIN - self.x;
        let mut rows = rows.map(|r| r.chunks_exact_mut(STRIDE));
        for j in 0..self.h + 2 * MARGIN {
            let mut own = rows.each_mut().map(|r| r.next().expect("room for a region"));
            let y = mirrored((self.y + j) as isize - MARGIN as isize, h);
            read(y, from, own.each_mut().map(|r| &mut r[start..start + to - from]));
            for row in own {
                for k in (0..start).chain(start + to - from..self.w + 2 * MARGIN) {
                    let x = mirrored((self.x + k) as isize - MARGIN as isize, w);
                    row[k] = row[x + MARGIN - self.x];
                }
            }
        }
    }

    /// Makes the bands of what `fill` left in `rows`: LL, HL, LH and HH, in
    /// rows of `BAND_W`.
    #[inline(always)]
    pub fn split<W: Wavelet>(&self, rows: &mut [W::Value], halves: &mut [W::Value], bands: [&mut [W::Value]; 4]) {
        let width = self.w + 2 * MARGIN;
        W::down(rows, self.h + 2 * MARGIN, width);
        let (lows, highs) = halves[..STRIDE].split_at_mut(STRIDE / 2);
        let (lows, highs) = (&mut lows[..width.div_ceil(2)], &mut highs[..width / 2]);
        let [ll, hl, lh, hh] = bands;
        for y in 0..self.h {
            let row = &rows[(y + MARGIN) * STRIDE..][..width];
            let pairs = row.as_chunks::<2>().0;
            for ((l, h), &[a, b]) in lows.iter_mut().zip(highs.iter_mut()).zip(pairs) {
                (*l, *h) = (a, b);
            }
            if width % 2 == 1 {
                lows[width / 2] = row[width - 1];
            }
            W::across(lows, highs);
            let (low, high) = if y % 2 == 0 { (&mut *ll, &mut *hl) } else { (&mut *lh, &mut *hh) };
            let (n, m) = (self.w.div_ceil(2), self.w / 2);
            low[y / 2 * BAND_W..][..n].copy_from_slice(&lows[MARGIN / 2..][..n]);
            high[y / 2 * BAND_W..][..m].copy_from_slice(&highs[MARGIN / 2..][..m]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clib::openjpeg::Band;
    use crate::rare::jp2::wave as back;

    /// One level split region by region, put together by the reader.
    fn there_and_back<W: Wavelet, B: back::Wavelet<Value = W::Value>>(w: usize, h: usize, low: impl Fn(W::Value) -> W::Value, store: impl Fn(&[W::Value], usize) -> back::Store, sample: impl Fn(u64) -> W::Value) -> (Vec<W::Value>, Vec<W::Value>) {
        let mut dice = (w * 1000 + h) as u64 | 1;
        let from: Vec<W::Value> = (0..w * h)
            .map(|_| {
                dice ^= dice << 13;
                dice ^= dice >> 7;
                dice ^= dice << 17;
                sample(dice >> 30)
            })
            .collect();
        let sizes = [(w.div_ceil(2), h.div_ceil(2)), (w / 2, h.div_ceil(2)), (w.div_ceil(2), h / 2), (w / 2, h / 2)];
        let mut whole = sizes.map(|(w, h)| vec![W::Value::default(); w * h]);
        for y in (0..h).step_by(REGION_H) {
            for x in (0..w).step_by(REGION_W) {
                let region = Region { x, y, w: REGION_W.min(w - x), h: REGION_H.min(h - y), whole: (w, h) };
                let (mut rows, mut halves) = (room().unwrap(), vec![W::Value::default(); STRIDE]);
                region.fill([&mut rows[..]], |y, x, [out]| out.copy_from_slice(&from[y * w + x..][..out.len()]));
                let mut bands = [(); 4].map(|_| vec![W::Value::default(); BAND_W * BAND_H]);
                region.split::<W>(&mut rows, &mut halves, bands.each_mut().map(|b| &mut b[..]));
                for ((to, band), (bw, bh)) in whole.iter_mut().zip(&bands).zip(sizes) {
                    for j in 0..BAND_H.min(bh.saturating_sub(y / 2)) {
                        let n = BAND_W.min(bw - (x / 2).min(bw));
                        to[(y / 2 + j) * bw + (x / 2).min(bw)..][..n].copy_from_slice(&band[j * BAND_W..][..n]);
                    }
                }
            }
        }
        let cells: Vec<back::Cells> = (1..4)
            .map(|o| {
                let band = Band { x1: sizes[o].0 as i32, y1: sizes[o].1 as i32, block_w: 10, block_h: 10, step: 1.0, ..Band::default() };
                let mut cells = back::Cells::new(band);
                cells.store = store(&whole[o], o);
                cells
            })
            .collect();
        let below: Vec<W::Value> = whole[0].iter().map(|&v| low(v)).collect();
        let level = back::Level::<B> { x0: 0, y0: 0, x1: w as i32, y1: h as i32, below: &below, bands: &cells };
        let mut rows = back::Rows::new(level, 0).unwrap();
        (from, (0..h).flat_map(|_| rows.next_row().to_vec()).collect())
    }

    const SIZES: [(usize, usize); 9] = [(1, 1), (1, 9), (9, 1), (2, 2), (3, 5), (8, 7), (512, 128), (515, 131), (1000, 259)];

    #[test]
    fn the_exact_wavelet_comes_back() {
        for (w, h) in SIZES {
            let (from, to) = there_and_back::<Exact<i16>, back::Exact<i16>>(w, h, |v| v, |v, _| back::Store::Small(v.to_vec()), |d| (d % 511) as i16 - 255);
            assert!(from == to, "{w} x {h}");
            let (from, to) = there_and_back::<Exact<i32>, back::Exact<i32>>(w, h, |v| v, |v, _| back::Store::Large(v.to_vec()), |d| (d % 131_071) as i32 - 65_535);
            assert!(from == to, "{w} x {h}, 16 bits");
        }
    }

    #[test]
    fn the_smooth_wavelet_comes_back() {
        for (w, h) in SIZES {
            // (The reader takes twice the number of steps, here of a 4,096th.)
            let store = |v: &[f32], o: usize| back::Store::Large(v.iter().map(|&v| (v * SCALES[o] * 8192.0).round() as i32).collect());
            let (from, to) = there_and_back::<Smooth, Shrunk>(w, h, |v| v * SCALES[0], store, |d| (d % 256) as f32 - 128.0);
            for (a, b) in from.iter().zip(&to) {
                assert!((a - b).abs() < 0.02, "{w} x {h}: {a} is {b}");
            }
        }
    }

    /// The reader's 9/7 wavelet, for an LL band without its scale and steps
    /// of a 4,096th.
    struct Shrunk;

    impl back::Wavelet for Shrunk {
        type Value = f32;
        const LAG: i64 = <back::Smooth as back::Wavelet>::LAG;
        fn take(cells: &back::Cells, row: usize, out: &mut [f32]) {
            back::Smooth::take(cells, row, out);
            out.iter_mut().for_each(|v| *v /= 4096.0);
        }
        fn lone(high: f32) -> f32 {
            back::Smooth::lone(high)
        }
        fn across(low: &mut [f32], high: &mut [f32], odd: bool) {
            back::Smooth::across(low, high, odd);
        }
        fn keep(odd: &mut [f32]) {
            back::Smooth::keep(odd);
        }
        fn down(kept: &mut [Vec<f32>; 4], even: &[f32], odd: &[f32], odd_done: &mut [f32], even_done: &mut [f32]) {
            back::Smooth::down(kept, even, odd, odd_done, even_done);
        }
    }
}
