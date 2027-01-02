//! A JPEG read at an eighth, a quarter or half of its size, where no more is
//! needed for what is made of it (`How::enough`, ENGINE_DESIGN 6.2).
//!
//! The scan is read as ever (`huffman.rs`), so that damage is found as ever. But of each
//! block only the means of its pixels go on that stand for one of the smaller picture, and the
//! colours, the turning and the writing have less to do. Colours that are halved in the file
//! need no doubling then; and of a block that becomes one pixel only its first coefficient
//! counts. It is read at the open: should anything be wrong with the file, its own reader takes
//! it then, and says so, as if this one weren't there. (libjpeg-turbo can read a JPEG smaller, too. It takes longer, and
//! passes over one in ten of the flaws without a word.)
//!
//! The picture is the same with any number of threads, and so is the size that it is read at:
//! what is made of a JPEG is the same bytes, whatever else the PC has to do. One thread reads
//! the coefficients, others make the pixels; a file with restart markers is read in parts.
//!
//! What is left to the other readers: what the two-stage decoder doesn't take, as
//! progressive files, which gain nothing.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_jpeg::dfv::{CoeffLayout, CoeffRows};
use zune_jpeg::dfv_rows::{Rows, Steps};
use zune_jpeg::JpegDecoder;

use crate::budget::{usable_cpus, Budget};
use crate::error::{Error, ErrorKind};
use crate::fit::Want;
use crate::how::{self, Decodes, How};
use crate::jpeg::huffman::{self, parse_scan};
use crate::jpeg::parallel;
use crate::jpeg::segments::{FrameInfo, JpegHeader, JpegPlan};
use crate::jpeg::two_stage::touch;
use crate::jpeg::whole;
use crate::mapped::Mapped;
use crate::sink::upright_size;
use crate::small::Pixels;
use crate::sniff::Kind;
use crate::store::{whole_fits, Header, Plan};
use crate::{room, work};

/// The picture that is read has at least so many pixels for one of the result's, each way. So
/// even at the sizes where it has just so many the result comes to 45 dB and more of what the whole
/// picture gives, with the photos of 19 cameras (2027-01-02). At 1.5, as it was, 221 of 513 tries
/// stayed under that, down to 37 dB. (Any more than this, and an 18-megapixel photo for 256 pixels
/// would have to be read at a quarter: its eighth has 3456 / 8 / 171 = 2.526 for one.)
const SPARE: f64 = 2.52;

/// What is to be made of a JPEG.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Smaller {
    pub want: Want,
    /// The upright size that `want` counts from, if it isn't the JPEG's own: the
    /// sensor's, for a RAW's own JPEG.
    pub full: Option<(u32, u32)>,
    /// The threads that there are for it. (The picture is the same with any number.)
    threads: usize,
}

impl Smaller {
    /// What `how` asks for; None: all of the picture.
    pub fn of(how: &How, full: Option<(u32, u32)>, budget: Budget) -> Option<Smaller> {
        let want = how.enough.filter(|_| how.page == 0)?;
        let threads = [Some(budget.workers), (how.cpus > 0).then_some(how.cpus), usable_cpus()].into_iter().flatten().min();
        Some(Smaller { want, full, threads: threads.unwrap_or(1).max(1) })
    }

    /// How many times smaller the result is than a JPEG of the upright size `own`, by the
    /// side that shrinks less.
    pub fn shrinks(&self, own: (u32, u32)) -> f64 {
        let (w, h) = self.want.size(self.full.unwrap_or(own));
        (f64::from(own.0) / f64::from(w)).min(f64::from(own.1) / f64::from(h))
    }

    /// The smallest part of its size, in eighths, that is enough of such a picture; None: no less
    /// than all of it is.
    pub fn eighths(&self, own: (u32, u32)) -> Option<u32> {
        let shrinks = self.shrinks(own);
        [1, 2, 4].into_iter().find(|&n| shrinks * f64::from(n) / 8.0 >= SPARE)
    }
}

/// The picture of `path` at the smallest of these sizes that is enough; None: no such
/// size is, or this reader isn't for it, and all of it is read.
pub(crate) fn plan_scaled(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    let Some(smaller) = Smaller::of(&how::asked(), None, budget).filter(|_| kind == Kind::Jpeg) else { return Ok(None) };
    // (What is wrong with it the other readers say.)
    let Ok((header, data, Ok(jpeg))) = whole::read(path, budget) else { return Ok(None) };
    plan_scaled_from(header, &data, &jpeg, smaller, budget)
}

/// `plan_scaled` on a file already mapped and walked (also a JPEG inside a camera RAW).
pub(crate) fn plan_scaled_from(
    header: Header,
    data: &Arc<Mapped>,
    jpeg: &JpegHeader,
    smaller: Smaller,
    budget: Budget,
) -> Result<Option<(Header, Plan)>, Error> {
    let baseline = |f: &FrameInfo| matches!(f.sof, 0xC0 | 0xC1) && f.precision == 8 && matches!(f.bands, 1 | 3);
    if !jpeg.frame.as_ref().is_some_and(baseline) {
        return Ok(None);
    }
    let Ok((mut header, _)) = whole::prepare(header, data.clone(), jpeg) else { return Ok(None) };
    let own = (header.width, header.height);
    let Some(eighths) = smaller.eighths(own) else { return Ok(None) };

    let stored = header.stored_size();
    let (w, h) = header.read_at(eighths);
    header.how = format!("{}, 1/{} of its size", whole::HOW, 8 / eighths);
    let raw = w as u128 * h as u128 * 3;
    let scratch = if header.turn == 1 { 0 } else { raw };
    if whole_fits(&header, scratch, budget).is_err() {
        return Ok(None); // (it is read by rows, or into a scratch file)
    }
    let Some(reader) = Reader::new(data, stored, eighths as usize, smaller.threads, jpeg.plan.as_ref().ok()) else { return Ok(None) };
    let spreads = reader.helpers > 0 || reader.parts_at_once > 1;
    // (What it works with apart from the pixels: by those a look tells what a pixel is.)
    let (bytes, besides) = (how::long(raw * 2), how::long(scratch + reader.holds() as u128));
    let (width, height) = (header.width, header.height);
    how::takes(Decodes { width, height, full: header.full, bytes, scratch: besides, tasks: 1, spreads })?;

    let mut pixels = room::filled::<u8>(raw as usize)?;
    let mut end = None;
    if let Some(plan) = jpeg.plan.as_ref().ok().filter(|_| reader.parts_at_once > 1) {
        let read = work::with_stop(|stop| reader.read_parts(data, plan, &mut pixels, w as usize, stop));
        end = read.map_err(|e| if e.kind == ErrorKind::Cancelled { e.final_() } else { e })?;
    }
    if end.is_none() {
        end = reader.read(data, &mut pixels, w as usize)?;
    }
    if !end.is_some_and(|end| whole::sound(data, jpeg, &end)) {
        return Ok(None);
    }
    let whole = Pixels { pixels: Mutex::new(Some(pixels)), warning: None };
    Ok(Some((header, Plan::Whole { decode: Box::new(whole), scratch })))
}

impl Header {
    /// It is read at `eighths`/8 of its size: the stored size then.
    pub(crate) fn read_at(&mut self, eighths: u32) -> (u32, u32) {
        let (own, stored) = ((self.width, self.height), self.stored_size());
        let (w, h) = (scaled_side(stored.0, eighths), scaled_side(stored.1, eighths));
        (self.width, self.height) = upright_size(self.turn, w, h);
        self.full = Some(own);
        self.shown = shown(self.turn, (w, h), (f64::from(stored.0 * eighths) / 8.0, f64::from(stored.1 * eighths) / 8.0));
        (w, h)
    }
}

/// A side of `n` pixels read at `eighths`/8 of its size: what is left over is a pixel, too.
fn scaled_side(n: u32, eighths: u32) -> u32 {
    (n * eighths).div_ceil(8)
}

/// A component of the smaller picture.
struct Part {
    steps: Steps,
    /// What its first coefficients are multiplied by.
    step: i32,
    /// Samples that each block is made into: 1, 2, 4 or 8 each way.
    wide: usize,
    high: usize,
    /// Its blocks in an MCU row: `down` rows of `across`.
    across: usize,
    down: usize,
}

/// The decoder: some MCU rows' coefficients, then their pixels.
struct Reader {
    layout: CoeffLayout,
    scan: huffman::Scan,
    parts: Vec<Part>,
    /// Rows of the smaller picture in an MCU row.
    rows: usize,
    /// Samples in one of these, those beyond the picture's edge among them.
    stride: usize,
    /// The threads that make pixels beside the one that reads the coefficients.
    helpers: usize,
    /// MCU rows that are handed to one of them at a time.
    batch: usize,
    /// Parts of a file with restart markers that are read at a time; 1: it isn't read so.
    parts_at_once: usize,
}

/// Pixels of the JPEG that are worth a helper: reading the coefficients of a million takes about
/// 1.2 ms, and their pixels 1.6.
const A_HELPER: usize = 1 << 20;
/// More have nothing to do: the coefficients come from one thread. (It is one beside the threads
/// there are, as in the whole picture's reader: it makes pixels only when they don't keep up.)
const HELPERS: usize = 3;
/// Pixels of the JPEG that are handed on at a time, at least.
const A_BATCH: usize = 1 << 16;
/// Pixels of a part of a file with restart markers, at least; and how many are read at a time.
const A_PART: usize = 1 << 19;
const PARTS: usize = 8;

impl Reader {
    /// None for a file that the two-stage decoder doesn't take either.
    fn new(data: &[u8], stored: (u32, u32), eighths: usize, threads: usize, plan: Option<&JpegPlan>) -> Option<Reader> {
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), whole::options());
        let layout = dec.dfv_coefficient_layout().ok()??;
        if (layout.width, layout.height) != (stored.0 as usize, stored.1 as usize) {
            return None;
        }
        let parts = layout.components.iter().map(|k| {
            // (Of colours that are halved a block stands for twice as many pixels.)
            let whole = layout.h_max % k.h == 0 && layout.v_max % k.v == 0;
            let (wide, high) = (eighths * layout.h_max / k.h, eighths * layout.v_max / k.v);
            (whole && wide <= 8 && high <= 8).then(|| Part { steps: Steps::new(&k.qt), step: k.qt[0], wide, high, across: k.h * layout.mcu_x, down: k.v })
        });
        let parts = parts.collect::<Option<Vec<Part>>>()?;
        let (rows, stride) = (eighths * layout.v_max, eighths * layout.h_max * layout.mcu_x);
        let mut scan = parse_scan(data)?;
        for (c, part) in parts.iter().enumerate() {
            if (part.wide, part.high) == (1, 1) {
                scan.only_firsts(c);
            }
        }
        // (Of an eighth nearly all the work is the coefficients'.)
        let worth = if eighths == 1 { 0 } else { layout.width * layout.height / A_HELPER };
        let helpers = if threads == 1 { 0 } else { worth.min(threads).min(HELPERS) };
        let row = layout.mcu_x * layout.h_max * layout.v_max * 64;
        let batch = if helpers == 0 { 1 } else { A_BATCH.div_ceil(row) };
        let same = |p: &&JpegPlan| {
            let mcus = (layout.mcu_x as u64, layout.mcu_y as u64);
            (p.per_row, p.mcu_rows, p.scan, usize::from(p.restart)) == (mcus.0, mcus.1, scan.start(), scan.restart())
        };
        let parts_at_once = plan.filter(same).map_or(1, |p| {
            let many = (layout.mcu_y * row / A_PART).min((p.mcu_rows / p.unit_rows) as usize);
            many.min(threads).min(PARTS)
        });
        Some(Reader { scan, parts, rows, stride, layout, helpers, batch, parts_at_once: parts_at_once.max(1) })
    }

    /// Coefficients in an MCU row.
    fn coefficients(&self) -> usize {
        (0..self.parts.len()).map(|c| self.layout.row_len(c)).sum()
    }

    /// The bytes it holds while it reads.
    fn holds(&self) -> usize {
        let pixels = self.parts.len() * self.rows * self.stride + self.layout.h_max * self.layout.mcu_x * 80;
        self.benches().max(self.parts_at_once) * (self.coefficients() * self.batch * 2 + pixels)
    }

    /// One for who reads the coefficients, one for each helper, and one that waits for the next of
    /// them that is free.
    fn benches(&self) -> usize {
        if self.helpers == 0 { 1 } else { self.helpers + 2 }
    }

    /// The picture, `w` pixels wide, into `out`, and how the scan ended; None if anything is
    /// wrong with it.
    ///
    /// Who reads the coefficients makes the pixels as well when every bench is taken, and so
    /// nobody waits for a helper that doesn't come: others may have the pool.
    fn read(&self, data: &[u8], out: &mut [u8], w: usize) -> Result<Option<huffman::End>, Error> {
        let benches = (0..self.benches()).map(|_| Bench::new(self)).collect::<Result<Vec<Bench>, Error>>()?;
        if self.helpers == 0 {
            return self.read_with(data, out, w, &Mutex::new(benches), &mut |job| job());
        }
        let benches = Mutex::new(benches);
        dfv_core::api::pool_for(self.helpers + 1).in_place_scope(|s| {
            // (Else who reads the coefficients waits for each of the file's pages.)
            s.spawn(|_| touch(data));
            self.read_with(data, out, w, &benches, &mut |job| s.spawn(move |_| job()))
        })
    }

    /// `hand_on` has a job done, now or later. (The last bench is never in one that is done later.)
    fn read_with<'s>(
        &'s self,
        data: &[u8],
        out: &'s mut [u8],
        w: usize,
        benches: &'s Mutex<Vec<Bench>>,
        hand_on: &mut dyn FnMut(Box<dyn FnOnce() + Send + 's>),
    ) -> Result<Option<huffman::End>, Error> {
        let free = || benches.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(mut bench) = free().pop() else { return Ok(None) };
        let (mut walk, mut end) = (huffman::Walk::new(&self.scan), None);
        // (Of the last MCU row all may lie below the picture that is smaller, but it is read.)
        let mut lines = out.chunks_mut(w * 3 * self.rows * self.batch);
        for first in (0..self.layout.mcu_y).step_by(self.batch) {
            let rows = first..(first + self.batch).min(self.layout.mcu_y);
            bench.filled = rows.len();
            for (row, coefficients) in rows.zip(bench.coefficients.chunks_exact_mut(self.coefficients())) {
                if work::stopped() {
                    return Err(Error::cancelled().final_());
                }
                match huffman::decode_rows(data, &self.scan, &self.layout, &mut walk, row..row + 1, &mut Held { layout: &self.layout, data: coefficients }) {
                    Ok(ended) => end = Some(ended),
                    Err(_) => return Ok(None),
                }
            }
            let lines = lines.next().unwrap_or_default();
            let other = free().pop();
            let Some(other) = other else {
                self.pixels(&mut bench, lines, w);
                continue;
            };
            let mut full = std::mem::replace(&mut bench, other);
            hand_on(Box::new(move || {
                self.pixels(&mut full, lines, w);
                benches.lock().unwrap_or_else(PoisonError::into_inner).push(full);
            }));
        }
        Ok(end)
    }

    /// `read` for a file with restart markers, in parts that start at one, several at a time.
    /// None: it has to be read from its start to its end.
    ///
    /// The markers that were found needn't be believed. Each part is read as `read` reads it, up to
    /// where it is led by its own coefficients; and only if all of them come out just where the next
    /// began is it what `read` would have given.
    fn read_parts(&self, data: &[u8], plan: &JpegPlan, out: &mut [u8], w: usize, stop: &AtomicI32) -> Result<Option<huffman::End>, Error> {
        let (unit, row) = (plan.unit_rows as usize, self.layout.mcu_x * self.layout.h_max * self.layout.v_max * 64);
        let rows = A_PART.div_ceil(row * unit) * unit;
        let Some(found) = parallel::locate(plan, data, self.parts_at_once, stop)? else { return Ok(None) };
        let starts: Option<Vec<usize>> = (0..self.layout.mcu_y).step_by(rows).map(|first| found.starts.get(first * self.layout.mcu_x / self.scan.restart()).copied()).collect();
        let Some(starts) = starts else { return Ok(None) };
        let lines: Vec<Mutex<&mut [u8]>> = {
            let mut lines = out.chunks_mut(w * 3 * self.rows * rows);
            starts.iter().map(|_| Mutex::new(lines.next().unwrap_or_default())).collect()
        };
        let (benches, last, odd) = (Mutex::new(Vec::new()), Mutex::new(None), AtomicBool::new(false));
        let all = || benches.lock().unwrap_or_else(PoisonError::into_inner);
        work::run_tasks(starts.len(), self.parts_at_once, stop, |i| {
            if odd.load(Ordering::Relaxed) {
                return Ok(());
            }
            let free = all().pop();
            let mut bench = match free {
                Some(bench) => bench,
                None => Bench::new(self)?,
            };
            let mut lines = lines[i].lock().unwrap_or_else(PoisonError::into_inner);
            let mut lines = lines.chunks_mut(w * 3 * self.rows);
            let mut walk = huffman::Walk::from(&self.scan, starts[i]);
            let mut end = None;
            bench.filled = 1;
            for row in i * rows..((i + 1) * rows).min(self.layout.mcu_y) {
                let mut held = Held { layout: &self.layout, data: &mut bench.coefficients[..self.coefficients()] };
                match huffman::decode_rows(data, &self.scan, &self.layout, &mut walk, row..row + 1, &mut held) {
                    Ok(ended) => end = Some(ended),
                    Err(_) => {
                        odd.store(true, Ordering::Relaxed);
                        return Ok(());
                    }
                }
                self.pixels(&mut bench, lines.next().unwrap_or_default(), w);
            }
            match starts.get(i + 1) {
                Some(&next) if walk != huffman::Walk::from(&self.scan, next) => odd.store(true, Ordering::Relaxed),
                Some(_) => {}
                None => *last.lock().unwrap_or_else(PoisonError::into_inner) = end,
            }
            all().push(bench);
            Ok(())
        })?;
        Ok(last.into_inner().unwrap_or_else(PoisonError::into_inner).filter(|_| !odd.into_inner()))
    }

    /// The pixels of the coefficients on `bench` into `lines`, rows of `w`.
    fn pixels(&self, bench: &mut Bench, lines: &mut [u8], w: usize) {
        let cpu = Rows::new();
        let Bench { filled, coefficients, samples, full, sums } = bench;
        let mut lines = lines.chunks_mut(w * 3 * self.rows);
        for mut left in coefficients.chunks_exact(self.coefficients()).take(*filled) {
            for (part, plane) in self.parts.iter().zip(samples.chunks_exact_mut(self.rows * self.stride)) {
                for plane in plane.chunks_exact_mut(part.high * self.stride).take(part.down) {
                    let (blocks, rest) = left.split_at(part.across * 64);
                    left = rest;
                    if (part.wide, part.high) == (1, 1) {
                        for (out, block) in plane.iter_mut().zip(blocks.as_chunks::<64>().0) {
                            // (The mean of its pixels, as libjpeg rounds it.)
                            *out = (i32::from(block[0]).wrapping_mul(part.step).wrapping_add(4 + 1024) >> 3).clamp(0, 255) as u8;
                        }
                        continue;
                    }
                    let side = part.across * 8;
                    cpu.idct(blocks, &part.steps, &mut full[..side * 8], side);
                    means(&full[..side * 8], (part.wide, part.high), &mut sums[..side], plane, self.stride);
                }
            }
            for (y, line) in lines.next().into_iter().flat_map(|rows| rows.chunks_exact_mut(w * 3)).enumerate() {
                let of = |c: usize| &samples[(c * self.rows + y) * self.stride..][..w];
                match self.layout.colorspace {
                    ColorSpace::Luma => cpu.grey(of(0), line),
                    _ => cpu.rgb(of(0), of(1), of(2), line),
                }
            }
        }
    }
}

/// What one thread has before it: the coefficients of a batch of MCU rows, `filled` of them, and
/// room to make the pixels of one.
struct Bench {
    filled: usize,
    coefficients: Vec<i16>,
    samples: Vec<u8>,
    full: Vec<u8>,
    sums: Vec<u16>,
}

impl Bench {
    fn new(r: &Reader) -> Result<Bench, Error> {
        let side = r.layout.h_max * r.layout.mcu_x * 8;
        Ok(Bench {
            filled: 0,
            coefficients: room::filled(r.coefficients() * r.batch)?,
            samples: room::filled(r.parts.len() * r.rows * r.stride)?,
            full: room::filled(side * 8)?,
            sums: room::filled(side)?,
        })
    }
}

/// An MCU row's coefficients, component by component.
struct Held<'a> {
    layout: &'a CoeffLayout,
    data: &'a mut [i16],
}

impl CoeffRows for Held<'_> {
    fn begin(&mut self, _row: usize) -> [&mut [i16]; 4] {
        let mut left = &mut *self.data;
        let mut out: [&mut [i16]; 4] = [&mut [], &mut [], &mut [], &mut []];
        for (c, part) in out.iter_mut().enumerate().take(self.layout.components.len()) {
            (*part, left) = std::mem::take(&mut left).split_at_mut(self.layout.row_len(c));
        }
        out
    }

    fn end(&mut self, _row: usize) -> bool {
        true
    }
}

/// `of`, eight rows of a component's samples, to their means over pieces of it that are
/// `8 / wide` samples wide and `8 / high` tall: `high` rows, `stride` apart.
fn means(of: &[u8], (wide, high): (usize, usize), sums: &mut [u16], out: &mut [u8], stride: usize) {
    for (rows, out) in of.chunks_exact(of.len() / high).zip(out.chunks_mut(stride)) {
        sums.fill(0);
        for row in rows.chunks_exact(sums.len()) {
            for (sum, &v) in sums.iter_mut().zip(row) {
                *sum += u16::from(v);
            }
        }
        match wide {
            1 => across::<8>(sums, high, out),
            2 => across::<4>(sums, high, out),
            4 => across::<2>(sums, high, out),
            _ => across::<1>(sums, high, out),
        }
    }
}

/// The means of `N` sums each, each sum one of `8 / high` samples.
#[inline(always)]
fn across<const N: usize>(sums: &[u16], high: usize, out: &mut [u8]) {
    let samples = (N * 8 / high) as u16;
    let (half, shift) = (samples / 2, samples.trailing_zeros());
    for (out, sums) in out.iter_mut().zip(sums.as_chunks::<N>().0) {
        *out = ((sums.iter().sum::<u16>() + half) >> shift) as u8;
    }
}

/// `Header::shown` of a picture stored with orientation `turn` and read as `held` pixels, of
/// which it fills `fills` from the top left: a last column or row may stand for less than
/// eight of its own.
fn shown(turn: u8, held: (u32, u32), fills: (f64, f64)) -> Option<[f64; 4]> {
    let (right, below) = (f64::from(held.0) - fills.0, f64::from(held.1) - fills.1);
    if (right, below) == (0.0, 0.0) {
        return None;
    }
    let (left, top) = match turn {
        2 => (right, 0.0),
        3 => (right, below),
        4 => (0.0, below),
        6 => (below, 0.0),
        7 => (below, right),
        8 => (0.0, right),
        _ => (0.0, 0.0),
    };
    let (w, h) = if turn >= 5 { (fills.1, fills.0) } else { fills };
    Some([left, top, w, h])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fit::Mode;
    use crate::sink::upright_at;

    fn inside(side: u32) -> Want {
        Want { width: Some(side), height: Some(side), mode: Mode::Inside, enlarge: false }
    }

    #[test]
    fn which_size_is_read() {
        let eighths = |want, full, own| Smaller { want, full, threads: 1 }.eighths(own);
        // `SPARE` times an eighth, a quarter and half of it is the most.
        for (side, n) in [(1, Some(1)), (297, Some(1)), (298, Some(2)), (594, Some(2)), (597, Some(4)), (1190, Some(4)), (1192, None), (9000, None)] {
            assert_eq!(eighths(inside(side), None, (6000, 4000)), n, "{side}");
        }
        assert_eq!(eighths(inside(256), None, (5184, 3456)), Some(1), "18 megapixels for 256");
        assert_eq!(eighths(inside(256), None, (32768, 1)), None, "a row has nothing to spare");
        // The side that shrinks less decides.
        let pulled = Want { width: Some(100), height: Some(700), mode: Mode::Stretch, enlarge: false };
        assert_eq!(eighths(pulled, None, (6000, 4000)), Some(4));
        // A RAW's own JPEG, smaller than the sensor's picture: by its own pixels.
        let raw = |own| eighths(inside(170), Some((6000, 4000)), own);
        assert_eq!((raw((6000, 4000)), raw((1800, 1200))), (Some(1), Some(2)));
    }

    #[test]
    fn the_threads_there_are_for_it() {
        let of = |workers, cpus| Smaller::of(&How { cpus, enough: Some(inside(9)), ..How::default() }, None, Budget { ram: 1, workers });
        let all = usable_cpus().unwrap_or(usize::MAX);
        for (workers, cpus, threads) in [(0, 0, 1), (1, 0, 1), (2, 0, 2), (2, 1, 1), (8, 1, 1), (8, 4, 4)] {
            assert_eq!(of(workers, cpus).unwrap().threads, all.min(threads), "{workers} {cpus}");
        }
        let none = Budget { ram: 1, workers: 1 };
        assert!(Smaller::of(&How::default(), None, none).is_none());
        assert!(Smaller::of(&How { page: 1, enough: Some(inside(9)), ..How::default() }, None, none).is_none());
    }

    #[test]
    fn samples_made_fewer() {
        let of: Vec<u8> = (0..8 * 24).map(|i| (i * 7919 % 251) as u8).collect();
        for (wide, high) in [(8, 8), (8, 4), (4, 8), (4, 4), (4, 2), (2, 4), (2, 2), (2, 1), (1, 2)] {
            let mut out = vec![0; 30 * high];
            means(&of, (wide, high), &mut [0; 24], &mut out, 30);
            let (across, down) = (8 / wide, 8 / high);
            for y in 0..high {
                for x in 0..30 {
                    let all: Vec<u32> = (0..8 * 24).filter(|i| i / 24 / down == y && i % 24 / across == x).map(|i| of[i].into()).collect();
                    let n = all.len().max(1) as u32;
                    assert_eq!(u32::from(out[y * 30 + x]), (all.iter().sum::<u32>() + n / 2) / n, "{wide} x {high}: {x}, {y}");
                }
            }
        }
    }

    #[test]
    fn what_hangs_over_is_turned_too() {
        assert_eq!(shown(6, (20, 10), (20.0, 10.0)), None);
        let (w, h) = (20, 10);
        for turn in 1..=8 {
            let [left, top, wide, high] = shown(turn, (w, h), (19.25, 9.5)).unwrap();
            let (uw, uh) = upright_size(turn, w, h);
            // The stored picture's last pixel is the one that hangs over: three quarters across,
            // half down.
            let (y, x) = upright_at(turn, h - 1, w - 1, w, h);
            let (across, down) = if turn >= 5 { (0.5, 0.75) } else { (0.75, 0.5) };
            assert_eq!((wide, high), (f64::from(uw) - across, f64::from(uh) - down), "turn {turn}");
            assert_eq!((left, top), (if x == 0 { across } else { 0.0 }, if y == 0 { down } else { 0.0 }), "turn {turn}");
        }
    }
}
