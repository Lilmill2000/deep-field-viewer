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
mod rows;
pub(crate) mod samples;
mod tile;
pub(crate) mod wave;

pub(crate) use rows::ByRows;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::Mutex;

use self::boxes::{Said, Size};
use self::codestream::{Reader, Tile, Trouble};
use self::look::{Brush, Far, Look};
use self::tile::{decode_blocks, raise, Work};
use self::wave::zeroes;
use crate::budget::Budget;
use super::{zeroed, Array, Got, Read, Values};
use crate::error::{Error, ErrorKind};
use crate::mapped::Mapped;
use crate::messages;
use crate::rich::read::blank as blank_picture;
use crate::rich::{More, Picture};
use crate::small::{fits_room, said, slurp, Refused};
use crate::sniff::Kind;
use crate::store::{Coarse, Header, Opaque, Plan, RowsDone, Whole};
use crate::work::run_tasks;
use crate::{BAND, PAGE, RAM_SHARE};

/// How messages name the file.
const NAME: &str = "JPEG 2000";
const HOW: &str = "JPEG 2000 via imagecodecs";
/// Samples of the tiles that are decoded at the same time.
const BATCH: usize = 48 << 20;
/// Rows of a tile a thread paints at once.
const PAINT_ROWS: usize = 96;
/// Pictures of fewer pixels are there before a look at them could be.
const LOOK_PIXELS: usize = 2_000_000;
/// The resolutions a look leaves out: three, for an eighth of the size.
const LOOK_LESS: usize = Coarse::SCALE.trailing_zeros() as usize;

/// `_plan_array` for a JPEG 2000 file: the header here, the pixels at load.
pub(crate) fn plan(header: Header, budget: Budget) -> Result<(Header, Plan), Error> {
    let data = slurp(&header.file, budget, NAME, true).map_err(refused)?;
    planned(header, data, budget)
}

/// A JPEG 2000 inside another file (an icon), decoded, if `check` has nothing
/// against its size.
pub(super) fn whole(blob: &[u8], budget: Budget, check: &dyn Fn(u32, u32) -> Result<(), Refused>) -> Read {
    let bad = |e: Error| match e.kind {
        ErrorKind::TooBig | ErrorKind::Memory | ErrorKind::Cancelled => Refused::Error(e),
        _ => said("a JPEG 2000 that can't be read"),
    };
    if let Some(said) = Said::read(blob) {
        let look = Look::new(&said, false);
        check(look.width, look.height)?;
    }
    let (header, plan) = planned(Header::new(Path::new(""), Kind::Jpeg2k), Mapped::from_vec(blob.to_vec()), budget).map_err(bad)?;
    let (width, height) = (header.width as usize, header.height as usize);
    let Plan::Whole { decode, scratch } = plan else { return Err(said("a JPEG 2000 of another kind")) };
    crate::how::decodes(width, height, scratch + width as u128 * height as u128 * 6, 0, true).map_err(bad)?;
    let mut rgb = zeroed(width * height * 3)?;
    let warning = decode.decode(&mut rgb, &AtomicI32::new(0), budget.workers).map_err(bad)?;
    let array = Array { width, height, channels: 3, values: Values::U8(rgb) };
    Ok(Got { icc: header.icc, warning, ..Got::new(array) })
}

fn refused(r: Refused) -> Error {
    match r {
        Refused::Error(e) => e,
        Refused::Said(why) => unreadable(&why),
        Refused::Unidentified => Error::internal("unidentified"),
    }
}

fn planned(mut header: Header, data: Mapped, budget: Budget) -> Result<(Header, Plan), Error> {
    let said = Said::read(&data).ok_or_else(|| unreadable("there is no sound codestream in the file"))?;
    let look = Look::new(&said, false);
    if look.width == 0 || look.height == 0 {
        return Err(unreadable("the picture has no pixels"));
    }
    fits_room(look.width as usize, look.height as usize, 3, budget, NAME).map_err(refused)?;
    let stream = &data[said.boxes.stream.clone()];
    // Every 2^20 pixels of a picture that isn't blank take a byte and more,
    // five wavelets down: a few bytes that promise a huge one are refused
    // before anything is taken for it.
    // (A blank one that is whole ends as it should.)
    let pixels = look.width as u64 * look.height as u64;
    if pixels > 1 << 26 && pixels >> 20 > stream.len() as u64 && !stream.ends_with(&[0xFF, 0xD9]) {
        return Err(Error::damaged(messages::INCOMPLETE));
    }
    let share = (budget.ram as f64 * RAM_SHARE) as u128;
    let tables = needs::tables(&said, stream, share)?;
    let largest = Reader::open(stream, said.size.comps.len(), share, 1, &AtomicI32::new(0)).and_then(|r| r.largest(said.size.tiles()));
    let scratch = tables + largest.map_err(trouble)? + coefficients(&said, &look);
    header.width = look.width;
    header.height = look.height;
    header.bits = look.bits;
    header.grey = look.grey();
    header.alpha = look.alpha();
    header.icc = profile(&said, &look, &data);
    header.ppi = said.boxes.ppi;
    header.band_h = BAND;
    header.how = HOW.to_string();
    header.more = look.more().map(|(alpha, bits)| More { alpha, bits, brightened: false, measured: Some(false) });
    let work = Jp2Whole { data, said, share, scratch, more: header.more.is_some(), opaque: header.opaque.clone() };
    Ok((header, Plan::Whole { decode: Box::new(work), scratch }))
}

/// The file's profile, if it is for its colours.
fn profile(said: &Said, look: &Look, data: &[u8]) -> Option<Vec<u8>> {
    let wanted: &[u8; 4] = if look.grey() { b"GRAY" } else { b"RGB " };
    said.boxes.icc.clone().filter(|_| look.profiled()).map(|r| crate::room::profile(&data[r])).filter(|icc| icc.get(16..20) == Some(wanted))
}

/// Python's answer for a file its decoder does not read (`_unreadable`).
fn unreadable(why: &str) -> Error {
    Error::unreadable(messages::unreadable_kind(Some(NAME)), [format!("imagecodecs: {why}")]).final_()
}

fn trouble(t: Trouble) -> Error {
    match t {
        Trouble::Memory => no_memory(),
        Trouble::TooMuch => Error::damaged(messages::INCOMPLETE),
        Trouble::Damaged(why) => unreadable(&why),
    }
}

fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

// ---- its memory ----------------------------------------------------------------------------

/// Bytes for the coefficients of the tiles that are decoded at the same
/// time, and for the resolutions on the way (a quarter of the picture in
/// numbers of twice the size, a sixteenth beside it); and for the components
/// that are gathered (`gather`).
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
    let whole = |c: usize| size.comps[c].grid(size).map(|v| v as u128).into_iter().skip(2).product::<u128>();
    let gathered = look.astride(size).into_iter().map(whole).sum::<u128>();
    samples * if deep { 4 } else { 2 } * 13 / 8 + gathered * 2
}

// ---- the load ------------------------------------------------------------------------------

/// A JPEG 2000 file to decode at load.
struct Jp2Whole {
    data: Mapped,
    said: Said,
    /// Bytes that a tile's lists may take.
    share: u128,
    /// Bytes beside the frame.
    scratch: u128,
    /// It has more than the frame can.
    more: bool,
    opaque: Opaque,
}

/// Where the pixels go.
enum Target<'a> {
    /// 8-bit RGB, on the page.
    Frame(&'a mut [u8]),
    /// A picture with all that there is; None as long as that isn't more.
    Rich(&'a mut Option<Picture>, Budget),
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
        let look = Look::new(&self.said, false);
        if out.len() != look.width as usize * look.height as usize * 3 {
            return Err(Error::internal("the frame and the picture differ in size"));
        }
        self.read(look, Target::Frame(out), cancel, workers, rows)
    }

    fn rich(&self, _floats: bool, budget: Budget, cancel: &AtomicI32) -> Option<Result<crate::rich::Got, Error>> {
        let read = || {
            let mut picture = None;
            let share = budget.ram as f64 * RAM_SHARE;
            if self.scratch as f64 > share {
                let (w, h) = (self.said.size.x1 as u64, self.said.size.y1 as u64);
                return Err(Error::too_big(messages::check_need(NAME, w, h, self.scratch as f64, share)));
            }
            let target = Target::Rich(&mut picture, Budget { ram: budget.ram - (self.scratch as f64 / RAM_SHARE) as u64, ..budget });
            match self.read(Look::new(&self.said, true), target, cancel, budget.workers, &NoRows)? {
                Some(warning) => Err(Error::damaged(warning)),
                None => Ok(picture.map(crate::rich::Got::shown)),
            }
        };
        self.more.then(read).and_then(Result::transpose)
    }
}

impl Jp2Whole {
    fn read(&self, look: Look, to: Target, cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        if !crate::sys::room_for(0, wave::SPARE) {
            return Err(no_memory());
        }
        let stream = &self.data[self.said.boxes.stream.clone()];
        let reader = Reader::open(stream, self.said.size.comps.len(), self.share, workers, cancel);
        let result = reader.map_err(trouble).and_then(|r| decode(r, &self.said, look, to, &self.opaque, cancel, workers, rows));
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        result
    }
}

/// The frame, painted by many threads, and the bands of it that are done.
struct Canvas<'a> {
    out: *mut u8,
    /// The picture's row that is its first.
    top: usize,
    width: usize,
    height: usize,
    /// Bytes a pixel, and whether they are a rich picture's.
    size: usize,
    rich: bool,
    /// Something can be seen through.
    through: AtomicBool,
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
    fn new(out: &'a mut [u8], width: usize, height: usize, size: usize, rich: bool, rows: &'a dyn RowsDone) -> Canvas<'a> {
        let band = BAND as usize;
        assert_eq!(out.len(), width * height * size);
        Canvas {
            out: out.as_mut_ptr(),
            top: 0,
            width,
            height,
            size,
            rich,
            through: AtomicBool::new(false),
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
        let y = y.wrapping_sub(self.top);
        assert!(x0 <= x1 && x1 <= self.width && y < self.height);
        // SAFETY: inside the frame, as just checked; the rest is the caller's.
        unsafe { std::slice::from_raw_parts_mut(self.out.add((y * self.width + x0) * self.size), (x1 - x0) * self.size) }
    }

    /// `width` pixels of each of the rows `y0..y1` have landed.
    fn landed(&self, y0: usize, y1: usize, width: usize) {
        if self.left.is_empty() {
            return;
        }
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

/// Every tile, undecoded.
struct Lists {
    works: Vec<Work>,
    /// Of each of the picture's tiles, whether it is there.
    seen: Vec<u8>,
    short: bool,
    damaged: bool,
}

/// Every tile's lists: what is coded where. `each` is given a tile first.
fn lists(mut reader: Reader, said: &Said, look: &Look, cancel: &AtomicI32, each: &dyn Fn(&mut Tile)) -> Result<Lists, Error> {
    let (across, down) = said.size.tiles();
    let count = (across * down) as usize;
    let mut seen = zeroes::<u8>(count).ok_or_else(no_memory)?;
    let precisions = look.precisions();
    let (mut works, mut damaged) = (Vec::new(), false);
    while cancel.load(Ordering::Relaxed) == 0 {
        match reader.next_tile() {
            Ok(Some(mut tile)) => {
                let last = tile.last;
                // (One without data has no components.)
                let index = tile.counts.index as usize;
                if tile.counts.comps as usize == precisions.len() && seen.get(index) == Some(&0) {
                    each(&mut tile);
                    works.push(Work::new(tile, &precisions, &look.needed)?);
                    seen[index] = 1;
                }
                if last {
                    break;
                }
            }
            Ok(None) => break,
            Err(Trouble::Damaged(_) | Trouble::TooMuch) if !works.is_empty() => {
                damaged = true;
                break;
            }
            Err(t) => return Err(trouble(t)),
        }
    }
    if cancel.load(Ordering::Relaxed) != 0 {
        return Err(Error::cancelled());
    }
    let short = reader.short() || works.len() < count;
    drop(reader);
    if works.is_empty() {
        return Err(Error::damaged(messages::INCOMPLETE));
    }
    Ok(Lists { works, seen, short, damaged })
}

#[allow(clippy::too_many_arguments)]
fn decode(
    reader: Reader,
    said: &Said,
    mut look: Look,
    to: Target,
    opaque: &Opaque,
    cancel: &AtomicI32,
    workers: usize,
    rows: &dyn RowsDone,
) -> Result<Option<String>, Error> {
    let from = (said.size.x0, said.size.y0);
    let (width, height) = (look.width as usize, look.height as usize);
    let Lists { mut works, seen, short, mut damaged } = lists(reader, said, &look, cancel, &|_| {})?;

    // First the lowest resolutions of all of them, for a look.
    let least = works.iter().map(Work::resolutions).min().unwrap_or(1);
    // (A small one's transparency is looked at in full. And what lies between
    // two entries of a palette is another colour altogether.)
    let less = if width * height < LOOK_PIXELS || look.indexed { 0 } else { LOOK_LESS.min(least - 1) };
    let shown = less == LOOK_LESS && matches!(to, Target::Frame(_));
    let first = shown || look.maybe_alpha.is_some();
    if first {
        damaged |= decode_blocks(&mut works, &|n| 0..n - less, workers, cancel)?;
        raise(&mut works, &|n| n - 1 - less, workers, cancel)?;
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
            if let Some(coarse) = coarse(&works, &look, &said.size) {
                rows.coarse(coarse);
            }
        }
    }

    let (out, size, rich) = match to {
        Target::Frame(out) => (out, look.pixel(), false),
        Target::Rich(picture, budget) => {
            let Some((alpha, bits)) = look.more() else { return Ok(None) };
            let picture = picture.insert(blank_picture(Kind::Jpeg2k, 1, (look.width, look.height), alpha, bits, 0, budget)?);
            let size = picture.channels() * bits as usize / 8;
            (picture.samples.bytes_mut(), size, true)
        }
    };

    let detail = |n: usize| if first { n - less..n } else { 0..n };
    let mut far: Vec<Option<Far>> = look.needed.iter().map(|_| None).collect();
    // (Components that were transformed together stay together.)
    let mixed = works.iter().any(Work::is_mixed);
    for c in look.astride(&said.size).into_iter().filter(|&c| c > 2 || !mixed) {
        let (gathered, harmed) = gather(&mut works, c, &said.size, detail, workers, cancel)?;
        far[c] = Some(gathered);
        damaged |= harmed;
    }

    // Then the rest, as many tiles at a time as there is to be memory for.
    let canvas = Canvas::new(out, width, height, size, rich, rows);
    for (i, _) in seen.iter().enumerate().filter(|s| *s.1 == 0) {
        blank(&canvas, &look, from, said.size.tile(i as u64));
    }
    while !works.is_empty() {
        let rest = works.split_off(batch(&works));
        let mut batch = std::mem::replace(&mut works, rest);
        damaged |= decode_blocks(&mut batch, &detail, workers, cancel)?;
        raise(&mut batch, &|n| n.saturating_sub(2), workers, cancel)?;
        paint(&batch, &look, &far, from, 0, &canvas, workers, cancel)?;
        let_go(batch, workers);
    }
    if !damaged && !short && !canvas.through.load(Ordering::Relaxed) {
        opaque.tell();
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

/// How many of the tiles are decoded at the same time.
fn batch(works: &[Work]) -> usize {
    let mut samples = 0;
    let fits = works.iter().take_while(|w| {
        samples += w.samples();
        samples <= BATCH
    });
    fits.count().max(1)
}

/// Component `c` of the whole picture: some of its samples belong to pixels
/// of two tiles, or a tile has pixels and no sample for them (`Look::astride`).
/// From here on it is not the tiles' any more. Also whether a block was damaged.
fn gather(
    works: &mut [Work],
    c: usize,
    size: &Size,
    detail: impl Fn(usize) -> std::ops::Range<usize>,
    workers: usize,
    cancel: &AtomicI32,
) -> Result<(Far, bool), Error> {
    let mut far = Far::new(&size.comps[c], size)?;
    let mut damaged = false;
    let mut left = works;
    while !left.is_empty() {
        let n = batch(left);
        let (now, rest) = left.split_at_mut(n);
        // (Only this one of them, for the while.)
        let idle: Vec<Vec<bool>> = now.iter().map(|w| w.comps.iter().map(|c| c.idle).collect()).collect();
        for work in now.iter_mut() {
            work.comps.iter_mut().enumerate().for_each(|(i, own)| own.idle |= i != c);
        }
        damaged |= decode_blocks(now, &detail, workers, cancel)?;
        raise(now, &|n| n - 1, workers, cancel)?;
        for (work, idle) in now.iter_mut().zip(idle) {
            far.take(&work.comps[c])?;
            work.comps[c].let_go();
            work.comps.iter_mut().zip(idle).for_each(|(own, idle)| own.idle = idle);
            work.comps[c].idle = true;
        }
        left = rest;
    }
    Ok((far, damaged))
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
    let (x1, y0, y1) = (x1.min(canvas.width), y0.max(canvas.top), y1.min(canvas.top + canvas.height));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        // SAFETY: this runs before the tiles are painted, on one thread.
        let row = unsafe { canvas.row(y, x0, x1) };
        match look.raw {
            Some(_) => row.fill(0),
            None => row.chunks_exact_mut(3).for_each(|p| p.copy_from_slice(&PAGE)),
        }
    }
    canvas.landed(y0, y1, x1 - x0);
}

/// Paints the tiles, made `1 / 2^reduce` of their size; `far`: what was
/// gathered of the components, or empty.
#[allow(clippy::too_many_arguments)]
fn paint(
    works: &[Work],
    look: &Look,
    far: &[Option<Far>],
    from: (u32, u32),
    reduce: usize,
    canvas: &Canvas,
    workers: usize,
    cancel: &AtomicI32,
) -> Result<(), Error> {
    let mut parts: Vec<(usize, usize, usize)> = Vec::new();
    for (i, work) in works.iter().enumerate() {
        let [_, y0, _, y1] = look.place(work.corners(), from, reduce);
        parts.extend((y0.max(canvas.top)..y1.min(canvas.top + canvas.height)).step_by(PAINT_ROWS).map(|y| (y, y0, i)));
    }
    parts.sort_unstable();
    run_tasks(parts.len(), workers, cancel, |n| {
        let (first, top, i) = parts[n];
        let [x0, _, x1, y1] = look.place(works[i].corners(), from, reduce);
        let (x1, end) = (x1.min(canvas.width), y1.min(canvas.top + canvas.height).min(first + PAINT_ROWS));
        if x0 >= x1 || first >= end {
            return Ok(());
        }
        let mut brush = Brush::new(look, &works[i], far, reduce, first - top)?;
        let mut through = false;
        for y in first..end {
            // SAFETY: tiles don't overlap, no tile is here twice, and each of
            // its rows is in one part.
            through |= brush.paint(unsafe { canvas.row(y, x0, x1) }, canvas.rich);
        }
        canvas.through.fetch_or(through, Ordering::Relaxed);
        canvas.landed(first, end, x1 - x0);
        Ok(())
    })
}

/// The whole picture at an eighth of its size; None when there is no room
/// for it (it is only a first look).
fn coarse(works: &[Work], look: &Look, size: &Size) -> Option<Coarse> {
    let (from, whole) = ((size.x0, size.y0), [size.x0, size.y0, size.x1, size.y1].map(|v| v as i32));
    let (width, height) = (look.width.div_ceil(Coarse::SCALE), look.height.div_ceil(Coarse::SCALE));
    let mut rgb = zeroes::<u8>(width as usize * height as usize * 3)?;
    rgb.fill(PAGE[0]);
    let canvas = Canvas::new(&mut rgb, width as usize, height as usize, 3, false, &NoRows);
    paint(works, look, &[], from, LOOK_LESS, &canvas, 1, &AtomicI32::new(0)).ok()?;
    // Where the picture begins between two of its pixels, there may be one
    // more of them at its end: as the one beside it.
    let [_, _, x1, y1] = look.place(whole, from, LOOK_LESS);
    let (w, h, row) = (width as usize, height as usize, width as usize * 3);
    if 0 < x1 && x1 < w {
        for line in rgb.chunks_exact_mut(row) {
            let (done, open) = line.split_at_mut(x1 * 3);
            open.chunks_exact_mut(3).for_each(|p| p.copy_from_slice(&done[x1 * 3 - 3..]));
        }
    }
    if 0 < y1 && y1 < h {
        for y in y1..h {
            rgb.copy_within((y1 - 1) * row..y1 * row, y * row);
        }
    }
    Some(Coarse { width, height, rgb })
}
