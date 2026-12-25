//! Any PNG, decoded to 8-bit RGB on many threads.
//!
//! Every colour type and bit depth, tRNS and Adam7 interlace; transparency is
//! laid over a page colour the caller names, 16-bit samples keep their high
//! byte, grey becomes R = G = B. Rows go straight into the caller's buffer,
//! top to bottom, with a callback as bands of rows become final.
//!
//! Nearly all of a PNG decoder's time goes into inflating, and a PNG is one
//! zlib stream, so that one stream is inflated in pieces on the shared pool
//! (pipe.rs, inflate.rs); undoing the row filters and converting the colours
//! (rows.rs, unfilter.rs, convert.rs) is done by the thread that called.
//! Memory stays bounded whatever the picture's size: the file is read a few
//! segments ahead of the decoder (store.rs), never as a whole.
//!
//! Unlike the slab reader next door this needs nothing from the writer: it
//! reads the app's own files and everybody else's alike.

mod container;
mod convert;
mod inflate;
mod pipe;
pub(crate) mod rich;
mod rows;
mod store;
mod unfilter;

#[cfg(test)]
mod tests;

use crate::pool::pool;
use super::decode::MOST_INFLATION;
use crate::{check_image, cpu, guard, Fail, CANCELLED, ERR_DATA, ERR_INTERNAL, ERR_IO, ERR_MEMORY, OK, WARNED};
use container::{Header, IdatReader, Input, RawCursor, ReadSeek};
use inflate::Error;
use pipe::{Band, ChunkSource, SerialSource, Tuning, Watch};
use rows::{Conv, Target};
use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::Arc;
use store::{Feeder, Store};
use unfilter::Unfilter;

/// What dfv_png_probe finds in a PNG's header. Mirrored in native.py.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct PngProbe {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u32,
    /// 0 grey, 2 RGB, 3 palette, 4 grey + alpha, 6 RGBA.
    pub color_type: u32,
    /// 1 for Adam7.
    pub interlace: u32,
    /// A tRNS chunk is present (before the pixel data, where it belongs).
    pub has_trns: u32,
    /// pHYs: pixels per unit, and 1 when the unit is the metre; has_phys 0 = no such chunk.
    pub has_phys: u32,
    pub phys_x: u32,
    pub phys_y: u32,
    pub phys_unit: u32,
    /// 0 = no sRGB chunk, otherwise its rendering intent + 1.
    pub srgb: u32,
    /// gAMA (gamma times 100000); 0 = none.
    pub gamma: u32,
    /// Where the compressed ICC profile lies in the file (a zlib stream); length 0 = none.
    pub icc_offset: u64,
    pub icc_len: u64,
}

/// With no thread count asked for, this many pool threads inflate (fewer on
/// a smaller PC). Past it the calling thread, which undoes the filters, is
/// what holds a decode back, so more would only take threads from the app.
const AUTO_THREADS: usize = 16;

/// The least inflated size decoded on many threads by a process that may use
/// `cpus` CPUs. From `pool::MIN_POOL` CPUs up: 4 MiB. Below (a 2- or 3-CPU
/// PC, whose pool is padded to `MIN_POOL` threads so that the reader and
/// stitcher leave two to inflate): 128 MiB, because there the parallel road
/// shares the CPUs with the calling thread's filters and the app's drawing
/// and only pays on big pictures (P4-14, small2: carina.png 233 MB inflated
/// decoded in 0.34 s against 0.55 s on one thread; photo8.png, 54 MB, took
/// 0.116 s against 0.092 s, with 84 MB more commit for the look-ahead).
pub fn par_min_for(cpus: usize) -> usize {
    if cpus >= crate::pool::MIN_POOL {
        4 << 20
    } else {
        128 << 20
    }
}

// Sizing knobs, for tests (dfv_png_tune); 0 = choose automatically.
static TUNE_SEG: AtomicUsize = AtomicUsize::new(0);
static TUNE_UNIT_OUT: AtomicUsize = AtomicUsize::new(0);
static TUNE_CAP: AtomicUsize = AtomicUsize::new(0);
static TUNE_CHUNK: AtomicUsize = AtomicUsize::new(0);
static TUNE_PAR_MIN: AtomicUsize = AtomicUsize::new(0);
static TUNE_SERIAL_SEG: AtomicUsize = AtomicUsize::new(0);
static TUNE_NO_CRC: AtomicUsize = AtomicUsize::new(0);

/// The sizes one decode works with; 0 = choose automatically.
#[derive(Clone, Copy, Default)]
struct Knobs {
    seg: usize,
    unit_out: usize,
    cap: usize,
    chunk: usize,
    par_min: usize,
    serial_seg: usize,
    no_crc: bool,
}

impl Knobs {
    fn current() -> Knobs {
        let get = |k: &AtomicUsize| k.load(Ordering::Relaxed);
        Knobs {
            seg: get(&TUNE_SEG),
            unit_out: get(&TUNE_UNIT_OUT),
            cap: get(&TUNE_CAP),
            chunk: get(&TUNE_CHUNK),
            par_min: get(&TUNE_PAR_MIN),
            serial_seg: get(&TUNE_SERIAL_SEG),
            no_crc: get(&TUNE_NO_CRC) != 0,
        }
    }
}

thread_local! {
    /// Pieces the pool's workers contributed to this thread's last decode.
    static LAST_UNITS: Cell<u64> = const { Cell::new(0) };
    /// What `api::png_was_opaque` says.
    pub(crate) static LAST_OPAQUE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) enum Source {
    Path(PathBuf),
    Mem(*const u8, usize),
}

impl Source {
    /// # Safety
    /// `path` must be NULL or a NUL-terminated string.
    unsafe fn path(path: *const c_char) -> Result<Source, Fail> {
        if path.is_null() {
            return Err(Fail::args("PNG: the file name is NULL"));
        }
        let name = CStr::from_ptr(path).to_str().map_err(|_| Fail::args("PNG: the file name is not UTF-8"))?;
        Ok(Source::Path(PathBuf::from(name)))
    }

    pub(crate) fn mem(data: *const u8, len: usize) -> Result<Source, Fail> {
        if data.is_null() || len > isize::MAX as usize {
            return Err(Fail::args("PNG: the file pointer is NULL or the length is impossible"));
        }
        Ok(Source::Mem(data, len))
    }

    /// The input and its size in bytes.
    ///
    /// # Safety
    /// For `Mem`, the bytes must stay valid and unchanged while the input is in use.
    unsafe fn open(&self) -> Result<(Input, u64), Fail> {
        match self {
            Source::Path(p) => {
                let f = std::fs::File::open(p).map_err(|e| Fail::new(ERR_IO, format!("{}: {e}", p.display())))?;
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                let b: Box<dyn ReadSeek> = Box::new(f);
                Ok((Input::new(b, 256 << 10).map_err(fail)?, len))
            }
            Source::Mem(p, n) => {
                let b: Box<dyn ReadSeek> = Box::new(RawCursor::new(*p, *n));
                Ok((Input::new(b, 64 << 10).map_err(fail)?, *n as u64))
            }
        }
    }
}

/// The words for a failure, for the user.
fn fail(e: Error) -> Fail {
    let damaged = |what: &str| Fail::new(ERR_DATA, format!("This PNG file is damaged ({what})."));
    match e {
        Error::Io => Fail::new(ERR_IO, "The PNG file could not be read to its end."),
        Error::NotPng => Fail::new(ERR_DATA, "This is not a PNG file."),
        Error::BadHeader => damaged("its header makes no sense"),
        Error::Unsupported => Fail::new(ERR_DATA, "This PNG file is too big to open."),
        Error::Corrupt => damaged("its pixel data cannot be unpacked"),
        Error::Truncated => Fail::new(ERR_DATA, "This PNG file is cut short."),
        Error::Cancelled => Fail::new(CANCELLED, "cancelled"),
        Error::Internal | Error::Limit => Fail::new(ERR_INTERNAL, "a PNG worker stopped unexpectedly"),
        Error::NoMemory => Fail::new(ERR_MEMORY, "There is not enough free memory to open this PNG file."),
    }
}

/// # Safety
/// As `Source::open`; `info` must be NULL or writable.
unsafe fn probe(src: &Source, info: *mut PngProbe) -> Result<i32, Fail> {
    if info.is_null() {
        return Err(Fail::args("PNG probe: the result pointer is NULL"));
    }
    let (mut r, _) = src.open()?;
    let h = container::read_header(&mut r).map_err(fail)?;
    let (phys_x, phys_y, phys_unit) = h.phys.unwrap_or((0, 0, 0));
    *info = PngProbe {
        width: h.width,
        height: h.height,
        bit_depth: h.bit_depth as u32,
        color_type: h.color_type as u32,
        interlace: h.interlace as u32,
        has_trns: h.has_trns as u32,
        has_phys: h.phys.is_some() as u32,
        phys_x,
        phys_y,
        phys_unit: phys_unit as u32,
        srgb: h.srgb.map(|v| v as u32 + 1).unwrap_or(0),
        gamma: h.gamma.unwrap_or(0),
        icc_offset: h.icc.0,
        icc_len: h.icc.1,
    };
    Ok(OK)
}

struct Job {
    out: *mut u8,
    stride: isize,
    /// Bytes from a pixel to the next: see `rows::Target`.
    step: isize,
    width: usize,
    height: usize,
    page: [u8; 3],
    /// Not RGB on the page, but all that the file holds (rich.rs).
    more: Option<rich::PngMore>,
    threads: i32,
    band_rows: i32,
    watch: Watch,
    /// The CPU level to use; no more than the CPU has.
    level: cpu::Level,
    knobs: Knobs,
}

/// Ok(false): every row was decoded, but a checksum did not match or the
/// file ends before its pixel data does.
///
/// # Safety
/// As `Source::open`; `job.out` must be writable for the rows it describes,
/// and the CPU must support `job.level`.
unsafe fn decode(src: &Source, job: &Job, done: &mut u32) -> Result<bool, Fail> {
    let (mut r, src_len) = src.open()?;
    let h: Header = container::read_header(&mut r).map_err(fail)?;
    // The caller sized its buffer from a probe; the file must still match.
    if h.width as usize != job.width || h.height as usize != job.height {
        return Err(Fail::args(format!(
            "PNG: the file holds {} x {} pixels, the buffer is for {} x {}",
            h.width, h.height, job.width, job.height
        )));
    }
    // Rows of any pixel format (up to 8 bytes a pixel, and the filter byte) must be addressable.
    if (job.width as u64) * 8 + 16 > (isize::MAX as u64) / 2 {
        return Err(fail(Error::Unsupported));
    }
    // A row that the whole file could not unpack to (deflate makes at most
    // 1032 bytes of one) is not there: say so before any memory is set
    // aside for rows of that length. (The length of the source is 0 when it
    // could not be asked for.)
    if src_len > 0 && h.row_bytes(job.width) as u64 + 1 > src_len.saturating_mul(MOST_INFLATION) {
        return Err(fail(Error::Truncated));
    }
    let conv = match job.more {
        None => Conv::new(&h, job.page, job.level),
        Some(more) => Conv::rich(&h, more),
    }
    .map_err(fail)?;
    let unf = Unfilter::new(job.level);
    let total = h.inflated_size();
    let target = Target {
        dst: job.out,
        stride: job.stride,
        step: job.step,
        band: if job.band_rows <= 0 { usize::MAX } else { job.band_rows as usize },
        watch: &job.watch,
    };
    let knobs = &job.knobs;
    let knob = |k: usize, d: usize| if k == 0 { d } else { k };
    // The pool also carries the task that reads the file and the one that
    // puts the pieces in order; on a PC too small for that, or for a picture
    // too small to be worth it, the calling thread does everything.
    //
    // One call's tasks never take every thread of the pool where that can be
    // helped (from five threads on: the workers, the reader and the stitcher
    // leave one free), and a call made from inside a callback of another
    // call takes none: that other call may be holding pool threads that wait
    // for the callback's own thread (see pool.rs).
    let pool_threads = pool().current_num_threads();
    let wanted = if job.threads <= 0 { AUTO_THREADS } else { job.threads as usize };
    let threads = wanted.min(pool_threads.saturating_sub(if pool_threads >= 5 { 3 } else { 2 }));
    let par_min = knob(knobs.par_min, par_min_for(crate::pool::usable_cpus())) as u64;
    let check = !knobs.no_crc;
    let idat = IdatReader::new(r, h.first_idat_len, check);
    LAST_UNITS.with(|u| u.set(0));
    LAST_OPAQUE.with(|o| o.set(false));
    // (before any task is started on the pool: see rows::Scratch)
    let scratch = rows::Scratch::new(&h, &conv, &target).map_err(fail)?;
    if threads < 2 || total < par_min || crate::pool::in_callback() {
        let s = knob(knobs.serial_seg, 128 << 10).max(128);
        let store = Arc::new(Store::new(s, 0, Feeder::new(idat, s), true));
        let mut source = SerialSource::new(store.clone(), knob(knobs.chunk, 128 << 10), check).map_err(fail)?;
        rows::decode_rows(&h, &conv, unf, &mut source, &target, scratch, done).map_err(fail)?;
        LAST_OPAQUE.with(|o| o.set(conv.opaque()));
        let ended = finish(&mut source);
        return Ok(ended && !(h.crc_bad || store.crc_bad() || source.sum_bad()));
    }
    // Units of compressed bytes sized so that each inflates to about
    // `unit_out` bytes, going by the file's overall compression ratio.
    let unit_out = knob(knobs.unit_out, 1 << 20);
    let ratio = (total as f64 / src_len.max(1) as f64).max(1.0);
    let mut seg = ((unit_out as f64 / ratio) as usize).clamp(32 << 10, 4 << 20);
    seg = (seg + 4095) & !4095;
    seg = knob(knobs.seg, seg).max(128);
    let units = (src_len as usize).div_ceil(seg).max(1);
    let workers = threads.min(units).max(1);
    let tune = Tuning {
        workers,
        seg,
        unit_cap: knob(knobs.cap, (unit_out * 4).max(1 << 20)),
        chunk: knob(knobs.chunk, 256 << 10),
        check,
    };
    let tune = Tuning { chunk: tune.chunk.min(tune.unit_cap), ..tune };
    let ahead = workers + workers / 2 + 2;
    let store = Arc::new(Store::new(seg, ahead + 6, Feeder::new(idat, seg), false));
    let (result, units) = pipe::with_parallel(store.clone(), tune, &job.watch, |source| {
        rows::decode_rows(&h, &conv, unf, source, &target, scratch, done).map(|()| finish(source) && !source.sum_bad())
    });
    LAST_UNITS.with(|u| u.set(units as u64));
    let ended = result.map_err(fail)?;
    LAST_OPAQUE.with(|o| o.set(conv.opaque()));
    Ok(ended && !(h.crc_bad || store.crc_bad()))
}

/// Every row is done; read the little that is left of the stream, so that
/// its end (and with it the last chunk's checksum, and the Adler-32 that
/// closes the stream: see `ChunkSource::sum_bad`) has been seen. False if
/// the stream turns out to be cut short or damaged after the last row.
/// A stream that goes on and on past the image is left alone, and so is the
/// rest of it when the caller asks to stop now: the picture is whole (and
/// the stream's own checksum is then never looked at).
fn finish(source: &mut dyn ChunkSource) -> bool {
    let mut extra = 0usize;
    loop {
        match source.next() {
            Ok(None) => return true,
            Ok(Some(parts)) => {
                extra += parts[0].1 + parts[1].1;
                if extra > 4 << 20 {
                    return true;
                }
            }
            Err(Error::Cancelled) => return true,
            Err(_) => return false,
        }
    }
}

/// Everything after the source: see dfv_png_decode.
///
/// # Safety
/// As dfv_png_decode / dfv_png_decode_mem.
#[allow(clippy::too_many_arguments)]
unsafe fn decode_call(
    src: Result<Source, Fail>,
    out: *mut u8,
    stride: isize,
    width: i32,
    height: i32,
    page: u32,
    threads: i32,
    band_rows: i32,
    cancel: *const i32,
    band: Option<Band>,
    user: *mut c_void,
    rows_out: *mut u32,
) -> i32 {
    guard(|| {
        if !rows_out.is_null() {
            *rows_out = 0;
        }
        let src = src?;
        let (width, height) = check_image("PNG", out, stride, width as i64, height as i64)?;
        let job = Job {
            out,
            stride,
            step: 3,
            width,
            height,
            page: [(page >> 16) as u8, (page >> 8) as u8, page as u8],
            more: None,
            threads,
            band_rows,
            watch: Watch::new(cancel as *const AtomicI32, band, user),
            level: cpu::level(),
            knobs: Knobs::current(),
        };
        // A stop asked for before the call: the file is not even opened.
        if job.watch.stopped() {
            return Ok(CANCELLED);
        }
        // The count of finished rows has to get out whatever happens, a
        // panic included (which then goes on to `guard`).
        let mut done = 0u32;
        let result = catch_unwind(AssertUnwindSafe(|| decode(&src, &job, &mut done)));
        if !rows_out.is_null() {
            *rows_out = done;
        }
        match result {
            Ok(Ok(true)) => Ok(OK),
            Ok(Ok(false)) => Err(Fail::new(
                WARNED,
                "This PNG file is damaged (a checksum does not match, or its end is missing): parts of the picture may be wrong.",
            )),
            Ok(Err(fail)) => Err(fail),
            Err(panic) => resume_unwind(panic),
        }
    })
}

/// Read a PNG's header: size, pixel format, interlacing, resolution, sRGB and
/// gamma marks, and where the ICC profile lies. Nothing is decoded.
///
/// path   UTF-8 file name.
/// info   receives the facts.
///
/// Returns 0; -4 when the file is not a PNG or its header is damaged or cut
/// short; -1 when it cannot be read; -2 for bad arguments (see dfv_last_error).
///
/// # Safety
/// `path` must be NULL or a NUL-terminated string, `info` NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn dfv_png_probe(path: *const c_char, info: *mut PngProbe) -> i32 {
    guard(|| probe(&Source::path(path)?, info))
}

/// As dfv_png_probe, for a file held in memory (or mapped).
///
/// # Safety
/// `data` must be NULL or readable for `len` bytes, `info` NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn dfv_png_probe_mem(data: *const u8, len: usize, info: *mut PngProbe) -> i32 {
    guard(|| probe(&Source::mem(data, len)?, info))
}

/// Decode any PNG to 8-bit RGB.
///
/// path            UTF-8 file name.
/// out, stride     where the rows go, `stride` bytes apart (at least width * 3).
/// width, height   the file's size, as dfv_png_probe gave it; a file that no
///                 longer matches is refused.
/// page            0xRRGGBB: the colour that shows through what is transparent.
/// threads         pool threads that inflate (two more, mostly waiting, read
///                 the file and put the pieces in order). 1: the calling
///                 thread does everything. 0: choose.
/// band_rows       call `band` every so many rows; 0 = once, at the end.
/// cancel          NULL, or an int the caller sets non-zero (from any thread) to stop.
/// band, user      NULL, or a callback run on the calling thread as rows
///                 [y0, y1) become final, top to bottom, each row once;
///                 non-zero from it also stops the decode. An interlaced
///                 file's rows only become final in its last pass; whenever
///                 no band has been due for 20 ms the callback is called
///                 with y0 == y1 (no new rows), so it can still say stop.
/// rows_out        NULL, or receives how many rows from the top are finished,
///                 whatever the return value: the top of a damaged or cut-off
///                 file can still be shown. It is 0 or `height` unless the
///                 return value is 1 or negative.
///
/// Returns 0; 1 when stopped; 3 when every row was decoded but a chunk fails
/// its checksum or the file's end is missing (some pixels may be wrong);
/// -4 for a file that is not a PNG, damaged or cut short; -1 when it cannot
/// be read; -2 for bad arguments. dfv_last_error has the words.
///
/// # Safety
/// `path` must be NULL or a NUL-terminated string; `out` writable for
/// `height` rows of `width` pixels, `stride` bytes apart; `cancel` and
/// `rows_out` NULL or valid; `band` callable with `user`.
#[no_mangle]
pub unsafe extern "C" fn dfv_png_decode(
    path: *const c_char,
    out: *mut u8,
    stride: isize,
    width: i32,
    height: i32,
    page: u32,
    threads: i32,
    band_rows: i32,
    cancel: *const i32,
    band: Option<Band>,
    user: *mut c_void,
    rows_out: *mut u32,
) -> i32 {
    decode_call(Source::path(path), out, stride, width, height, page, threads, band_rows, cancel, band, user, rows_out)
}

/// As dfv_png_decode, for a file held in memory (or mapped): `data`, `len`.
///
/// # Safety
/// `data` must be NULL or readable for `len` bytes and unchanged during the
/// call; otherwise as dfv_png_decode.
#[no_mangle]
pub unsafe extern "C" fn dfv_png_decode_mem(
    data: *const u8,
    len: usize,
    out: *mut u8,
    stride: isize,
    width: i32,
    height: i32,
    page: u32,
    threads: i32,
    band_rows: i32,
    cancel: *const i32,
    band: Option<Band>,
    user: *mut c_void,
    rows_out: *mut u32,
) -> i32 {
    decode_call(Source::mem(data, len), out, stride, width, height, page, threads, band_rows, cancel, band, user, rows_out)
}

/// As dfv_png_decode, for a file named by a Rust path (any name Windows
/// takes, not only UTF-8): what `api::png_decode_file` calls. Rust only, not
/// a DLL export (PHASE4_DESIGN 6.5, decision 20): the export list stays as it is.
///
/// # Safety
/// As dfv_png_decode, without its `path`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn decode_path(
    path: &Path,
    out: *mut u8,
    stride: isize,
    width: i32,
    height: i32,
    page: u32,
    threads: i32,
    band_rows: i32,
    cancel: *const i32,
    band: Option<Band>,
    user: *mut c_void,
    rows_out: *mut u32,
) -> i32 {
    decode_call(Ok(Source::Path(path.to_path_buf())), out, stride, width, height, page, threads, band_rows, cancel, band, user, rows_out)
}

/// For tests: override the decoder's sizing, so that small files go through
/// the many-thread path and its corner cases (0 = automatic again).
/// 0 unit size in compressed bytes, 1 target inflated bytes per unit, 2 most
/// inflated bytes per unit, 3 inflated bytes per piece handed on, 4 smallest
/// inflated size decoded on many threads, 5 segment size of the one-thread
/// decoder, 6 non-zero = do not verify chunk checksums.
#[no_mangle]
pub extern "C" fn dfv_png_tune(key: i32, value: usize) {
    let knob = match key {
        0 => &TUNE_SEG,
        1 => &TUNE_UNIT_OUT,
        2 => &TUNE_CAP,
        3 => &TUNE_CHUNK,
        4 => &TUNE_PAR_MIN,
        5 => &TUNE_SERIAL_SEG,
        6 => &TUNE_NO_CRC,
        _ => return,
    };
    knob.store(value, Ordering::Relaxed);
}

/// For tests and timing notes: how many pieces of the stream the pool's
/// workers inflated ahead in the calling thread's last decode (0 when it ran
/// on one thread, or when the stream gave them nowhere to start).
#[no_mangle]
pub extern "C" fn dfv_png_decode_units() -> u64 {
    catch_unwind(|| LAST_UNITS.try_with(|u| u.get()).unwrap_or(0)).unwrap_or(0)
}
