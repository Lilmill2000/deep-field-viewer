//! The restart-marker parallel JPEG path (design §5.1, "Parallel path";
//! Appendix D.3-D.5): a port of `ImageStore._plan_jpeg` / `_load_jpeg` /
//! `_load_jpeg_part` (imaging.py:1134-1171, 1760-1810, 1851-1902) and of
//! `jpeg_parallel.locate`, `locate_part`, `_span`, `_piece` and
//! `decode_rows` (jpeg_parallel.py:610-863).
//!
//! A baseline JPEG with restart markers (every JPEG DFV writes) is cut into
//! runs of rows that start on a marker; each run becomes a little JPEG of its
//! own (the file's tables, the run's height, the run's bytes) that the
//! two-stage decoder's code reads on a pool thread, straight into the picture
//! when it can (P6-N3a). With chroma halved in height a run is decoded with a
//! neighbouring unit of rows above and below, so the upsampler sees what it
//! sees in the whole file. The pixels are libjpeg's, as of every other JPEG.
//!
//! The roads, as in Python:
//! 1. `locate` finds every restart marker. When they are not where the
//!    header says (a damaged or cut-short file), or a run can't be decoded,
//!    the file goes to the whole-file reader (`whole.rs`, the native stand-in
//!    for `_vips_road`): bands done again, `how = "JPEG via zune-jpeg"`.
//! 2. If the whole-file reader gives up too, `locate_part` finds the runs at
//!    the top whose markers are all there and in order: those are decoded
//!    and the rest left black, `how = "parallel JPEG, as far as it goes"`,
//!    with `DAMAGED_PART`. With not one run, the whole-file reader's error
//!    stands.
//!
//! The walk through a run's data is its check, too. A run that isn't clean, or
//! is of a kind the two stages don't take, is zune-jpeg's, and dfv_core's
//! Huffman check walks its data after that (zune, like libjpeg-turbo, draws a
//! damaged run without a word): a bad interval gives `DAMAGED_PART`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use zune_core::bytestream::ZCursor;
use zune_jpeg::JpegDecoder;

use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::jpeg::huffman;
use crate::jpeg::segments::JpegPlan;
use crate::jpeg::two_stage;
use crate::jpeg::whole::{self, WholeJpeg};
use crate::mapped::Mapped;
use crate::messages;
use crate::room;
use crate::sink::{RowSink, Upright};
use crate::sniff::Kind;
use crate::store::{Header, Outcome, Plan, Store};
use crate::sys::spare;
use crate::work::{run_tasks, run_tasks_in, spread_order};
use crate::BAND;

/// `how` while the parallel path reads the file (design §7).
pub const HOW: &str = "parallel JPEG";

/// `how` when only the top of the file could be read (imaging.py:1808).
pub const HOW_PART: &str = "parallel JPEG, as far as it goes";

/// The marker search reads the scan in chunks of this many bytes, one task
/// each (`_SCAN_CHUNK`, jpeg_parallel.py:607).
pub const SCAN_CHUNK: usize = 4 << 20;

/// Bands taller than this are not decoded whole: runs are (imaging.py:1163).
const BY_ROWS_OVER: u32 = 4096;

/// Bands to a run of rows when one worker does them all.
const ALONE_BANDS: usize = 4;

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// `math.lcm` of two positive numbers.
fn lcm(a: u32, b: u32) -> u64 {
    a as u64 / gcd(a, b) as u64 * b as u64
}

/// A JPEG read by the parallel path, with the whole-file reader behind it.
pub struct ParallelJpeg {
    data: Arc<Mapped>,
    plan: JpegPlan,
    whole: WholeJpeg,
    turn: u8,
    /// Bands of `lcm(seg_h, 128)` rows would be over 4096 rows: runs of
    /// rows are the tasks instead, and bands are 128 rows.
    by_rows: bool,
    /// Tests: the whole-file reader gives this error instead of reading,
    /// so that the `locate_part` road can be taken on purpose.
    #[cfg(test)]
    whole_fails: Option<Error>,
}

impl ParallelJpeg {
    /// The picture is shown as stored (held reduced, P4-13): its runs go
    /// where they are stored.
    pub(crate) fn as_stored(&mut self) {
        self.turn = 1;
    }

    /// The reader behind it.
    pub(crate) fn whole(&self) -> &WholeJpeg {
        &self.whole
    }

    /// The picture's rows given on as they are made, and not held: `each(r, give)` once for
    /// every run of `rows` rows, on `workers` threads at once, from the top on. False: a
    /// run isn't as it must be, and what was given on is of no use.
    pub(crate) fn give(
        &self,
        rows: u32,
        workers: usize,
        cancel: &AtomicI32,
        each: &(dyn Fn(usize, &mut two_stage::Give) -> Result<(), Error> + Sync),
    ) -> Result<bool, Error> {
        let (plan, data) = (&self.plan, &self.data[..]);
        let Some(loc) = locate(plan, data, workers, cancel)? else { return Ok(false) };
        let bad = AtomicBool::new(false);
        let done = run_tasks(plan.height.div_ceil(rows) as usize, workers, cancel, |r| {
            let (y0, y1) = (r as u32 * rows, plan.height.min((r as u32 + 1) * rows));
            each(r, &mut |take| {
                let p = piece(plan, &loc, data, y0, y1)?;
                let end = two_stage::give_rows(&p.bytes, plan.width, p.rows, y0 - p.top..y1 - p.top, cancel, &mut |y, px| take((p.top as usize) + y, px))?;
                if !is_clean(plan, &loc, &p, y1, end) {
                    bad.store(true, Ordering::Relaxed);
                    return Err(Error::internal("a run of JPEG rows is damaged"));
                }
                Ok(())
            })
        });
        if bad.load(Ordering::Relaxed) {
            return Ok(false);
        }
        done.map(|()| true)
    }

    /// The rows from which on a run may begin.
    pub(crate) fn unit(&self) -> u32 {
        self.plan.seg_h
    }
}

/// The planner's parallel JPEG slot (`_plan_jpeg`, imaging.py:1134-1171).
/// None when `read_plan` would give None (no restart markers, progressive,
/// CMYK, ...: the whole-file reader's file).
pub(crate) fn plan_parallel(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    if kind != Kind::Jpeg {
        return Ok(None);
    }
    let (header, data, jpeg) = whole::read(path, budget)?;
    plan_parallel_from(header, data, &jpeg)
}

/// `plan_parallel` on a file already mapped and walked (also a JPEG inside
/// another file: `Store::open_range`).
pub(crate) fn plan_parallel_from(
    header: Header,
    data: Arc<Mapped>,
    jpeg: &Result<crate::jpeg::segments::JpegHeader, crate::jpeg::segments::WalkError>,
) -> Result<Option<(Header, Plan)>, Error> {
    let Ok(jpeg) = jpeg else { return Ok(None) };
    let plan = match &jpeg.plan {
        Ok(plan) => plan.clone(),
        Err(_) => return Ok(None),
    };
    // libvips still reads the header, as for any JPEG (`_plan_vips`): the
    // size, the turn, the profile and the resolution come from there.
    let (mut header, whole) = whole::prepare(header, data.clone(), jpeg)?;
    let turn = header.turn;
    if header.stored_size() != (plan.width, plan.height) {
        // The whole-file reader sees another picture in the file: it reads it.
        let scratch = if turn != 1 { header.width as u128 * header.height as u128 * 3 } else { 0 };
        return Ok(Some((header, Plan::Whole { decode: Box::new(whole), scratch })));
    }
    let seg_h = plan.seg_h;
    // Bands decoded on their own must start on a restart marker, like a
    // TIFF's strips; markers too far apart for that are decoded run by run.
    let band_h = lcm(seg_h, BAND);
    let by_rows = band_h > BY_ROWS_OVER as u64;
    header.band_h = if by_rows { BAND } else { band_h as u32 };
    header.how = HOW.to_string();
    // A worker's own share: the decoded run with the rows around it that
    // subsampled colour needs, twice when it can't go straight into the picture.
    let twice = if plan.context || turn != 1 { 2 } else { 1 };
    let scratch = (header.band_h as u128 + 2 * seg_h as u128) * plan.width as u128 * 3 * twice;
    let jpeg = ParallelJpeg {
        data,
        plan,
        whole,
        turn,
        by_rows,
        #[cfg(test)]
        whole_fails: None,
    };
    Ok(Some((header, Plan::Parallel { jpeg: Box::new(jpeg), scratch })))
}

// -- Finding the restart markers -----------------------------------------------

/// Where each restart interval's data lies, for the rows `0..height`: the
/// whole picture (`locate`) or its top (`locate_part`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    /// Rows this covers (the picture's height, or fewer).
    pub height: u32,
    /// Restart intervals in those rows.
    pub intervals: u64,
    /// MCUs in those intervals (`min(mcus, intervals * restart)`).
    pub mcus: u64,
    /// Where each interval's data starts (after its marker) and ends (at the
    /// next marker, or the scan's end).
    pub starts: Vec<usize>,
    pub ends: Vec<usize>,
}

/// What one chunk of the scan holds.
#[derive(Debug, Default)]
struct Chunk {
    /// Restart markers (their `FF`) before the scan's end, and their numbers.
    marks: Vec<usize>,
    numbers: Vec<u8>,
    /// The first other marker: the scan's end.
    end: Option<usize>,
    /// More restart markers than the header allows (none kept then).
    many: bool,
}

/// One chunk of `_find_markers` (jpeg_parallel.py:686-722): the `FF` bytes
/// at `lo .. lo + SCAN_CHUNK` (each with the byte after it, one past the
/// chunk). In scan data `FF` is followed by `00` (a stuffed byte), a
/// restart marker or more `FF` (fill); anything else ends the scan. At most
/// `cap` markers are kept.
fn scan_chunk(buf: &[u8], lo: usize, cap: usize) -> Result<Chunk, Error> {
    let hi = buf.len().min(lo.saturating_add(SCAN_CHUNK + 1));
    let mut out = Chunk::default();
    if hi <= lo + 1 {
        return Ok(out);
    }
    let last = hi - 1; // an FF here has its follower at `last`
    let mut p = lo;
    while p < last {
        let Some(n) = buf[p..last].iter().position(|&b| b == 0xFF) else { break };
        let at = p + n;
        let after = buf[at + 1];
        if after == 0x00 || after == 0xFF {
            p = at + 1;
        } else if after & 0xF8 == 0xD0 {
            if out.marks.len() >= cap {
                out.many = true;
                out.marks.clear();
                out.numbers.clear();
                return Ok(out);
            }
            room::more(&mut out.marks, 1)?;
            out.marks.push(at);
            out.numbers.push(after);
            p = at + 2;
        } else {
            out.end = Some(at);
            break;
        }
    }
    Ok(out)
}

/// The markers of the scan, in file order (`_find_markers`,
/// jpeg_parallel.py:675-774).
struct Markers {
    marks: Vec<usize>,
    numbers: Vec<u8>,
    end: Option<usize>,
    /// More markers than the header allows.
    many: bool,
}

/// Search the scan in chunks on the pool (from the loading thread, never
/// from a task: design §4.5). Chunks are taken in file order up to the one
/// holding the scan's end; chunks past an end already found are not searched.
///
/// Python lets a chunk past the end that is full of markers spoil the
/// search when it happens to run before the end is found (a race); here the
/// chunks are judged in file order only, so the answer never depends on timing.
fn find_markers(plan: &JpegPlan, buf: &[u8], workers: usize, cancel: &AtomicI32) -> Result<Markers, Error> {
    let first = plan.scan;
    let size = buf.len();
    let cap = plan.intervals.saturating_sub(1).min(usize::MAX as u64) as usize;
    let n = if first < size { (size - first).div_ceil(SCAN_CHUNK) } else { 0 };
    let stop = AtomicUsize::new(size);
    let found: Vec<Mutex<Option<Chunk>>> = (0..n).map(|_| Mutex::new(None)).collect();
    run_tasks(n, workers, cancel, |k| {
        let lo = first + k * SCAN_CHUNK;
        if lo > stop.load(Ordering::Acquire) {
            return Ok(()); // past the scan's end: nothing here is image data
        }
        let chunk = scan_chunk(buf, lo, cap)?;
        if let Some(end) = chunk.end {
            stop.fetch_min(end, Ordering::AcqRel);
        }
        *found[k].lock().unwrap_or_else(|p| p.into_inner()) = Some(chunk);
        Ok(())
    })?;
    let mut out = Markers { marks: Vec::new(), numbers: Vec::new(), end: None, many: false };
    for slot in found {
        let Some(chunk) = slot.into_inner().unwrap_or_else(|p| p.into_inner()) else { break };
        if chunk.many {
            out.many = true;
            break;
        }
        room::more(&mut out.marks, chunk.marks.len())?;
        room::more(&mut out.numbers, chunk.numbers.len())?;
        out.marks.extend_from_slice(&chunk.marks);
        out.numbers.extend_from_slice(&chunk.numbers);
        if out.marks.len() > cap {
            out.many = true;
            break;
        }
        if chunk.end.is_some() {
            out.end = chunk.end;
            break;
        }
    }
    Ok(out)
}

/// `locate` (jpeg_parallel.py:610-631; Appendix D.3): every restart marker,
/// or None when they are not where the header says (a damaged or cut-short
/// file), or the scan is shorter than any picture of the header's size can
/// be. Err only when cancelled (or a search task panicked).
pub fn locate(plan: &JpegPlan, data: &[u8], workers: usize, cancel: &AtomicI32) -> Result<Option<Located>, Error> {
    let m = find_markers(plan, data, workers, cancel)?;
    let Some(end) = m.end else { return Ok(None) };
    if m.many || m.marks.is_empty() {
        return Ok(None);
    }
    // A block of 64 coefficients takes two bits at the very least.
    if ((end - plan.scan) as u128) * 4 < plan.blocks as u128 {
        return Ok(None);
    }
    let in_order = m.numbers.iter().enumerate().all(|(k, &n)| n as usize == 0xD0 + k % 8);
    if m.marks.len() as u64 != plan.intervals - 1 || data.get(end + 1) != Some(&0xD9) || !in_order {
        return Ok(None);
    }
    let from = std::iter::once(plan.scan).chain(m.marks.iter().map(|&at| at + 2));
    let starts = room::collected(m.marks.len() + 1, from)?;
    let mut ends = m.marks;
    room::more(&mut ends, 1)?;
    ends.push(end);
    Ok(Some(Located { height: plan.height, intervals: plan.intervals, mcus: plan.mcus, starts, ends }))
}

/// `locate_part` (jpeg_parallel.py:634-672; Appendix D.5): for a file
/// `locate` turned down, the rows at its top whose restart intervals are all
/// there, each ended by the marker numbered next in order; None when not
/// one unit of rows is (or the file has more markers than the header
/// allows). Err only when cancelled.
pub fn locate_part(plan: &JpegPlan, data: &[u8], workers: usize, cancel: &AtomicI32) -> Result<Option<Located>, Error> {
    let m = find_markers(plan, data, workers, cancel)?;
    if m.many {
        return Ok(None);
    }
    let total = plan.intervals as usize;
    let count = m.numbers.iter().enumerate().position(|(k, &n)| n as usize != 0xD0 + k % 8).unwrap_or(m.numbers.len());
    let count = count.min(total - 1);
    // The last interval ends at the scan's end.
    let whole = count + usize::from(count == total - 1 && m.end.is_some());
    let (rows, intervals) = if whole >= total {
        (plan.height, total)
    } else {
        let units = (whole as u64 / plan.unit_intervals) as usize;
        let rows = (plan.height as u64).min(units as u64 * plan.seg_h as u64) as u32;
        (rows, units * plan.unit_intervals as usize)
    };
    if rows < 1 {
        return Ok(None);
    }
    let mut ends = m.marks;
    ends.truncate(count);
    if whole > count {
        room::more(&mut ends, 1)?;
        ends.push(m.end.expect("counted"));
    }
    ends.truncate(intervals);
    let from = std::iter::once(plan.scan).chain(ends[..ends.len() - 1].iter().map(|&at| at + 2));
    let starts = room::collected(ends.len(), from)?;
    let mcus = plan.mcus.min(intervals as u64 * plan.restart as u64);
    Ok(Some(Located { height: rows, intervals: intervals as u64, mcus, starts, ends }))
}

// -- Decoding runs of rows --------------------------------------------------------

/// `_span` (jpeg_parallel.py:777-795; Appendix D.4): the restart intervals
/// `i0..i1` decoded for rows `y0..y1`, the first row they hold and how many.
fn span(plan: &JpegPlan, loc: &Located, y0: u32, y1: u32) -> Result<(usize, usize, u32, u32), Error> {
    let (seg_h, height) = (plan.seg_h, loc.height);
    if y0 % seg_h != 0 || !(y0 < y1 && y1 <= height) || (y1 % seg_h != 0 && y1 != height) {
        return Err(Error::internal(format!("rows {y0}-{y1} don't start and end on restart markers")));
    }
    let units = height.div_ceil(seg_h);
    let (mut u0, mut u1) = (y0 / seg_h, y1.div_ceil(seg_h));
    if plan.context {
        // The chroma upsampler leans on the rows just outside: decode a neighbour too.
        u0 = u0.saturating_sub(1);
        u1 = (u1 + 1).min(units);
    }
    let per = plan.unit_intervals;
    let i0 = (u0 as u64 * per) as usize;
    let i1 = (loc.intervals.min(u1 as u64 * per)) as usize;
    let top = u0 * seg_h;
    let rows = ((height as u64).min(u1 as u64 * seg_h as u64) - top as u64) as u32;
    Ok((i0, i1, top, rows))
}

/// A run of rows as a JPEG of its own (`_piece`, jpeg_parallel.py:798-817).
pub struct Piece {
    /// The file's kept header with this run's height, the run's intervals
    /// (markers renumbered from 0), and `FF D9`.
    pub bytes: Vec<u8>,
    /// The first row it holds, and how many.
    pub top: u32,
    pub rows: u32,
    /// The restart intervals in it.
    pub i0: usize,
    pub i1: usize,
}

impl Piece {
    /// The MCUs its scan must hold.
    fn mcus(&self, plan: &JpegPlan, loc: &Located) -> u64 {
        let restart = plan.restart as u64;
        loc.mcus.min(self.i1 as u64 * restart).saturating_sub(self.i0 as u64 * restart)
    }
}

/// `_piece`: a complete little JPEG holding rows `y0..y1` (and, with
/// subsampled chroma, a neighbouring unit above and below).
pub fn piece(plan: &JpegPlan, loc: &Located, data: &[u8], y0: u32, y1: u32) -> Result<Piece, Error> {
    let (i0, i1, top, rows) = span(plan, loc, y0, y1)?;
    let (a, b) = (loc.starts[i0], loc.ends[i1 - 1]);
    if a > b || b > data.len() || plan.hpos + 1 >= plan.head.len() {
        return Err(Error::internal("a run of JPEG rows lies outside the file"));
    }
    let head = &plan.head;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(head.len() + (b - a) + 2)
        .map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    bytes.extend_from_slice(head);
    bytes[plan.hpos] = (rows >> 8) as u8;
    bytes[plan.hpos + 1] = rows as u8;
    bytes.extend_from_slice(&data[a..b]);
    if i0 % 8 != 0 && i1 - i0 > 1 {
        // Restart markers count 0-7 from the top of a scan: renumber this run's.
        for k in 0..i1 - i0 - 1 {
            bytes[head.len() + loc.ends[i0 + k] - a + 1] = 0xD0 + (k % 8) as u8;
        }
    }
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    Ok(Piece { bytes, top, rows, i0, i1 })
}

/// Rows `y0..y1` of `p` into `out`, packed, by the two stages' own decoder, whose walk
/// is the check, too (P6-N3a). False: they aren't clean, or not of a kind it
/// takes; zune decodes them (again), then.
fn decode_clean(plan: &JpegPlan, loc: &Located, p: &Piece, y0: u32, y1: u32, out: &mut [u8]) -> Result<bool, Error> {
    let never = AtomicI32::new(0);
    let end = two_stage::decode_rows_on_this_thread(&p.bytes, plan.width, p.rows, y0 - p.top..y1 - p.top, out, &never, &|_| {})?;
    Ok(is_clean(plan, loc, p, y1, end))
}

/// Whether `end` is how a run whose rows were read down to `y1` must end.
fn is_clean(plan: &JpegPlan, loc: &Located, p: &Piece, y1: u32, end: Option<huffman::End>) -> bool {
    // (The rows below these, if any, are another run's to check.)
    let ended = |e: &huffman::End| p.top + p.rows > y1 || (e.clean && e.at == p.bytes.len() - 2);
    end.is_some_and(|e| ended(&e) && e.mcus == p.mcus(plan, loc) && e.restart == plan.restart as u64)
}

/// `decode_rows` (jpeg_parallel.py:825-863): decode rows `y0..y1` of the
/// picture as stored into `out` (rows `stride` bytes apart, `width * 3`
/// used of each). Straight into `out` when it is packed (and, for zune, the run
/// holds exactly those rows); else by a buffer.
///
/// Gives true when the compressed data of these rows (or of the neighbouring
/// rows decoded with them) is found damaged; the pixels are
/// there either way. A check that can't read the tables has nothing to say
/// (false). A zune error is `_damaged`'s (whole.rs), a size other than
/// `(rows, width)` the "wrong size" Internal error.
pub fn decode_rows(
    plan: &JpegPlan,
    loc: &Located,
    data: &[u8],
    y0: u32,
    y1: u32,
    out: &mut [u8],
    stride: usize,
) -> Result<bool, Error> {
    let row = plan.width as usize * 3;
    let n = (y1 - y0) as usize;
    if stride < row || out.len() < (n - 1) * stride + row {
        return Err(Error::internal(format!("{n} rows of {row} bytes, {stride} apart, do not fit in {} bytes", out.len())));
    }
    if stride != row {
        let mut packed = room::filled(n * row)?;
        let hit = decode_rows(plan, loc, data, y0, y1, &mut packed, row)?;
        for (to, from) in out.chunks_mut(stride).zip(packed.chunks_exact(row)) {
            to[..row].copy_from_slice(from);
        }
        return Ok(hit);
    }
    let out = &mut out[..n * row];
    let p = piece(plan, loc, data, y0, y1)?;
    let (restart, mcus) = (plan.restart as u64, p.mcus(plan, loc));
    if decode_clean(plan, loc, &p, y0, y1, out)? {
        return Ok(false);
    }
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(&p.bytes[..]), whole::options());
    dec.decode_headers().map_err(|e| whole::damaged(&whole::zune_words(&e)))?;
    let size = p.rows as usize * row;
    if dec.dimensions() != Some((plan.width as usize, p.rows as usize)) || dec.output_buffer_size() != Some(size) {
        return Err(Error::internal(messages::JPEG_RUN_WRONG_SIZE));
    }
    if size == out.len() {
        dec.decode_into(out).map_err(|e| whole::damaged(&whole::zune_words(&e)))?;
    } else {
        let mut px = Vec::new();
        px.try_reserve_exact(size).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        px.resize(size, 0);
        dec.decode_into(&mut px).map_err(|e| whole::damaged(&whole::zune_words(&e)))?;
        let skip = (y0 - p.top) as usize;
        out.copy_from_slice(&px[skip * row..(skip + n) * row]);
    }
    if !crate::jpeg::damage_check() {
        return Ok(false);
    }
    let body = &p.bytes[plan.head.len()..p.bytes.len() - 2];
    // An Err (tables the check can't read): nothing to say.
    Ok(matches!(dfv_core::api::jpeg_check(&plan.head, body, restart as usize, mcus), Ok(k) if k > 0))
}

// -- The load ------------------------------------------------------------------------

/// Rows `y0..y1` of `target` filled by `f(rows, stride)`: in place when the
/// sink has them, else in a buffer that is then put.
fn into_sink<T>(
    target: &dyn RowSink,
    row: usize,
    y0: u32,
    y1: u32,
    f: impl FnOnce(&mut [u8], usize) -> Result<T, Error>,
) -> Result<T, Error> {
    if let Some(rows) = target.direct(y0, y1) {
        return f(rows.data, rows.stride);
    }
    let size = (y1 - y0) as usize * row;
    let mut buf = Vec::new();
    buf.try_reserve_exact(size).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    buf.resize(size, 0);
    let t = f(&mut buf, row)?;
    target.put(y0, &buf, row)?;
    Ok(t)
}

/// `_load_jpeg` (imaging.py:1851-1902), then `_vips_road` and
/// `_load_jpeg_part` when it fails.
pub(crate) fn load(store: &Store, p: &ParallelJpeg, sink: &dyn RowSink) -> Result<Outcome, Error> {
    let status = store.status();
    if status.cancelled() {
        return Err(Error::cancelled());
    }
    let found = match locate(&p.plan, &p.data, store.workers(), status.cancel_flag()) {
        Ok(found) => found,
        Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
        Err(_) => None,
    };
    if let Some(loc) = found {
        match decode_all(store, p, &loc, sink) {
            Ok(damaged) => {
                let warning = damaged.then(|| messages::DAMAGED_PART.to_string());
                return Ok(Outcome { warning, how: HOW.to_string(), rows: store.header().height });
            }
            Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
            Err(_) if status.cancelled() => return Err(Error::cancelled()),
            // A run zune can't get through, or memory ran short: the whole
            // file is read again from the top.
            Err(_) => {}
        }
    }
    whole_road(store, p, sink)
}

/// Every band to do again, and what the failed road wrote blanked
/// (`_drop_tasks`, imaging.py:1730-1741).
fn start_again(store: &Store, sink: &dyn RowSink) {
    // The roads after this one take the rows top to bottom.
    store.status().no_spread();
    store.status().reset_bands();
    if let Some(frame) = sink.as_frame() {
        // SAFETY: every task of the road that gave up has ended (run_tasks
        // and the whole-file decode return only then), and nothing of it
        // still holds rows of the frame.
        unsafe { frame.start_again() };
    }
}

/// `_vips_road` (imaging.py:1743-1758): the whole-file reader from the top,
/// and `_load_jpeg_part` when it gives up.
fn whole_road(store: &Store, p: &ParallelJpeg, sink: &dyn RowSink) -> Result<Outcome, Error> {
    let status = store.status();
    start_again(store, sink);
    if status.cancelled() {
        return Err(Error::cancelled());
    }
    let refused = spare::times();
    #[cfg(test)]
    let tried = match &p.whole_fails {
        Some(e) => Err(e.clone()),
        None => store.load_whole(&p.whole, sink),
    };
    #[cfg(not(test))]
    let tried = store.load_whole(&p.whole, sink);
    let why = match tried {
        Ok(outcome) => return Ok(Outcome { how: whole::HOW.to_string(), ..outcome }),
        // zune gave up (its words made `_damaged`'s error): the runs at the top may still be had.
        // (Not when it gave up for want of memory.)
        Err(e) if matches!(e.kind, ErrorKind::Damaged | ErrorKind::Unreadable) && spare::times() == refused => e,
        Err(e) => return Err(e),
    };
    start_again(store, sink);
    if status.cancelled() {
        return Err(Error::cancelled());
    }
    let part = match locate_part(&p.plan, &p.data, store.workers(), status.cancel_flag()) {
        Ok(Some(part)) => part,
        Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
        _ => return Err(why),
    };
    decode_part(store, p, &part, sink)?;
    Ok(Outcome { warning: Some(messages::DAMAGED_PART.to_string()), how: HOW_PART.to_string(), rows: store.header().height })
}

/// Rows of a picture stored turned can only go into a Frame (design §3.2).
fn upright<'a>(sink: &'a dyn RowSink, p: &ParallelJpeg) -> Result<Upright<'a>, Error> {
    let frame = sink
        .as_frame()
        .ok_or_else(|| Error::internal("a picture stored turned can only be loaded into a Frame"))?;
    Upright::new(frame, p.turn, p.plan.width, p.plan.height)
}

/// Every run decoded on the pool (imaging.py:1871-1898). True when the check
/// found a run damaged.
fn decode_all(store: &Store, p: &ParallelJpeg, loc: &Located, sink: &dyn RowSink) -> Result<bool, Error> {
    let status = store.status();
    let cancel = status.cancel_flag();
    let plan = &p.plan;
    let (sh, seg_h) = (plan.height, plan.seg_h);
    let row = plan.width as usize * 3;
    let data = &p.data[..];
    let damaged = AtomicBool::new(false);
    let fill = |target: &dyn RowSink, y0: u32, y1: u32| -> Result<(), Error> {
        if into_sink(target, row, y0, y1, |out, stride| decode_rows(plan, loc, data, y0, y1, out, stride))? {
            damaged.store(true, Ordering::Relaxed);
        }
        Ok(())
    };
    // Rows that must arrive in order get one worker, which takes them in order.
    let workers = if sink.in_order() { 1 } else { store.workers() };
    let band_h = store.header().band_h;
    if p.turn == 1 && !p.by_rows {
        // A task a band: bands start on restart markers.
        let tasks = sh.div_ceil(band_h) as usize;
        // One worker: the rows around a run are read twice, so runs of more bands (the
        // first alone, to be seen soon) cost less (P6-N3a).
        let each = if workers == 1 && plan.context && !status.spread() { ALONE_BANDS } else { 1 };
        let runs = 1 + (tasks - 1).div_ceil(each);
        let run = |t: usize| {
            let bands = if t == 0 { 0..1 } else { (t - 1) * each + 1..(t * each + 1).min(tasks) };
            let rows_of = |b: usize| (b as u32 * band_h, sh.min((b as u32 + 1) * band_h));
            let (y0, y1) = (rows_of(bands.start).0, rows_of(bands.end - 1).1);
            let together = if each > 1 { sink.direct(y0, y1) } else { None };
            if let Some(rows) = together {
                debug_assert_eq!(rows.stride, row, "a sink's own rows are packed");
                if !decode_clean(plan, loc, &piece(plan, loc, data, y0, y1)?, y0, y1, rows.data)? {
                    for (b, out) in bands.clone().zip(rows.data.chunks_mut(band_h as usize * row)) {
                        let (y0, y1) = rows_of(b);
                        if decode_rows(plan, loc, data, y0, y1, out, row)? {
                            damaged.store(true, Ordering::Relaxed);
                        }
                    }
                }
                bands.for_each(|b| status.mark_band(b));
                return Ok(());
            }
            for b in bands {
                let (y0, y1) = rows_of(b);
                fill(sink, y0, y1)?;
                status.mark_band(b);
            }
            Ok(())
        };
        if status.spread() {
            // A big picture: its intervals in the spread order, a coarse
            // whole first (PHASE4_DESIGN 8.1).
            run_tasks_in(&spread_order(runs), workers, cancel, run)?;
        } else {
            run_tasks(runs, workers, cancel, run)?;
        }
    } else if p.turn == 1 {
        status.no_spread();
        // `_row_tasks` (imaging.py:1461-1486): runs of any height, each once;
        // a band is done when the last run touching it is in.
        let step = seg_h * (64 / seg_h).max(1);
        let tasks = sh.div_ceil(step) as usize;
        let waiting: Vec<AtomicUsize> = (0..status.bands()).map(|_| AtomicUsize::new(0)).collect();
        for t in 0..tasks as u32 {
            let (y0, y1) = (t * step, sh.min(t * step + step));
            for b in y0 / band_h..=(y1 - 1) / band_h {
                waiting[b as usize].fetch_add(1, Ordering::Relaxed);
            }
        }
        run_tasks(tasks, workers, cancel, |t| {
            let y0 = t as u32 * step;
            let y1 = sh.min(y0 + step);
            fill(sink, y0, y1)?;
            for b in y0 / band_h..=(y1 - 1) / band_h {
                if waiting[b as usize].fetch_sub(1, Ordering::AcqRel) == 1 {
                    status.mark_band(b as usize);
                }
            }
            Ok(())
        })?;
    } else {
        // Stored sideways or mirrored: each run as stored goes where turning
        // the picture upright puts it; the bands are done when all of it is in.
        let up = upright(sink, p)?;
        let step = seg_h * (BAND / seg_h).max(1);
        let tasks = sh.div_ceil(step) as usize;
        run_tasks(tasks, store.workers(), cancel, |t| {
            let y0 = t as u32 * step;
            fill(&up, y0, sh.min(y0 + step))
        })?;
        drop(up);
        for b in 0..status.bands() {
            status.mark_band(b);
        }
    }
    Ok(damaged.load(Ordering::Relaxed))
}

/// `_load_jpeg_part` (imaging.py:1760-1810), with the picture held whole:
/// the rows of `part` decoded, a run zune can't get through left black, and
/// the rows below it black.
fn decode_part(store: &Store, p: &ParallelJpeg, part: &Located, sink: &dyn RowSink) -> Result<(), Error> {
    let status = store.status();
    let cancel = status.cancel_flag();
    let plan = &p.plan;
    let (sh, seg_h, good) = (plan.height, plan.seg_h, part.height);
    let row = plan.width as usize * 3;
    let data = &p.data[..];
    let step = seg_h * (BAND / seg_h).max(1);
    let tasks = good.div_ceil(step) as usize;
    let run = |target: &dyn RowSink, y0: u32, y1: u32| -> Result<(), Error> {
        into_sink(target, row, y0, y1, |out, stride| {
            if let Err(e) = decode_rows(plan, part, data, y0, y1, out, stride) {
                if e.kind == ErrorKind::Memory {
                    return Err(e);
                }
                for i in 0..(y1 - y0) as usize {
                    out[i * stride..i * stride + row].fill(0);
                }
            }
            Ok(())
        })
    };
    if p.turn == 1 {
        let workers = if sink.in_order() { 1 } else { store.workers() };
        run_tasks(tasks, workers, cancel, |t| {
            let y0 = t as u32 * step;
            run(sink, y0, good.min(y0 + step))
        })?;
        if sink.as_frame().is_none() {
            // A Frame's rows below are black already; any other sink is given them.
            let zeros = crate::room::filled(step as usize * row)?;
            let mut y0 = good;
            while y0 < sh {
                let y1 = sh.min(y0 + step);
                sink.put(y0, &zeros[..(y1 - y0) as usize * row], row)?;
                y0 = y1;
            }
        }
    } else {
        let up = upright(sink, p)?;
        run_tasks(tasks, store.workers(), cancel, |t| {
            let y0 = t as u32 * step;
            run(&up, y0, good.min(y0 + step))
        })?;
    }
    for b in 0..status.bands() {
        status.mark_band(b);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg::segments::read_plan;
    use std::path::PathBuf;

    const PLENTY: Budget = Budget { ram: 64 << 30, workers: 8 };

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures").join(name)
    }

    #[test]
    fn lcm_as_math_lcm() {
        assert_eq!(lcm(16, 128), 128);
        assert_eq!(lcm(80, 128), 640);
        assert_eq!(lcm(24, 128), 384);
        assert_eq!(lcm(528, 128), 4224);
        assert_eq!(lcm(4096, 128), 4096);
    }

    /// A plan with `intervals` intervals for hand-made scans.
    fn plan_for(scan: usize, intervals: u64) -> JpegPlan {
        JpegPlan {
            width: 16,
            height: 8 * intervals as u32,
            bands: 1,
            sampling: vec![(1, 1)],
            subsampling: "444",
            restart: 2,
            intervals,
            mcu_w: 8,
            mcu_h: 8,
            per_row: 2,
            mcu_rows: intervals,
            unit_rows: 1,
            unit_intervals: 1,
            seg_h: 8,
            context: false,
            head: vec![],
            hpos: 0,
            scan,
            mcus: 2 * intervals,
            blocks: 2 * intervals,
        }
    }

    #[test]
    fn markers_are_found_and_checked() {
        let never = AtomicI32::new(0);
        // Head of 4 bytes, then 3 intervals: stuffing and fill bytes inside.
        let mut f = vec![0xAA; 4];
        f.extend_from_slice(b"\x11\xff\x00\x22\xff\xd0\x33\xff\xff\xd1\x44\xff\xd9");
        let plan = plan_for(4, 3);
        let loc = locate(&plan, &f, 4, &never).unwrap().unwrap();
        assert_eq!(loc.starts, vec![4, 10, 14]);
        assert_eq!(loc.ends, vec![8, 12, 15]);
        assert_eq!((loc.height, loc.intervals, loc.mcus), (24, 3, 6));
        // One marker short, one too many, out of order, or no EOI: not there.
        assert!(locate(&plan_for(4, 4), &f, 4, &never).unwrap().is_none());
        assert!(locate(&plan_for(4, 2), &f, 4, &never).unwrap().is_none());
        let mut g = f.clone();
        g[9] = 0xD2;
        assert!(locate(&plan, &g, 4, &never).unwrap().is_none());
        let mut g = f.clone();
        g[16] = 0xC4;
        assert!(locate(&plan, &g, 4, &never).unwrap().is_none());
        assert!(locate(&plan, &f[..f.len() - 2], 4, &never).unwrap().is_none());
        // A scan too short for the blocks the header claims.
        let mut big = plan.clone();
        big.blocks = 100;
        assert!(locate(&big, &f, 4, &never).unwrap().is_none());
        // A cancel is an error.
        assert_eq!(locate(&plan, &f, 4, &AtomicI32::new(1)).unwrap_err().kind, ErrorKind::Cancelled);
        // The scan starting past the end.
        assert!(locate(&plan_for(100, 3), &f, 4, &never).unwrap().is_none());
    }

    #[test]
    fn markers_across_chunks() {
        // Markers on both sides of a chunk border, and one straddling it.
        let never = AtomicI32::new(0);
        let mut f = vec![0x12u8; 3 * SCAN_CHUNK];
        let at = [100, SCAN_CHUNK - 1, SCAN_CHUNK + 5, 2 * SCAN_CHUNK - 1];
        for (k, &a) in at.iter().enumerate() {
            f[a] = 0xFF;
            f[a + 1] = 0xD0 + k as u8;
        }
        let end = 2 * SCAN_CHUNK + 77;
        f[end] = 0xFF;
        f[end + 1] = 0xD9;
        let plan = plan_for(0, 5);
        for workers in [1, 3] {
            let loc = locate(&plan, &f, workers, &never).unwrap().unwrap();
            assert_eq!(loc.ends, vec![at[0], at[1], at[2], at[3], end]);
            assert_eq!(loc.starts, vec![0, at[0] + 2, at[1] + 2, at[2] + 2, at[3] + 2]);
        }
        // More markers than the header allows: none.
        assert!(locate(&plan_for(0, 4), &f, 3, &never).unwrap().is_none());
        assert!(locate_part(&plan_for(0, 4), &f, 3, &never).unwrap().is_none());
    }

    #[test]
    fn the_top_of_a_cut_file() {
        let never = AtomicI32::new(0);
        // 5 intervals, 2 markers in order then a wrong number, no end.
        let mut f = vec![0x10u8; 64];
        f[10] = 0xFF;
        f[11] = 0xD0;
        f[20] = 0xFF;
        f[21] = 0xD1;
        f[30] = 0xFF;
        f[31] = 0xD5;
        let plan = plan_for(0, 5);
        let part = locate_part(&plan, &f, 2, &never).unwrap().unwrap();
        assert_eq!((part.height, part.intervals, part.mcus), (16, 2, 4));
        assert_eq!((part.starts, part.ends), (vec![0, 12], vec![10, 20]));
        // Two units to a row of rows (unit_intervals 2): one whole unit.
        let mut wide = plan.clone();
        wide.unit_intervals = 2;
        wide.seg_h = 16;
        let part = locate_part(&wide, &f, 2, &never).unwrap().unwrap();
        assert_eq!((part.height, part.intervals), (16, 2));
        // Every marker in order and the end found: the whole picture.
        let mut g = vec![0x10u8; 64];
        for (k, a) in [10usize, 20, 30, 40].into_iter().enumerate() {
            g[a] = 0xFF;
            g[a + 1] = 0xD0 + k as u8;
        }
        g[50] = 0xFF;
        g[51] = 0xD9;
        let part = locate_part(&plan, &g, 2, &never).unwrap().unwrap();
        assert_eq!((part.height, part.intervals), (40, 5));
        assert_eq!(part.ends, vec![10, 20, 30, 40, 50]);
        // ... and without the end, the last interval is not whole.
        g[51] = 0x00;
        let part = locate_part(&plan, &g, 2, &never).unwrap().unwrap();
        assert_eq!((part.height, part.intervals), (32, 4));
        // Not one interval: None.
        assert!(locate_part(&plan, &[0x10u8; 64], 2, &never).unwrap().is_none());
        assert!(locate_part(&wide, &f[..15], 2, &never).unwrap().is_none());
    }

    #[test]
    fn spans_as_python() {
        let mut plan = plan_for(0, 10);
        plan.seg_h = 16;
        plan.unit_intervals = 3;
        plan.intervals = 28; // ceil(150 / 16) = 10 units, the last one short
        let loc = Located { height: 150, intervals: 28, mcus: 56, starts: vec![], ends: vec![] };
        assert_eq!(span(&plan, &loc, 0, 16).unwrap(), (0, 3, 0, 16));
        assert_eq!(span(&plan, &loc, 32, 150).unwrap(), (6, 28, 32, 118));
        plan.context = true;
        assert_eq!(span(&plan, &loc, 0, 16).unwrap(), (0, 6, 0, 32));
        assert_eq!(span(&plan, &loc, 32, 64).unwrap(), (3, 15, 16, 64));
        assert_eq!(span(&plan, &loc, 144, 150).unwrap(), (24, 28, 128, 22));
        for (y0, y1) in [(1, 16), (0, 17), (16, 16), (0, 151)] {
            assert!(span(&plan, &loc, y0, y1).is_err(), "{y0}-{y1}");
        }
    }

    /// A load through the `locate_part` road: the whole-file reader made to
    /// give up on a file cut at 60 % (it would draw the rest grey).
    #[test]
    fn the_part_road() {
        let path = fixture("dri_cut60.jpg");
        let full = std::fs::read(fixture("dri_420_r5.jpg")).unwrap();
        let rgb = std::fs::read(fixture("dri_420_r5.jpg.rgb")).unwrap();
        let data = std::fs::read(&path).unwrap();
        let plan = read_plan(&data).unwrap();
        let never = AtomicI32::new(0);
        assert!(locate(&plan, &data, 4, &never).unwrap().is_none());
        let part = locate_part(&plan, &data, 4, &never).unwrap().unwrap();
        assert!(part.height > 0 && part.height < plan.height && part.height % plan.seg_h == 0, "{}", part.height);
        let why = whole::damaged("Exhausted data in the image");
        for other_sink in [false, true] {
            let (header, mut planned) = plan_parallel(&path, Kind::Jpeg, PLENTY).unwrap().unwrap();
            let Plan::Parallel { jpeg, .. } = &mut planned else { panic!("not the parallel plan") };
            jpeg.whole_fails = Some(why.clone());
            let store = Store::with_plan(header, planned, PLENTY).unwrap();
            let (w, h) = (store.header().width, store.header().height);
            let (outcome, px) = if other_sink {
                // Any sink: rows below the part are put black.
                struct Rows(Mutex<Vec<u8>>, u32);
                impl RowSink for Rows {
                    fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), Error> {
                        let row = self.1 as usize * 3;
                        let mut all = self.0.lock().unwrap();
                        for (i, r) in rows.chunks(stride).enumerate() {
                            let at = (y0 as usize + i) * row;
                            all[at..at + row].copy_from_slice(&r[..row]);
                        }
                        Ok(())
                    }
                }
                let sink = Rows(Mutex::new(vec![77u8; w as usize * h as usize * 3]), w);
                let o = store.load(&sink).unwrap();
                (o, sink.0.into_inner().unwrap())
            } else {
                let (mut frame, o) = store.load_frame().unwrap();
                (o, frame.rows().to_vec())
            };
            assert_eq!(outcome.how, HOW_PART);
            assert_eq!(outcome.warning.as_deref(), Some(messages::DAMAGED_PART));
            let status = store.status();
            assert!((0..status.bands()).all(|b| status.band_done(b)));
            let row = w as usize * 3;
            let good = part.height as usize;
            // Black below the part; above it, Python's pixels within 2 levels
            // except the last unit, whose upsampler sees no row below it.
            assert!(px[good * row..].iter().all(|&v| v == 0));
            let sure = (good - plan.seg_h as usize) * row;
            let d = px[..sure].iter().zip(&rgb[..sure]).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(d <= 2, "{d} levels off");
            // And as the two stages decode those rows of the whole file.
            let (_, _, z) = two_stage::decode_stored(&full, 64, 8).unwrap().unwrap();
            assert_eq!(&px[..sure], &z[..sure]);
        }
        // Not one run of rows: the whole-file reader's error stands.
        let short = std::env::temp_dir().join(format!("dfv_t11_short_{}.jpg", std::process::id()));
        std::fs::write(&short, &data[..plan.scan + 100]).unwrap();
        let (header, mut planned) = plan_parallel(&short, Kind::Jpeg, PLENTY).unwrap().unwrap();
        let Plan::Parallel { jpeg, .. } = &mut planned else { panic!("not the parallel plan") };
        jpeg.whole_fails = Some(why.clone());
        let store = Store::with_plan(header, planned, PLENTY).unwrap();
        let e = store.load_frame().err().unwrap();
        assert_eq!((e.kind, e.reason.as_str()), (ErrorKind::Damaged, why.reason.as_str()));
        assert_eq!(store.status().error().unwrap().reason, why.reason);
        drop(store);
        let _ = std::fs::remove_file(&short);
    }
}
