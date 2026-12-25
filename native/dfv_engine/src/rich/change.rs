//! What a save on the rich road does to a picture between its reader, its
//! resizer and its writer (P6-E5): other samples, white under what can be
//! seen through, see-through corners, a crop. A band of rows at a time, each
//! with a look at `cancel`.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

use super::resize::{to_linear, to_srgb, Sample};
use super::{Picture, Samples};
use crate::error::Error;
use crate::export::geometry::{cos_sin, CropBox};
use crate::work::{run_tasks, workers_for_in};

/// Bytes a task goes through, and those a worker is worth.
const BAND: usize = 1 << 18;
const WORKER: usize = 1 << 20;

/// The part `area` of `from` as a picture of its own, its samples of `bits`
/// bits (as `Picture::blank`'s; whole numbers are clipped and rounded). With
/// opacity if `alpha`, whole where there was none; else on white, as the plain
/// road puts it there (`mix`), but for what is opaque: that isn't changed.
pub(crate) fn brought(from: &Picture, area: [u32; 4], alpha: bool, bits: u8, mix: Mix, threads: usize, cancel: &AtomicI32) -> Result<Picture, Error> {
    from.check("the picture", area)?;
    if from.bits() < 32 && bits == 32 {
        return Err(Error::internal("whole numbers aren't made floats of"));
    }
    let mut to = Picture::blank(area[2], area[3], alpha, bits)?;
    let ([x, y, w, _], c, n) = (area.map(|v| v as usize), from.channels(), 3 + alpha as usize);
    let wide = from.width as usize * c;
    by_rows(&mut to.samples, 0..area[3], w * n, threads, cancel, &|k, mut row| {
        let start = (y + k) * wide + x * c;
        // (Some pixels at a time, as light.)
        let (mut line, mut made) = ([0f32; 4 * SOME], [0f32; 4 * SOME]);
        for x in (0..w).step_by(SOME) {
            let some = SOME.min(w - x);
            let (line, made) = (&mut line[..some * c], &mut made[..some * n]);
            from.samples.light(start + x * c, line);
            match (from.alpha, alpha) {
                (false, true) => made.chunks_exact_mut(4).zip(line.chunks_exact(3)).for_each(|(d, s)| d.copy_from_slice(&[s[0], s[1], s[2], 1.0])),
                (true, false) => made.chunks_exact_mut(3).zip(line.chunks_exact(4)).for_each(|(d, s)| {
                    let a = s[3].clamp(0.0, 1.0);
                    let on = |v: f32| v * a + (1.0 - a);
                    d.copy_from_slice(&[s[0], s[1], s[2]].map(|v| match mix {
                        _ if a == 1.0 => v,
                        Mix::AsItIs => on(v),
                        Mix::AsLight => to_srgb(on(to_linear(v))),
                        Mix::AsShown => to_linear(on(to_srgb(v))),
                    }));
                }),
                _ => made.copy_from_slice(line),
            }
            row.put(x * n, made);
        }
    })?;
    Ok(to)
}

/// In what the page and the colours of a picture are mixed where it is half seen
/// through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mix {
    /// In the samples as they are.
    AsItIs,
    /// The samples are display values: in light.
    AsLight,
    /// The samples are light: in display values.
    AsShown,
}

/// Pixels that are held as light at a time.
const SOME: usize = 256;

/// Whether anything can be seen through in the part `area` of `picture`, which has
/// opacity, and whether any of that only half.
pub(crate) fn seen_through(picture: &mut Picture, area: [u32; 4], threads: usize, cancel: &AtomicI32) -> Result<(bool, bool), Error> {
    let (row, across) = (picture.width as usize * 4, area[0] as usize * 4..(area[0] + area[2]) as usize * 4);
    let (through, half) = (AtomicBool::new(false), AtomicBool::new(false));
    by_rows(&mut picture.samples, area[1]..area[1] + area[3], row, threads, cancel, &|_, row| {
        fn of<T: Sample>(row: &[T]) -> (bool, bool) {
            let opacity = || row.chunks_exact(4).map(|p| p[3].light());
            (opacity().any(|a| a < 1.0), opacity().any(|a| a > 0.0 && a < 1.0))
        }
        // (Then there is nothing left to find out.)
        if half.load(Ordering::Relaxed) {
            return;
        }
        let across = across.clone();
        let (some, between) = match row {
            Row::U8(v) => of(&v[across]),
            Row::U16(v) => of(&v[across]),
            Row::F32(v) => of(&v[across]),
        };
        through.fetch_or(some, Ordering::Relaxed);
        half.fetch_or(between, Ordering::Relaxed);
    })?;
    Ok((through.into_inner(), half.into_inner()))
}

impl Samples {
    /// Samples `at..` as light.
    fn light(&self, at: usize, to: &mut [f32]) {
        let part = at..at + to.len();
        match self {
            Samples::U8(v) => to.iter_mut().zip(&v[part]).for_each(|(d, s)| *d = s.light()),
            Samples::U16(v) => to.iter_mut().zip(&v[part]).for_each(|(d, s)| *d = s.light()),
            Samples::F32(v) => to.iter_mut().zip(&v[part]).for_each(|(d, s)| *d = s.light()),
        }
    }
}

/// Samples that a task changes.
pub(crate) enum Row<'a> {
    U8(&'a mut [u8]),
    U16(&'a mut [u16]),
    F32(&'a mut [f32]),
}

impl<'a> Row<'a> {
    /// Light as samples `at..`.
    fn put(&mut self, at: usize, light: &[f32]) {
        let part = at..at + light.len();
        match self {
            Row::U8(v) => v[part].iter_mut().zip(light).for_each(|(d, s)| *d = u8::of(*s)),
            Row::U16(v) => v[part].iter_mut().zip(light).for_each(|(d, s)| *d = u16::of(*s)),
            Row::F32(v) => v[part].copy_from_slice(light),
        }
    }

    /// As they lie in memory.
    pub fn bytes(self) -> &'a mut [u8] {
        fn of<T>(v: &mut [T]) -> &mut [u8] {
            // SAFETY: the bytes of numbers that have no padding, and may be any.
            unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr().cast(), std::mem::size_of_val(v)) }
        }
        match self {
            Row::U8(v) => v,
            Row::U16(v) => of(v),
            Row::F32(v) => of(v),
        }
    }
}

/// Whether the box `b`, turned by `angle`, reaches outside a `w` x `h` picture.
pub(crate) fn reaches_out(b: CropBox, angle: f64, (w, h): (u32, u32)) -> bool {
    let (ex, ey) = crate::export::geometry::box_extent(b[2], b[3], angle);
    // (By less than can be seen in 8 bits isn't outside.)
    let least = -1.0 / 512.0;
    b[0] - ex < least || b[1] - ey < least || b[0] + ex - w as f64 > -least || b[1] + ey - h as f64 > -least
}

/// Make see-through what lies outside a picture of `size` in `turned`, which is
/// its box `b` turned by `angle` (`resize::turned`), a pixel on the edge by as
/// much of it as does. `turned` is what begins at `at` in that, which is as
/// large as `all`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cut_corners(
    turned: &mut Picture,
    at: (u32, u32),
    all: (u32, u32),
    b: CropBox,
    angle: f64,
    size: (u32, u32),
    threads: usize,
    cancel: &AtomicI32,
) -> Result<(), Error> {
    let [cx, cy, w, _] = b;
    let (cos, sin) = cos_sin(angle);
    let scale = all.0 as f64 / w;
    let (sw, sh) = (size.0 as f64, size.1 as f64);
    let (half_w, half_h) = (all.0 as f64 / 2.0 - at.0 as f64, all.1 as f64 / 2.0 - at.1 as f64);
    // How far inside the picture the middle of a pixel lies, in its pixels.
    let inside = |x: f64, y: f64| {
        let (x, y) = ((x + 0.5 - half_w) / scale, (y + 0.5 - half_h) / scale);
        let (x, y) = (cx + x * cos - y * sin, cy + x * sin + y * cos);
        x.min(sw - x).min(y).min(sh - y) * scale
    };
    let wide = turned.width as usize;
    let row = |y: usize, covers: &mut dyn FnMut(usize, f32)| {
        let y = y as f64;
        // (Between two pixels well inside all are.)
        if inside(0.0, y) >= 0.5 && inside(wide as f64 - 1.0, y) >= 0.5 {
            return;
        }
        for x in 0..wide {
            let cover = inside(x as f64, y) + 0.5;
            if cover < 1.0 {
                covers(x, cover.max(0.0) as f32);
            }
        }
    };
    by_rows(&mut turned.samples, 0..turned.height, wide * 4, threads, cancel, &|y, mut line| {
        row(y, &mut |x, cover| {
            let at = x * 4 + 3;
            let a = match &line {
                Row::U8(v) => v[at].light(),
                Row::U16(v) => v[at].light(),
                Row::F32(v) => v[at],
            };
            line.put(at, &[a * cover]);
        })
    })
}

/// `picture` becomes its part `area`, in its own memory.
pub(crate) fn crop(picture: &mut Picture, area: [u32; 4]) -> Result<(), Error> {
    picture.check("the picture", area)?;
    let ([x, y, w, h], c, wide) = (area.map(|v| v as usize), picture.channels(), picture.width as usize);
    fn within<T: Copy>(v: &mut Vec<T>, start: usize, wide: usize, row: usize, rows: usize) {
        for y in 0..rows {
            let at = start + y * wide;
            v.copy_within(at..at + row, y * row);
        }
        v.truncate(rows * row);
    }
    if area != picture.whole() {
        let (start, wide, row) = ((y * wide + x) * c, wide * c, w * c);
        match &mut picture.samples {
            Samples::U8(v) => within(v, start, wide, row, h),
            Samples::U16(v) => within(v, start, wide, row, h),
            Samples::F32(v) => within(v, start, wide, row, h),
        }
        (picture.width, picture.height) = (area[2], area[3]);
    }
    Ok(())
}

/// `change` on every row of `rows` of `samples`, each `row` samples long. (It
/// gets their numbers from the first of `rows` on.)
pub(crate) fn by_rows(samples: &mut Samples, rows: Range<u32>, row: usize, threads: usize, cancel: &AtomicI32, change: &(dyn Fn(usize, Row) + Sync)) -> Result<(), Error> {
    let size = samples.bytes().len() / samples.len().max(1);
    let rows = rows.start as usize * row..rows.end as usize * row;
    let per = (BAND / size.max(1) / row).max(1);
    let (n, len) = (per * row, rows.len());
    let bands: Vec<_> = match samples {
        Samples::U8(v) => v[rows].chunks_mut(n).map(|b| Mutex::new(Some(Row::U8(b)))).collect(),
        Samples::U16(v) => v[rows].chunks_mut(n).map(|b| Mutex::new(Some(Row::U16(b)))).collect(),
        Samples::F32(v) => v[rows].chunks_mut(n).map(|b| Mutex::new(Some(Row::F32(b)))).collect(),
    };
    run_tasks(bands.len(), workers_for_in(len * size, WORKER, threads), cancel, |i| {
        let first = i * per;
        match bands[i].lock().unwrap_or_else(|p| p.into_inner()).take() {
            Some(Row::U8(b)) => b.chunks_exact_mut(row).enumerate().for_each(|(k, r)| change(first + k, Row::U8(r))),
            Some(Row::U16(b)) => b.chunks_exact_mut(row).enumerate().for_each(|(k, r)| change(first + k, Row::U16(r))),
            Some(Row::F32(b)) => b.chunks_exact_mut(row).enumerate().for_each(|(k, r)| change(first + k, Row::F32(r))),
            None => {}
        }
        Ok(())
    })
}
