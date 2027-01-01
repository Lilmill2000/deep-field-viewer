//! The picture as one tile, on the engine's threads: its colours changed,
//! split into bands level by level, and the bands' code blocks coded.
//!
//! Everything is cut in regions of 512 x 128 samples (`wave::Region`). Those
//! of the picture itself, three quarters of the work, are split and coded in
//! one go, so that their coefficients never leave the processor's cache; what
//! they leave to the next level is a quarter as large. A region of the next
//! level can be split once those above it are done, so all levels are worked
//! on at the same time, the deepest first.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use super::block::{Cut, Encoder, SIDE};
use super::wave::{self, How, Region, Wavelet, BAND_H, BAND_W, MARGIN, REGION_H, REGION_W};
use super::Area;
use crate::error::Error;
use crate::rare::jp2::wave::{zeroes, SPARE};
use crate::work::{panic_error, spread};

/// Code blocks beside each other in a region's band.
const ACROSS: usize = BAND_W / SIDE;

/// Why the work ended early.
#[derive(Debug)]
pub enum Stop {
    Cancelled,
    Memory,
    Words(Error),
}

/// One of the picture's bands, the same for all components.
#[derive(Clone, Copy, Debug)]
pub struct Band {
    /// 0 LL, 1 HL, 2 LH, 3 HH.
    pub orient: usize,
    /// How many times the picture was split to get it.
    pub level: usize,
    /// Code blocks in a row, and rows of them.
    pub across: usize,
    pub down: usize,
    /// The first of its blocks among a component's.
    pub first: usize,
    /// What a coefficient is multiplied by to be `1 << FINE` for a step.
    pub scale: f32,
    /// The error in the picture that one step makes, squared, by component.
    pub weights: [f64; 3],
}

/// A code block.
#[derive(Debug, Default)]
pub struct Block {
    pub planes: u32,
    /// Where it may be cut off so that no other place is better; the last is
    /// the end. The gains are in the picture's levels, squared.
    pub cuts: Vec<Cut>,
    /// What planes would have gained that weren't coded.
    pub rest: f64,
    pub bytes: Vec<u8>,
}

/// The coded picture: every component's blocks, one component after the other.
pub struct Coded {
    pub blocks: Vec<OnceLock<Block>>,
}

/// What is wanted.
#[derive(Clone, Copy)]
pub struct Order<'a> {
    pub view: Area<'a>,
    /// Which components.
    pub how: How,
    /// How many times it is split.
    pub levels: usize,
    /// Of a component; LL first, then HL, LH and HH from the smallest on.
    pub bands: &'a [Band],
    pub threads: usize,
    pub cancel: &'a AtomicI32,
    pub rows_done: &'a (dyn Fn(u32) + Sync),
}

/// The bands of a picture split `levels` times; `quantiser` gives the scale
/// and the weights of one.
pub fn bands(w: usize, h: usize, levels: usize, quantiser: &dyn Fn(usize, usize) -> (f32, [f64; 3])) -> Vec<Band> {
    let mut bands = Vec::with_capacity(3 * levels + 1);
    let mut first = 0;
    for (level, orient) in [(levels, 0)].into_iter().chain((1..=levels).rev().flat_map(|l| [(l, 1), (l, 2), (l, 3)])) {
        let half = |n: usize, high: bool| if high { size(n, level - 1) / 2 } else { size(n, level) };
        let (across, down) = (half(w, orient & 1 != 0).div_ceil(SIDE), half(h, orient & 2 != 0).div_ceil(SIDE));
        let (scale, weights) = quantiser(level, orient);
        bands.push(Band { orient, level, across, down, first, scale, weights });
        first += across * down;
    }
    bands
}

/// A side after `level` splits.
pub fn size(n: usize, level: usize) -> usize {
    n.div_ceil(1 << level)
}

/// A level while it is split.
struct Level<T> {
    /// The size of what is split.
    whole: (usize, usize),
    across: usize,
    down: usize,
    /// What is left for the next level, `BAND_W` x `BAND_H` samples for each
    /// region, one component after the other.
    lows: Vec<Low<T>>,
}

/// None: not there yet, or not needed any more.
type Low<T> = Mutex<Option<Arc<Vec<T>>>>;

impl<T> Level<T> {
    fn low(&self, at: usize) -> std::sync::MutexGuard<'_, Option<Arc<Vec<T>>>> {
        self.lows[at].lock().unwrap_or_else(|p| p.into_inner())
    }

    fn region(&self, at: usize) -> Region {
        let (x, y) = (at % self.across * REGION_W, at / self.across * REGION_H);
        let (w, h) = self.whole;
        Region { x, y, w: REGION_W.min(w - x), h: REGION_H.min(h - y), whole: self.whole }
    }
}

/// The high bands of a component's region, to be coded.
struct Bands<T> {
    level: usize,
    at: usize,
    component: usize,
    high: [Vec<T>; 3],
}

enum Job<T> {
    Split { level: usize, at: usize },
    Code(Bands<T>),
}

/// What is still to do.
struct Queue<T> {
    /// By level from 0 on: the next region, and how many are done of each row.
    next: Vec<usize>,
    done: Vec<Vec<usize>>,
    code: Vec<Bands<T>>,
    /// Jobs that aren't finished.
    left: usize,
    stop: Option<Stop>,
}

struct Tile<'a, W: Wavelet> {
    order: &'a Order<'a>,
    /// How many components.
    parts: usize,
    /// See `encode`.
    enough: f64,
    /// The rows that were told to be done.
    told: Mutex<u32>,
    levels: Vec<Level<W::Value>>,
    /// Of a component.
    count: usize,
    blocks: Vec<OnceLock<Block>>,
    /// Bands that aren't needed any more: memory for the next.
    spare: Mutex<Vec<Vec<W::Value>>>,
    queue: Mutex<Queue<W::Value>>,
    news: Condvar,
}

/// One thread's room.
struct Bench<W: Wavelet> {
    encoder: Box<Encoder>,
    rows: [Vec<W::Value>; 3],
    halves: Vec<W::Value>,
    high: [Vec<W::Value>; 3],
}

fn reserved<T>(n: usize) -> Result<Vec<T>, Stop> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| Stop::Memory)?;
    Ok(v)
}

/// Empty places for `n` results.
fn places<T: Default>(n: usize) -> Result<Vec<T>, Stop> {
    let mut v = reserved(n)?;
    v.extend((0..n).map(|_| T::default()));
    Ok(v)
}

fn band<T: crate::rare::jp2::wave::Plain>() -> Result<Vec<T>, Stop> {
    zeroes(BAND_W * BAND_H).ok_or(Stop::Memory)
}

/// Splits and codes the picture. `MEASURE`: where the blocks may be cut off
/// is worked out too, and planes that gain less than `enough` a byte (levels
/// squared) are left out.
pub fn encode<W: Wavelet, const MEASURE: bool>(order: &Order, enough: f64) -> Result<Coded, Stop> {
    let whole = (order.view.w as usize, order.view.h as usize);
    let parts = if order.how == How::Cover { 1 } else { 3 };
    let mut levels = Vec::with_capacity(order.levels);
    for level in 0..order.levels {
        let whole = (size(whole.0, level), size(whole.1, level));
        let (across, down) = (whole.0.div_ceil(REGION_W), whole.1.div_ceil(REGION_H));
        levels.push(Level { whole, across, down, lows: places(parts * across * down)? });
    }
    let count = order.bands.last().map_or(0, |b| b.first + b.across * b.down);
    let regions: usize = levels.iter().map(|l| l.across * l.down).sum();
    let queue = Queue {
        next: vec![0; order.levels],
        done: levels.iter().map(|l: &Level<W::Value>| vec![0; l.down]).collect(),
        code: Vec::new(),
        left: regions,
        stop: None,
    };
    let spare = Mutex::new(Vec::new());
    let tile = Tile::<W> { order, parts, enough, told: Mutex::new(0), blocks: places(parts * count)?, levels, count, spare, queue: Mutex::new(queue), news: Condvar::new() };
    let workers = order.threads.clamp(1, 3 * regions);
    spread(workers, workers, |_| tile.work::<MEASURE>());
    let queue = tile.queue.into_inner().unwrap_or_else(|p| p.into_inner());
    match queue.stop {
        Some(stop) => Err(stop),
        None => Ok(Coded { blocks: tile.blocks }),
    }
}

impl<W: Wavelet> Tile<'_, W> {
    /// Room for a band, with anything in it.
    fn room(&self) -> Result<Vec<W::Value>, Stop> {
        let spare = self.spare.lock().unwrap_or_else(|p| p.into_inner()).pop();
        spare.map_or_else(band, Ok)
    }

    fn done_with(&self, band: Vec<W::Value>) {
        let mut spare = self.spare.lock().unwrap_or_else(|p| p.into_inner());
        if spare.try_reserve(1).is_ok() {
            spare.push(band);
        }
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, Queue<W::Value>> {
        self.queue.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The next job; waits until there is one. None: all is done, or it stops.
    fn next(&self) -> Option<Job<W::Value>> {
        let mut q = self.queue();
        loop {
            if self.order.cancel.load(Ordering::Relaxed) != 0 && q.stop.is_none() {
                q.stop = Some(Stop::Cancelled);
                self.news.notify_all();
            }
            if q.left == 0 || q.stop.is_some() {
                return None;
            }
            // The deepest level first: the others wait for it at the end.
            for level in (1..self.levels.len()).rev() {
                let (at, l) = (q.next[level], &self.levels[level]);
                if at == l.across * l.down {
                    continue;
                }
                // Its region lies over two rows of the level above, and its
                // margins over the ones around them.
                let (y, above) = (at / l.across, &self.levels[level - 1]);
                let rows = (2 * y).saturating_sub(1)..(2 * y + 3).min(above.down);
                if q.done[level - 1][rows].iter().all(|&n| n == above.across) {
                    q.next[level] += 1;
                    return Some(Job::Split { level, at });
                }
            }
            if let Some(bands) = q.code.pop() {
                return Some(Job::Code(bands));
            }
            if q.next[0] < self.levels[0].across * self.levels[0].down {
                q.next[0] += 1;
                return Some(Job::Split { level: 0, at: q.next[0] - 1 });
            }
            q = self.news.wait(q).unwrap_or_else(|p| p.into_inner());
        }
    }

    fn work<const MEASURE: bool>(&self) {
        let mut bench = None;
        while let Some(job) = self.next() {
            // (A panic must not leave the others waiting.)
            let done = catch_unwind(AssertUnwindSafe(|| {
                // (What a job takes is small, but Rust's own needs end the
                // program when there is nothing left for them.)
                if !crate::sys::room_for(0, SPARE) {
                    return Err(Stop::Memory);
                }
                if bench.is_none() {
                    bench = Some(Bench::<W>::new()?);
                }
                match job {
                    Job::Split { level, at } => self.split::<MEASURE>(bench.as_mut().unwrap(), level, at),
                    Job::Code(b) => {
                        self.code::<MEASURE>(&mut bench.as_mut().unwrap().encoder, b.level, b.at, b.component, &b.high)?;
                        b.high.into_iter().for_each(|v| self.done_with(v));
                        Ok(())
                    }
                }
            }))
            .unwrap_or_else(|p| Err(Stop::Words(panic_error(p))));
            let mut q = self.queue();
            q.left -= 1;
            if let Err(stop) = done {
                q.stop.get_or_insert(stop);
            }
            if q.left == 0 || q.stop.is_some() {
                self.news.notify_all();
            }
        }
    }

    fn split<const MEASURE: bool>(&self, bench: &mut Bench<W>, level: usize, at: usize) -> Result<(), Stop> {
        let l = &self.levels[level];
        let region = l.region(at);
        if level == 0 {
            fill::<W>(&region, &self.order.view, self.order.how, &mut bench.rows);
        }
        for component in 0..self.parts {
            let place = component * l.across * l.down + at;
            let mut low = self.room()?;
            if level == 0 {
                halve::<W>(&region, &mut bench.rows[component], &mut bench.halves, &mut low, &mut bench.high);
                *l.low(place) = Some(Arc::new(low));
                self.code::<MEASURE>(&mut bench.encoder, level, at, component, &bench.high)?;
                continue;
            }
            let above = &self.levels[level - 1];
            let (x0, y0) = (region.x.saturating_sub(MARGIN) / BAND_W, region.y.saturating_sub(MARGIN) / BAND_H);
            let mut from = Vec::with_capacity(16);
            for y in y0..=((region.y + region.h + MARGIN - 1) / BAND_H).min(above.down - 1) {
                for x in x0..x0 + 4 {
                    // (`next` gives no region whose sources aren't there.)
                    let at = (x < above.across).then(|| (component * above.down + y) * above.across + x);
                    from.push(at.and_then(|at| above.low(at).clone()).unwrap_or_default());
                }
            }
            gather::<W>(&region, &from, (x0, y0), &mut bench.rows[0]);
            drop(from);
            // (Coded later, so that the next level can begin.)
            let mut high = [self.room()?, self.room()?, self.room()?];
            halve::<W>(&region, &mut bench.rows[0], &mut bench.halves, &mut low, &mut high);
            *l.low(place) = Some(Arc::new(low));
            let mut q = self.queue();
            q.code.try_reserve(1).map_err(|_| Stop::Memory)?;
            q.code.push(Bands { level, at, component, high });
            q.left += 1;
            drop(q);
            self.news.notify_one();
        }
        let mut q = self.queue();
        let row = at / l.across;
        q.done[level][row] += 1;
        let done: usize = q.done[0].iter().sum();
        // Rows of the level above that no region needs any more.
        let over = |y: usize| y >= l.down || q.done[level][y] == l.across;
        let mut rows = [false; 4];
        if level > 0 && over(row) {
            for (k, free) in rows.iter_mut().enumerate() {
                let above = (2 * row + k).wrapping_sub(1);
                *free = above < self.levels[level - 1].down && over(above.saturating_sub(1) / 2) && over(above.div_ceil(2));
            }
        }
        drop(q);
        self.news.notify_all();
        for (k, _) in rows.iter().enumerate().filter(|(_, free)| **free) {
            let above = &self.levels[level - 1];
            for at in (0..self.parts).flat_map(|c| (0..above.across).map(move |x| (c * above.down + 2 * row + k - 1) * above.across + x)) {
                let low = above.low(at).take();
                low.and_then(Arc::into_inner).into_iter().for_each(|v| self.done_with(v));
            }
        }
        if level == 0 {
            let rows = (done as u64 * self.order.view.h as u64 / (l.across * l.down) as u64) as u32;
            let mut told = self.told.lock().unwrap_or_else(|p| p.into_inner());
            if rows > *told {
                *told = rows;
                (self.order.rows_done)(rows);
            }
        }
        Ok(())
    }

    /// Codes the high bands of a component's region, and what is left after
    /// the last split.
    #[allow(clippy::too_many_arguments)]
    fn code<const MEASURE: bool>(&self, encoder: &mut Encoder, level: usize, at: usize, component: usize, high: &[Vec<W::Value>; 3]) -> Result<(), Stop> {
        let l = &self.levels[level];
        let region = l.region(at);
        let last = level + 1 == self.levels.len();
        let low = if last { l.low(component * l.across * l.down + at).clone().unwrap_or_default() } else { Default::default() };
        for orient in !last as usize..4 {
            let from = if orient == 0 { &low[..] } else { &high[orient - 1] };
            let band = &self.order.bands[if orient == 0 { 0 } else { 3 * (self.levels.len() - 1 - level) + orient }];
            let w = if orient & 1 != 0 { region.w / 2 } else { region.w.div_ceil(2) };
            let h = if orient & 2 != 0 { region.h / 2 } else { region.h.div_ceil(2) };
            if h == 0 {
                continue;
            }
            let first = component * self.count + band.first + at / l.across * band.across + at % l.across * ACROSS;
            for (k, x) in (0..w).step_by(SIDE).enumerate() {
                let weight = band.weights[component];
                let (planes, last, rest) = take_block::<W, MEASURE>(encoder, &from[x..], (w - x).min(SIDE), h, band.scale, self.enough / weight);
                if !code_block::<MEASURE>(encoder, orient, planes, last) {
                    return Err(Stop::Words(Error::internal("a code block has no room")));
                }
                let block = result(encoder, planes, rest * weight, weight)?;
                let _ = self.blocks[first + k].set(block);
            }
        }
        Ok(())
    }
}

/// The block that `encoder` has just coded.
fn result(encoder: &Encoder, planes: u32, rest: f64, weight: f64) -> Result<Block, Stop> {
    let mut cuts: Vec<Cut> = reserved(encoder.cuts.len())?;
    for cut in &encoder.cuts {
        let cut = Cut { gain: cut.gain * weight, ..*cut };
        // Those before it stay that lie above the line from there to here.
        while let Some(&last) = cuts.last() {
            let before = cuts.len().checked_sub(2).map_or(Cut { passes: 0, bytes: 0, gain: 0.0 }, |k| cuts[k]);
            let (dy, dx) = (last.gain - before.gain, (last.bytes - before.bytes) as f64);
            let (ey, ex) = (cut.gain - last.gain, (cut.bytes - last.bytes) as f64);
            if dy * ex > ey * dx {
                break;
            }
            cuts.pop();
        }
        cuts.push(cut);
    }
    let from = encoder.bytes(cuts.last().map_or(0, |c| c.bytes));
    let mut bytes = reserved(from.len())?;
    bytes.extend_from_slice(from);
    Ok(Block { planes, cuts, rest, bytes })
}

impl<W: Wavelet> Bench<W> {
    fn new() -> Result<Bench<W>, Stop> {
        let room = || wave::room().ok_or(Stop::Memory);
        Ok(Bench {
            encoder: Encoder::new().ok_or(Stop::Memory)?,
            rows: [room()?, room()?, room()?],
            halves: band()?,
            high: [band()?, band()?, band()?],
        })
    }
}

// -- The loops, for the CPU at hand ----------------------------------------------------------

newer!(fill, fill_newer, fill_any, <W: Wavelet>, (region: &Region, view: &Area, how: How, rows: &mut [Vec<W::Value>; 3]));
newer!(gather, gather_newer, gather_any, <W: Wavelet>, (region: &Region, lows: &[Arc<Vec<W::Value>>], first: (usize, usize), rows: &mut [W::Value]));
newer!(halve, halve_newer, halve_any, <W: Wavelet>, (region: &Region, rows: &mut [W::Value], halves: &mut [W::Value], low: &mut [W::Value], high: &mut [Vec<W::Value>; 3]));
newer!(take_block, take_block_newer, take_block_any, <W: Wavelet> const MEASURE, (encoder: &mut Encoder, from: &[W::Value], w: usize, h: usize, scale: f32, enough: f64) -> (u32, u32, f64));
newer!(code_block, code_block_newer, code_block_any, <> const MEASURE, (encoder: &mut Encoder, orient: usize, planes: u32, last: u32) -> bool);

/// A region of the picture, its colours changed.
#[inline(always)]
fn fill_any<W: Wavelet>(region: &Region, view: &Area, how: How, rows: &mut [Vec<W::Value>; 3]) {
    let size = view.shape.size();
    region.fill(rows.each_mut().map(|r| &mut r[..]), |y, x, out| {
        let n = out[0].len();
        W::colours(&view.data[y * view.stride + x * size..][..n * size], view.shape, how, out);
    });
}

/// A region of a level, out of what the regions of the one above it left: 4
/// in a row, from `first` on.
#[inline(always)]
fn gather_any<W: Wavelet>(region: &Region, lows: &[Arc<Vec<W::Value>>], first: (usize, usize), rows: &mut [W::Value]) {
    region.fill([rows], |y, mut x, [mut out]| {
        while !out.is_empty() {
            let n = out.len().min(BAND_W - x % BAND_W);
            let (now, rest) = out.split_at_mut(n);
            let low = &lows[(y / BAND_H - first.1) * 4 + x / BAND_W - first.0];
            now.copy_from_slice(&low[y % BAND_H * BAND_W + x % BAND_W..][..n]);
            (out, x) = (rest, x + n);
        }
    });
}

#[inline(always)]
fn halve_any<W: Wavelet>(region: &Region, rows: &mut [W::Value], halves: &mut [W::Value], low: &mut [W::Value], high: &mut [Vec<W::Value>; 3]) {
    let [hl, lh, hh] = high;
    region.split::<W>(rows, halves, [low, hl, lh, hh]);
}

/// The planes of a block, the last that is coded, and what is lost by that.
#[inline(always)]
fn take_block_any<W: Wavelet, const MEASURE: bool>(encoder: &mut Encoder, from: &[W::Value], w: usize, h: usize, scale: f32, enough: f64) -> (u32, u32, f64) {
    let planes = W::block(encoder, from, w, h, scale);
    let (last, rest) = if MEASURE { encoder.leave_out(planes, enough) } else { (0, 0.0) };
    (planes, last, rest)
}

/// (Apart from the wavelets, so that there is one for all of them.)
#[inline(always)]
fn code_block_any<const MEASURE: bool>(encoder: &mut Encoder, orient: usize, planes: u32, last: u32) -> bool {
    encoder.encode::<MEASURE>(orient, planes, last)
}
