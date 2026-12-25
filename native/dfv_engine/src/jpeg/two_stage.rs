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
//! - **Stage two**, a pool task per band: dequantise, IDCT (zune's vendored
//!   libjpeg `islow`), upsample the colour, convert to RGB (zune's vendored
//!   libjpeg `ycc_rgb_convert`), straight into the band's rows of `out`.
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
//! **Progressive files with subsampled colour** ([`decode_progressive`]):
//! zune reads the scans (its coefficients, as its own decode has them), and
//! stage two finishes them, so their upsampling is libjpeg's too.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Condvar, Mutex, RwLock, RwLockWriteGuard};

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_jpeg::dfv::{idct, ycbcr_to_rgb16, CoeffLayout, CoeffRows};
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
#[derive(Clone, Debug)]
struct Comp {
    /// Sampling factors.
    v: usize,
    qt: [i32; 64],
    /// Blocks in a row of blocks (`h * mcu_x`).
    blocks: usize,
    /// Samples in a decoded row: `blocks * 8`, padding included.
    plane_w: usize,
    /// libjpeg's `downsampled_width` and `downsampled_height`: the real ones.
    dw: usize,
    dh: usize,
    up: Up,
    /// Where it starts in an MCU row of a slot, and its length there.
    off: usize,
    len: usize,
}

/// The frame as the two stages split it.
#[derive(Clone, Debug)]
struct Geometry {
    width: usize,
    height: usize,
    mcu_y: usize,
    v_max: usize,
    comps: Vec<Comp>,
    grey: bool,
    /// Three components that are R, G and B already (no conversion; only
    /// `decode_alone` sets it).
    rgb: bool,
    /// Four components (`Inked`), the first three of which are YCbCr.
    ycck: bool,
    /// Coefficients in one MCU row, all components.
    mcu_len: usize,
    /// Rows per band (a multiple of the MCU height), MCU rows per band, bands.
    band_h: usize,
    mpb: usize,
    bands: usize,
    /// Some component is upsampled vertically: a band's task reads the
    /// bands next to it.
    vertical: bool,
}

impl Geometry {
    /// None for a layout this decoder does not take, or a band height that
    /// is not a whole number of MCU rows.
    fn new(l: &CoeffLayout, band_h: usize) -> Option<Geometry> {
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
                qt: k.qt,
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
    fn readers(&self, j: usize) -> std::ops::Range<usize> {
        if self.vertical {
            j.saturating_sub(1)..(j + 2).min(self.bands)
        } else {
            j..j + 1
        }
    }

    /// The component rows picture rows `y0..y1` need of component `c` (its
    /// upsampling context included), clamped to the real ones.
    fn rows_needed(&self, y0: usize, y1: usize, c: &Comp) -> (usize, usize) {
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
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), crate::jpeg::whole::options());
    let Ok(Some(layout)) = dec.dfv_coefficient_layout() else {
        return Ok(None);
    };
    if (layout.width, layout.height) != (width as usize, height as usize) || out.len() != layout.width * layout.height * 3
    {
        return Ok(None);
    }
    let Some(g) = Geometry::new(&layout, band_h) else {
        return Ok(None);
    };
    let Some(scan) = parse_scan(data) else {
        return Ok(None);
    };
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
    let units = g.units();
    let mut left = vec![0; g.bands];
    let mut first_unit = vec![usize::MAX; g.bands];
    for (i, u) in units.iter().enumerate() {
        left[u.band] += 1;
        first_unit[u.band] = first_unit[u.band].min(i);
    }
    let progress = Mutex::new(Progress { left, failed: None, top: 0 });
    let changed = Condvar::new();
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
    let task = |i: usize| {
        let u = units[i];
        let result = catch_unwind(AssertUnwindSafe(|| {
            let rows = chunks[i].lock().unwrap_or_else(|p| p.into_inner()).take();
            match rows {
                Some(rows) => {
                    let mut s = scratches.lock().unwrap_or_else(|p| p.into_inner()).pop().unwrap_or_default();
                    let r = band(&g, &ring, u, rows, &mut s);
                    scratches.lock().unwrap_or_else(|p| p.into_inner()).push(s);
                    r
                }
                None => Err(Error::internal("a band of the picture was handed out twice")),
            }
        }))
        .unwrap_or_else(|p| Err(panic_error(p)));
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
    let stage_two = crate::work::workers_for_in(g.height, crate::work::STAGE_TWO_ROWS, workers);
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
        // The file's pages, read ahead of stage one on a pool thread (a
        // mapped file's pages fault in on first touch).
        s.spawn(|_| {
            let mut sum = 0u8;
            for page in data.chunks(4096) {
                // SAFETY: a valid byte of the slice.
                sum = sum.wrapping_add(unsafe { std::ptr::read_volatile(&page[0]) });
            }
            std::hint::black_box(sum);
        });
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
        let (units, first_unit) = (&units, &first_unit);
        let mut feed = Feed {
            g: &g,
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
        stage_one = huffman::decode(data, &scan, &layout, &mut feed);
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
            if let Some(c) = dc_look(l, planes) {
                look(c);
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
/// `planes`: per component, `v * mcu_y` rows of `h * mcu_x` blocks of 64
/// coefficients, as [`zune_jpeg::JpegDecoder::dfv_progressive_coefficients`]
/// gives them. None for any other layout.
pub fn dc_look(layout: &CoeffLayout, planes: &[Vec<i16>; 4]) -> Option<crate::store::Coarse> {
    let l = layout;
    if l.components.len() != 3 || l.colorspace != ColorSpace::YCbCr || l.width == 0 || l.height == 0 {
        return None;
    }
    if l.h_max == 0 || l.v_max == 0 || l.h_max > 2 || l.v_max > 2 {
        return None;
    }
    let s = crate::store::Coarse::SCALE as usize;
    let (ew, eh) = (l.width.div_ceil(s), l.height.div_ceil(s));
    // Per component: blocks in a row, block rows, sampling, DC's step.
    let mut comps = Vec::with_capacity(3);
    for (c, k) in l.components.iter().enumerate() {
        let (blocks, rows) = (k.h * l.mcu_x, k.v * l.mcu_y);
        if k.h == 0 || k.v == 0 || planes[c].len() < blocks * rows * 64 {
            return None;
        }
        // The last pixel's block must be there (a frame wider than its MCUs is no frame).
        if (ew - 1) * k.h / l.h_max >= blocks || (eh - 1) * k.v / l.v_max >= rows {
            return None;
        }
        comps.push((blocks, k.h, k.v, k.qt[0]));
    }
    let dc = |c: usize, x: usize, y: usize| -> i16 {
        let (blocks, h, v, q0) = comps[c];
        let (bx, by) = (x * h / l.h_max, y * v / l.v_max);
        let d = i32::from(planes[c][(by * blocks + bx) * 64]).wrapping_mul(q0);
        ((d.wrapping_add(4).wrapping_add(1024)) >> 3).clamp(0, 255) as i16
    };
    let convert = ycbcr_to_rgb16();
    let mut rgb = filled(ew * eh * 3).ok()?;
    let (mut yy, mut cb, mut cr) = (vec![0i16; ew], vec![0i16; ew], vec![0i16; ew]);
    for (y, line) in rgb.chunks_exact_mut(ew * 3).enumerate() {
        for x in 0..ew {
            (yy[x], cb[x], cr[x]) = (dc(0, x, y), dc(1, x, y), dc(2, x, y));
        }
        to_rgb(convert, &yy, &cb, &cr, ew, line);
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
struct Scratch {
    planes: [Vec<i16>; 4],
    rows: [Vec<i16>; 4],
    sums: Vec<i32>,
}

/// Stage two for unit `u`: its rows of the picture into `out`.
fn band(g: &Geometry, ring: &[RwLock<Slot>], u: Unit, out: &mut [u8], s: &mut Scratch) -> Result<(), Error> {
    let (b, y0, y1) = (u.band, u.y0, u.y1);
    if out.len() != (y1 - y0) * g.width * 3 {
        return Err(Error::internal("a band of the picture of the wrong size"));
    }
    // The bands whose coefficients this task reads, and their slots.
    let (mut lo, mut hi) = (b, b);
    for c in &g.comps {
        let (r0, r1) = g.rows_needed(y0, y1, c);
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
    let coeffs = |mcu_row: usize| -> &[i16] {
        let k = g.band_of(mcu_row);
        let at = (mcu_row % g.mpb) * g.mcu_len;
        &held[k - lo].data[at..at + g.mcu_len]
    };
    let block_row = |ci: usize, br: usize| -> &[i16] {
        let c = &g.comps[ci];
        let base = c.off + (br % c.v) * c.blocks * 64;
        &coeffs(br / c.v)[base..base + c.blocks * 64]
    };
    stage_two(g, y0, y1, out, s, &block_row)
}

/// Stage two proper for picture rows `y0..y1` into `out`: dequantise, IDCT,
/// upsample and convert. `block_row(c, r)`: component `c`'s block row `r`
/// (`blocks * 64` coefficients), for every row the band needs. Four components
/// come as four samples a pixel, as libjpeg gives CMYK.
fn stage_two<'a>(
    g: &Geometry,
    y0: usize,
    y1: usize,
    out: &mut [u8],
    s: &mut Scratch,
    block_row: &dyn Fn(usize, usize) -> &'a [i16],
) -> Result<(), Error> {
    let idct = idct();
    let convert = ycbcr_to_rgb16();
    {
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
            let mut tmp = [0i32; 64];
            for br in br0..br1 {
                let row = block_row(ci, br);
                let dst = &mut plane[(br - br0) * 8 * c.plane_w..];
                for bx in 0..c.blocks {
                    let blk: &[i16; 64] = row[bx * 64..bx * 64 + 64].try_into().unwrap();
                    let at = bx * 8;
                    if blk[1..].iter().fold(0, |a, &x| a | x) == 0 {
                        // DC only: libjpeg's IDCT gives one value (zune's 1x1 shortcut).
                        let dc = i32::from(blk[0]).wrapping_mul(c.qt[0]);
                        let v = ((dc.wrapping_add(4).wrapping_add(1024)) >> 3).clamp(0, 255) as i16;
                        for r in 0..8 {
                            dst[r * c.plane_w + at..r * c.plane_w + at + 8].fill(v);
                        }
                    } else {
                        for i in 0..64 {
                            tmp[i] = i32::from(blk[i]).wrapping_mul(c.qt[i]);
                        }
                        idct(&mut tmp, &mut dst[at..], c.plane_w);
                    }
                }
            }
        }
        // Upsample and convert, a row at a time.
        let w = g.width;
        let Scratch { planes, rows, sums } = s;
        for y in y0..y1 {
            // The components that are not full size, upsampled into `rows`.
            for (ci, c) in g.comps.iter().enumerate() {
                let plane = &planes[ci];
                let at = |r: usize| &plane[(r - first[ci]) * c.plane_w..(r - first[ci] + 1) * c.plane_w];
                let buf = &mut rows[ci];
                match c.up {
                    Up::None => {}
                    Up::H2V1 { fancy } => {
                        buf.resize(2 * c.dw, 0);
                        h2v1(&at(y)[..c.dw], buf, fancy);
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
                                buf.resize(c.dw, 0);
                                for x in 0..c.dw {
                                    buf[x] = ((3 * i32::from(near[x]) + i32::from(far[x]) + bias) >> 2) as i16;
                                }
                            }
                            Up::H2V2 { fancy: true } => {
                                buf.resize(2 * c.dw, 0);
                                sums.resize(c.dw, 0);
                                for x in 0..c.dw {
                                    sums[x] = 3 * i32::from(near[x]) + i32::from(far[x]);
                                }
                                h2v2_columns(sums, buf);
                            }
                            _ => {
                                // `h2v2_upsample`: the nearer row, each sample twice.
                                buf.resize(2 * c.dw, 0);
                                h2v1(near, buf, false);
                            }
                        }
                    }
                }
            }
            let mut full: [&[i16]; 4] = [&[]; 4];
            for (ci, c) in g.comps.iter().enumerate() {
                full[ci] = match c.up {
                    Up::None => {
                        let r = y - first[ci];
                        &planes[ci][r * c.plane_w..(r + 1) * c.plane_w]
                    }
                    _ => &rows[ci][..],
                };
            }
            if g.comps.len() == 4 {
                to_inks(g.ycck.then_some(convert), &full, &mut out[(y - y0) * w * 4..(y - y0 + 1) * w * 4]);
                continue;
            }
            let line = &mut out[(y - y0) * w * 3..(y - y0 + 1) * w * 3];
            if g.grey {
                for (px, &v) in line.chunks_exact_mut(3).zip(&full[0][..w]) {
                    px.fill(v as u8);
                }
            } else if g.rgb {
                // libjpeg's `rgb_rgb_convert`: the samples as they are.
                for (x, px) in line.chunks_exact_mut(3).enumerate() {
                    px.copy_from_slice(&[full[0][x] as u8, full[1][x] as u8, full[2][x] as u8]);
                }
            } else {
                to_rgb(convert, full[0], full[1], full[2], w, line);
            }
        }
        Ok(())
    }
}

/// One row of four components to CMYK: libjpeg's `null_convert`, or
/// for YCCK its `ycck_cmyk_convert` (RGB, turned over, and the fourth as it is).
fn to_inks(ycck: Option<Convert16>, full: &[&[i16]; 4], line: &mut [u8]) {
    if let Some(convert) = ycck {
        let mut rgb = [0u8; 48];
        for (k, px) in line.chunks_mut(64).enumerate() {
            let (x, n) = (k * 16, px.len() / 4);
            to_rgb(convert, &full[0][x..], &full[1][x..], &full[2][x..], n, &mut rgb[..n * 3]);
            for (i, px) in px.chunks_exact_mut(4).enumerate() {
                px.copy_from_slice(&[255 - rgb[i * 3], 255 - rgb[i * 3 + 1], 255 - rgb[i * 3 + 2], full[3][x + i] as u8]);
            }
        }
    } else {
        for (x, px) in line.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[0, 1, 2, 3].map(|c| full[c][x] as u8));
        }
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
            let (part, rest) = std::mem::take(&mut left).split_at_mut(self.g.comps[c].len);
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

/// `h2v1_fancy_upsample` (jdsample.c) over all of `input` (the component's
/// real width, at least 3), or `h2v1_upsample` (each sample twice) when
/// `fancy` is false. `out` is twice as long.
fn h2v1(input: &[i16], out: &mut [i16], fancy: bool) {
    let n = input.len();
    if !fancy || n < 3 {
        for (pair, &v) in out.chunks_exact_mut(2).zip(input) {
            pair.fill(v);
        }
        return;
    }
    let s = |i: usize| i32::from(input[i]);
    out[0] = input[0];
    out[1] = ((s(0) * 3 + s(1) + 2) >> 2) as i16;
    for i in 1..n - 1 {
        let v = s(i) * 3;
        out[2 * i] = ((v + s(i - 1) + 1) >> 2) as i16;
        out[2 * i + 1] = ((v + s(i + 1) + 2) >> 2) as i16;
    }
    out[2 * n - 2] = ((s(n - 1) * 3 + s(n - 2) + 1) >> 2) as i16;
    out[2 * n - 1] = input[n - 1];
}

/// The horizontal half of `h2v2_fancy_upsample` (jdsample.c): `sums` are
/// the column sums `3 * nearer row + further row` (at least 3 of them).
fn h2v2_columns(sums: &[i32], out: &mut [i16]) {
    let n = sums.len();
    out[0] = ((sums[0] * 4 + 8) >> 4) as i16;
    out[1] = ((sums[0] * 3 + sums[1] + 7) >> 4) as i16;
    for i in 1..n - 1 {
        let v = sums[i] * 3;
        out[2 * i] = ((v + sums[i - 1] + 8) >> 4) as i16;
        out[2 * i + 1] = ((v + sums[i + 1] + 7) >> 4) as i16;
    }
    out[2 * n - 2] = ((sums[n - 1] * 3 + sums[n - 2] + 8) >> 4) as i16;
    out[2 * n - 1] = ((sums[n - 1] * 4 + 7) >> 4) as i16;
}

/// One row of YCbCr samples (each at least `w` long) to `w` RGB pixels,
/// 16 at a time through zune's conversion.
fn to_rgb(convert: Convert16, y: &[i16], cb: &[i16], cr: &[i16], w: usize, line: &mut [u8]) {
    let mut x = 0;
    while x + 16 <= w {
        let mut pos = x * 3;
        convert(
            y[x..x + 16].try_into().unwrap(),
            cb[x..x + 16].try_into().unwrap(),
            cr[x..x + 16].try_into().unwrap(),
            line,
            &mut pos,
        );
        x += 16;
    }
    if x < w {
        let n = w - x;
        let (mut a, mut b, mut c) = ([0i16; 16], [0i16; 16], [0i16; 16]);
        a[..n].copy_from_slice(&y[x..w]);
        b[..n].copy_from_slice(&cb[x..w]);
        c[..n].copy_from_slice(&cr[x..w]);
        let mut tail = [0u8; 48];
        let mut pos = 0;
        convert(&a, &b, &c, &mut tail, &mut pos);
        line[x * 3..].copy_from_slice(&tail[..n * 3]);
    }
}

/// zune's 16-pixel colour conversion (`ColorConvert16Ptr`).
type Convert16 = fn(&[i16; 16], &[i16; 16], &[i16; 16], &mut [u8], &mut usize);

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
    fn h2v1_as_libjpeg() {
        // jdsample.c h2v1_fancy_upsample by hand: ends copy, then 3:1 with
        // biases 1 (left) and 2 (right).
        let input = [10i16, 20, 40, 41, 255];
        let mut out = [0i16; 10];
        h2v1(&input, &mut out, true);
        let s = |i: usize| input[i] as i32;
        let want = [
            10,
            (3 * s(0) + s(1) + 2) >> 2,
            (3 * s(1) + s(0) + 1) >> 2,
            (3 * s(1) + s(2) + 2) >> 2,
            (3 * s(2) + s(1) + 1) >> 2,
            (3 * s(2) + s(3) + 2) >> 2,
            (3 * s(3) + s(2) + 1) >> 2,
            (3 * s(3) + s(4) + 2) >> 2,
            (3 * s(4) + s(3) + 1) >> 2,
            255,
        ];
        assert_eq!(out.map(i32::from), want);
        // Not fancy (2 samples or fewer): each sample twice.
        let mut out = [0i16; 4];
        h2v1(&[7, 9], &mut out, false);
        assert_eq!(out, [7, 7, 9, 9]);
    }

    #[test]
    fn h2v2_as_libjpeg() {
        let sums = [40i32, 80, 100, 1020];
        let mut out = [0i16; 8];
        h2v2_columns(&sums, &mut out);
        let want = [
            (40 * 4 + 8) >> 4,
            (40 * 3 + 80 + 7) >> 4,
            (80 * 3 + 40 + 8) >> 4,
            (80 * 3 + 100 + 7) >> 4,
            (100 * 3 + 80 + 8) >> 4,
            (100 * 3 + 1020 + 7) >> 4,
            (1020 * 3 + 100 + 8) >> 4,
            (1020 * 4 + 7) >> 4,
        ];
        assert_eq!(out.map(i32::from), want);
    }

    #[test]
    fn to_rgb_tail_and_body_agree() {
        let w = 37;
        let y: Vec<i16> = (0..w).map(|i| (i * 7 % 256) as i16).collect();
        let cb: Vec<i16> = (0..w).map(|i| (255 - i * 5 % 256) as i16).collect();
        let cr: Vec<i16> = (0..w).map(|i| (i * 13 % 256) as i16).collect();
        let mut line = vec![0u8; w * 3];
        to_rgb(ycbcr_to_rgb16(), &y, &cb, &cr, w, &mut line);
        for x in 0..w {
            let (yy, b, r) = (y[x] as i32, cb[x] as i32 - 128, cr[x] as i32 - 128);
            // jdcolor.c's tables, as the vendored conversion's own tests give them.
            let red = yy + ((91881 * r + 32768) >> 16);
            let green = yy + ((-22554 * b + 32768 - 46802 * r) >> 16);
            let blue = yy + ((116130 * b + 32768) >> 16);
            assert_eq!(
                &line[x * 3..x * 3 + 3],
                &[red.clamp(0, 255) as u8, green.clamp(0, 255) as u8, blue.clamp(0, 255) as u8],
                "pixel {x}"
            );
        }
    }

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
