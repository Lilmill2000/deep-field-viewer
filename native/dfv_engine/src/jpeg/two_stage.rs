//! The two-stage JPEG decoder (design §5.1 "Two-stage decoder";
//! SPEED_PLAN 1.3 step 3) for baseline JPEGs without restart markers, the
//! whole-file path's fast road.
//!
//! - **Stage one**, on the loading thread: the Huffman decode of
//!   [`crate::jpeg::huffman`] (`dfv_core`'s damage-check walk, extended to
//!   give coefficients) writes each MCU row's coefficients into a ring of
//!   band-sized slots, a band ([`BAND_H`] rows) at a time. A full slot is
//!   handed to stage two; the ring is the bounded queue, so a slow stage
//!   two holds stage one back rather than growing memory. zune-jpeg (the
//!   vendored copy's `dfv` module) reads the frame's layout and quantisation
//!   tables.
//! - **Stage two**, a pool task per band: dequantise, IDCT (libjpeg's
//!   `islow`), upsample the colour, convert to RGB (`ycc_rgb_convert`),
//!   straight into the band's rows of `out`. The arithmetic is the vendored
//!   copy's `dfv_rows` module, with SSE2, AVX2 or NEON (P6-N3a).
//! - **On one thread** ([`decode_on_this_thread`], P6-N3a): the two stages of
//!   an MCU row after each other, so that nothing leaves the processor's cache.
//!
//! **Upsampling is libjpeg-turbo's**, not zune's: `h2v1`, `h1v2` and `h2v2`
//! "fancy" upsampling (jdsample.c) with libjpeg's rounding and its edges
//! (the row above the first is the first; rows past the component's real
//! height are its last real row; a component's width is its real
//! `downsampled_width`, not the padded one). zune rounds twice where
//! libjpeg rounds once, which put `phone.jpg` 3 levels from Python (T12).
//! With libjpeg's IDCT, conversion and upsampling, the pixels are libjpeg's.
//!
//! **What it takes** ([`zune_jpeg::dfv::JpegDecoder::dfv_coefficient_layout`]):
//! baseline or extended sequential, one scan holding every component, grey
//! or YCbCr, sampling factors 1 or 2. Anything else, and anything stage one
//! finds wrong in the scan (a Huffman error, data that ends early, a stray
//! marker), is left to zune's own decode, which draws it as before: the
//! caller gets `Ok(false)` and the frame is decoded again by zune.
//!
//! **Progressive files** are `progressive.rs`'s; damaged ones with subsampled
//! colour come here ([`decode_progressive`]):
//! zune reads the scans (its coefficients, as its own decode has them), and
//! stage two finishes them, so their upsampling is libjpeg's too.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Condvar, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_jpeg::dfv::{CoeffLayout, CoeffRows};
use zune_jpeg::dfv_rows::{Rows, Steps};
use zune_jpeg::JpegDecoder;

use crate::error::Error;
use crate::jpeg::huffman::{self, parse_scan};
use crate::room::filled;
use crate::work::panic_error;

/// Rows in a band of the two stages (a slot of the ring, a task of stage
/// two): a whole number of MCU rows for every sampling taken (8 or 16), and
/// small, so that the first slot (which stage one faults in itself) and the
/// last task (which the load waits for) are short.
pub const BAND_H: usize = 64;

/// Slots in the ring between the stages. At least 3: a band's task reads the
/// bands above and below it (vertical upsampling), and the task for band
/// `k - 1` is only started once band `k` is decoded.
pub const SLOTS: usize = 8;

/// Slots on a PC with 2 usable CPUs or fewer (PHASE4_DESIGN 4.1, P4-6):
/// the two stage-two workers drain the ring as fast as stage one fills it,
/// so half the ring (and its coefficient memory: about 1 MB a slot for
/// photo.jpg) is enough there. Measured in the small-PC profile (2026-12-14,
/// 21 alternating runs each, `measure_ring_slots`): with 2 CPUs, 4 and 8
/// slots decode in the same time (photo.jpg 39.4 / 39.6 ms, camera.jpg
/// 51.0 / 50.7, large.jpg 124.2 / 124.0, medians); with 4 CPUs 4 slots slow
/// large.jpg from 92 to 128 ms, so the design's "4 slots on 4 CPUs or
/// fewer" became 2 or fewer.
pub const SLOTS_FEW: usize = 4;

/// The ring size for a process that may use `cpus` CPUs (`usable_cpus()`;
/// None: unknown, the full ring).
pub fn slots_for(cpus: Option<usize>) -> usize {
    match cpus {
        Some(n) if n <= 2 => SLOTS_FEW,
        _ => SLOTS,
    }
}

/// Rows stage two does at a time in [`decode_alone`].
pub const ALONE_ROWS: usize = 256;

/// The last bands are handed to stage two in this many parts each: nothing
/// is left for stage one to do then, so the load waits on them, and parts
/// run side by side.
const TAIL_BANDS: usize = 2;
const TAIL_PARTS: usize = 4;

/// How a component becomes full size (libjpeg's `jinit_upsampler` choices).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Up {
    /// Full size already.
    None,
    /// Twice as wide: `h2v1_fancy_upsample`, or `h2v1_upsample` (copies)
    /// when the component is at most 2 samples wide.
    H2V1 { fancy: bool },
    /// Twice as tall: `h1v2_fancy_upsample`.
    H1V2,
    /// Both: `h2v2_fancy_upsample`, or `h2v2_upsample` (copies) when the
    /// component is at most 2 samples wide.
    H2V2 { fancy: bool },
}

/// A component as the stages see it.
#[derive(Clone)]
pub(super) struct Comp {
    /// Sampling factors.
    pub v: usize,
    steps: Steps,
    /// Blocks in a row of blocks (`h * mcu_x`).
    pub blocks: usize,
    /// Samples in a decoded row: `blocks * 8`, padding included.
    plane_w: usize,
    /// libjpeg's `downsampled_width` and `downsampled_height`: the real ones.
    pub dw: usize,
    pub dh: usize,
    up: Up,
    /// Where it starts in an MCU row of a slot, and its length there.
    pub off: usize,
    len: usize,
}

/// The frame as the two stages split it.
#[derive(Clone)]
pub(super) struct Geometry {
    pub width: usize,
    pub height: usize,
    pub mcu_y: usize,
    pub v_max: usize,
    pub comps: Vec<Comp>,
    /// Stage two's arithmetic, for this CPU.
    rows: Rows,
    grey: bool,
    /// Three components that are R, G and B already (no conversion; only
    /// `decode_alone` sets it).
    rgb: bool,
    /// Four components (`Inked`), the first three of which are YCbCr.
    ycck: bool,
    /// Coefficients in one MCU row, all components.
    pub mcu_len: usize,
    /// Rows per band (a multiple of the MCU height), MCU rows per band, bands.
    pub band_h: usize,
    pub mpb: usize,
    pub bands: usize,
    /// Some component is upsampled vertically: a band's task reads the
    /// bands next to it.
    pub vertical: bool,
}

impl Geometry {
    /// None for a layout this decoder does not take, or a band height that
    /// is not a whole number of MCU rows.
    pub fn new(l: &CoeffLayout, band_h: usize) -> Option<Geometry> {
        let grey = match (l.colorspace, l.components.len()) {
            (ColorSpace::Luma, 1) => true,
            (ColorSpace::YCbCr, 3) => false,
            (ColorSpace::CMYK | ColorSpace::YCCK, 4) => false,
            _ => return None,
        };
        if l.h_max > 2 || l.v_max > 2 || l.width == 0 || l.height == 0 {
            return None;
        }
        let mcu_h = 8 * l.v_max;
        if band_h == 0 || band_h % mcu_h != 0 {
            return None;
        }
        let mut comps = Vec::with_capacity(l.components.len());
        let mut off = 0;
        for (c, k) in l.components.iter().enumerate() {
            if l.h_max % k.h != 0 || l.v_max % k.v != 0 {
                return None;
            }
            let dw = (l.width * k.h).div_ceil(l.h_max);
            let dh = (l.height * k.v).div_ceil(l.v_max);
            let up = match (l.h_max / k.h, l.v_max / k.v) {
                (1, 1) => Up::None,
                (2, 1) => Up::H2V1 { fancy: dw > 2 },
                (1, 2) => Up::H1V2,
                (2, 2) => Up::H2V2 { fancy: dw > 2 },
                _ => return None,
            };
            let len = l.row_len(c);
            comps.push(Comp {
                v: k.v,
                steps: Steps::new(&k.qt),
                blocks: k.h * l.mcu_x,
                plane_w: k.h * l.mcu_x * 8,
                dw,
                dh,
                up,
                off,
                len,
            });
            off += len;
        }
        let vertical = comps.iter().any(|c| matches!(c.up, Up::H1V2 | Up::H2V2 { .. }));
        Some(Geometry {
            width: l.width,
            height: l.height,
            mcu_y: l.mcu_y,
            v_max: l.v_max,
            comps,
            rows: Rows::new(),
            grey,
            rgb: false,
            ycck: l.colorspace == ColorSpace::YCCK,
            mcu_len: off,
            band_h,
            mpb: band_h / mcu_h,
            bands: l.height.div_ceil(band_h),
            vertical,
        })
    }

    /// The band an MCU row is in.
    fn band_of(&self, mcu_row: usize) -> usize {
        mcu_row / self.mpb
    }

    /// Stage two's tasks, in row order: picture rows `y0..y1` of band `b`.
    /// A band is one task, but the last [`TAIL_BANDS`] are cut into
    /// [`TAIL_PARTS`] (whole MCU rows each).
    fn units(&self) -> Vec<Unit> {
        let mcu_h = self.band_h / self.mpb;
        let mut out = Vec::new();
        for b in 0..self.bands {
            let y0 = b * self.band_h;
            let y1 = (y0 + self.band_h).min(self.height);
            let parts = if b + TAIL_BANDS >= self.bands { TAIL_PARTS } else { 1 };
            let step = (y1 - y0).div_ceil(parts).div_ceil(mcu_h) * mcu_h;
            let mut y = y0;
            while y < y1 {
                out.push(Unit { band: b, y0: y, y1: (y + step).min(y1) });
                y += step;
            }
        }
        out
    }

    /// The bands whose tasks read band `j`'s slot.
    pub fn readers(&self, j: usize) -> std::ops::Range<usize> {
        if self.vertical {
            j.saturating_sub(1)..(j + 2).min(self.bands)
        } else {
            j..j + 1
        }
    }

    /// The component rows picture rows `y0..y1` need of component `c` (its
    /// upsampling context included), clamped to the real ones.
    pub fn rows_needed(&self, y0: usize, y1: usize, c: &Comp) -> (usize, usize) {
        if c.v == self.v_max {
            (y0, y1.min(c.dh))
        } else {
            ((y0 / 2).saturating_sub(1), (y1.div_ceil(2) + 1).min(c.dh))
        }
    }
}

/// A task of stage two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unit {
    band: usize,
    y0: usize,
    y1: usize,
}

/// One slot of the ring: the coefficients of a band's MCU rows.
#[derive(Default)]
struct Slot {
    /// The band it holds (None: never written).
    band: Option<usize>,
    data: Vec<i16>,
}

/// What the stages tell each other.
struct Progress {
    /// Per band, its tasks that have not finished (well or not) yet.
    left: Vec<usize>,
    /// The first task error (a panic).
    failed: Option<Error>,
    /// Bands from the top whose tasks have all ended well (told to `rows_done`).
    top: usize,
}

/// Decode `data`, a JPEG of `width` x `height` as stored, into `out`
/// (`width * height * 3` bytes, rows packed) with the two stages, on
/// dfv_core's pool.
///
/// - `Ok(true)`: `out` holds the picture.
/// - `Ok(false)`: the file is not one this decoder takes, or stage one
///   found the scan damaged; `out` may hold part of it. Decode it with zune.
/// - `Err`: cancelled (`cancel` not 0), or a task panicked.
///
/// `band_h` (a multiple of the MCU height) and `slots` (at least 3) are the
/// band height and ring size; the engine uses [`BAND_H`] and [`SLOTS`].
pub fn decode_into(
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
    cancel: &AtomicI32,
    band_h: usize,
    slots: usize,
) -> Result<bool, Error> {
    decode_into_marking(data, width, height, out, cancel, band_h, slots, &|_| {})
}

/// [`decode_into`], calling `rows_done(upto)` (on a pool thread, in order of
/// `upto`) each time rows `0..upto` of `out` are final: every band above has
/// had all its stage-two tasks end well. An export follows the load by it
/// (PHASE2_DESIGN §6). Rows told final stay so unless this then gives
/// `Ok(false)` (the caller decodes the picture again) or an error.
#[allow(clippy::too_many_arguments)]
pub fn decode_into_marking(
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
    cancel: &AtomicI32,
    band_h: usize,
    slots: usize,
    rows_done: &(dyn Fn(usize) + Sync),
) -> Result<bool, Error> {
    decode_into_marking_on(data, width, height, out, cancel, band_h, slots, crate::budget::worker_count(), rows_done)
}

/// [`decode_into_marking`] with stage two on at most `workers` pool tasks at
/// once, fewer for a small picture (`work::STAGE_TWO_ROWS` rows each,
/// PHASE4_DESIGN 3.6): a band's units wait in a queue that that many tasks
/// take from, in order. The pixels are the same whatever the number.
#[allow(clippy::too_many_arguments)]
pub fn decode_into_marking_on(
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
    cancel: &AtomicI32,
    band_h: usize,
    slots: usize,
    workers: usize,
    rows_done: &(dyn Fn(usize) + Sync),
) -> Result<bool, Error> {
    decode_into_ended(data, width, height, out, cancel, band_h, slots, workers, rows_done).map(|end| end.is_some())
}

/// [`decode_into_marking_on`], giving how stage one's walk of the scan ended
/// (`Some`: `out` holds the picture; `None`: the `Ok(false)` of
/// [`decode_into`]). The whole-file reader takes its damage verdict from it
/// (PHASE4_DESIGN 6.6, decision 21).
#[allow(clippy::too_many_arguments)]
pub fn decode_into_ended(
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
    cancel: &AtomicI32,
    band_h: usize,
    slots: usize,
    workers: usize,
    rows_done: &(dyn Fn(usize) + Sync),
) -> Result<Option<huffman::End>, Error> {
    let Some((layout, g, scan)) = taken(data, width, height, out.len(), Some(band_h)) else {
        return Ok(None);
    };
    let units = g.units();
    let row_bytes = g.width * 3;
    let mut chunks: Vec<Mutex<Option<&mut [u8]>>> = Vec::with_capacity(units.len());
    let mut rest = &mut out[..];
    for u in &units {
        let (this, after) = rest.split_at_mut((u.y1 - u.y0) * row_bytes);
        chunks.push(Mutex::new(Some(this)));
        rest = after;
    }
    // The tasks' buffers: one per task running at once, freed with the decode.
    let scratches: Mutex<Vec<Scratch>> = Mutex::new(Vec::new());
    let make = |i: usize, ring: &Ring| {
        let rows = chunks[i].lock().unwrap_or_else(|p| p.into_inner()).take();
        match rows {
            Some(rows) => {
                let mut s = scratches.lock().unwrap_or_else(|p| p.into_inner()).pop().unwrap_or_default();
                let r = band(&g, ring, units[i], rows, &mut s);
                scratches.lock().unwrap_or_else(|p| p.into_inner()).push(s);
                r
            }
            None => Err(Error::internal("a band of the picture was handed out twice")),
        }
    };
    // The file's pages, read ahead of stage one on a pool thread (a
    // mapped file's pages fault in on first touch).
    let ahead = || touch(data);
    let stage_two = crate::work::workers_for_in(g.height, crate::work::STAGE_TWO_ROWS, workers);
    staged(&g, &units, cancel, slots, stage_two, &make, rows_done, &ahead, &mut |feed| huffman::decode(data, &scan, &layout, feed))
}

/// Touch every page of `data`.
pub(super) fn touch(data: &[u8]) {
    let mut sum = 0u8;
    for page in data.chunks(4096) {
        // SAFETY: a valid byte of the slice.
        sum = sum.wrapping_add(unsafe { std::ptr::read_volatile(&page[0]) });
    }
    std::hint::black_box(sum);
}

/// The coefficients between the stages.
type Ring = [RwLock<Slot>];

/// Both stages, side by side: stage one is `one`, on this thread, and `make(i, ring)` is
/// stage two for `units[i]`, on at most `stage_two` threads of the pool at once.
/// `ahead` runs on one more. What comes of it is [`decode_into_ended`]'s.
#[allow(clippy::too_many_arguments)]
fn staged(
    g: &Geometry,
    units: &[Unit],
    cancel: &AtomicI32,
    slots: usize,
    stage_two: usize,
    make: &(dyn Fn(usize, &Ring) -> Result<(), Error> + Sync),
    rows_done: &(dyn Fn(usize) + Sync),
    ahead: &(dyn Fn() + Sync),
    one: &mut dyn FnMut(&mut dyn CoeffRows) -> Result<huffman::End, huffman::Refused>,
) -> Result<Option<huffman::End>, Error> {
    if slots < 3 {
        return Err(Error::internal("the two-stage JPEG decoder needs 3 slots or more"));
    }
    let nslots = slots.min(g.bands);
    let slot_len = g.mpb * g.mcu_len;
    // (Asked for here, where a refusal can be told; no page of them is touched yet.)
    // (With few of them it only waits more. They are no more than some MB, so nothing has
    // to stay free beside them but for what is asked for next: with 64 MB it was, a camera's
    // photo was refused that fits: P6-W5b's review.)
    let mut ring = Vec::with_capacity(nslots);
    while ring.len() < nslots {
        match filled(slot_len) {
            Ok(data) => ring.push(RwLock::new(Slot { band: None, data })),
            Err(_) if ring.len() > 3 => {
                ring.pop();
                break;
            }
            Err(_) if ring.len() == 3 => break,
            Err(e) => return Err(e),
        }
    }
    let mut left = vec![0; g.bands];
    let mut first_unit = vec![usize::MAX; g.bands];
    for (i, u) in units.iter().enumerate() {
        left[u.band] += 1;
        first_unit[u.band] = first_unit[u.band].min(i);
    }
    let progress = Mutex::new(Progress { left, failed: None, top: 0 });
    let changed = Condvar::new();
    let task = |i: usize| {
        let u = units[i];
        let result = catch_unwind(AssertUnwindSafe(|| make(i, &ring))).unwrap_or_else(|p| Err(panic_error(p)));
        let mut p = progress.lock().unwrap_or_else(|p| p.into_inner());
        p.left[u.band] -= 1;
        if let Err(e) = result {
            p.failed.get_or_insert(e);
        }
        if p.failed.is_none() && p.top == u.band && p.left[u.band] == 0 {
            while p.top < g.bands && p.left[p.top] == 0 {
                p.top += 1;
            }
            // (Under the lock, so the calls come in order.)
            rows_done((p.top * g.band_h).min(g.height));
        }
        changed.notify_all();
    };

    // Stage two's units wait here for one of at most `stage_two` runners.
    let queue: Mutex<(std::collections::VecDeque<usize>, usize)> = Mutex::new((std::collections::VecDeque::new(), 0));
    let runner = || loop {
        let i = {
            let mut q = queue.lock().unwrap_or_else(|p| p.into_inner());
            match q.0.pop_front() {
                Some(i) => i,
                None => {
                    // (Under the lock: a unit queued from now on starts a runner.)
                    q.1 -= 1;
                    break;
                }
            }
        };
        task(i);
    };
    let mut stage_one: Result<huffman::End, huffman::Refused> = Err("not started");
    dfv_core::api::pool_for(stage_two).in_place_scope(|s| {
        s.spawn(|_| ahead());
        // Fault in the slots stage one has not reached yet, one pool task each.
        for slot in ring.iter().skip(1) {
            s.spawn(move |_| {
                if let Ok(mut slot) = slot.try_write() {
                    if slot.band.is_none() {
                        fault_in(&mut slot.data);
                    }
                }
            });
        }
        let (runner, queue) = (&runner, &queue);
        let first_unit = &first_unit;
        let mut feed = Feed {
            g,
            ring: &ring,
            progress: &progress,
            changed: &changed,
            cancel,
            guard: None,
            spawn: &|b| {
                let more = {
                    let mut q = queue.lock().unwrap_or_else(|p| p.into_inner());
                    for i in first_unit[b]..units.len() {
                        if units[i].band != b {
                            break;
                        }
                        q.0.push_back(i);
                    }
                    let more = stage_two.saturating_sub(q.1).min(q.0.len());
                    q.1 += more;
                    more
                };
                for _ in 0..more {
                    s.spawn(move |_| runner());
                }
            },
        };
        stage_one = one(&mut feed);
    });
    if cancel.load(Ordering::Acquire) != 0 {
        return Err(Error::cancelled());
    }
    let p = progress.into_inner().unwrap_or_else(|p| p.into_inner());
    if let Some(e) = p.failed {
        return Err(e);
    }
    Ok(stage_one.ok().filter(|_| p.left.iter().all(|&n| n == 0)))
}

/// What both stages go by, for a file this decoder takes. `band_h`: None for an
/// MCU row to a band.
fn taken(data: &[u8], width: u32, height: u32, room: usize, band_h: Option<usize>) -> Option<(CoeffLayout, Geometry, huffman::Scan)> {
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), crate::jpeg::whole::options());
    let layout = dec.dfv_coefficient_layout().ok()??;
    if (layout.width, layout.height) != (width as usize, height as usize) || room != layout.width * layout.height * 3 {
        return None;
    }
    let g = Geometry::new(&layout, band_h.unwrap_or(8 * layout.v_max))?;
    Some((layout, g, parse_scan(data)?))
}

/// Rows of the picture that [`decode_on_this_thread`] has done before it tells so.
const TOLD_ROWS: usize = 64;

/// [`decode_into_ended`] without another thread (P6-N3a): both stages of an MCU
/// row, then of the next, so that the coefficients and samples stay in the
/// processor's cache. The pixels, and what is refused, are the same.
pub fn decode_on_this_thread(
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
    cancel: &AtomicI32,
    rows_done: &dyn Fn(usize),
) -> Result<Option<huffman::End>, Error> {
    decode_rows_on_this_thread(data, width, height, 0..height, out, cancel, rows_done)
}

/// [`decode_on_this_thread`] for the picture's rows `rows` alone, which start
/// at an MCU row and end at one, or at the picture's end: `out` holds those.
/// The rows above them are read, but only the MCU row next to them is made into
/// samples (halved colours lean on it); below them no more than one MCU row is
/// read. So what is given says how the scan ended only if `rows` go to its end;
/// if not, that the data was good so far.
pub fn decode_rows_on_this_thread(
    data: &[u8],
    width: u32,
    height: u32,
    rows: std::ops::Range<u32>,
    out: &mut [u8],
    cancel: &AtomicI32,
    rows_done: &dyn Fn(usize),
) -> Result<Option<huffman::End>, Error> {
    let (from, to) = (rows.start as usize, rows.end as usize);
    let Some((layout, g, scan)) = taken(data, width, height, width as usize * height as usize * 3, None) else {
        return Ok(None);
    };
    if from >= to || to > g.height || from % g.band_h != 0 || (to % g.band_h != 0 && to != g.height) || out.len() != (to - from) * g.width * 3 {
        return Err(Error::internal("rows of a JPEG that aren't whole MCU rows"));
    }
    let mut coefficients = filled(g.mcu_len)?;
    let mut rolling = Rolling::new(&g)?;
    rolling.given = from;
    let (mut walk, mut told, mut end) = (huffman::Walk::new(&scan), from, None);
    for row in 0..g.mcu_y {
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        let mut rows = Few { g: &g, first: row, data: &mut coefficients };
        match huffman::decode_rows(data, &scan, &layout, &mut walk, row..row + 1, &mut rows) {
            Ok(e) => end = Some(e),
            Err(_) => return Ok(None),
        }
        if (row + 2) * g.band_h <= from {
            rolling.put += 1;
            continue;
        }
        let ready = rolling.put(&g, &|ci, r| {
            let c = &g.comps[ci];
            &coefficients[c.off + r * c.blocks * 64..][..c.blocks * 64]
        });
        let ready = ready.min(to);
        if ready > rolling.given {
            rolling.give(&g, ready, &mut out[(rolling.given - from) * g.width * 3..(ready - from) * g.width * 3]);
        }
        if ready >= told + TOLD_ROWS || ready == to {
            told = ready;
            rows_done(ready);
        }
        if ready == to {
            break;
        }
    }
    Ok(end)
}

/// Decode `data` (a small JPEG: a TIFF's strip or tile) with the two
/// stages' own code, one after the other on the calling thread: every MCU
/// row's coefficients into one slot, then stage two over the whole picture.
/// For callers that run on a pool task, where the ring can't be used. The
/// pixels are libjpeg's (its upsampling, which zune's own decode does not
/// have). `colorspace`: how the components are to be taken (YCbCr or RGB
/// for three; zune's `dfv_set_input_colorspace`), or None for what the
/// markers say. `out`: `width * rows * 3` bytes of RGB, the picture's
/// first `rows` rows (1 to its height; a TIFF strip may be coded taller
/// than the rows it holds).
///
/// Stage two runs [`ALONE_ROWS`] rows at a time, so the IDCT planes it
/// holds stay a few MB whatever the piece's size: the coefficients (about
/// the size of the RGB picture for 4:2:0) are the only piece-sized memory
/// beside `out`. `tiff::jpeg::extra_memory` counts them for the plan.
///
/// `Ok(false)`: a frame the two stages don't take (see [`decode_into`]), or
/// scan data stage one refuses.
pub fn decode_alone(data: &[u8], colorspace: Option<ColorSpace>, out: &mut [u8]) -> Result<bool, Error> {
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), crate::jpeg::whole::options());
    if dec.decode_headers().is_err() {
        return Ok(false);
    }
    let rgb = colorspace == Some(ColorSpace::RGB);
    if let Some(cs) = colorspace {
        // (RGB components are laid out as YCbCr ones, and left unconverted.)
        dec.dfv_set_input_colorspace(if rgb { ColorSpace::YCbCr } else { cs });
    }
    let Ok(Some(layout)) = dec.dfv_coefficient_layout() else {
        return Ok(false);
    };
    let row = layout.width * 3;
    if row == 0 || out.len() % row != 0 || !(1..=layout.height).contains(&(out.len() / row)) {
        return Ok(false);
    }
    if rgb && layout.components.len() != 3 {
        return Ok(false);
    }
    let Some(mut g) = Geometry::new(&layout, layout.mcu_y * 8 * layout.v_max) else {
        return Ok(false);
    };
    g.rgb = rgb;
    let Some(scan) = parse_scan(data) else {
        return Ok(false);
    };
    struct All<'a> {
        g: &'a Geometry,
        data: &'a mut [i16],
    }
    impl CoeffRows for All<'_> {
        fn begin(&mut self, row: usize) -> [&mut [i16]; 4] {
            let at = row * self.g.mcu_len;
            let mut rest = &mut self.data[at..at + self.g.mcu_len];
            let mut out: [&mut [i16]; 4] = [&mut [], &mut [], &mut [], &mut []];
            for (c, comp) in self.g.comps.iter().enumerate() {
                let (this, after) = rest.split_at_mut(comp.len);
                out[c] = this;
                rest = after;
            }
            out
        }
        fn end(&mut self, _row: usize) -> bool {
            true
        }
    }
    let mut coeffs = Vec::new();
    if coeffs.try_reserve_exact(g.mpb * g.mcu_len).is_err() {
        return Err(Error::memory(crate::messages::NO_MEMORY_TO_READ));
    }
    coeffs.resize(g.mpb * g.mcu_len, 0);
    if huffman::decode(data, &scan, &layout, &mut All { g: &g, data: &mut coeffs }).is_err() {
        return Ok(false);
    }
    let ring = [RwLock::new(Slot { band: Some(0), data: coeffs })];
    // Whole MCU rows at a time (as the ring's units are), the planes reused.
    let step = ALONE_ROWS.div_ceil(8 * g.v_max) * 8 * g.v_max;
    let mut s = Scratch::default();
    for (k, part) in out.chunks_mut(step * row).enumerate() {
        let y0 = k * step;
        band(&g, &ring, Unit { band: 0, y0, y1: y0 + part.len() / row }, part, &mut s)?;
    }
    Ok(true)
}

/// Rows a task of [`decode_progressive`] does (rounded up to whole MCU rows).
const PROGRESSIVE_ROWS: usize = 128;

/// Decode `data`, a progressive JPEG of `width` x `height` (as stored) with
/// subsampled colour, into `out` (`width * height * 3` bytes): zune's
/// coefficients (the vendored `dfv_progressive_coefficients`, which reads
/// the scans exactly as zune's own decode does, a damaged file's included),
/// then stage two with libjpeg's upsampling, on the pool when `workers` is
/// over 1. zune's own progressive upsampling put noisy pictures up to 46
/// levels off Python's (libjpeg-turbo's) pixels.
///
/// `Ok(false)`: not such a frame (baseline, 4:4:4 or grey, which zune's own
/// decode gets exactly; other layouts), or zune's decode of it fails; decode
/// it with zune, which draws it, or fails, as before. `Err`: cancelled, or a
/// task panicked.
pub fn decode_progressive(
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
    cancel: &AtomicI32,
    workers: usize,
) -> Result<bool, Error> {
    decode_progressive_looking(data, width, height, out, cancel, workers, &|_| {})
}

/// [`decode_progressive`], giving `look` the DC look of the picture
/// ([`dc_look`]) as soon as the scans read so far hold every component's DC
/// (PHASE4_DESIGN 6.7), on the calling thread, before the other scans are
/// read. The pixels in `out` are the same.
pub fn decode_progressive_looking(
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
    cancel: &AtomicI32,
    workers: usize,
    look: &dyn Fn(crate::store::Coarse),
) -> Result<bool, Error> {
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), crate::jpeg::whole::options());
    let mut dc_in = |l: &CoeffLayout, planes: &[Vec<i16>; 4]| {
        if (l.width, l.height) == (width as usize, height as usize) && cancel.load(Ordering::Relaxed) == 0 {
            let held = |(c, k): (usize, &zune_jpeg::dfv::CoeffComponent)| planes[c].len() >= k.h * l.mcu_x * k.v * l.mcu_y * 64;
            if l.components.iter().enumerate().all(held) {
                if let Some(c) = dc_look(l, &|c, i| planes[c][i * 64]) {
                    look(c);
                }
            }
        }
    };
    // (Asked before each row of blocks: the scans of 36 megapixels take 0.2
    // to 0.4 s, and nobody waits for a page turned over; P6-N4.)
    let stop = || cancel.load(Ordering::Relaxed) != 0;
    let read = dec.dfv_progressive_coefficients_looking(&mut dc_in, &stop);
    if stop() {
        return Err(Error::cancelled());
    }
    let (layout, planes) = match read {
        Ok(Some(found)) => found,
        Err(e) if e.is_no_memory() => return Err(Error::memory(crate::messages::NO_MEMORY_TO_READ)),
        _ => return Ok(false),
    };
    drop(dec);
    let (w, h) = (width as usize, height as usize);
    if (layout.width, layout.height) != (w, h) || out.len() != w * h * 3 {
        return Ok(false);
    }
    let Some(g) = Geometry::new(&layout, layout.mcu_y * 8 * layout.v_max) else {
        return Ok(false);
    };
    if g.grey || g.comps.iter().enumerate().any(|(ci, c)| planes[ci].len() != c.blocks * 64 * c.v * g.mcu_y) {
        return Ok(false);
    }
    let planes = &planes;
    let g = &g;
    let block_row = move |ci: usize, br: usize| -> &[i16] {
        let n = g.comps[ci].blocks * 64;
        &planes[ci][br * n..(br + 1) * n]
    };
    let mcu_h = 8 * g.v_max;
    let step = PROGRESSIVE_ROWS.div_ceil(mcu_h) * mcu_h;
    let row = w * 3;
    let failed: Mutex<Option<Error>> = Mutex::new(None);
    let part = |k: usize, rows: &mut [u8], s: &mut Scratch| {
        if cancel.load(Ordering::Relaxed) != 0 {
            return;
        }
        let y0 = k * step;
        let y1 = y0 + rows.len() / row;
        let done = catch_unwind(AssertUnwindSafe(|| stage_two(g, y0, y1, rows, s, &block_row))).unwrap_or_else(|p| Err(panic_error(p)));
        if let Err(e) = done {
            failed.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(e);
        }
    };
    if workers <= 1 {
        let mut s = Scratch::default();
        for (k, rows) in out.chunks_mut(step * row).enumerate() {
            part(k, rows, &mut s);
        }
    } else {
        let part = &part;
        // Workers by work, as the baseline decoder's stage two (FIX 2: it
        // took every worker, 28 on 32 CPUs, for an 18 MP picture). Local
        // console, shipped mode, maximised, 8 interleaved runs, medians,
        // progressive.jpg (5202 x 3464), 28 / 4 workers: loaded 126.3 /
        // 121.4 ms, 0.597 / 0.299 s of CPU (cycles), peak working set 169 /
        // 146 MB, threads 38 / 16.
        let n = crate::work::workers_for_in(h, crate::work::STAGE_TWO_ROWS, workers).min(h.div_ceil(step));
        dfv_core::api::pool_for(n).in_place_scope(|sc| {
            for (k, rows) in out.chunks_mut(step * row).enumerate() {
                sc.spawn(move |_| part(k, rows, &mut Scratch::default()));
            }
        });
    }
    if cancel.load(Ordering::Acquire) != 0 {
        return Err(Error::cancelled());
    }
    if let Some(e) = failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
        return Err(e);
    }
    Ok(true)
}

/// The DC look of a YCbCr frame (PHASE4_DESIGN 6.7): an eighth-size RGB
/// picture as stored (`ceil(w / 8)` x `ceil(h / 8)`), one pixel per luma
/// block, from each block's DC coefficient alone: dequantised, then libjpeg's
/// 1 x 1 IDCT (`(dc * q0 + 4 + 1024) >> 3`, as stage two's DC-only blocks),
/// the colour taken from the chroma block that covers the luma block (no
/// smoothing: it is a coarse look), and converted as stage two converts.
/// `dc(c, i)`: component `c`'s DC of its block `i`, of `v * mcu_y` rows of
/// `h * mcu_x` blocks. None for any other layout.
pub(super) fn dc_look(l: &CoeffLayout, dc: &dyn Fn(usize, usize) -> i16) -> Option<crate::store::Coarse> {
    if l.components.len() != 3 || l.colorspace != ColorSpace::YCbCr || l.width == 0 || l.height == 0 {
        return None;
    }
    if l.h_max == 0 || l.v_max == 0 || l.h_max > 2 || l.v_max > 2 {
        return None;
    }
    let s = crate::store::Coarse::SCALE as usize;
    let (ew, eh) = (l.width.div_ceil(s), l.height.div_ceil(s));
    // The last pixel's block must be there (a frame wider than its MCUs is no frame).
    if l.components.iter().any(|k| k.h == 0 || (ew - 1) * k.h / l.h_max >= k.h * l.mcu_x || (eh - 1) * k.v / l.v_max >= k.v * l.mcu_y) {
        return None;
    }
    let mut rgb = filled(ew * eh * 3).ok()?;
    let mut lines = [0; 3].map(|_| vec![0u8; ew]);
    let rows = Rows::new();
    for (y, out) in rgb.chunks_exact_mut(ew * 3).enumerate() {
        for ((c, k), line) in l.components.iter().enumerate().zip(&mut lines) {
            let row = y * k.v / l.v_max * k.h * l.mcu_x;
            for (x, px) in line.iter_mut().enumerate() {
                let d = i32::from(dc(c, row + x * k.h / l.h_max)).wrapping_mul(k.qt[0]);
                *px = (d.wrapping_add(4 + 1024) >> 3).clamp(0, 255) as u8;
            }
        }
        rows.rgb(&lines[0], &lines[1], &lines[2], out);
    }
    Some(crate::store::Coarse { width: ew as u32, height: eh as u32, rgb })
}

/// Touch every page of `part` (fresh, zeroed memory), so that the page
/// faults are taken here rather than by stage one.
fn fault_in(part: &mut [i16]) {
    for page in part.chunks_mut(2048) {
        // SAFETY: a valid, aligned element of the slice.
        unsafe { std::ptr::write_volatile(&mut page[0], 0) };
    }
}

/// Stage one's side of the ring.
struct Feed<'a> {
    g: &'a Geometry,
    ring: &'a [RwLock<Slot>],
    progress: &'a Mutex<Progress>,
    changed: &'a Condvar,
    cancel: &'a AtomicI32,
    /// The slot being filled.
    guard: Option<RwLockWriteGuard<'a, Slot>>,
    /// Start band `b`'s task.
    spawn: &'a (dyn Fn(usize) + Sync),
}

impl Feed<'_> {
    /// Whether band `k` may be written into its slot: every task that reads
    /// the band the slot held is done (the ring is the queue's bound).
    fn free(&self, p: &Progress, k: usize) -> bool {
        match k.checked_sub(self.ring.len()) {
            Some(j) => self.g.readers(j).all(|t| p.left[t] == 0),
            None => true,
        }
    }

    fn stop(&self) -> bool {
        if self.cancel.load(Ordering::Relaxed) != 0 {
            return true;
        }
        self.progress.lock().unwrap_or_else(|p| p.into_inner()).failed.is_some()
    }
}

impl CoeffRows for Feed<'_> {
    fn begin(&mut self, row: usize) -> [&mut [i16]; 4] {
        let k = self.g.band_of(row);
        if self.guard.is_none() {
            let mut p = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            while !self.free(&p, k) && p.failed.is_none() && self.cancel.load(Ordering::Relaxed) == 0 {
                p = self.changed.wait(p).unwrap_or_else(|p| p.into_inner());
            }
            drop(p);
            let mut slot = self.ring[k % self.ring.len()].write().unwrap_or_else(|p| p.into_inner());
            slot.band = Some(k);
            self.guard = Some(slot);
        }
        let slot = self.guard.as_mut().expect("just taken");
        let at = (row % self.g.mpb) * self.g.mcu_len;
        let mut rest = &mut slot.data[at..at + self.g.mcu_len];
        let mut out: [&mut [i16]; 4] = [&mut [], &mut [], &mut [], &mut []];
        for (c, comp) in self.g.comps.iter().enumerate() {
            let (this, after) = rest.split_at_mut(comp.len);
            out[c] = this;
            rest = after;
        }
        out
    }

    fn end(&mut self, row: usize) -> bool {
        let k = self.g.band_of(row);
        let last = row + 1 == self.g.mcu_y;
        if last || (row + 1) % self.g.mpb == 0 {
            self.guard = None;
            // Band k is decoded. Without vertical upsampling its task needs
            // nothing else; with it, band k - 1's task now has the rows below.
            if !self.g.vertical {
                (self.spawn)(k);
            } else {
                if k > 0 {
                    (self.spawn)(k - 1);
                }
                if last {
                    (self.spawn)(k);
                }
            }
        }
        !self.stop()
    }
}

/// A task's buffers, reused from band to band. They belong to one decode
/// (a pool of them in [`decode_into`], one in [`decode_alone`]) and go with
/// it: kept on the pool threads instead, each thread would hold the planes
/// of the largest picture or piece it had ever decoded (a whole 4096-row
/// TIFF strip's, about 100 MB) for the life of the process.
#[derive(Default)]
pub(super) struct Scratch {
    planes: [Vec<u8>; 4],
    rows: [Vec<u8>; 4],
}

/// Stage two for unit `u`: its rows of the picture into `out`.
fn band(g: &Geometry, ring: &Ring, u: Unit, out: &mut [u8], s: &mut Scratch) -> Result<(), Error> {
    let (y0, y1) = (u.y0, u.y1);
    if out.len() != (y1 - y0) * g.width * 3 {
        return Err(Error::internal("a band of the picture of the wrong size"));
    }
    let (lo, held) = slots_of(g, ring, u)?;
    stage_two(g, y0, y1, out, s, &|ci, br| block_row(g, lo, &held, ci, br))
}

/// The slots of the bands whose coefficients the task of `u` reads, and the first of these.
fn slots_of<'a>(g: &Geometry, ring: &'a Ring, u: Unit) -> Result<(usize, Vec<RwLockReadGuard<'a, Slot>>), Error> {
    let (mut lo, mut hi) = (u.band, u.band);
    for c in &g.comps {
        let (r0, r1) = g.rows_needed(u.y0, u.y1, c);
        let mcu_rows = |r: usize| r / 8 / c.v;
        lo = lo.min(g.band_of(mcu_rows(r0)));
        hi = hi.max(g.band_of(mcu_rows(r1 - 1)));
    }
    let mut held = Vec::with_capacity(hi - lo + 1);
    for k in lo..=hi {
        let slot = ring[k % ring.len()].read().unwrap_or_else(|p| p.into_inner());
        if slot.band != Some(k) {
            return Err(Error::internal("a band's coefficients were not where they should be"));
        }
        held.push(slot);
    }
    Ok((lo, held))
}

/// Row `br` of blocks of component `ci`, from the slots of the bands from `lo` on.
fn block_row<'a>(g: &Geometry, lo: usize, held: &'a [RwLockReadGuard<Slot>], ci: usize, br: usize) -> &'a [i16] {
    let c = &g.comps[ci];
    let mcu_row = br / c.v;
    let base = (mcu_row % g.mpb) * g.mcu_len + c.off + (br % c.v) * c.blocks * 64;
    &held[g.band_of(mcu_row) - lo].data[base..base + c.blocks * 64]
}

/// Stage two proper for picture rows `y0..y1` into `out`: dequantise, IDCT,
/// upsample and convert. `block_row(c, r)`: component `c`'s block row `r`
/// (`blocks * 64` coefficients), for every row the band needs. Four components
/// come as four samples a pixel, as libjpeg gives CMYK.
pub(super) fn stage_two<'a>(
    g: &Geometry,
    y0: usize,
    y1: usize,
    out: &mut [u8],
    s: &mut Scratch,
    block_row: &dyn Fn(usize, usize) -> &'a [i16],
) -> Result<(), Error> {
    // Dequantise and IDCT every block row the band needs, component by component.
    let mut first = [0usize; 4];
    for (ci, c) in g.comps.iter().enumerate() {
        let (r0, r1) = g.rows_needed(y0, y1, c);
        let (br0, br1) = (r0 / 8, r1.div_ceil(8));
        first[ci] = br0 * 8;
        let plane = &mut s.planes[ci];
        let len = (br1 - br0) * 8 * c.plane_w;
        crate::room::more(plane, len.saturating_sub(plane.len()))?;
        plane.resize(len, 0);
        for (br, rows) in (br0..br1).zip(plane.chunks_exact_mut(8 * c.plane_w)) {
            g.rows.idct(block_row(ci, br), &c.steps, rows, c.plane_w);
        }
    }
    to_pixels(g, y0, y1, first, s, out);
    Ok(())
}

/// Picture rows `y0..y1` from the components' samples in `s.planes`, the first
/// row of which is their row `first`.
fn to_pixels(g: &Geometry, y0: usize, y1: usize, first: [usize; 4], s: &mut Scratch, out: &mut [u8]) {
    let w = g.width;
    let Scratch { planes, rows } = s;
    let samples = if g.comps.len() == 4 { 4 } else { 3 };
    for (y, line) in (y0..y1).zip(out.chunks_exact_mut(w * samples)) {
        // The components that are not full size, upsampled into `rows`.
        let mut full: [&[u8]; 4] = [&[]; 4];
        for (((ci, c), plane), buf) in g.comps.iter().enumerate().zip(planes.iter()).zip(rows.iter_mut()) {
            // (`first` is below 0 where rows above the picture have a place.)
            let at = |r: usize| &plane[r.wrapping_sub(first[ci]) * c.plane_w..][..c.plane_w];
            let up = |buf: &mut Vec<u8>, n: usize| {
                if buf.len() != n {
                    buf.resize(n, 0);
                }
            };
            match c.up {
                Up::None => {
                    full[ci] = at(y);
                    continue;
                }
                Up::H2V1 { fancy } => {
                    up(buf, 2 * c.dw);
                    if fancy {
                        g.rows.h2v1(&at(y)[..c.dw], buf);
                    } else {
                        twice(&at(y)[..c.dw], buf);
                    }
                }
                Up::H1V2 | Up::H2V2 { .. } => {
                    // The nearer row and the further one: above for an
                    // even output row, below for an odd one, clamped to
                    // the real rows (jdmainct.c's context pointers).
                    let r = y / 2;
                    let (far, bias) = if y % 2 == 0 { (r.saturating_sub(1), 1) } else { ((r + 1).min(c.dh - 1), 2) };
                    let (near, far) = (&at(r)[..c.dw], &at(far)[..c.dw]);
                    match c.up {
                        Up::H1V2 => {
                            up(buf, c.dw);
                            for ((o, &n), &f) in buf.iter_mut().zip(near).zip(far) {
                                *o = ((3 * u16::from(n) + u16::from(f) + bias) >> 2) as u8;
                            }
                        }
                        Up::H2V2 { fancy: true } => {
                            up(buf, 2 * c.dw);
                            g.rows.h2v2(near, far, buf);
                        }
                        _ => {
                            // `h2v2_upsample`: the nearer row, each sample twice.
                            up(buf, 2 * c.dw);
                            twice(near, buf);
                        }
                    }
                }
            }
            full[ci] = buf;
        }
        if g.comps.len() == 4 {
            to_inks(g, &full, line);
        } else if g.grey {
            g.rows.grey(full[0], line);
        } else if g.rgb {
            // libjpeg's `rgb_rgb_convert`: the samples as they are.
            for (((px, &r), &g), &b) in line.chunks_exact_mut(3).zip(full[0]).zip(full[1]).zip(full[2]) {
                px.copy_from_slice(&[r, g, b]);
            }
        } else {
            g.rows.rgb(full[0], full[1], full[2], line);
        }
    }
}

/// `h2v1_upsample` (jdsample.c): each sample twice.
fn twice(row: &[u8], out: &mut [u8]) {
    for (pair, &v) in out.chunks_exact_mut(2).zip(row) {
        pair.fill(v);
    }
}

/// One row of four components to CMYK: libjpeg's `null_convert`, or
/// for YCCK its `ycck_cmyk_convert` (RGB, turned over, and the fourth as it is).
fn to_inks(g: &Geometry, full: &[&[u8]; 4], line: &mut [u8]) {
    if g.ycck {
        let mut rgb = [0u8; 48];
        for (k, px) in line.chunks_mut(64).enumerate() {
            let (x, n) = (k * 16, px.len() / 4);
            g.rows.rgb(&full[0][x..], &full[1][x..], &full[2][x..], &mut rgb[..n * 3]);
            for (i, px) in px.chunks_exact_mut(4).enumerate() {
                px.copy_from_slice(&[255 - rgb[i * 3], 255 - rgb[i * 3 + 1], 255 - rgb[i * 3 + 2], full[3][x + i]]);
            }
        }
    } else {
        for (x, px) in line.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[0, 1, 2, 3].map(|c| full[c][x]));
        }
    }
}

/// Stage two an MCU row at a time, from the top: the samples of the row and of
/// the last lines before it, so that no block is transformed twice. (For one
/// thread: everything it goes by lies in the processor's cache.)
struct Rolling {
    s: Scratch,
    /// MCU rows put in, and picture rows given out.
    put: usize,
    given: usize,
}

/// Lines kept of the MCU row before.
const KEPT: usize = 2;

/// Rows that a picture is given on in, at most (of whole MCUs of any kind).
pub(crate) const GIVEN: usize = 16;

/// Takes the picture's rows from the one given on, [`GIVEN`] of them or, at the end, the rest.
pub(crate) type Take<'a> = dyn FnMut(usize, &[u8]) -> Result<(), Error> + 'a;

/// Who gives the rows of band `b` of a picture to a [`Take`], from the top.
pub(crate) type Give<'a> = dyn FnMut(&mut Take) -> Result<(), Error> + 'a;

/// A [`Rolling`] whose rows are given on as they are made, from memory that stays in the
/// processor's cache.
struct Giving {
    rolling: Rolling,
    /// Rows of the picture that may be asked for, and the one from which they are given.
    ready: usize,
    from: usize,
    px: Vec<u8>,
}

impl Giving {
    fn new(g: &Geometry) -> Result<Giving, Error> {
        Ok(Giving { rolling: Rolling::new(g)?, ready: 0, from: 0, px: filled(GIVEN * g.width * 3)? })
    }

    /// Give those on that are ready, up to `to`: a multiple of [`GIVEN`] from `from` on, or the end.
    fn give(&mut self, g: &Geometry, to: usize, take: &mut Take) -> Result<(), Error> {
        let row = g.width * 3;
        let ready = self.ready.min(to);
        while self.rolling.given < ready {
            let from = self.rolling.given;
            let at = (from - self.from) % GIVEN;
            let end = ready.min(from - at + GIVEN);
            self.rolling.give(g, end, &mut self.px[at * row..(at + end - from) * row]);
            if (end - self.from) % GIVEN == 0 || end == to {
                take(from - at, &self.px[..(at + end - from) * row])?;
            }
        }
        Ok(())
    }

    /// The rows of `u`, whose coefficients are in the ring.
    fn unit(&mut self, g: &Geometry, ring: &Ring, u: Unit, take: &mut Take) -> Result<(), Error> {
        let (lo, held) = slots_of(g, ring, u)?;
        let mcu_h = 8 * g.v_max;
        let (first, end) = (u.y0 / mcu_h, u.y1.div_ceil(mcu_h));
        (self.rolling.given, self.ready) = (u.y0, u.y0);
        let above = g.vertical && first > 0;
        self.rolling.put = first - usize::from(above);
        for row in self.rolling.put..end + usize::from(g.vertical && end < g.mcu_y) {
            let beside = !(first..end).contains(&row);
            let ready = self.rolling.put_some(g, beside, &|ci, r| block_row(g, lo, &held, ci, row * g.comps[ci].v + r));
            if row >= first {
                self.ready = ready;
                self.give(g, u.y1, take)?;
            }
        }
        Ok(())
    }
}

/// Decode `data` as [`decode_into_ended`] does, but hold none of the picture: its rows are
/// given on, [`GIVEN`] at a time, while the processor still has them in its cache (P6-R5x).
///
/// `each(b, give)` is called once for every band of [`BAND_H`] rows, on `workers` threads of
/// the pool at once at most, from the top on; `give`, if it is called, gives the band's rows. `read(at)` is
/// told how far in the file the coefficients are read. With one worker, all is done on this
/// thread. None: the file isn't of a kind that this takes, or it is damaged, and what was
/// given on is of no use.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_giving(
    data: &[u8],
    width: u32,
    height: u32,
    cancel: &AtomicI32,
    slots: usize,
    workers: usize,
    each: &(dyn Fn(usize, &mut Give) -> Result<(), Error> + Sync),
    read: &(dyn Fn(usize) + Sync),
) -> Result<Option<huffman::End>, Error> {
    let Some((layout, g, scan)) = taken(data, width, height, width as usize * height as usize * 3, Some(BAND_H)) else {
        return Ok(None);
    };
    if g.comps.len() == 4 {
        return Ok(None);
    }
    let walk = huffman::Walk::new(&scan);
    if workers <= 1 {
        let mut walk = walk;
        let mut coefficients = filled(g.mcu_len)?;
        let (mut giving, mut row, mut refused, mut end) = (Giving::new(&g)?, 0, false, None);
        for b in 0..g.bands {
            let to = ((b + 1) * g.band_h).min(g.height);
            let mut go = |take: &mut Take| loop {
                giving.give(&g, to, take)?;
                if giving.rolling.given == to {
                    return Ok(());
                }
                if cancel.load(Ordering::Relaxed) != 0 {
                    return Err(Error::cancelled());
                }
                let mut rows = Few { g: &g, first: row, data: &mut coefficients };
                match huffman::decode_rows(data, &scan, &layout, &mut walk, row..row + 1, &mut rows) {
                    Ok(e) => end = Some(e),
                    Err(why) => {
                        refused = true;
                        return Err(Error::internal(why));
                    }
                }
                row += 1;
                giving.ready = giving.rolling.put(&g, &|ci, r| {
                    let c = &g.comps[ci];
                    &coefficients[c.off + r * c.blocks * 64..][..c.blocks * 64]
                });
            };
            // (Whoever doesn't want these rows may want the next.)
            let done = each(b, &mut go).and_then(|()| go(&mut |_, _| Ok(())));
            if refused {
                return Ok(None);
            }
            done?;
            read(walk.at());
        }
        return Ok(end);
    }
    let units: Vec<Unit> = (0..g.bands).map(|b| Unit { band: b, y0: b * g.band_h, y1: ((b + 1) * g.band_h).min(g.height) }).collect();
    let idle: Mutex<Vec<Giving>> = Mutex::new(Vec::new());
    let make = |i: usize, ring: &Ring| {
        let mut giving = idle.lock().unwrap_or_else(|p| p.into_inner()).pop();
        // (Asked for in there: `each` has to know of every band that comes to nothing.)
        let made = each(i, &mut |take| {
            if giving.is_none() {
                giving = Some(Giving::new(&g)?);
            }
            giving.as_mut().map_or(Ok(()), |giving| giving.unit(&g, ring, units[i], take))
        });
        idle.lock().unwrap_or_else(|p| p.into_inner()).extend(giving);
        made
    };
    let stage_two = crate::work::workers_for_in(g.height, crate::work::STAGE_TWO_ROWS, workers);
    let ahead = Ahead::default();
    std::thread::scope(|s| {
        // (Without this thread stage one waits for the file's pages itself.)
        let _ = dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().spawn_scoped(s, || ahead.touch(data, walk.at())));
        let _over = Over(&ahead);
        let mut walk = walk;
        staged(&g, &units, cancel, slots, stage_two, &make, &|_| {}, &|| {}, &mut |feed| {
            let mut end = Err("a picture without rows");
            for b in 0..g.bands {
                end = Ok(huffman::decode_rows(data, &scan, &layout, &mut walk, b * g.mpb..((b + 1) * g.mpb).min(g.mcu_y), feed)?);
                ahead.tell(walk.at(), false);
                read(walk.at());
            }
            end
        })
    })
}

/// The rows `rows` alone of `data`, which start at an MCU row and end at one or at the
/// picture's end, given on without another thread: [`decode_rows_on_this_thread`], whose
/// `None` and end these are, for [`decode_giving`].
pub(crate) fn give_rows(
    data: &[u8],
    width: u32,
    height: u32,
    rows: std::ops::Range<u32>,
    cancel: &AtomicI32,
    take: &mut Take,
) -> Result<Option<huffman::End>, Error> {
    let (from, to) = (rows.start as usize, rows.end as usize);
    let Some((layout, g, scan)) = taken(data, width, height, width as usize * height as usize * 3, None) else {
        return Ok(None);
    };
    if from >= to || to > g.height || from % g.band_h != 0 || (to % g.band_h != 0 && to != g.height) {
        return Err(Error::internal("rows of a JPEG that aren't whole MCU rows"));
    }
    let mut coefficients = filled(g.mcu_len)?;
    let (mut giving, mut walk, mut end) = (Giving::new(&g)?, huffman::Walk::new(&scan), None);
    (giving.rolling.given, giving.from) = (from, from);
    for row in 0..g.mcu_y {
        if giving.rolling.given == to {
            break;
        }
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        match huffman::decode_rows(data, &scan, &layout, &mut walk, row..row + 1, &mut Few { g: &g, first: row, data: &mut coefficients }) {
            Ok(e) => end = Some(e),
            Err(_) => return Ok(None),
        }
        if (row + 2) * g.band_h <= from {
            giving.rolling.put += 1;
            continue;
        }
        // (Of the row next above them, only what is halved is made into samples.)
        giving.ready = giving.rolling.put_some(&g, (row + 1) * g.band_h <= from, &|ci, r| {
            let c = &g.comps[ci];
            &coefficients[c.off + r * c.blocks * 64..][..c.blocks * 64]
        });
        giving.give(&g, to, take)?;
    }
    Ok(end)
}

/// Who touches the pages of a mapped file a little ahead of who reads it, so that they are
/// never all in memory: how far that one is, and whether he has ended.
#[derive(Default)]
struct Ahead {
    at: Mutex<(usize, bool)>,
    changed: Condvar,
}

/// So many bytes ahead, and so many at a time.
const AHEAD: usize = 8 << 20;
const TOUCHED: usize = 1 << 20;

impl Ahead {
    fn tell(&self, at: usize, over: bool) {
        *self.at.lock().unwrap_or_else(|p| p.into_inner()) = (at, over);
        self.changed.notify_all();
    }

    fn touch(&self, data: &[u8], mut from: usize) {
        while from < data.len() {
            let far = |&mut (at, over): &mut (usize, bool)| !over && from >= at.saturating_add(AHEAD);
            let now = self.at.lock().unwrap_or_else(|p| p.into_inner());
            if self.changed.wait_while(now, far).unwrap_or_else(|p| p.into_inner()).1 {
                return;
            }
            let to = (from + TOUCHED).min(data.len());
            touch(&data[from..to]);
            from = to;
        }
    }
}

/// Ends the [`Ahead`], however this goes.
struct Over<'a>(&'a Ahead);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.tell(usize::MAX, true);
    }
}

impl Rolling {
    fn new(g: &Geometry) -> Result<Rolling, Error> {
        let mut s = Scratch::default();
        for (plane, c) in s.planes.iter_mut().zip(&g.comps) {
            *plane = filled((8 * c.v + KEPT) * c.plane_w)?;
        }
        Ok(Rolling { s, put: 0, given: 0 })
    }

    /// The next MCU row's coefficients (`block_row(c, r)`: row `r` of component
    /// `c`'s `v` rows of blocks in it). Gives how many rows of the picture are
    /// ready now, from its top.
    fn put<'a>(&mut self, g: &Geometry, block_row: &dyn Fn(usize, usize) -> &'a [i16]) -> usize {
        self.put_some(g, false, block_row)
    }

    /// `put`; of the MCU row above or below the rows that are asked for `beside` is true:
    /// only what is halved leans on it.
    fn put_some<'a>(&mut self, g: &Geometry, beside: bool, block_row: &dyn Fn(usize, usize) -> &'a [i16]) -> usize {
        for (ci, (plane, c)) in self.s.planes.iter_mut().zip(&g.comps).enumerate() {
            plane.copy_within(8 * c.v * c.plane_w.., 0);
            if beside && c.v == g.v_max {
                continue;
            }
            for (r, rows) in plane[KEPT * c.plane_w..].chunks_exact_mut(8 * c.plane_w).enumerate() {
                g.rows.idct(block_row(ci, r), &c.steps, rows, c.plane_w);
            }
        }
        self.put += 1;
        // (The last row of halved colours needs the one below it.)
        let end = self.put * 8 * g.v_max;
        if self.put == g.mcu_y { g.height } else { end - usize::from(g.vertical) }
    }

    /// Those that weren't given out yet, up to `ready`, into `out`, which holds just them.
    fn give(&mut self, g: &Geometry, ready: usize, out: &mut [u8]) {
        let mut first = [0; 4];
        for (f, c) in first.iter_mut().zip(&g.comps) {
            *f = ((self.put - 1) * 8 * c.v).wrapping_sub(KEPT);
        }
        to_pixels(g, self.given, ready, first, &mut self.s, out);
        self.given = ready;
    }
}

/// A baseline scan of four components (CMYK, YCCK) whose rows are decoded a few
/// at a time (`big::inks`).
pub(crate) struct Inked {
    scan: huffman::Scan,
    layout: CoeffLayout,
    g: Geometry,
    /// Its data was found damaged, or to end early: from there on there is nothing.
    pub cut: AtomicBool,
}

/// A place between two MCU rows of an `Inked`: before the row `row`, and before
/// the one above it, which the rows below it are made smooth with (None: past
/// damaged data).
#[derive(Clone, Copy)]
pub(crate) struct Between {
    row: usize,
    above: Option<huffman::Walk>,
    here: Option<huffman::Walk>,
}

impl Between {
    /// The place in the file.
    pub fn at(&self) -> usize {
        self.above.map_or(usize::MAX, |walk| walk.at())
    }
}

/// The coefficients of the MCU rows from `first` on.
struct Few<'a> {
    g: &'a Geometry,
    first: usize,
    data: &'a mut [i16],
}

impl CoeffRows for Few<'_> {
    fn begin(&mut self, row: usize) -> [&mut [i16]; 4] {
        let mut left = &mut self.data[(row - self.first) * self.g.mcu_len..][..self.g.mcu_len];
        [0, 1, 2, 3].map(|c| {
            let (part, rest) = std::mem::take(&mut left).split_at_mut(self.g.comps.get(c).map_or(0, |k| k.len));
            left = rest;
            part
        })
    }

    fn end(&mut self, _row: usize) -> bool {
        true
    }
}

impl Inked {
    /// None: a scan without all four, or a layout that isn't decoded here.
    pub fn new(scan: huffman::Scan, layout: CoeffLayout) -> Option<Inked> {
        let g = Geometry::new(&layout, 8 * layout.v_max)?;
        let mut which: Vec<usize> = scan.comps.iter().map(|c| c.0).collect();
        which.sort_unstable();
        (which == [0, 1, 2, 3]).then_some(Inked { scan, layout, g, cut: AtomicBool::new(false) })
    }

    pub fn start(&self) -> Between {
        let here = Some(huffman::Walk::new(&self.scan));
        Between { row: 0, above: here, here }
    }

    /// Take `at` over MCU rows up to `to`, their coefficients into `into` (which
    /// begins with row `first`), or each into the same place.
    fn go(&self, data: &[u8], at: &mut Between, to: usize, first: Option<usize>, into: &mut [i16], cancel: &AtomicI32) -> Result<(), Error> {
        while at.row < to {
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            at.above = at.here;
            if let Some(mut walk) = at.here {
                let mut rows = Few { g: &self.g, first: first.unwrap_or(at.row), data: &mut *into };
                let end = huffman::decode_rows(data, &self.scan, &self.layout, &mut walk, at.row..at.row + 1, &mut rows);
                at.here = end.is_ok().then_some(walk);
                let last = at.row + 1 == self.g.mcu_y;
                let ends = || data[walk.at().min(data.len())..].windows(2).any(|m| m == [0xFF, 0xD9]);
                if end.is_err() || last && !ends() {
                    self.cut.store(true, Ordering::Relaxed);
                }
            }
            at.row += 1;
        }
        Ok(())
    }

    /// Take `at` over `rows` rows of the picture (whole MCU rows, or the last).
    pub fn pass(&self, data: &[u8], at: &mut Between, rows: usize, cancel: &AtomicI32) -> Result<(), Error> {
        let to = (at.row + rows.div_ceil(self.g.band_h)).min(self.g.mcu_y);
        let mut row = crate::rare::zeroed(self.g.mcu_len).map_err(|_| Error::memory(crate::messages::NO_MEMORY_TO_READ))?;
        self.go(data, at, to, None, &mut row, cancel)
    }

    /// The samples of rows `y0..y1` into `out`, four a pixel. `at` stands before
    /// them, and is taken past them.
    pub fn rows(&self, data: &[u8], at: &mut Between, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let g = &self.g;
        let (a, b) = (y0 / g.band_h, y1.div_ceil(g.band_h));
        if at.row != a || y0 % g.band_h != 0 {
            return Err(Error::internal("rows of a JPEG that aren't the next"));
        }
        let (first, last) = if g.vertical { (a.saturating_sub(1), (b + 1).min(g.mcu_y)) } else { (a, b) };
        let mut coeffs = crate::rare::zeroed((last - first) * g.mcu_len).map_err(|_| Error::memory(crate::messages::NO_MEMORY_TO_READ))?;
        let mut from = if first < a { Between { row: first, above: at.above, here: at.above } } else { *at };
        self.go(data, &mut from, b, Some(first), &mut coeffs, cancel)?;
        *at = from;
        self.go(data, &mut from, last, Some(first), &mut coeffs, cancel)?;
        let block_row = |ci: usize, br: usize| -> &[i16] {
            let c = &g.comps[ci];
            let base = (br / c.v - first) * g.mcu_len + c.off + (br % c.v) * c.blocks * 64;
            &coeffs[base..base + c.blocks * 64]
        };
        // (Not all at once, so that a cancel is seen.)
        let mut s = Scratch::default();
        for (k, out) in out.chunks_mut(64 * g.width * 4).enumerate() {
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            let y = y0 + k * 64;
            stage_two(g, y, y1.min(y + 64), out, &mut s, &block_row)?;
        }
        Ok(())
    }
}

/// zune-jpeg's decode of `data` through the two stages, as stored (no
/// turn): width, height and `w*h*3` bytes of RGB. None when the two-stage
/// decoder leaves the file to zune (see [`decode_into`]). For tests and the
/// bench, with any band height and ring size.
pub fn decode_stored(data: &[u8], band_h: usize, slots: usize) -> Result<Option<(u32, u32, Vec<u8>)>, Error> {
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), crate::jpeg::whole::options());
    if dec.decode_headers().is_err() {
        return Ok(None);
    }
    let Some((w, h)) = dec.dimensions() else { return Ok(None) };
    let mut out = vec![0u8; w * h * 3];
    let never = AtomicI32::new(0);
    Ok(decode_into(data, w as u32, h as u32, &mut out, &never, band_h, slots)?.then(|| (w as u32, h as u32, out)))
}

/// One reused MCU row (for timing stage one), or every row kept (to
/// compare decoders).
struct Collect {
    lens: Vec<usize>,
    buf: Vec<i16>,
    keep: Option<Vec<i16>>,
}

impl CoeffRows for Collect {
    fn begin(&mut self, _row: usize) -> [&mut [i16]; 4] {
        let mut out: [&mut [i16]; 4] = [&mut [], &mut [], &mut [], &mut []];
        let mut rest = &mut self.buf[..];
        for (c, &n) in self.lens.iter().enumerate() {
            let (this, after) = rest.split_at_mut(n);
            out[c] = this;
            rest = after;
        }
        out
    }
    fn end(&mut self, _row: usize) -> bool {
        if let Some(all) = &mut self.keep {
            all.extend_from_slice(&self.buf);
        }
        true
    }
}

/// Which Huffman decoder [`coefficients`] uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Huffman {
    /// Stage one's own (`huffman.rs`).
    StageOne,
    /// zune-jpeg's, through the vendored `dfv` module.
    Zune,
}

/// Every MCU row's coefficients (as stage one hands them over, one row after
/// another), from one of the two Huffman decoders; None when it refuses the
/// file or its data. For tests that hold the two against each other, and
/// (with `keep` false: one reused row) for timing stage one alone.
fn run_stage_one(data: &[u8], which: Huffman, keep: bool) -> Option<Vec<i16>> {
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), crate::jpeg::whole::options());
    let layout = dec.dfv_coefficient_layout().ok()??;
    let lens: Vec<usize> = (0..layout.components.len()).map(|c| layout.row_len(c)).collect();
    let mut rows = Collect { buf: vec![0; lens.iter().sum()], lens, keep: keep.then(Vec::new) };
    let ok = match which {
        Huffman::StageOne => huffman::decode(data, &parse_scan(data)?, &layout, &mut rows).is_ok(),
        Huffman::Zune => dec.dfv_decode_coefficients(&layout, &mut rows).is_ok(),
    };
    ok.then(|| rows.keep.unwrap_or_default())
}

/// See [`run_stage_one`]: every coefficient, one MCU row after another.
pub fn coefficients(data: &[u8], which: Huffman) -> Option<Vec<i16>> {
    run_stage_one(data, which, true)
}

/// Stage one alone, for timing (T16's "Huffman-only" floor): the scan's
/// Huffman decode into one reused MCU row, nothing else. True when stage one
/// took the file and got to its end.
pub fn stage_one_alone(data: &[u8], which: Huffman) -> bool {
    run_stage_one(data, which, false).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_and_rows_needed() {
        let l = CoeffLayout {
            width: 419,
            height: 301,
            h_max: 2,
            v_max: 2,
            mcu_x: 27,
            mcu_y: 19,
            components: vec![
                zune_jpeg::dfv::CoeffComponent { h: 2, v: 2, qt: [1; 64] },
                zune_jpeg::dfv::CoeffComponent { h: 1, v: 1, qt: [1; 64] },
                zune_jpeg::dfv::CoeffComponent { h: 1, v: 1, qt: [1; 64] },
            ],
            colorspace: ColorSpace::YCbCr,
        };
        assert!(Geometry::new(&l, 8).is_none(), "half an MCU row");
        let g = Geometry::new(&l, 32).unwrap();
        assert_eq!((g.bands, g.mpb, g.vertical), (10, 2, true));
        assert_eq!(g.comps[1].up, Up::H2V2 { fancy: true });
        assert_eq!((g.comps[1].dw, g.comps[1].dh), (210, 151));
        assert_eq!(g.readers(0), 0..2);
        assert_eq!(g.readers(4), 3..6);
        assert_eq!(g.readers(9), 8..10);
        // Band 1 (rows 32..64): chroma rows 15..33 with the context; luma 32..64.
        assert_eq!(g.rows_needed(32, 64, &g.comps[1]), (15, 33));
        assert_eq!(g.rows_needed(32, 64, &g.comps[0]), (32, 64));
        // The last band stops at the real height.
        assert_eq!(g.rows_needed(288, 301, &g.comps[1]), (143, 151));
        assert_eq!(g.rows_needed(288, 301, &g.comps[0]), (288, 301));
        assert_eq!(g.rows_needed(0, 32, &g.comps[1]), (0, 17));
        // Tasks: a band each, the last two in parts of whole MCU rows.
        let units = g.units();
        let u = |band, y0, y1| Unit { band, y0, y1 };
        assert_eq!(units[..8], (0..8).map(|b| u(b, 32 * b, 32 * b + 32)).collect::<Vec<_>>()[..]);
        assert_eq!(units[8..], [u(8, 256, 272), u(8, 272, 288), u(9, 288, 301)]);
        let g = Geometry::new(&l, 128).unwrap();
        assert_eq!(
            g.units(),
            [
                u(0, 0, 128),
                u(1, 128, 160),
                u(1, 160, 192),
                u(1, 192, 224),
                u(1, 224, 256),
                u(2, 256, 272),
                u(2, 272, 288),
                u(2, 288, 301)
            ]
        );
    }
}
