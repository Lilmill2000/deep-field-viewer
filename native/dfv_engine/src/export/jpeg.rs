//! JPEG (PHASE2_DESIGN §5.1): `jpeg_parallel.encode(..., optimize=True)`,
//! byte for byte, as `formats.save_array` calls it for the app's export
//! (`jpeg_parallel_settings`: quality, 4:4:4, optimised tables; formats.py
//! 2405-2416, 2610-2622) and as `_encode_native` writes it
//! (jpeg_parallel.py:366-452, "sample" mode).
//!
//! - The quantisation tables are libjpeg's `jpeg_set_quality(q, TRUE)`:
//!   ITU T.81 Annex K scaled by `jpeg_quality_scaling`, clamped to 1..255,
//!   in zigzag order (Python reads them from a libjpeg-turbo probe).
//! - The picture is cut into strips of about 2 MB of pixels, a restart
//!   marker after every MCU row (`strip_layout`).
//! - The Huffman symbols of every strip (or of every 8th, from 32 strips on)
//!   are counted on dfv_core's pool; one set of optimised tables is built.
//! - The header is `_file_header`'s: Exif resolution (or JFIF without a
//!   ppi), the profile in APP2 chunks, DQT, SOF0, DHT, DRI, SOS.
//! - The strips are encoded on the pool and written in order, each followed
//!   by its restart marker, the last by EOI. What counting a strip found is
//!   kept (`KEPT`), so that its pixels are transformed once, not twice.
//! - From `BIG` pixels on, a source that is read anew for each pass has `FEW`
//!   strips counted instead, and a JPEG goes `through.rs`' way where it can:
//!   the same pixels, the file meant to be within 1 % (0.81 % larger was the most
//!   measured; PHASE6_DESIGN 7.3, P6-R5x).
//!
//! The writer writes the `.part` file only. On any failure or cancel the
//! file is closed and then removed (`encode` deletes what it began).

use std::fs::File;
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dfv_core::api::{self, CoreError, JpegCodes, JpegPlanes};

use crate::error::{Error, ErrorKind};
use crate::export::follow::Source;
use crate::export::geometry::View;
use crate::export::keep;
use crate::export::progress::Told;
use crate::export::target;
use crate::export::Refusal;
use crate::room::Buffered;
use crate::text::round_half_even;

/// `jpeg_parallel.MAX_SIDE`: libjpeg (and every reader) stops at 65,500.
pub const MAX_SIDE: u32 = 65500;
/// `_STRIP_BYTES`: pixels handed to one encoder call, about.
pub const STRIP_BYTES: u64 = 2 << 20;
/// `_ICC_CHUNK`: profile bytes that fit in one APP2 segment.
pub const ICC_CHUNK: usize = 65519;
/// `_SAMPLE_EVERY`: from `4 * _SAMPLE_EVERY` strips on, every 8th is counted.
pub const SAMPLE_EVERY: u64 = 8;

/// As many bytes of what counting found are kept, and a strip's for each thread
/// (up to a byte for a pixel or a little more; a strip beyond is encoded anew). Nothing
/// is of a picture of which only some strips are counted, unless its load is followed.
const KEPT: usize = 12 << 20;

/// Pixels from which a picture's tables may be made from less of it than every eighth strip,
/// where to look at that much takes long (P6-R5x; the file is meant to be at most 1 % larger). Any
/// smaller picture's file is the same however it is read.
pub(super) const BIG: u64 = 50_000_000;

/// The strips, evenly spread, that are counted of a picture so `BIG` whose rows are
/// made anew each time (at least 72 there are).
const FEW: usize = 24;

/// The same while a load is followed and nothing else is at work, as long as so much is
/// left beside it: the strips are then transformed while the decoder hasn't come to the
/// last one that is counted, on cores that would only wait for it (P6-N4). Of two threads
/// none is to spare (2 to 4 % slower), and from seven on the decoder is soon there: nothing
/// is gained.
const AHEAD: std::ops::RangeInclusive<usize> = 3..=6;
const KEPT_AHEAD: usize = 32 << 20;
const BESIDE_AHEAD: u64 = 256 << 20;

/// What has to be left when memory for that is asked for. (A request so small mustn't be
/// refused: that stops all work, `sys::spare`. With less a strip is only counted.)
const BESIDE: u64 = 64 << 20;

/// `_file_header`'s refusal of a profile of more than 255 chunks.
pub const ICC_TOO_BIG: &str = "the colour profile is too big for a JPEG (16 MB at most)";
/// `_encode_native`'s refusal when even the worst-case room is too small.
pub const NO_ROOM: &str = "the native JPEG encoder ran out of room for a strip";

/// ITU T.81 Annex K.1, the luminance table, in natural (row) order.
const LUMA: [u32; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, //
    12, 12, 14, 19, 26, 58, 60, 55, //
    14, 13, 16, 24, 40, 57, 69, 56, //
    14, 17, 22, 29, 51, 87, 80, 62, //
    18, 22, 37, 56, 68, 109, 103, 77, //
    24, 35, 55, 64, 81, 104, 113, 92, //
    49, 64, 78, 87, 103, 121, 120, 101, //
    72, 92, 95, 98, 112, 100, 103, 99,
];

/// ITU T.81 Annex K.2, the chrominance table, in natural order.
const CHROMA: [u32; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, //
    18, 21, 26, 66, 99, 99, 99, 99, //
    24, 26, 56, 99, 99, 99, 99, 99, //
    47, 66, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99,
];

/// libjpeg's `jpeg_natural_order`: the natural index of each zigzag position.
pub(super) const NATURAL_ORDER: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, //
    17, 24, 32, 25, 18, 11, 4, 5, //
    12, 19, 26, 33, 40, 48, 41, 34, //
    27, 20, 13, 6, 7, 14, 21, 28, //
    35, 42, 49, 56, 57, 50, 43, 36, //
    29, 22, 15, 23, 30, 37, 44, 51, //
    58, 59, 52, 45, 38, 31, 39, 46, //
    53, 60, 61, 54, 47, 55, 62, 63,
];

/// libjpeg's `jpeg_quality_scaling`: a percentage scale for the Annex K tables.
pub fn quality_scaling(quality: i64) -> i64 {
    let q = quality.clamp(1, 100);
    if q < 50 {
        5000 / q
    } else {
        200 - q * 2
    }
}

/// The two quantisation tables of `jpeg_set_quality(q, force_baseline=TRUE)`,
/// luma then chroma, each in zigzag order (as DQT and `dfv_jpeg_strip` hold them).
pub fn quant_tables(quality: i64) -> [u8; 128] {
    let scale = quality_scaling(quality) as u64;
    let mut out = [0u8; 128];
    for (t, base) in [&LUMA, &CHROMA].into_iter().enumerate() {
        for (i, &natural) in NATURAL_ORDER.iter().enumerate() {
            // jpeg_add_quant_table: (base * scale + 50) / 100, at least 1, at most 255 (baseline).
            let v = (base[natural] as u64 * scale + 50) / 100;
            out[t * 64 + i] = v.clamp(1, 255) as u8;
        }
    }
    out
}

/// The DQT segments' payloads: `[table id] + 64 values`, one per table.
pub fn dqt_payloads(quality: i64) -> [Vec<u8>; 2] {
    let q = quant_tables(quality);
    [0usize, 1].map(|t| {
        let mut p = Vec::with_capacity(65);
        p.push(t as u8);
        p.extend_from_slice(&q[t * 64..(t + 1) * 64]);
        p
    })
}

/// How `_encode_native` cuts a picture up (jpeg_parallel.py:371-394, 436).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Luma sampling factors.
    pub hs: u32,
    pub vs: u32,
    pub mcu_w: u32,
    pub mcu_h: u32,
    /// MCUs across.
    pub per_row: u32,
    /// MCU rows down.
    pub mcu_rows: u32,
    /// MCU rows in one strip.
    pub strip_mcus: u32,
    /// Pixel rows in one strip (`strip_mcus * mcu_h`).
    pub rows: u32,
    pub strips: u32,
    /// DRI's interval: `per_row` when there is more than one MCU row, else 0.
    pub restart: u32,
    /// 1: counted in full; 8: every 8th strip counted (`_SAMPLE_EVERY`).
    pub every: u32,
}

/// The layout of a `width` x `height` RGB picture with luma sampling (hs, vs).
pub fn strip_layout(width: u32, height: u32, hs: u32, vs: u32) -> Layout {
    let (mcu_w, mcu_h) = (8 * hs, 8 * vs);
    let per_row = width.div_ceil(mcu_w);
    let mcu_rows = height.div_ceil(mcu_h);
    let fit = STRIP_BYTES / (width as u64 * 3 * mcu_h as u64).max(1);
    let strip_mcus = fit.min(mcu_rows as u64).max(1) as u32;
    let strips = mcu_rows.div_ceil(strip_mcus);
    Layout {
        hs,
        vs,
        mcu_w,
        mcu_h,
        per_row,
        mcu_rows,
        strip_mcus,
        rows: strip_mcus * mcu_h,
        strips,
        restart: if mcu_rows > 1 { per_row } else { 0 },
        every: if (strips as u64) < 4 * SAMPLE_EVERY { 1 } else { SAMPLE_EVERY as u32 },
    }
}

impl Layout {
    /// Whether the strip that has row `y` is one of those counted.
    pub(super) fn counts(&self, y: u32) -> bool {
        (y / self.rows).is_multiple_of(self.every)
    }
}

/// `_segment(marker, payload)`.
fn segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
}

/// `_exif_resolution(ppi)`: an Exif block saying the picture is upright and
/// has `ppi` pixels per inch, in thousandths as far as 32 bits go.
pub fn exif_resolution(ppi: f64) -> Vec<u8> {
    let scale: u32 = if ppi * 1000.0 < 4294967296.0 { 1000 } else { 1 };
    let value = round_half_even(ppi * scale as f64).clamp(1.0, 4294967295.0) as u32;
    let mut t = Vec::with_capacity(84);
    t.extend_from_slice(b"Exif\0\0");
    t.extend_from_slice(b"II*\0");
    t.extend_from_slice(&8u32.to_le_bytes());
    t.extend_from_slice(&4u16.to_le_bytes());
    let entry = |t: &mut Vec<u8>, tag: u16, kind: u16, value: u32| {
        t.extend_from_slice(&tag.to_le_bytes());
        t.extend_from_slice(&kind.to_le_bytes());
        t.extend_from_slice(&1u32.to_le_bytes());
        t.extend_from_slice(&value.to_le_bytes());
    };
    entry(&mut t, 0x0112, 3, 1); // Orientation: as stored (a SHORT, then 0 padding)
    entry(&mut t, 0x011A, 5, 62); // XResolution at 62
    entry(&mut t, 0x011B, 5, 70); // YResolution at 70
    entry(&mut t, 0x0128, 3, 2); // ResolutionUnit: inches
    t.extend_from_slice(&0u32.to_le_bytes());
    for v in [value, scale, value, scale] {
        t.extend_from_slice(&v.to_le_bytes());
    }
    t
}

/// `_file_header` for the native road: resolution (Exif; JFIF when `ppi` is
/// 0), the profile, the two DQT segments, SOF0, the four DHT payloads, DRI,
/// SOS. Refused: a profile of more than 255 chunks, and one that there is no memory for.
pub fn header(
    width: u32,
    height: u32,
    layout: &Layout,
    quality: i64,
    icc: Option<&[u8]>,
    ppi: f64,
    dht: &[Vec<u8>],
) -> Result<Vec<u8>, Error> {
    let mut out = vec![0xFF, 0xD8];
    if ppi != 0.0 {
        segment(&mut out, 0xE1, &exif_resolution(ppi));
    } else {
        segment(&mut out, 0xE0, b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\0\0");
    }
    if let Some(icc) = icc.filter(|p| !p.is_empty()) {
        let count = icc.len().div_ceil(ICC_CHUNK);
        if count > 255 {
            return Err(Error::value(ICC_TOO_BIG));
        }
        // (With the other segments, so that it doesn't grow again.)
        crate::room::more(&mut out, icc.len() + 18 * count + 2048).map_err(|_| Error::memory(crate::messages::NO_MEMORY_SAVE))?;
        for (n, chunk) in icc.chunks(ICC_CHUNK).enumerate() {
            let mut p = Vec::with_capacity(14 + chunk.len());
            p.extend_from_slice(b"ICC_PROFILE\0");
            p.extend_from_slice(&[n as u8 + 1, count as u8]);
            p.extend_from_slice(chunk);
            segment(&mut out, 0xE2, &p);
        }
    }
    for p in dqt_payloads(quality) {
        segment(&mut out, 0xDB, &p);
    }
    let (h, w) = ((height as u16).to_be_bytes(), (width as u16).to_be_bytes());
    let luma = ((layout.hs as u8) << 4) | layout.vs as u8;
    segment(&mut out, 0xC0, &[8, h[0], h[1], w[0], w[1], 3, 1, luma, 0, 2, 0x11, 1, 3, 0x11, 1]);
    for table in dht {
        segment(&mut out, 0xC4, table);
    }
    if layout.restart != 0 {
        segment(&mut out, 0xDD, &(layout.restart as u16).to_be_bytes());
    }
    segment(&mut out, 0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);
    Ok(out)
}

/// Why the encode stopped.
pub(super) enum Stop {
    Core(CoreError),
    Io(std::io::Error),
    Words(Error),
    Cancelled,
    /// (Following a load, §6.) Rows already read are being drawn again by
    /// another road: what was made of them is worthless.
    Again,
    /// (Following a load.) The load ended without every row: its error,
    /// or a cancel, is the answer.
    LoadEnded,
}

/// When the counting began, and how long it took (`--trace`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Times {
    /// When the first strip was handed to the counter.
    pub count_start: Option<Instant>,
    pub count_ms: Option<f64>,
}

/// A stop no plain write can have (`Again`, `LoadEnded`), in words.
pub(super) fn not_followed(stop: &Stop) -> Option<Error> {
    match stop {
        Stop::Again => Some(Error::internal("the picture was drawn again while it was being saved")),
        Stop::LoadEnded => Some(Error::internal("the picture's load ended before it was saved")),
        _ => None,
    }
}

pub(super) fn is_cancelled(cancel: &AtomicI32) -> bool {
    cancel.load(Ordering::Acquire) != 0
}

/// Python's `OSError` from writing the file, in Windows' words (elsewhere the
/// system's own, whose error is the errno already).
pub(super) fn io_error(e: &std::io::Error) -> Error {
    if crate::sys::no_memory(e) {
        return Error::memory(crate::messages::NO_MEMORY_SAVE);
    }
    match e.raw_os_error() {
        #[cfg(windows)]
        Some(win) => Error::from_errno(crate::first_look::crt_errno(win as u32)),
        #[cfg(not(windows))]
        Some(errno) => Error { reason: crate::sys::words(e), ..Error::from_errno(errno) },
        None => Error::new(ErrorKind::Os, e.to_string()),
    }
}

/// What a stop comes to.
pub(super) fn refusal(stop: Stop, cancel: &AtomicI32) -> Refusal {
    if let Some(e) = not_followed(&stop) {
        return Refusal::Words(e);
    }
    match stop {
        Stop::Cancelled => Refusal::Cancelled,
        Stop::Core(e) if e.code == dfv_core::CANCELLED || is_cancelled(cancel) => Refusal::Cancelled,
        Stop::Core(e) if e.code == dfv_core::ERR_MEMORY => Refusal::Words(Error::memory(crate::messages::NO_MEMORY_SAVE)),
        Stop::Core(e) => {
            let words = if e.code == dfv_core::NO_ROOM { NO_ROOM.to_string() } else { e.message };
            Refusal::Words(Error::internal(words))
        }
        Stop::Io(e) => Refusal::Words(io_error(&e)),
        Stop::Words(e) => Refusal::Words(e),
        Stop::Again | Stop::LoadEnded => unreachable!("handled above"),
    }
}

/// `_in_order(pool, work, items, ahead)`: `work(i)` for `i` in `0..n` on
/// dfv_core's pool, handed to `consume` in order, with at most `ahead` of
/// them running or waiting in memory at once, and at most `threads` running
/// (Python's pool of `threads` workers; P4-4: the pool's other threads, if
/// started, are not woken for it). The first failure (or a cancel) stops
/// the tasks that have not started; those running finish before this
/// returns. One thread (a picture of many, which has one core) is the caller's own.
///
/// Task `i` starts only once `ready(i)` says its rows may be read (at once
/// for a picture held whole; as the load goes for one that follows it, §6).
/// While the task to hand on next can't start yet, `wait()` blocks until
/// something may have changed; its error stops everything.
pub(super) fn in_order_when<T, W, C>(
    n: usize,
    ahead: usize,
    threads: usize,
    cancel: &AtomicI32,
    ready: &dyn Fn(usize) -> bool,
    wait: &dyn Fn() -> Result<(), Stop>,
    work: W,
    mut consume: C,
) -> Result<(), Stop>
where
    T: Send,
    W: Fn(usize) -> Result<T, CoreError> + Sync,
    C: FnMut(usize, T) -> Result<(), Stop>,
{
    if n == 0 {
        return Ok(());
    }
    if threads <= 1 {
        for i in 0..n {
            while !is_cancelled(cancel) && !ready(i) {
                wait()?;
            }
            if is_cancelled(cancel) {
                return Err(Stop::Cancelled);
            }
            consume(i, caught(|| work(i)).map_err(failed)?)?;
        }
        return Ok(());
    }
    let ahead = ahead.max(1);
    let slots: Mutex<Vec<Option<Result<T, CoreError>>>> = Mutex::new((0..n).map(|_| None).collect());
    let landed = Condvar::new();
    let stop = AtomicBool::new(false);
    let (work, slots_ref, landed_ref, stop_ref) = (&work, &slots, &landed, &stop);
    let job = move |k: usize| {
        let r = if stop_ref.load(Ordering::Acquire) || is_cancelled(cancel) {
            Err(CoreError { code: dfv_core::CANCELLED, message: "cancelled".into() })
        } else {
            caught(|| work(k))
        };
        let mut g = slots_ref.lock().unwrap_or_else(|p| p.into_inner());
        g[k] = Some(r);
        drop(g);
        landed_ref.notify_all();
    };
    // Tasks wait here, in order, for one of at most `threads` runners.
    let threads = threads.clamp(1, ahead.min(n));
    let queue: Mutex<(std::collections::VecDeque<usize>, usize)> = Mutex::new((std::collections::VecDeque::new(), 0));
    let runner = || loop {
        let k = {
            let mut q = queue.lock().unwrap_or_else(|p| p.into_inner());
            match q.0.pop_front() {
                Some(k) => k,
                None => {
                    // (Under the lock: a task queued from now on starts a runner.)
                    q.1 -= 1;
                    break;
                }
            }
        };
        job(k);
    };
    let (runner, queue) = (&runner, &queue);
    let lease = api::pool_for(threads);
    // On a thread of the pool (a frame of an animation) there may be no other one that
    // could run them: this one does then, instead of waiting for ever (P6-W5b's review).
    // (It is one of the `threads`: no more tasks than that run at once.)
    let on_the_pool = lease.current_thread_index().is_some();
    let threads = threads - on_the_pool as usize;
    lease.in_place_scope(|s| {
        let mut next = 0usize;
        let mut result = Ok(());
        'tasks: for i in 0..n {
            if is_cancelled(cancel) {
                result = Err(Stop::Cancelled);
                break;
            }
            let got = loop {
                let first = next;
                while next < n && next < i + ahead && ready(next) {
                    next += 1;
                }
                if next > first {
                    let more = {
                        let mut q = queue.lock().unwrap_or_else(|p| p.into_inner());
                        q.0.extend(first..next);
                        let more = threads.saturating_sub(q.1).min(q.0.len());
                        q.1 += more;
                        more
                    };
                    for _ in 0..more {
                        s.spawn(move |_| runner());
                    }
                }
                let mut g = slots.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(r) = g[i].take() {
                    break r;
                }
                let own = if on_the_pool { queue.lock().unwrap_or_else(|p| p.into_inner()).0.pop_front() } else { None };
                if let Some(k) = own {
                    drop(g);
                    job(k);
                    continue;
                }
                if next > i {
                    // Task i is under way. Look again soon if tasks of the
                    // window are still waiting for their rows.
                    if next < n && next < i + ahead {
                        drop(landed.wait_timeout(g, Duration::from_millis(2)).unwrap_or_else(|p| p.into_inner()));
                    } else {
                        drop(landed.wait(g).unwrap_or_else(|p| p.into_inner()));
                    }
                } else {
                    drop(g);
                    // (No task is under way: all before i have landed.)
                    if let Err(e) = lease.lend(wait) {
                        result = Err(e);
                        break 'tasks;
                    }
                }
            };
            let step = match got {
                Ok(t) => consume(i, t),
                Err(e) => Err(failed(e)),
            };
            if let Err(e) = step {
                result = Err(e);
                break;
            }
        }
        if result.is_err() {
            stop.store(true, Ordering::Release);
        }
        result
    })
}

fn failed(e: CoreError) -> Stop {
    if e.code == dfv_core::CANCELLED { Stop::Cancelled } else { Stop::Core(e) }
}

/// What `work` gives, a panic as an error.
fn caught<T>(work: impl FnOnce() -> Result<T, CoreError>) -> Result<T, CoreError> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|p| {
        let what = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
        Err(CoreError { code: dfv_core::ERR_INTERNAL, message: format!("internal error in dfv_engine: {what}") })
    })
}

/// Write `pixels` as a baseline JPEG with optimised Huffman tables to `part`
/// (a long path): `jpeg_parallel.encode(pixels, part, quality, subsampling,
/// icc, ppi, threads, optimize=True)` on the native road. `quality` is
/// clamped to 1..100 as `save_array` does; (hs, vs) is (1, 1), (2, 1) or
/// (2, 2). Returns the file's size.
#[allow(clippy::too_many_arguments)]
pub fn write(
    part: &Path,
    pixels: &View,
    quality: i64,
    sampling: (u32, u32),
    icc: Option<&[u8]>,
    ppi: f64,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<u64, Refusal> {
    write_timed(part, pixels, quality, sampling, icc, ppi, threads, cancel, &mut Times::default())
}

/// `write`, also telling when the counting began and how long it took. A
/// stop during the counting leaves `times.count_ms` None (the cancel tests
/// tell by it where the stop came).
#[allow(clippy::too_many_arguments)]
pub fn write_timed(
    part: &Path,
    pixels: &View,
    quality: i64,
    sampling: (u32, u32),
    icc: Option<&[u8]>,
    ppi: f64,
    threads: usize,
    cancel: &AtomicI32,
    times: &mut Times,
) -> Result<u64, Refusal> {
    write_from(part, pixels, quality, sampling, icc, ppi, &[], threads, cancel, times, &|_| ()).map_err(|stop| refusal(stop, cancel))
}

/// `write` from any source of rows (a picture still loading, §6), with the
/// segments `details` (`meta::wrap::jpeg`). On any stop the part is closed and
/// removed before this returns.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_from(
    part: &Path,
    pixels: &dyn Source,
    quality: i64,
    sampling: (u32, u32),
    icc: Option<&[u8]>,
    ppi: f64,
    details: &[u8],
    threads: usize,
    cancel: &AtomicI32,
    times: &mut Times,
    told: Told,
) -> Result<u64, Stop> {
    let (width, height) = (pixels.width(), pixels.height());
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return Err(Stop::Words(Error::value(format!(
            "JPEG can't hold more than 65,500 px on a side (this is {} x {})",
            crate::text::thousands(width as i128),
            crate::text::thousands(height as i128)
        ))));
    }
    let (hs, vs) = sampling;
    if !matches!((hs, vs), (1, 1) | (2, 1) | (2, 2)) {
        return Err(Stop::Words(Error::value(format!("unknown subsampling {hs}x{vs}"))));
    }
    let quality = quality.clamp(1, 100);
    let threads = threads.max(1);
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    // (Python finds a profile too big only when it writes the header, after the
    // count; the answer is the same, without the work.)
    if icc.is_some_and(|p| p.len().div_ceil(ICC_CHUNK) > 255) {
        return Err(Stop::Words(Error::value(ICC_TOO_BIG)));
    }
    into_part(part, |sink| encode(sink, pixels, quality, hs, vs, icc, ppi, details, threads, cancel, times, told))
}

/// `write` into the new file `part`. Any stop closes and removes it.
pub(super) fn into_part<T>(part: &Path, write: impl FnOnce(&mut Buffered<File>) -> Result<T, Stop>) -> Result<T, Stop> {
    let file = File::create(part).map_err(Stop::Io)?;
    let mut sink = match Buffered::new(1 << 20, file) {
        Ok(sink) => sink,
        Err(e) => {
            target::remove(part);
            return Err(Stop::Io(e));
        }
    };
    let result = write(&mut sink);
    // The handle is closed before the file is removed or replaced.
    let closed = if result.is_ok() { sink.done().map(drop) } else { Ok(drop(sink)) };
    match (result, closed) {
        (Ok(done), Ok(())) => Ok(done),
        (Err(stop), _) => {
            target::remove(part);
            Err(stop)
        }
        (Ok(_), Err(e)) => {
            target::remove(part);
            Err(Stop::Io(e))
        }
    }
}

/// One set of tables for the picture whose symbols are counted in `total`: as the encoder
/// takes them, and as DHT holds them. Where not `all` were counted a symbol may
/// have been missed that the rest of the picture uses: every possible one gets a code then.
pub(super) fn tables(total: &[u64; 1024], all: bool, cancel: &AtomicI32) -> Result<(Box<[u8; 4 * 272]>, Vec<Vec<u8>>), Stop> {
    let mut tables = Box::new([0u8; 4 * 272]);
    let mut dht = Vec::with_capacity(4);
    for t in 0..4usize {
        let ensure = if all { 0 } else { 1 + (t % 2) as i32 };
        let freq: &[u64; 256] = total[t * 256..(t + 1) * 256].try_into().expect("256 counts");
        let (table, used) = api::jpeg_optimal_table(freq, ensure, cancel).map_err(Stop::Core)?;
        tables[t * 272..(t + 1) * 272].copy_from_slice(&table);
        let mut p = Vec::with_capacity(17 + used);
        p.push((((t % 2) << 4) | (t / 2)) as u8);
        p.extend_from_slice(&table[..16 + used]);
        dht.push(p);
    }
    Ok((tables, dht))
}

/// Everything before the scan's data. Gives how many bytes that is.
#[allow(clippy::too_many_arguments)]
pub(super) fn begin(
    out: &mut (impl Write + ?Sized),
    width: u32,
    height: u32,
    layout: &Layout,
    quality: i64,
    icc: Option<&[u8]>,
    ppi: f64,
    details: &[u8],
    dht: &[Vec<u8>],
) -> Result<u64, Stop> {
    let head = header(width, height, layout, quality, icc, ppi, dht).map_err(Stop::Words)?;
    // (The details have the resolution among them: they take its segment's place.)
    let (start, rest) = match details {
        [] => (head.len(), head.len()),
        _ => (2, 4 + u16::from_be_bytes([head[4], head[5]]) as usize),
    };
    let mut bytes = 0;
    for part in [&head[..start], details, &head[rest..]] {
        out.write_all(part).map_err(Stop::Io)?;
        bytes += part.len() as u64;
    }
    Ok(bytes)
}

/// `_encode_native(fh, pool, job, "sample")`. A strip's tasks start once
/// its rows are ready (at once for a picture held whole).
#[allow(clippy::too_many_arguments)]
pub(super) fn encode(
    out: &mut (impl Write + ?Sized),
    pixels: &dyn Source,
    quality: i64,
    hs: u32,
    vs: u32,
    icc: Option<&[u8]>,
    ppi: f64,
    details: &[u8],
    threads: usize,
    cancel: &AtomicI32,
    times: &mut Times,
    told: Told,
) -> Result<u64, Stop> {
    let (width, height) = (pixels.width(), pixels.height());
    let stride = pixels.stride();
    let layout = strip_layout(width, height, hs, vs);
    let quant = quant_tables(quality);
    let span = |n: usize| -> (u32, u32) {
        let y0 = (n as u64 * layout.rows as u64).min(height as u64) as u32;
        let y1 = (y0 as u64 + layout.rows as u64).min(height as u64) as u32;
        (y0, y1)
    };
    let strip = |n: usize| -> (&[u8], u32) {
        let (y0, y1) = span(n);
        (pixels.rows(y0, y1), y1 - y0)
    };
    let ready = |n: usize| {
        let (y0, y1) = span(n);
        pixels.ready(y0, y1)
    };
    let wait = || pixels.wait();

    // The symbols of every strip, or of every 8th; of a big picture whose rows are made
    // again for each time they are read, of fewer.
    let every = layout.every as usize;
    let few = every > 1 && pixels.made_anew() && width as u64 * height as u64 >= BIG;
    let sampled: Vec<usize> = match few {
        true => (0..FEW).map(|k| (2 * k + 1) * layout.strips as usize / (2 * FEW)).collect(),
        false => (0..layout.strips as usize).step_by(every).collect(),
    };
    pixels.pass(&mut sampled.iter().map(|&n| span(n)));
    // Those between them are transformed too, for as long as the last is waited for.
    let last = sampled[sampled.len() - 1];
    let ahead = AHEAD.contains(&threads) && pixels.follows_alone() && !ready(last);
    let look: Vec<usize> = if ahead { (0..=last).collect() } else { sampled.clone() };
    let (most, beside) = if ahead { (KEPT_AHEAD, BESIDE_AHEAD) } else { (if every == 1 { KEPT } else { 0 }, BESIDE) };
    // (Counting a strip takes what encoding it from its pixels does, and writing
    // one that was kept a sixth of that.)
    let whole = 6 * sampled.len() + if every == 1 { 1 } else { 6 } * layout.strips as usize;
    let work = |counted: usize, written: usize| (6 * counted + if every == 1 { 1 } else { 6 } * written) as f64 / whole as f64;
    let (kept, held): (Vec<Mutex<Vec<u16>>>, _) = ((0..=last).map(|_| Mutex::default()).collect(), AtomicUsize::new(0));
    let mut total = Box::new([0u64; 1024]);
    let counting = Instant::now();
    let first_count = OnceLock::new();
    let count = |i: usize| {
        first_count.get_or_init(Instant::now);
        let (n, counts) = (look[i], few || look[i] % every == 0);
        if !counts && (held.load(Ordering::Relaxed) >= most || ready(last)) {
            return Ok(None);
        }
        let (y0, y1) = span(n);
        pixels.need(y0, y1)?;
        let (px, rows) = strip(n);
        let mut freq = Box::new([0u64; 1024]);
        let mut found = if threads == 1 { keep::symbols() } else { Vec::new() };
        // (Room for a byte for each pixel to begin with.)
        let begin = width as usize * rows as usize / 2;
        let there_is = |bytes: usize| crate::sys::could_have(bytes as u64 + beside);
        if held.load(Ordering::Relaxed) < most && (found.capacity() >= begin || there_is(2 * begin)) {
            let _ = found.try_reserve_exact(begin);
            api::jpeg_count_keeping(&mut JpegPlanes::default(), px, stride, width, rows, 3, hs, vs, &quant, 1, &mut freq, &mut found, &there_is, cancel)?;
            held.fetch_add(2 * found.len(), Ordering::Relaxed);
        } else if counts {
            api::jpeg_count(&mut JpegPlanes::default(), px, stride, width, rows, 3, hs, vs, &quant, 1, &mut freq, cancel)?;
        }
        *kept[n].lock().unwrap_or_else(|p| p.into_inner()) = found;
        pixels.read(y0, y1);
        Ok(counts.then_some(freq))
    };
    let mut counted = 0;
    let add = |_: usize, freq: Option<Box<[u64; 1024]>>| {
        let Some(freq) = freq else { return Ok(()) };
        counted += 1;
        told(work(counted, 0));
        for (t, f) in total.iter_mut().zip(freq.iter()) {
            *t += f;
        }
        Ok(())
    };
    in_order_when(look.len(), 4 * threads, threads, cancel, &|i| ready(look[i]), &wait, count, add)?;

    let (tables, dht) = tables(&total, every == 1, cancel)?;
    let codes = JpegCodes::new(&tables).map_err(Stop::Core)?;
    times.count_start = first_count.get().copied();
    times.count_ms = Some(counting.elapsed().as_secs_f64() * 1000.0);
    let mut bytes = begin(out, width, height, &layout, quality, icc, ppi, details, &dht)?;

    // The strips, encoded on the pool, written in order. Buffers come back
    // to `spare` once written (Python keeps one per thread).
    let spare: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
    let strips = layout.strips as usize;
    let keeps = threads == 1 && keep::room();
    let kept = |n: usize| kept.get(n).map(|k| k.lock().unwrap_or_else(|p| p.into_inner()));
    pixels.pass(&mut (0..strips).filter(|&n| kept(n).is_none_or(|k| k.is_empty())).map(span));
    let make = |n: usize| {
        let mut buf = spare.lock().unwrap_or_else(|p| p.into_inner()).pop().unwrap_or_default();
        let first_marker = ((n as u64 * layout.strip_mcus as u64) % 8) as u32;
        let found = kept(n).map(|mut k| std::mem::take(&mut *k)).unwrap_or_default();
        if !found.is_empty() {
            api::jpeg_kept_strip(&found, &codes, first_marker, &mut buf, cancel)?;
            if keeps {
                keep::keep_symbols(found);
            }
            return Ok(buf);
        }
        let (y0, y1) = span(n);
        pixels.need(y0, y1)?;
        let (px, rows) = strip(n);
        api::jpeg_strip(px, stride, width, rows, 3, hs, vs, &quant, &tables, 1, first_marker, &mut buf, cancel)?;
        pixels.read(y0, y1);
        Ok(buf)
    };
    let put = |n: usize, buf: Vec<u8>| {
        out.write_all(&buf).map_err(Stop::Io)?;
        let last_row = (layout.mcu_rows as u64).min((n as u64 + 1) * layout.strip_mcus as u64) - 1;
        let end = if n == strips - 1 { [0xFF, 0xD9] } else { [0xFF, 0xD0 + (last_row % 8) as u8] };
        out.write_all(&end).map_err(Stop::Io)?;
        bytes += buf.len() as u64 + 2;
        told(work(sampled.len(), n + 1));
        spare.lock().unwrap_or_else(|p| p.into_inner()).push(buf);
        Ok(())
    };
    in_order_when(strips, 2 * threads, threads, cancel, &ready, &wait, make, put)?;
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disk that fills up, in the words of the PC it is on (Windows' own
    /// number for it is another).
    #[test]
    fn a_full_disk_is_told_of() {
        let full = std::io::Error::from_raw_os_error(if cfg!(windows) { 112 } else { 28 });
        assert_eq!(crate::plain_words(&io_error(&full), crate::Doing::Save), crate::messages::DISK_FULL);
    }

    /// Called on every thread of the pool at once, none is left to help and none is waited for.
    #[test]
    fn in_order_on_the_pools_own_threads() {
        let go = AtomicI32::new(0);
        dfv_core::api::pool_start_all();
        let made = dfv_core::api::pool().broadcast(|n| {
            let (mut made, threads, busy) = (Vec::new(), 1 + n.index() % 3, AtomicUsize::new(0));
            let work = |k| {
                assert!(busy.fetch_add(1, Ordering::SeqCst) < threads, "more at once than were asked for");
                std::thread::yield_now();
                busy.fetch_sub(1, Ordering::SeqCst);
                Ok(k * k)
            };
            in_order_when(40, 6, threads, &go, &|_| true, &|| Ok(()), work, |i, square| {
                made.push((i, square));
                Ok(())
            })
            .ok().unwrap();
            made
        });
        assert!(made.iter().all(|made| made.iter().copied().eq((0..40).map(|i| (i, i * i)))));
    }

    #[test]
    fn quality_scaling_is_libjpegs() {
        assert_eq!(quality_scaling(1), 5000);
        assert_eq!(quality_scaling(49), 102);
        assert_eq!(quality_scaling(50), 100);
        assert_eq!(quality_scaling(90), 20);
        assert_eq!(quality_scaling(100), 0);
        assert_eq!(quality_scaling(0), 5000);
        assert_eq!(quality_scaling(250), 0);
        // q 100: everything 1; q 50: Annex K itself.
        assert!(quant_tables(100).iter().all(|&v| v == 1));
        let q50 = quant_tables(50);
        assert_eq!(&q50[..6], &[16, 11, 12, 14, 12, 10]);
        assert_eq!(q50[64], 17);
    }

    #[test]
    fn layout() {
        // 1 x 1: one MCU, one strip, no DRI.
        let l = strip_layout(1, 1, 1, 1);
        assert_eq!((l.per_row, l.mcu_rows, l.strip_mcus, l.rows, l.strips, l.restart, l.every), (1, 1, 1, 8, 1, 0, 1));
        // 2000 wide: 2 MiB / (2000*3*8) = 43 MCU rows a strip.
        let l = strip_layout(2000, 1000, 1, 1);
        assert_eq!((l.per_row, l.mcu_rows, l.strip_mcus, l.rows, l.strips, l.restart), (250, 125, 43, 344, 3, 250));
        let l = strip_layout(2000, 1000, 2, 2);
        assert_eq!((l.mcu_w, l.mcu_h, l.per_row, l.mcu_rows, l.strip_mcus, l.strips), (16, 16, 125, 63, 21, 3));
        // Wider than 2 MiB a row of MCUs: one MCU row a strip.
        let l = strip_layout(65500, 300, 1, 1);
        assert_eq!((l.strip_mcus, l.strips, l.every), (1, 38, 8));
        let l = strip_layout(43690, 8 * 62, 1, 1);
        assert_eq!((l.strip_mcus, l.strips, l.every), (2, 31, 1));
        let l = strip_layout(43690, 8 * 63, 1, 1);
        assert_eq!((l.strip_mcus, l.strips, l.every), (2, 32, 8));
    }

    #[test]
    fn profile_chunks() {
        let l = strip_layout(8, 8, 1, 1);
        let dht = vec![vec![0u8; 17]; 4];
        let icc = vec![7u8; ICC_CHUNK + 1];
        let h = header(8, 8, &l, 90, Some(&icc), 300.0, &dht).unwrap();
        let app2: Vec<usize> = (0..h.len() - 1).filter(|&i| h[i] == 0xFF && h[i + 1] == 0xE2).collect();
        assert_eq!(app2.len(), 2);
        assert_eq!(&h[app2[0] + 4..app2[0] + 18], b"ICC_PROFILE\0\x01\x02");
        let big = vec![0u8; 255 * ICC_CHUNK];
        assert!(header(8, 8, &l, 90, Some(&big), 300.0, &dht).is_ok());
        let bigger = vec![0u8; 255 * ICC_CHUNK + 1];
        assert_eq!(header(8, 8, &l, 90, Some(&bigger), 300.0, &dht).unwrap_err().reason, ICC_TOO_BIG);
    }
}
