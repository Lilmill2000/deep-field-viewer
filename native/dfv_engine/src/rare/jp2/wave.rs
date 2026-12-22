//! The wavelets of JPEG 2000 backwards (T.800, annex F): from the bands of a
//! tile's component to its rows.
//!
//! A band's coefficients are kept as whole numbers of 16 bits wherever they
//! fit (every 8-bit picture), a quarter of the memory OpenJPEG takes with
//! what it has in two places. The last step up, three quarters of the work,
//! keeps nothing: [`Rows`] gives the picture's rows one after the other out of
//! a handful of rows, so that they go from the cache into the frame.

use std::ops::Range;

use crate::clib::openjpeg::Band;

/// The coefficients of a band: its code blocks one after the other, each in
/// a cell of its own, so that threads can fill them at the same time.
pub struct Cells {
    pub band: Band,
    /// Of a cell, in coefficients: what a block has at most.
    pub cell_w: usize,
    pub cell_h: usize,
    /// Cells in a row, and rows of them.
    pub across: usize,
    pub down: usize,
    pub store: Store,
}

/// Coefficients of 16 or of 32 bits; for the 9/7 wavelet twice the number of
/// steps. Empty: all are 0.
pub enum Store {
    Small(Vec<i16>),
    Large(Vec<i32>),
}

/// Memory that is always left, for whatever Rust allocates without asking
/// and for the rest of the program.
pub const SPARE: usize = 64 << 20;

/// Zeroes the system provides as they are touched; None when it has no room.
pub fn zeroes<T: Plain>(n: usize) -> Option<Vec<T>> {
    if n == 0 {
        return Some(Vec::new());
    }
    let layout = std::alloc::Layout::array::<T>(n).ok()?;
    if layout.size() >= 1 << 20 && !crate::sys::room_for(layout.size(), SPARE) {
        return None;
    }
    // SAFETY: the size is not 0; the memory is the global allocator's, `n`
    // numbers for which all bits 0 is a value (`Plain`), and the vector's own.
    unsafe {
        let p = std::alloc::alloc_zeroed(layout) as *mut T;
        (!p.is_null()).then(|| Vec::from_raw_parts(p, n, n))
    }
}

/// # Safety
/// All bits 0 must be a value of the type.
pub unsafe trait Plain: Copy + Default + Send + Sync + 'static {}
// SAFETY: 0.
unsafe impl Plain for u8 {}
// SAFETY: 0.
unsafe impl Plain for u16 {}
// SAFETY: 0.
unsafe impl Plain for i16 {}
// SAFETY: 0.
unsafe impl Plain for i32 {}
// SAFETY: 0.0.
unsafe impl Plain for f32 {}
// SAFETY: 0.0.
unsafe impl Plain for f64 {}

impl Cells {
    /// The cells of `band`, without room for coefficients yet.
    pub fn new(band: Band) -> Cells {
        let (w, h) = ((band.x1 - band.x0).max(0) as usize, (band.y1 - band.y0).max(0) as usize);
        let count = |from: i32, to: i32, exponent: u32| if to > from { ((to - 1 >> exponent) - (from >> exponent) + 1) as usize } else { 0 };
        Cells {
            band,
            cell_w: w.min(1 << band.block_w),
            cell_h: h.min(1 << band.block_h),
            across: count(band.x0, band.x1, band.block_w),
            down: count(band.y0, band.y1, band.block_h),
            store: Store::Small(Vec::new()),
        }
    }

    pub fn len(&self) -> usize {
        self.across * self.down * self.cell_w * self.cell_h
    }

    /// The cell that a block at (`x`, `y`) of size `w` x `h` fills; None when
    /// it doesn't lie where a block of the band can.
    pub fn cell(&self, x: i32, y: i32, w: usize, h: usize) -> Option<usize> {
        let b = &self.band;
        let inside = x >= b.x0 && y >= b.y0 && x as i64 + w as i64 <= b.x1 as i64 && y as i64 + h as i64 <= b.y1 as i64;
        let (cx, cy) = ((x >> b.block_w) - (b.x0 >> b.block_w), (y >> b.block_h) - (b.y0 >> b.block_h));
        let begins = x == b.x0.max(x >> b.block_w << b.block_w) && y == b.y0.max(y >> b.block_h << b.block_h);
        (inside && begins && w <= self.cell_w && h <= self.cell_h).then(|| cy as usize * self.across + cx as usize)
    }

    /// Row `row` of the band, from its left edge, as `(numbers, how many)`:
    /// where they begin in the store, cell after cell.
    #[inline(always)]
    fn pieces(&self, row: usize) -> impl Iterator<Item = Range<usize>> + '_ {
        let b = &self.band;
        let y = b.y0 + row as i32;
        let line = (y >> b.block_h) - (b.y0 >> b.block_h);
        let top = b.y0.max(y >> b.block_h << b.block_h);
        let area = self.cell_w * self.cell_h;
        let first = line as usize * self.across * area + (y - top) as usize * self.cell_w;
        let mut x = b.x0;
        (0..self.across).map(move |cell| {
            let end = b.x1.min((x >> b.block_w) + 1 << b.block_w);
            let at = first + cell * area;
            let piece = at..at + (end - x) as usize;
            x = end;
            piece
        })
    }
}

impl Cells {
    /// `read(at, coefficients)` for the pieces of a row. Those of the next one
    /// are asked for: they lie in so many places, one in each cell, that the
    /// processor doesn't see by itself what comes next.
    #[inline(always)]
    fn each<T>(&self, v: &[T], row: usize, mut read: impl FnMut(usize, &[T])) {
        let mut at = 0;
        let more = (self.band.y0 + (row as i32) < self.band.y1 - 1) as usize;
        for (piece, next) in self.pieces(row).zip(self.pieces(row + more)) {
            #[cfg(target_arch = "x86_64")]
            for line in v[next].chunks(64 / size_of::<T>()) {
                use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
                // SAFETY: only a hint, and of memory that is there.
                unsafe { _mm_prefetch(line.as_ptr().cast(), _MM_HINT_T0) };
            }
            #[cfg(not(target_arch = "x86_64"))]
            let _ = next;
            let from = &v[piece];
            read(at, from);
            at += from.len();
        }
    }
}

/// One of the wavelets, in the numbers it is worked out in.
pub trait Wavelet: 'static {
    type Value: Plain;
    /// How many rows below the even row a [`down`](Wavelet::down) is given
    /// lies the even row it completes.
    const LAG: i64;
    /// The coefficients of `cells`' row `row` into `out`.
    fn take(cells: &Cells, row: usize, out: &mut [Self::Value]);
    /// A row (or a column) of one sample that is a high one.
    fn lone(high: Self::Value) -> Self::Value;
    /// The low and the high half of a row, backwards; `odd`: it begins with a high one.
    fn across(low: &mut [Self::Value], high: &mut [Self::Value], odd: bool);
    /// An odd row, made what [`down`](Wavelet::down) keeps of the one above.
    fn keep(_odd: &mut [Self::Value]) {}
    /// Two rows further down, an even and an odd one as [`across`](Wavelet::across)
    /// left them; gives an odd row and the even row below it.
    fn down(
        kept: &mut [Vec<Self::Value>; 4],
        even: &[Self::Value],
        odd: &[Self::Value],
        odd_done: &mut [Self::Value],
        even_done: &mut [Self::Value],
    );
}

/// `target[k] = f(target[k], source[k + shift - 1], source[k + shift])`,
/// where the ends are mirrored: beyond them the last one counts again.
#[inline(always)]
fn lift<T: Copy>(target: &mut [T], source: &[T], shift: usize, f: impl Fn(T, T, T) -> T) {
    let (n, m) = (target.len(), source.len());
    if m == 0 {
        return;
    }
    let (from, to) = ((1 - shift).min(n), n.min(m - shift.min(m)));
    let end = |k: usize| f(target[k], source[(k + shift).saturating_sub(1).min(m - 1)], source[(k + shift).min(m - 1)]);
    let first = (from > 0).then(|| end(0));
    let last = (to < n && n > from).then(|| end(n - 1));
    if from < to {
        let (a, b) = (&source[from + shift - 1..to + shift - 1], &source[from + shift..to + shift]);
        for ((t, a), b) in target[from..to].iter_mut().zip(a).zip(b) {
            *t = f(*t, *a, *b);
        }
    }
    if let Some(v) = first {
        target[0] = v;
    }
    if let Some(v) = last {
        target[n - 1] = v;
    }
}

/// The 5/3 wavelet, exact.
pub struct Exact<T>(std::marker::PhantomData<T>);

macro_rules! exact {
    ($t:ty, $store:ident) => {
        impl Exact<$t> {
            #[inline(always)]
            fn low(v: $t, a: $t, b: $t) -> $t {
                v.wrapping_sub(a.wrapping_add(b).wrapping_add(2) >> 2)
            }

            #[inline(always)]
            fn high(v: $t, a: $t, b: $t) -> $t {
                v.wrapping_add(a.wrapping_add(b) >> 1)
            }
        }

        impl Wavelet for Exact<$t> {
            type Value = $t;
            const LAG: i64 = 0;

            #[inline(always)]
            fn take(cells: &Cells, row: usize, out: &mut [$t]) {
                match &cells.store {
                    Store::$store(v) if !v.is_empty() => {
                        cells.each(v, row, |at, from| out[at..at + from.len()].copy_from_slice(from));
                    }
                    _ => out.fill(0),
                }
            }

            fn lone(high: $t) -> $t {
                high / 2
            }

            #[inline(always)]
            fn across(low: &mut [$t], high: &mut [$t], odd: bool) {
                lift(low, high, odd as usize, Self::low);
                lift(high, low, !odd as usize, Self::high);
            }

            // kept: the odd row above, and the even row done above it.
            #[inline(always)]
            fn down(kept: &mut [Vec<$t>; 4], even: &[$t], odd: &[$t], odd_done: &mut [$t], even_done: &mut [$t]) {
                // (Rows as arguments: so the compiler knows that they are apart.)
                #[inline(always)]
                fn rows(odd_above: &mut [$t], even_above: &mut [$t], even: &[$t], odd: &[$t], odd_done: &mut [$t], even_done: &mut [$t]) {
                    let n = even.len();
                    let (odd_above, even_above) = (&mut odd_above[..n], &mut even_above[..n]);
                    let (odd, odd_done, even_done) = (&odd[..n], &mut odd_done[..n], &mut even_done[..n]);
                    for x in 0..n {
                        let s = Exact::<$t>::low(even[x], odd_above[x], odd[x]);
                        odd_done[x] = Exact::<$t>::high(odd_above[x], even_above[x], s);
                        even_done[x] = s;
                        (odd_above[x], even_above[x]) = (odd[x], s);
                    }
                }
                let [odd_above, even_above, ..] = kept;
                rows(odd_above, even_above, even, odd, odd_done, even_done);
            }
        }
    };
}

exact!(i16, Small);
exact!(i32, Large);

/// The 9/7 wavelet.
pub struct Smooth;

/// Table F.4, and what the low and the high ones are scaled by (the high
/// ones' own gain of 2 is not in the bands' steps, as OpenJPEG gives them).
const ALPHA: f32 = -1.586_134_3;
const BETA: f32 = -0.052_980_12;
const GAMMA: f32 = 0.882_911_1;
const DELTA: f32 = 0.443_506_85;
const LOW: f32 = 1.230_174_1;
const HIGH: f32 = 1.625_732_4;

#[inline(always)]
fn less(by: f32) -> impl Fn(f32, f32, f32) -> f32 {
    move |v, a, b| v - by * (a + b)
}

impl Wavelet for Smooth {
    type Value = f32;
    const LAG: i64 = 2;

    #[inline(always)]
    fn take(cells: &Cells, row: usize, out: &mut [f32]) {
        let step = cells.band.step * 0.5;
        match &cells.store {
            Store::Small(v) if !v.is_empty() => {
                cells.each(v, row, |at, from| out[at..].iter_mut().zip(from).for_each(|(o, &c)| *o = c as f32 * step));
            }
            Store::Large(v) if !v.is_empty() => {
                cells.each(v, row, |at, from| out[at..].iter_mut().zip(from).for_each(|(o, &c)| *o = c as f32 * step));
            }
            _ => out.fill(0.0),
        }
    }

    fn lone(high: f32) -> f32 {
        high
    }

    #[inline(always)]
    fn across(low: &mut [f32], high: &mut [f32], odd: bool) {
        low.iter_mut().for_each(|v| *v *= LOW);
        high.iter_mut().for_each(|v| *v *= HIGH);
        let (to_low, to_high) = (odd as usize, !odd as usize);
        lift(low, high, to_low, less(DELTA));
        lift(high, low, to_high, less(GAMMA));
        lift(low, high, to_low, less(BETA));
        lift(high, low, to_high, less(ALPHA));
    }

    fn keep(odd: &mut [f32]) {
        odd.iter_mut().for_each(|v| *v *= HIGH);
    }

    // kept: the odd row above; above that the even row after its first step,
    // the odd row after its, and the even row done.
    #[inline(always)]
    fn down(kept: &mut [Vec<f32>; 4], even: &[f32], odd: &[f32], odd_done: &mut [f32], even_done: &mut [f32]) {
        #[allow(clippy::too_many_arguments)]
        #[inline(always)]
        fn rows(r: &mut [f32], e1: &mut [f32], o1: &mut [f32], e2: &mut [f32], even: &[f32], odd: &[f32], odd_done: &mut [f32], even_done: &mut [f32]) {
            let n = even.len();
            let (r, e1, o1, e2) = (&mut r[..n], &mut e1[..n], &mut o1[..n], &mut e2[..n]);
            let (odd, odd_done, even_done) = (&odd[..n], &mut odd_done[..n], &mut even_done[..n]);
            for x in 0..n {
                let below = odd[x] * HIGH;
                let a = less(DELTA)(even[x] * LOW, r[x], below);
                let b = less(GAMMA)(r[x], e1[x], a);
                let c = less(BETA)(e1[x], o1[x], b);
                odd_done[x] = less(ALPHA)(o1[x], e2[x], c);
                even_done[x] = c;
                (r[x], e1[x], o1[x], e2[x]) = (below, a, b, c);
            }
        }
        let [r, e1, o1, e2] = kept;
        rows(r, e1, o1, e2, even, odd, odd_done, even_done);
    }
}

/// A resolution of a tile's component, put together from the one below it
/// and three bands.
pub struct Level<'a, W: Wavelet> {
    /// Its corners on the component's grid of this resolution.
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    /// The resolution below, its rows packed.
    pub below: &'a [W::Value],
    /// HL, LH and HH.
    pub bands: &'a [Cells],
}

impl<W: Wavelet> Level<'_, W> {
    pub fn width(&self) -> usize {
        (self.x1 - self.x0).max(0) as usize
    }

    /// The row at `y` (anywhere: beyond the ends the rows are mirrored) with
    /// its two halves put together, `y`'s own neighbours not yet.
    #[inline(always)]
    fn line(&self, y: i64, halves: &mut [W::Value], out: &mut [W::Value]) {
        let (y0, y1) = (self.y0 as i64, self.y1 as i64);
        let turn = (2 * (y1 - y0 - 1)).max(1);
        let from = (y - y0).rem_euclid(turn);
        let y = y0 + from.min(turn - from).min(y1 - y0 - 1);
        let w = self.width();
        let odd = self.x0 & 1 != 0;
        let low_w = ((self.x1 + 1 >> 1) - (self.x0 + 1 >> 1)) as usize;
        let (low, high) = halves[..w].split_at_mut(low_w);
        if y & 1 == 0 {
            let row = ((y >> 1) - (y0 + 1 >> 1)) as usize;
            low.copy_from_slice(&self.below[row * low_w..(row + 1) * low_w]);
            W::take(&self.bands[0], row, high);
        } else {
            let row = ((y >> 1) - (y0 >> 1)) as usize;
            W::take(&self.bands[1], row, low);
            W::take(&self.bands[2], row, high);
        }
        if w == 1 {
            out[0] = if odd { W::lone(high[0]) } else { low[0] };
            return;
        }
        W::across(low, high, odd);
        let (first, second) = if odd { (&*high, &*low) } else { (&*low, &*high) };
        for (o, (a, b)) in out.as_chunks_mut::<2>().0.iter_mut().zip(first.iter().zip(second)) {
            *o = [*a, *b];
        }
        if w % 2 == 1 {
            out[w - 1] = first[w / 2];
        }
    }
}

/// The rows of a [`Level`] from the top one asked for on.
pub struct Rows<'a, W: Wavelet> {
    level: Level<'a, W>,
    /// The row given next.
    y: i64,
    /// The even row that is read next.
    next: i64,
    /// The even row that lies in `done`; the odd one above it is there too.
    held: i64,
    done: [Vec<W::Value>; 2],
    kept: [Vec<W::Value>; 4],
    read: [Vec<W::Value>; 2],
    halves: Vec<W::Value>,
}

impl<'a, W: Wavelet> Rows<'a, W> {
    /// From row `from` of the level on, counted from its top; None when there
    /// is no room for a few rows.
    pub fn new(level: Level<'a, W>, from: usize) -> Option<Rows<'a, W>> {
        let w = level.width();
        let y = level.y0 as i64 + from as i64;
        let row = || zeroes::<W::Value>(w);
        let mut rows = Rows {
            y,
            // (An odd row needs the even one above it.)
            next: (y & !1) - W::LAG,
            held: i64::MIN,
            done: [row()?, row()?],
            kept: [row()?, row()?, row()?, row()?],
            read: [row()?, row()?],
            halves: row()?,
            level,
        };
        if rows.level.y1 - rows.level.y0 > 1 {
            // The first step needs the odd row above.
            let above = rows.next - 1;
            rows.level.line(above, &mut rows.halves, &mut rows.kept[0]);
            W::keep(&mut rows.kept[0]);
        }
        Some(rows)
    }

    /// The next row. (There must be one.)
    pub fn next_row(&mut self) -> &[W::Value] {
        let y = self.y;
        self.y += 1;
        #[cfg(target_arch = "x86_64")]
        if dfv_core::api::cpu_level() >= 3 {
            // SAFETY: the CPU has AVX2.
            unsafe { self.reach_avx2(y) };
            return self.reached(y);
        }
        self.reach(y);
        self.reached(y)
    }

    /// `reach`, compiled for AVX2.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn reach_avx2(&mut self, y: i64) {
        self.reach(y)
    }

    /// Row `y`, once [`reach`](Rows::reach) has been there.
    fn reached(&self, y: i64) -> &[W::Value] {
        &self.done[(self.held == y) as usize]
    }

    /// Works out rows until row `y` is done.
    #[inline(always)]
    fn reach(&mut self, y: i64) {
        let (y0, y1) = (self.level.y0 as i64, self.level.y1 as i64);
        if y1 - y0 == 1 {
            self.level.line(y0, &mut self.halves, &mut self.done[0]);
            if y0 & 1 != 0 {
                self.done[0].iter_mut().for_each(|v| *v = W::lone(*v));
            }
            return;
        }
        while self.held < y {
            let [even, odd] = &mut self.read;
            self.level.line(self.next, &mut self.halves, even);
            self.level.line(self.next + 1, &mut self.halves, odd);
            let [odd_done, even_done] = &mut self.done;
            W::down(&mut self.kept, even, odd, odd_done, even_done);
            self.held = self.next - W::LAG;
            self.next += 2;
        }
    }
}
