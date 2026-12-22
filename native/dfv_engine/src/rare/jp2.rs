//! JPEG 2000 (PHASE5_DESIGN 4.9, PHASE6_DESIGN W4): .jp2, .jpx and bare
//! codestreams, lossless and lossy.
//!
//! OpenJPEG reads the markers and the packets (`codestream.rs`); what takes
//! the time, the code blocks (`block.rs`), the wavelets (`wave.rs`) and the
//! colours (`look.rs`), is done here, on the decode pool: OpenJPEG's own way
//! is half as fast, and holds the picture twice in 32-bit numbers beside the
//! frame.
//!
//! The header is read at open. The load first decodes the lowest resolutions
//! only, for a look at the whole picture at an eighth of its size, then the
//! rest; the last step up goes from the wavelet straight into the frame's
//! rows, and the bands are marked as they fill.
//!
//! An ICC profile stays with the header, and the pixels in its colours
//! (Python's decoder turns them into sRGB itself, where the colours that a
//! wide screen can show and sRGB can't are lost).

pub(crate) mod block;
pub(crate) mod boxes;
mod codestream;
mod look;
mod needs;
mod tile;
pub(crate) mod wave;

use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::Mutex;

use self::boxes::Said;
use self::codestream::{Reader, Trouble};
use self::look::{Brush, Look};
use self::tile::{decode_blocks, raise, Work};
use self::wave::zeroes;
use crate::budget::Budget;
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages;
use crate::small::{check_room, slurp, Refused};
use crate::store::{Coarse, Header, Plan, RowsDone, Whole};
use crate::work::run_tasks;
use crate::{BAND, PAGE, RAM_SHARE};

/// How messages name the file.
const NAME: &str = "JPEG 2000";
/// Samples of the tiles that are decoded at the same time.
const BATCH: usize = 48 << 20;
/// Rows of a tile a thread paints at once.
const PAINT_ROWS: usize = 96;
/// Pictures of fewer pixels are there before a look at them could be.
const LOOK_PIXELS: usize = 2_000_000;
/// The resolutions a look leaves out: three, for an eighth of the size.
const LOOK_LESS: usize = Coarse::SCALE.trailing_zeros() as usize;

/// `_plan_array` for a JPEG 2000 file: the header here, the pixels at load.
pub(crate) fn plan(mut header: Header, budget: Budget) -> Result<(Header, Plan), Error> {
    let refused = |r: Refused| match r {
        Refused::Error(e) => e,
        Refused::Later(why) | Refused::Said(why) => unreadable(&why),
        Refused::Unidentified => Error::internal("unidentified"),
    };
    let data = slurp(&header.file, budget, NAME, true).map_err(refused)?;
    let said = Said::read(&data).ok_or_else(|| unreadable("there is no sound codestream in the file"))?;
    let look = Look::new(&said);
    if look.width == 0 || look.height == 0 {
        return Err(unreadable("the picture has no pixels"));
    }
    check_room(look.width as usize, look.height as usize, 3, budget, NAME).map_err(refused)?;
    let stream = &data[said.boxes.stream.clone()];
    // Every 2^20 pixels of a picture that isn't blank take a byte and more,
    // five wavelets down: a few bytes that promise a huge one are refused
    // before anything is taken for it.
    let pixels = look.width as u64 * look.height as u64;
    if pixels > 1 << 26 && pixels >> 20 > stream.len() as u64 {
        return Err(Error::damaged(messages::INCOMPLETE));
    }
    let share = (budget.ram as f64 * RAM_SHARE) as u128;
    let scratch = needs::lists(&said, stream, share)? + coefficients(&said, &look);
    drop(Reader::open(stream, 1).map_err(trouble)?);
    header.width = look.width;
    header.height = look.height;
    header.bits = look.bits;
    header.grey = look.grey();
    let wanted: &[u8; 4] = if look.grey() { b"GRAY" } else { b"RGB " };
    header.icc = said.boxes.icc.clone().filter(|_| look.profiled()).map(|r| data[r].to_vec()).filter(|icc| icc.get(16..20) == Some(wanted));
    header.ppi = said.boxes.ppi;
    header.band_h = BAND;
    header.how = "JPEG 2000 via imagecodecs".to_string();
    Ok((header, Plan::Whole { decode: Box::new(Jp2Whole { data, said, share }), scratch }))
}

/// Python's answer for a file its decoder does not read (`_unreadable`).
fn unreadable(why: &str) -> Error {
    Error::unreadable(messages::unreadable_kind(Some(NAME)), [format!("imagecodecs: {why}")]).final_()
}

fn trouble(t: Trouble) -> Error {
    match t {
        Trouble::Memory => no_memory(),
        Trouble::Damaged(why) => unreadable(&why),
    }
}

fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

// ---- its memory ----------------------------------------------------------------------------

/// Bytes for the coefficients of the tiles that are decoded at the same
/// time, and for the resolutions on the way (a quarter of the picture in
/// numbers of twice the size, a sixteenth beside it).
fn coefficients(said: &Said, look: &Look) -> u128 {
    let size = &said.size;
    let area = |w: u32, h: u32| {
        let shown = size.comps.iter().zip(&look.needed).filter(|c| *c.1);
        shown.map(|(c, _)| w.div_ceil(c.dx) as u128 * h.div_ceil(c.dy) as u128).sum::<u128>()
    };
    let (w, h) = (size.x1 - size.x0, size.y1 - size.y0);
    let tile = area(w.min(size.tile_w), h.min(size.tile_h));
    let samples = area(w, h).min(tile + BATCH as u128);
    let deep = size.comps.iter().zip(&look.needed).any(|(c, needed)| *needed && c.precision > 10);
    samples * if deep { 4 } else { 2 } * 13 / 8
}

// ---- the load ------------------------------------------------------------------------------

/// A JPEG 2000 file to decode at load.
struct Jp2Whole {
    data: Mapped,
    said: Said,
    /// Bytes that a tile's lists may take.
    share: u128,
}

/// Holds a `RowsDone` that is not told anything (a plain `decode`).
struct NoRows;

impl RowsDone for NoRows {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

impl Whole for Jp2Whole {
    fn spreads(&self) -> bool {
        true
    }

    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &NoRows)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        let look = Look::new(&self.said);
        if out.len() != look.width as usize * look.height as usize * 3 {
            return Err(Error::internal("the frame and the picture differ in size"));
        }
        if !crate::sys::room_for(0, wave::SPARE) {
            return Err(no_memory());
        }
        let stream = &self.data[self.said.boxes.stream.clone()];
        needs::tiles(&self.said, stream, self.share, cancel)?;
        let result = decode(stream, &self.said, look, out, cancel, workers, rows);
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        result
    }
}

/// The frame, painted by many threads, and the bands of it that are done.
struct Canvas<'a> {
    out: *mut u8,
    width: usize,
    height: usize,
    /// Pixels still to come in each band.
    left: Vec<AtomicUsize>,
    /// Bands done from the top.
    done: Mutex<usize>,
    rows: &'a dyn RowsDone,
}

// SAFETY: `row` lends parts of the frame that no two threads ask for at the
// same time (each belongs to one tile, and each row of a tile to one task).
unsafe impl Sync for Canvas<'_> {}

impl<'a> Canvas<'a> {
    fn new(out: &'a mut [u8], width: usize, height: usize, rows: &'a dyn RowsDone) -> Canvas<'a> {
        let band = BAND as usize;
        assert_eq!(out.len(), width * height * 3);
        Canvas {
            out: out.as_mut_ptr(),
            width,
            height,
            left: (0..height.div_ceil(band)).map(|b| AtomicUsize::new((height - b * band).min(band) * width)).collect(),
            done: Mutex::new(0),
            rows,
        }
    }

    /// Row `y` from column `x0` to `x1`.
    ///
    /// # Safety
    /// Nobody else may have any of these pixels.
    #[allow(clippy::mut_from_ref)]
    unsafe fn row(&self, y: usize, x0: usize, x1: usize) -> &mut [u8] {
        assert!(x0 <= x1 && x1 <= self.width && y < self.height);
        // SAFETY: inside the frame, as just checked; the rest is the caller's.
        unsafe { std::slice::from_raw_parts_mut(self.out.add((y * self.width + x0) * 3), (x1 - x0) * 3) }
    }

    /// `width` pixels of each of the rows `y0..y1` have landed.
    fn landed(&self, y0: usize, y1: usize, width: usize) {
        let band = BAND as usize;
        let mut full = false;
        for b in y0 / band..y1.div_ceil(band) {
            let count = (y1.min((b + 1) * band) - y0.max(b * band)) * width;
            full |= count > 0 && self.left[b].fetch_sub(count, Ordering::AcqRel) == count;
        }
        if !full {
            return;
        }
        let mut done = self.done.lock().unwrap_or_else(|p| p.into_inner());
        let from = *done;
        while self.left.get(*done).is_some_and(|left| left.load(Ordering::Acquire) == 0) {
            *done += 1;
        }
        if *done > from {
            self.rows.rows_done((*done * band).min(self.height) as u32);
        }
    }
}

fn decode(
    stream: &[u8],
    said: &Said,
    mut look: Look,
    out: &mut [u8],
    cancel: &AtomicI32,
    workers: usize,
    rows: &dyn RowsDone,
) -> Result<Option<String>, Error> {
    let from = (said.size.x0, said.size.y0);
    let (width, height) = (look.width as usize, look.height as usize);
    // Every tile's lists: what is coded where.
    let mut reader = Reader::open(stream, workers).map_err(trouble)?;
    let (across, down) = said.size.tiles();
    let count = (across * down) as usize;
    let mut seen = zeroes::<u8>(count).ok_or_else(no_memory)?;
    let precisions = look.precisions();
    let (mut works, mut damaged) = (Vec::new(), false);
    while cancel.load(Ordering::Relaxed) == 0 {
        match reader.next_tile(cancel) {
            Ok(Some(tile)) => {
                let last = tile.last;
                let new = seen.get_mut(tile.counts.index as usize).is_some_and(|s| std::mem::replace(s, 1) == 0);
                if new && tile.counts.comps as usize == precisions.len() {
                    works.push(Work::new(tile, &precisions, &look.needed)?);
                }
                if last {
                    break;
                }
            }
            Ok(None) => break,
            Err(Trouble::Damaged(_)) if !works.is_empty() => {
                damaged = true;
                break;
            }
            Err(t) => return Err(trouble(t)),
        }
    }
    let short = reader.short() || works.len() < count;
    drop(reader);
    if cancel.load(Ordering::Relaxed) != 0 {
        return Err(Error::cancelled());
    }
    if works.is_empty() {
        return Err(Error::damaged(messages::INCOMPLETE));
    }
    // (A tile that has nothing to show of a component is damaged.)
    let whole = |w: &Work| w.comps.iter().all(|c| c.idle || (c.size(c.resolutions() - 1).0 > 0 && c.size(c.resolutions() - 1).1 > 0));
    let all = works.len();
    works.retain(|w| {
        let whole = whole(w);
        seen[w.index() as usize] &= whole as u8;
        whole
    });
    damaged |= works.len() < all;

    // First the lowest resolutions of all of them, for a look.
    let least = works.iter().map(Work::resolutions).min().unwrap_or(1);
    // (A small one's transparency is looked at in full.)
    let less = if width * height < LOOK_PIXELS { 0 } else { LOOK_LESS.min(least - 1) };
    let shown = less == LOOK_LESS;
    let first = shown || look.maybe_alpha.is_some();
    if first {
        damaged |= decode_blocks(&mut works, |n| 0..n - less, workers, cancel)?;
        raise(&mut works, |n| n - 1 - less, workers, cancel)?;
        if let Some(a) = look.maybe_alpha {
            // A plane of zeros: nothing is coded for it above, and all is 0 here.
            let mut any = false;
            for work in &works {
                let c = &work.comps[a];
                any |= c.has_detail(c.resolutions() - less) || look::any(work, a, said.size.comps[a], less)?;
            }
            if !any {
                look.no_alpha();
                works.iter_mut().for_each(|w| w.comps[a].idle = true);
            }
        }
        if shown {
            if let Some(coarse) = coarse(&works, &look, from) {
                rows.coarse(coarse);
            }
        }
    }

    // Then the rest, as many tiles at a time as there is to be memory for.
    let canvas = Canvas::new(out, width, height, rows);
    for (i, _) in seen.iter().enumerate().filter(|s| *s.1 == 0) {
        blank(&canvas, &look, from, said.size.tile(i as u64));
    }
    while !works.is_empty() {
        let mut samples = 0;
        let fits = works.iter().take_while(|w| {
            samples += w.samples();
            samples <= BATCH
        });
        let n = fits.count().max(1);
        let rest = works.split_off(n);
        let mut batch = std::mem::replace(&mut works, rest);
        damaged |= decode_blocks(&mut batch, |n| if first { n - less..n } else { 0..n }, workers, cancel)?;
        raise(&mut batch, |n| n.saturating_sub(2), workers, cancel)?;
        paint(&batch, &look, from, 0, &canvas, workers, cancel)?;
        let_go(batch, workers);
    }
    // (Of a file that ends early, the last block has no end either.)
    Ok(if short {
        Some(messages::INCOMPLETE.to_string())
    } else if damaged {
        Some(messages::DAMAGED_PART.to_string())
    } else {
        None
    })
}

/// Lets the memory go on a pool thread, when one is free: giving 100 MB back
/// to Windows takes longer than the last of the picture.
fn let_go(works: Vec<Work>, workers: usize) {
    let lease = (workers > 1).then(|| dfv_core::api::pool_for(1)).filter(|l| l.free() > 0);
    if let Some(lease) = lease {
        dfv_core::api::pool().spawn(move || {
            drop(works);
            drop(lease);
        });
    }
}

/// The page's colour where a tile is missing.
fn blank(canvas: &Canvas, look: &Look, from: (u32, u32), tile: [i32; 4]) {
    let [x0, y0, x1, y1] = look.place(tile, from, 0);
    let (x1, y1) = (x1.min(canvas.width), y1.min(canvas.height));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        // SAFETY: this runs before the tiles are painted, on one thread.
        unsafe { canvas.row(y, x0, x1) }.chunks_exact_mut(3).for_each(|p| p.copy_from_slice(&PAGE));
    }
    canvas.landed(y0, y1, x1 - x0);
}

/// Paints the tiles, made `1 / 2^reduce` of their size.
fn paint(works: &[Work], look: &Look, from: (u32, u32), reduce: usize, canvas: &Canvas, workers: usize, cancel: &AtomicI32) -> Result<(), Error> {
    let mut parts: Vec<(usize, usize, usize)> = Vec::new();
    for (i, work) in works.iter().enumerate() {
        let [_, y0, _, y1] = look.place(work.corners(), from, reduce);
        parts.extend((y0..y1).step_by(PAINT_ROWS).map(|y| (y, y0, i)));
    }
    parts.sort_unstable();
    run_tasks(parts.len(), workers, cancel, |n| {
        let (first, top, i) = parts[n];
        let [x0, _, x1, y1] = look.place(works[i].corners(), from, reduce);
        let (x1, end) = (x1.min(canvas.width), y1.min(canvas.height).min(first + PAINT_ROWS));
        if x0 >= x1 || first >= end {
            return Ok(());
        }
        let mut brush = Brush::new(look, &works[i], reduce, first - top)?;
        for y in first..end {
            // SAFETY: tiles don't overlap, no tile is here twice, and each of
            // its rows is in one part.
            brush.paint(unsafe { canvas.row(y, x0, x1) });
        }
        canvas.landed(first, end, x1 - x0);
        Ok(())
    })
}

/// The whole picture at an eighth of its size; None when there is no room
/// for it (it is only a first look).
fn coarse(works: &[Work], look: &Look, from: (u32, u32)) -> Option<Coarse> {
    let (width, height) = (look.width.div_ceil(Coarse::SCALE), look.height.div_ceil(Coarse::SCALE));
    let mut rgb = zeroes::<u8>(width as usize * height as usize * 3)?;
    rgb.fill(PAGE[0]);
    let canvas = Canvas::new(&mut rgb, width as usize, height as usize, &NoRows);
    paint(works, look, from, LOOK_LESS, &canvas, 1, &AtomicI32::new(0)).ok()?;
    Some(Coarse { width, height, rgb })
}
