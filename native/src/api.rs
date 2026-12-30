//! For Rust callers (dfv_engine). The C exports stay the API of dfv_core.dll.
//!
//! Everything here is additive: each wrapper calls the exported function (or
//! the in-crate routine behind it), so the C path and the Rust path run the
//! same code. A failure comes back as a `CoreError`: the code an export would
//! return (`ERR_*`, `CANCELLED`, `WARNED`, ...) and the words that
//! `dfv_last_error` would give, read on the calling thread straight after
//! the call. Nothing here lets a panic of dfv_core's own out: as in the
//! exports, it becomes `ERR_INTERNAL`.

pub use crate::png::read::rich::PngMore;
pub use crate::png::read::PngProbe;
pub use crate::png::PngInfo;

use crate::png::read::{dfv_png_decode_mem, dfv_png_probe_mem};
use crate::affine;
use crate::jpeg::{codes, count, count_keeping, dfv_jpeg_optimal_table, dfv_jpeg_strip, strip_behind, write_strip, Codes};
use crate::png::dfv_png_read_slab;
use crate::png::filter::Pixels;
use crate::png::{decode, encode, read, zl};
use crate::pool::Hooks;
use crate::resize::{self, dfv_resize_rgb8};
use crate::{dfv_half_rgb8, Fail, CANCELLED, ERR_ARGS, ERR_DATA, ERR_INTERNAL, ERR_MEMORY, NO_ROOM, OK, WARNED};
use libz_rs_sys as z;
use std::any::Any;
use std::ffi::c_void;
use std::io::Write;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicI32, Ordering};

#[cfg(test)]
mod tests;

/// A failure of a dfv_core routine: `code` is one of the crate's codes
/// (`ERR_*`, or `CANCELLED` / `WARNED` where a call can end that way) and
/// `message` the words that go with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreError {
    pub code: i32,
    pub message: String,
}

impl CoreError {
    fn new(code: i32, message: impl Into<String>) -> CoreError {
        CoreError { code, message: message.into() }
    }
    fn args(message: impl Into<String>) -> CoreError {
        CoreError::new(ERR_ARGS, message)
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CoreError {}

fn from_fail(fail: Fail) -> CoreError {
    CoreError { code: fail.code, message: fail.message }
}

/// The calling thread's `dfv_last_error` text.
fn last_error() -> String {
    crate::LAST_ERROR.try_with(|e| e.borrow().clone()).unwrap_or_default()
}

/// The error for a code an export returned, with its words.
fn failed(code: i32) -> CoreError {
    if code == CANCELLED {
        return CoreError::new(CANCELLED, "cancelled");
    }
    CoreError::new(code, last_error())
}

/// Run an in-crate routine as an export would: a panic becomes ERR_INTERNAL.
fn run<T>(body: impl FnOnce() -> Result<T, Fail>) -> Result<T, CoreError> {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(result) => result.map_err(from_fail),
        Err(panic) => {
            let what = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            Err(CoreError::new(ERR_INTERNAL, format!("internal error in dfv_core: {what}")))
        }
    }
}

/// Check that `buf` holds `rows` rows of `row` bytes, `stride` apart.
fn fits(what: &str, buf: usize, stride: usize, row: usize, rows: usize) -> Result<(), CoreError> {
    if rows == 0 || row == 0 {
        return Ok(()); // the export refuses the size itself, with its own words
    }
    let need = (rows - 1).checked_mul(stride).and_then(|v| v.checked_add(row));
    match need {
        Some(n) if n <= buf && stride >= row && stride <= isize::MAX as usize => Ok(()),
        _ => Err(CoreError::args(format!(
            "{what}: {rows} rows of {row} bytes, {stride} apart, do not fit in a buffer of {buf} bytes"
        ))),
    }
}

fn to_i32(what: &str, v: u32) -> Result<i32, CoreError> {
    i32::try_from(v).map_err(|_| CoreError::args(format!("{what}: {v} is too big")))
}

/// The shared thread pool (`dfv_threads` reports its size).
pub fn pool() -> &'static rayon_core::ThreadPool {
    crate::pool::pool()
}

/// The shared pool's size, also before it is made (it isn't for this):
/// Rust only, not a DLL export.
pub fn pool_threads() -> usize {
    crate::pool::threads()
}

/// How many of the shared pool's threads have started so far (0 before the
/// pool is): Rust only, not a DLL export (PHASE4_DESIGN 3.1).
pub fn pool_threads_started() -> usize {
    crate::pool::threads_started()
}

/// Start every thread of the shared pool now, for a caller whose own threads
/// start with less than theirs should have (a `nice` value on Linux). Rust
/// only, not a DLL export.
pub fn pool_start_all() {
    crate::pool::want_all();
}

#[cfg(windows)]
pub use crate::pool::{can_have, LEFT as MEMORY_LEFT};
pub use crate::pool::{pool_if, refused as no_threads, room_for_a_helper, room_for_a_thread, Lease, NO_THREAD};

/// The shared pool, lent for `tasks` tasks: threads are started for them
/// beyond those other live leases hold (all of the pool's at most). Call it,
/// instead of `pool()`, for a scope that puts that many tasks on the pool at
/// once, and keep the lease for the scope (`pool_for(n).in_place_scope(..)`).
/// Threads start only as calls ask for them (PHASE4_DESIGN 3.6). Rust only,
/// not a DLL export.
pub fn pool_for(tasks: usize) -> Lease {
    crate::pool::pool_for(tasks)
}

/// The CPUs this process may use (its affinity mask, which a job object's
/// limit sets): the shared pool's size. Rust only, not a DLL export.
pub fn usable_cpus() -> usize {
    crate::pool::usable_cpus()
}

/// The instruction set in use: 1 = plain x86-64, 2 = SSE4.1, 3 = AVX2 (`dfv_cpu_level`).
pub fn cpu_level() -> i32 {
    crate::cpu::level() as i32
}

/// Read a PNG's header (`dfv_png_probe_mem`). Nothing is decoded.
pub fn png_probe(data: &[u8]) -> Result<PngProbe, CoreError> {
    let mut info = PngProbe::default();
    // SAFETY: `data` is a live slice and `info` a live, writable struct.
    let code = unsafe { dfv_png_probe_mem(data.as_ptr(), data.len(), &mut info) };
    if code == OK {
        Ok(info)
    } else {
        Err(failed(code))
    }
}

/// How a whole decode ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PngDone {
    /// Every row decoded and every check passed.
    Clean,
    /// Every row decoded, but a checksum does not match or the file's end is
    /// missing (`WARNED`): some pixels may be wrong. The words say so.
    Warned(String),
}

/// What the band trampoline carries: the caller's closure, and a panic from
/// it, held until the export has returned (a panic may not cross `extern "C"`).
struct BandState<'a> {
    on_band: &'a mut dyn FnMut(u32, u32) -> bool,
    panic: Option<Box<dyn Any + Send>>,
}

unsafe extern "C" fn trampoline(user: *mut c_void, y0: i32, y1: i32) -> i32 {
    // SAFETY: `user` is the `BandState` png_decode passed, alive for the call,
    // and the export only calls back on the thread that called it.
    let state = &mut *(user as *mut BandState<'_>);
    if state.panic.is_some() {
        return 1;
    }
    let on_band = &mut *state.on_band;
    match catch_unwind(AssertUnwindSafe(|| on_band(y0.max(0) as u32, y1.max(0) as u32))) {
        Ok(stop) => stop as i32,
        Err(panic) => {
            state.panic = Some(panic);
            1
        }
    }
}

/// Decode any PNG into `out` (`height` rows, `stride` bytes apart) as 8-bit
/// RGB over the page colour `page` (`dfv_png_decode_mem`).
///
/// `on_band(y0, y1)` runs on the calling thread as rows `[y0, y1)` become
/// final, top to bottom; it is also called with `y0 == y1` (no new rows)
/// whenever no band has been due for 20 ms. Returning true stops the decode,
/// as does setting `cancel` non-zero from any thread; both end in
/// `Err` with code `CANCELLED`. A panic in `on_band` stops the decode and is
/// resumed once the export has returned.
///
/// On Err, `rows` says how many top rows are finished.
#[allow(clippy::too_many_arguments)]
pub fn png_decode(
    data: &[u8],
    out: &mut [u8],
    stride: usize,
    width: u32,
    height: u32,
    page: [u8; 3],
    threads: i32,
    band_rows: i32,
    cancel: &AtomicI32,
    on_band: &mut dyn FnMut(u32, u32) -> bool,
) -> Result<PngDone, (CoreError, u32)> {
    // SAFETY: `data` is a live slice; the rest is as `png_decode_with` says.
    png_decode_with(out, stride, width, height, page, threads, band_rows, cancel, on_band, |out, stride, w, h, page, threads, band_rows, cancel, band, user, rows| unsafe {
        dfv_png_decode_mem(data.as_ptr(), data.len(), out, stride, w, h, page, threads, band_rows, cancel, band, user, rows)
    })
}

/// As `png_decode`, for the PNG file at `path`, read with buffered reads
/// (`dfv_png_decode`'s road) instead of from a mapping: the same decoder, the
/// same pixels, bands, codes and words. A file that cannot be opened is
/// `ERR_IO` with 0 rows. Rust only, not a DLL export (PHASE4_DESIGN 6.5,
/// decision 20): a fresh mapping's page faults land on the decoding thread,
/// where buffered reads are cheaper (GATE1 item 3).
#[allow(clippy::too_many_arguments)]
pub fn png_decode_file(
    path: &std::path::Path,
    out: &mut [u8],
    stride: usize,
    width: u32,
    height: u32,
    page: [u8; 3],
    threads: i32,
    band_rows: i32,
    cancel: &AtomicI32,
    on_band: &mut dyn FnMut(u32, u32) -> bool,
) -> Result<PngDone, (CoreError, u32)> {
    // SAFETY: as `png_decode_with` says.
    png_decode_with(out, stride, width, height, page, threads, band_rows, cancel, on_band, |out, stride, w, h, page, threads, band_rows, cancel, band, user, rows| unsafe {
        crate::png::read::decode_path(path, out, stride, w, h, page, threads, band_rows, cancel, band, user, rows)
    })
}

/// The part of `png_decode` and `png_decode_file` after the source: checks
/// the buffer, runs `call` (one of the decode entries) with the band
/// trampoline, and turns its code into the result. `call` gets `out` holding
/// `height` rows of `width` pixels `stride` apart (checked here), `cancel` as
/// a live i32, and a `user` that outlives it and matches the trampoline.
#[allow(clippy::too_many_arguments)]
fn png_decode_with(
    out: &mut [u8],
    stride: usize,
    width: u32,
    height: u32,
    page: [u8; 3],
    threads: i32,
    band_rows: i32,
    cancel: &AtomicI32,
    on_band: &mut dyn FnMut(u32, u32) -> bool,
    call: impl FnOnce(*mut u8, isize, i32, i32, u32, i32, i32, *const i32, Option<unsafe extern "C" fn(*mut c_void, i32, i32) -> i32>, *mut c_void, &mut u32) -> i32,
) -> Result<PngDone, (CoreError, u32)> {
    let w = to_i32("PNG", width).map_err(|e| (e, 0))?;
    let h = to_i32("PNG", height).map_err(|e| (e, 0))?;
    fits("PNG", out.len(), stride, width as usize * 3, height as usize).map_err(|e| (e, 0))?;
    let page = (page[0] as u32) << 16 | (page[1] as u32) << 8 | page[2] as u32;
    let mut state = BandState { on_band, panic: None };
    let mut rows = 0u32;
    let code = call(
        out.as_mut_ptr(),
        stride as isize,
        w,
        h,
        page,
        threads,
        band_rows,
        cancel.as_ptr() as *const i32,
        Some(trampoline),
        &mut state as *mut BandState<'_> as *mut c_void,
        &mut rows,
    );
    if let Some(panic) = state.panic.take() {
        resume_unwind(panic);
    }
    match code {
        OK => Ok(PngDone::Clean),
        WARNED => Ok(PngDone::Warned(last_error())),
        _ => Err((failed(code), rows)),
    }
}

/// Whether the PNG that this thread has decoded last (`png_decode`,
/// `png_decode_file`) had an opacity for each pixel, all of them whole: nothing of
/// it shows the page. A picture that failed, or whose transparency is a colour's, isn't.
pub fn png_was_opaque() -> bool {
    read::LAST_OPAQUE.with(|o| o.get())
}

/// What a PNG holds that 8-bit RGB does not; None: nothing. Rust only, as
/// everything of the rich road.
pub fn png_more(data: &[u8]) -> Result<Option<PngMore>, CoreError> {
    // SAFETY: `data` is a live slice.
    run(|| unsafe { read::rich::of_file(&read::Source::mem(data.as_ptr(), data.len())?) })
}

/// The most bytes of rows that a byte of a PNG can unpack to.
pub const PNG_MOST_INFLATION: u64 = decode::MOST_INFLATION;

/// The samples to fill with a picture that holds more than 8-bit RGB: RGB or
/// RGBA, of 8 or of 16 bits, as its `PngMore` says.
#[derive(Debug)]
pub enum PngInto<'a> {
    U8(&'a mut [u8]),
    U16(&'a mut [u16]),
}

impl PngInto<'_> {
    /// Where they lie and how many pixels of `more` they are; an error when
    /// they are of the other size.
    fn pixels(&mut self, more: PngMore) -> Result<(*mut u8, usize), CoreError> {
        let (at, bytes, sixteen) = match self {
            PngInto::U8(s) => (s.as_mut_ptr(), s.len(), false),
            PngInto::U16(s) => (s.as_mut_ptr().cast(), std::mem::size_of_val(*s), true),
        };
        if sixteen != more.sixteen {
            return Err(CoreError::args("PNG: samples of the wrong size"));
        }
        Ok((at, bytes / more.size()))
    }
}

/// Decode a PNG with all that it holds (`more`, from `png_more`) into `out`:
/// the file at `file`, read with buffered reads, or else `data`. `width` and
/// `height` are its size as stored. `at`, in pixels of `out`: where the first
/// one goes, how far it is from there to the next in its row, and from a row
/// to the next, so that a picture stored turned is upright at once. The first
/// call to `cancel` stops it. Ok(false): decoded, but damaged (as `Warned`).
#[allow(clippy::too_many_arguments)]
pub fn png_decode_rich(
    file: Option<&std::path::Path>,
    data: &[u8],
    mut out: PngInto,
    at: (usize, isize, isize),
    width: u32,
    height: u32,
    more: PngMore,
    threads: i32,
    cancel: &AtomicI32,
) -> Result<bool, CoreError> {
    let (w, h) = (to_i32("PNG", width)? as i128, to_i32("PNG", height)? as i128);
    let (start, room) = out.pixels(more)?;
    // Every place lies between the picture's four corners.
    let corner = |x: i128, y: i128| (0..room as i128).contains(&(at.0 as i128 + x * at.1 as i128 + y * at.2 as i128));
    if w * h == 0 || !(corner(0, 0) && corner(w - 1, 0) && corner(0, h - 1) && corner(w - 1, h - 1)) {
        return Err(CoreError::args(format!("PNG: {w} x {h} pixels do not fit in a buffer of {room}")));
    }
    let size = more.size();
    run(|| {
        let src = match file {
            Some(f) => read::Source::Path(f.to_path_buf()),
            None => read::Source::mem(data.as_ptr(), data.len())?,
        };
        // SAFETY: `data` and `cancel` are live; the places lie in `out`
        // (checked), so these products are smaller than it.
        unsafe {
            let at = read::rich::Place { out: start.add(at.0 * size), step: at.1 * size as isize, stride: at.2 * size as isize };
            read::rich::decode_rich(&src, more, at, w as usize, h as usize, threads, cancel)
        }
    })
}

/// Decode one slab (`png_read_slab`) of a picture of more than 8-bit RGB
/// into `out`, its rows packed. The file must store what `more` says and
/// nothing else: colour type 6, or 2 without a tRNS chunk.
#[allow(clippy::too_many_arguments)]
pub fn png_read_slab_rich(
    file: &[u8],
    slab: (u64, u64),
    first: bool,
    rows: u32,
    width: u32,
    more: PngMore,
    mut out: PngInto,
    cancel: &AtomicI32,
) -> Result<(), CoreError> {
    let (w, h) = (to_i32("PNG slab", width)? as usize, to_i32("PNG slab", rows)? as usize);
    let (start, room) = out.pixels(more)?;
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| n > room) {
        return Err(CoreError::args(format!("PNG slab: {w} x {h} pixels do not fit in a buffer of {room}")));
    }
    run(|| {
        let damaged = |_| Fail::new(ERR_DATA, "This PNG file is damaged (a block of its pixel data).");
        let mut data = decode::checked_idat(file, slab.0, slab.1).map_err(damaged)?;
        if first {
            data = decode::after_zlib_header(data).map_err(damaged)?;
        }
        // SAFETY: `out` holds the rows (checked).
        unsafe { read::rich::read_slab(data, first, h, w, more, start, cancel) }
    })
}

/// What `png_scan` finds.
#[derive(Debug, Clone, PartialEq)]
pub enum Slabs {
    /// A slab file: its header facts and the (offset, length) of each slab's IDAT payload.
    Found(PngInfo, Vec<(u64, u64)>),
    /// Not a file to read slab by slab, and why.
    NotOurs(String),
}

/// Find the slabs of a PNG that DFV's parallel writer made (`dfv_png_scan`).
pub fn png_scan(file: &[u8]) -> Slabs {
    match crate::png::scan::scan(file) {
        crate::png::scan::Scan::Slabs(info, list) => Slabs::Found(info, list),
        crate::png::scan::Scan::NotOurs(why) => Slabs::NotOurs(why.to_string()),
    }
}

/// Decode one slab found by `png_scan` into `rows` rows of `width` pixels,
/// `pitch` bytes apart (`dfv_png_read_slab`). `first`: the image's first slab.
pub fn png_read_slab(
    file: &[u8],
    slab: (u64, u64),
    first: bool,
    rows: u32,
    width: u32,
    out: &mut [u8],
    pitch: usize,
) -> Result<(), CoreError> {
    let r = to_i32("PNG slab", rows)?;
    let w = to_i32("PNG slab", width)?;
    fits("PNG slab", out.len(), pitch, width as usize * 3, rows as usize)?;
    // SAFETY: `file` and `out` are live slices; `out` holds the rows (checked).
    let code = unsafe {
        dfv_png_read_slab(file.as_ptr(), file.len(), slab.0, slab.1, first as i32, r, w, out.as_mut_ptr(), pitch as isize)
    };
    if code == OK {
        Ok(())
    } else {
        Err(failed(code))
    }
}

/// Free the calling thread's slab scratch memory (`dfv_png_release_scratch`).
pub fn png_release_scratch() {
    crate::png::decode::release_scratch();
}

/// How many of the restart intervals in `data` are damaged (`dfv_jpeg_check`).
///
/// `head` runs from SOI through the scan header (SOS); `data` is the
/// compressed bytes of `mcus` MCUs, `restart` to an interval, with the
/// restart markers between intervals and nothing after the last (no EOI).
pub fn jpeg_check(head: &[u8], data: &[u8], restart: usize, mcus: u64) -> Result<u32, CoreError> {
    if restart == 0 {
        return Err(CoreError::args("JPEG check: a restart interval of 0"));
    }
    run(|| crate::jpeg::check::check(head, data, restart, mcus))
}

/// Half-size copy of 8-bit RGB (`dfv_half_rgb8`): each output pixel is the
/// rounded 2x2 mean `(a + b + c + d + 2) >> 2`. `w` x `h` is the OUTPUT size;
/// `src` must hold `2h` rows of `2w` pixels. Runs on the calling thread.
pub fn half_rgb8(src: &[u8], src_stride: usize, w: u32, h: u32, dst: &mut [u8], dst_stride: usize) -> Result<(), CoreError> {
    let ow = to_i32("half: output", w)?;
    let oh = to_i32("half: output", h)?;
    fits("half: output", dst.len(), dst_stride, w as usize * 3, h as usize)?;
    fits("half: source", src.len(), src_stride, w as usize * 6, h as usize * 2)?;
    let (s, d) = (src.as_ptr() as usize, dst.as_ptr() as usize);
    if s < d + dst.len() && d < s + src.len() {
        return Err(CoreError::args("half: the source and the output overlap"));
    }
    // SAFETY: both buffers hold what the sizes need (checked) and do not overlap.
    let code = unsafe { dfv_half_rgb8(src.as_ptr(), src_stride as isize, dst.as_mut_ptr(), dst_stride as isize, ow, oh) };
    if code == OK {
        Ok(())
    } else {
        Err(failed(code))
    }
}

// ---------------------------------------------------------------------------
// Encoders and resamplers (Phase 2: dfv_app's export)
//
// Each takes the caller's cancel flag (set it non-zero from any thread to
// stop; the call then ends in `Err` with code `CANCELLED`) and never a
// progress callback.
// ---------------------------------------------------------------------------

fn is_cancelled(cancel: &AtomicI32) -> bool {
    cancel.load(Ordering::Relaxed) != 0
}

fn cancelled() -> CoreError {
    CoreError::new(CANCELLED, "cancelled")
}

/// The pixel checks `dfv_jpeg_count` and `dfv_jpeg_strip` share, on the Rust side:
/// `pixels` holds `rows` rows of `width * bands` bytes, `stride` apart.
fn jpeg_view(pixels: &[u8], stride: usize, width: u32, rows: u32, bands: u32) -> Result<(i32, i32, i32), CoreError> {
    let w = to_i32("JPEG", width)?;
    let r = to_i32("JPEG", rows)?;
    let b = to_i32("JPEG", bands)?;
    fits("JPEG", pixels.len(), stride, width as usize * bands as usize, rows as usize)?;
    Ok((w, r, b))
}

/// The codes of a file's four Huffman tables (`jpeg_strip`'s `huffman`), made once for all that is coded with
/// them: to make them takes as long as to code some hundred blocks.
pub struct JpegCodes(Box<[Codes; 4]>);

impl JpegCodes {
    pub fn new(huffman: &[u8; 4 * 272]) -> Result<JpegCodes, CoreError> {
        run(|| codes(huffman)).map(|codes| JpegCodes(Box::new(codes)))
    }
}

/// What `jpeg_strip_behind`, `jpeg_count` and `jpeg_count_keeping` work in: kept from strip to strip, its memory is asked for once.
#[derive(Default)]
pub struct JpegPlanes(crate::jpeg::Planes);

/// `jpeg_strip` for the one who makes a strip an MCU row or so at a time: no restart
/// markers, and the bytes go behind those that `out` has, which grows by as many as it
/// takes. With `freq` the strip's symbols are added to that, as `jpeg_count` does.
/// (On an error `out` and `freq` hold what they held.)
#[allow(clippy::too_many_arguments)]
pub fn jpeg_strip_behind(
    planes: &mut JpegPlanes,
    pixels: &[u8],
    stride: usize,
    width: u32,
    rows: u32,
    bands: u32,
    hs: u32,
    vs: u32,
    qtables: &[u8; 128],
    codes: &JpegCodes,
    out: &mut Vec<u8>,
    mut freq: Option<&mut [u64; 1024]>,
) -> Result<(), CoreError> {
    let (w, r, b) = jpeg_view(pixels, stride, width, rows, bands)?;
    let (mw, mh) = (8 * hs.clamp(1, 2) as u64, 8 * vs.clamp(1, 2) as u64);
    let padded = (width as u64).div_ceil(mw) * mw * (rows as u64).div_ceil(mh) * mh * bands as u64;
    let (hs, vs) = (hs.min(i32::MAX as u32) as i32, vs.min(i32::MAX as u32) as i32);
    // (Room for the first as in `jpeg_strip`; a strip of a photo takes a tenth of it.)
    for each in [1, 7] {
        let want = padded.checked_mul(each).and_then(|v| v.checked_add(JPEG_SLACK)).and_then(|v| usize::try_from(v).ok()).ok_or_else(no_memory)?;
        if out.capacity() - out.len() < want {
            out.try_reserve(want).map_err(|_| no_memory())?;
        }
        // SAFETY: `pixels` holds the rows (checked), and `qtables` 128 bytes.
        if run(|| unsafe { strip_behind(&mut planes.0, pixels.as_ptr(), stride as isize, w, r, b, hs, vs, qtables.as_ptr(), &codes.0, out, freq.as_deref_mut()) })? {
            return Ok(());
        }
    }
    Err(CoreError::new(NO_ROOM, "the native JPEG encoder ran out of room for a strip"))
}

/// Count the Huffman symbols a strip would need (`dfv_jpeg_count`), adding
/// to `freq`: DC luma, AC luma, DC chroma, AC chroma, 256 counters each.
///
/// The other arguments are those of `jpeg_strip`. The strip is one piece of work:
/// `cancel` is looked at before it starts, and a set flag leaves `freq` as it was.
#[allow(clippy::too_many_arguments)]
pub fn jpeg_count(
    planes: &mut JpegPlanes,
    pixels: &[u8],
    stride: usize,
    width: u32,
    rows: u32,
    bands: u32,
    hs: u32,
    vs: u32,
    qtables: &[u8; 128],
    restart_rows: u32,
    freq: &mut [u64; 1024],
    cancel: &AtomicI32,
) -> Result<(), CoreError> {
    let (w, r, b) = jpeg_view(pixels, stride, width, rows, bands)?;
    let restart = to_i32("JPEG", restart_rows)?;
    if is_cancelled(cancel) {
        return Err(cancelled());
    }
    let (hs, vs) = (hs.min(i32::MAX as u32) as i32, vs.min(i32::MAX as u32) as i32);
    // SAFETY: `pixels` holds the rows (checked), and `qtables` 128 bytes.
    run(|| unsafe { count(&mut planes.0, pixels.as_ptr(), stride as isize, w, r, b, hs, vs, qtables.as_ptr(), restart, freq) })
}

/// `jpeg_count` that keeps what it finds in `kept` too (about a byte for a pixel
/// in photos of quality 90; its room is used, and made larger where `may` says yes to
/// so many bytes): with that
/// `jpeg_kept_strip` writes the strip for a tenth of what `jpeg_strip` takes, and
/// without its pixels. False: there was no memory to keep it in, and `kept` is empty.
#[allow(clippy::too_many_arguments)]
pub fn jpeg_count_keeping(
    planes: &mut JpegPlanes,
    pixels: &[u8],
    stride: usize,
    width: u32,
    rows: u32,
    bands: u32,
    hs: u32,
    vs: u32,
    qtables: &[u8; 128],
    restart_rows: u32,
    freq: &mut [u64; 1024],
    kept: &mut Vec<u16>,
    may: &dyn Fn(usize) -> bool,
    cancel: &AtomicI32,
) -> Result<bool, CoreError> {
    let (w, r, b) = jpeg_view(pixels, stride, width, rows, bands)?;
    let restart = to_i32("JPEG", restart_rows)?;
    if is_cancelled(cancel) {
        return Err(cancelled());
    }
    let (hs, vs) = (hs.min(i32::MAX as u32) as i32, vs.min(i32::MAX as u32) as i32);
    // SAFETY: `pixels` holds the rows (checked), and `qtables` 128 bytes.
    run(|| unsafe { count_keeping(&mut planes.0, pixels.as_ptr(), stride as isize, w, r, b, hs, vs, qtables.as_ptr(), restart, freq, kept, may) })
}

/// The strip that `jpeg_count_keeping` kept, as `jpeg_strip` writes it: the same
/// bytes for the same Huffman tables and marker.
pub fn jpeg_kept_strip(kept: &[u16], codes: &JpegCodes, first_marker: u32, out: &mut Vec<u8>, cancel: &AtomicI32) -> Result<(), CoreError> {
    out.clear();
    if is_cancelled(cancel) {
        return Err(cancelled());
    }
    // A symbol takes half of 16 bits, and 31 with a zero after every byte at the most.
    for each in [2, 8] {
        let want = kept.len().checked_mul(each).and_then(|v| v.checked_add(JPEG_SLACK as usize)).ok_or_else(no_memory)?;
        if out.capacity() < want {
            out.try_reserve_exact(want).map_err(|_| no_memory())?;
        }
        if run(|| write_strip(kept, &codes.0, first_marker, out))? {
            return Ok(());
        }
    }
    Err(CoreError::new(NO_ROOM, "the native JPEG encoder ran out of room for a strip"))
}

/// A Huffman table from 256 symbol counts, as libjpeg builds it
/// (`dfv_jpeg_optimal_table`): the 272 bytes of a DHT body (16 counts, then
/// the symbols, zero padded) and how many symbols it holds. `ensure`: 0 only
/// the counted symbols get a code, 1 every DC symbol, 2 every AC symbol.
pub fn jpeg_optimal_table(freq: &[u64; 256], ensure: i32, cancel: &AtomicI32) -> Result<([u8; 272], usize), CoreError> {
    if is_cancelled(cancel) {
        return Err(cancelled());
    }
    let mut table = [0u8; 272];
    let mut used = 0i32;
    // SAFETY: 256 counts in, 272 bytes and one int out.
    let code = unsafe { dfv_jpeg_optimal_table(freq.as_ptr(), ensure, table.as_mut_ptr(), &mut used) };
    if code == OK {
        Ok((table, used.max(0) as usize))
    } else {
        Err(failed(code))
    }
}

/// What a strip of JPEG needs at most: padded width * padded rows * bands * 7
/// bytes (the export's own bound is that + 4096), plus 64 KiB.
const JPEG_SLACK: u64 = 64 << 10;

/// Encode a strip to entropy-coded JPEG bytes (`dfv_jpeg_strip`) into `out`,
/// which is cleared first and holds exactly the strip's bytes on `Ok`.
///
/// `out`'s room is used, at least `padded rows * padded width * bands` + 64 KiB;
/// when the export answers `NO_ROOM` it grows to `* 7` + 64 KiB and tries once
/// more (a second `NO_ROOM` is an error with that code). `ERR_DATA`: the
/// Huffman tables have no code for a value this strip needs (`out` is then
/// empty). `cancel` is looked at before the strip starts.
///
/// `hs, vs`: luma sampling, 1,1 (4:4:4), 2,1 (4:2:2), 2,2 (4:2:0); grey
/// (`bands` 1) takes 1,1. `qtables`: luma then chroma, zigzag order.
/// `huffman`: DC luma, AC luma, DC chroma, AC chroma, 272 bytes each.
#[allow(clippy::too_many_arguments)]
pub fn jpeg_strip(
    pixels: &[u8],
    stride: usize,
    width: u32,
    rows: u32,
    bands: u32,
    hs: u32,
    vs: u32,
    qtables: &[u8; 128],
    huffman: &[u8; 4 * 272],
    restart_rows: u32,
    first_marker: u32,
    out: &mut Vec<u8>,
    cancel: &AtomicI32,
) -> Result<(), CoreError> {
    out.clear();
    let (w, r, b) = jpeg_view(pixels, stride, width, rows, bands)?;
    let restart = to_i32("JPEG", restart_rows)?;
    let marker = to_i32("JPEG", first_marker)?;
    if is_cancelled(cancel) {
        return Err(cancelled());
    }
    // The MCU's size; the export refuses sampling it does not take.
    let (mw, mh) = (8 * hs.clamp(1, 2) as u64, 8 * vs.clamp(1, 2) as u64);
    let padded = (width as u64).div_ceil(mw) * mw * (rows as u64).div_ceil(mh) * mh * bands as u64;
    let first = padded.checked_add(JPEG_SLACK);
    let most = padded.checked_mul(7).and_then(|v| v.checked_add(JPEG_SLACK));
    for want in [first, most] {
        let want = want.and_then(|v| usize::try_from(v).ok()).filter(|&v| v <= isize::MAX as usize).ok_or_else(no_memory)?;
        if out.capacity() < want {
            out.try_reserve_exact(want).map_err(|_| no_memory())?;
        }
        let cap = out.capacity().min(isize::MAX as usize);
        let mut written = 0usize;
        // SAFETY: `pixels` holds the rows (checked); the tables are their
        // sizes; `out` has room for `cap` bytes, which the export only writes.
        let code = unsafe {
            dfv_jpeg_strip(
                pixels.as_ptr(),
                stride as isize,
                w,
                r,
                b,
                hs.min(i32::MAX as u32) as i32,
                vs.min(i32::MAX as u32) as i32,
                qtables.as_ptr(),
                huffman.as_ptr(),
                restart,
                marker,
                out.as_mut_ptr(),
                cap,
                &mut written,
            )
        };
        match code {
            OK => {
                assert!(written <= cap, "dfv_jpeg_strip wrote past its room");
                // SAFETY: the export wrote these `written` bytes.
                unsafe { out.set_len(written) };
                return Ok(());
            }
            NO_ROOM => continue,
            _ => return Err(failed(code)),
        }
    }
    Err(CoreError::new(NO_ROOM, "the native JPEG encoder ran out of room for a strip"))
}

/// Who gives `png_write_from` its rows, and is told how far it is.
pub use crate::png::encode::Watch as PngWatch;

/// What `png_write` wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PngWritten {
    /// The file's size in bytes.
    pub bytes: u64,
    /// How many slabs `Codec::Auto` gave to zlib.
    pub lz_slabs: u32,
}

/// Write 8-bit RGB pixels as a PNG to `sink`: the in-crate encoder with the
/// options `dfv_png_write` builds, so the bytes are the ones that export
/// writes to its file.
///
/// `src` holds `height` rows of `width` pixels, `pitch` bytes apart. `icc`:
/// a profile to embed, or None (or empty) for an sRGB chunk. `ppi`: pHYs,
/// left out when the pixels per metre round outside `[1, 2^31 - 1)`.
/// `filter` 0..=6, `codec` 0 auto / 1 Huffman-only / 2 zlib / 3 stored,
/// `level` effort 1..=9 (0: the default, 5; negative: plain zlib level),
/// `rows_per` 0 for the app's slab rule; as `dfv_png_write`. The app's
/// export passes filter 5, codec 0, level 5, rows_per 0.
///
/// A set `cancel` before the start writes nothing; during the write it stops
/// it. On `Err` the sink may hold the start of a file, which the caller
/// throws away (the export deletes its file). The sink is flushed at the end.
#[allow(clippy::too_many_arguments)]
pub fn png_write(
    sink: &mut dyn Write,
    src: &[u8],
    pitch: usize,
    width: u32,
    height: u32,
    icc: Option<&[u8]>,
    ppi: f64,
    filter: i32,
    codec: i32,
    level: i32,
    rows_per: u32,
    threads: i32,
    cancel: &AtomicI32,
) -> Result<PngWritten, CoreError> {
    fits("PNG", src.len(), pitch, width as usize * 3, height as usize)?;
    // SAFETY: `src` holds every row.
    unsafe { png_write_from(sink, src.as_ptr(), pitch, width, height, icc, ppi, filter, codec, level, rows_per, threads, None, cancel) }
}

/// The rows of a slab when `png_write` is given 0 for them.
pub fn png_rows_per(width: u32) -> u32 {
    encode::default_rows_per((width as usize * 3).max(1)) as u32
}

/// `png_write`, from rows that need not be there yet: `watch` is asked for them
/// before they are read (`PngWatch::need`).
///
/// # Safety
/// `src` is where row 0 is or would be, and every row that `watch` says is
/// there may be read until its slab has been (`PngWatch::read`); without a
/// `watch`, all of them.
#[allow(clippy::too_many_arguments)]
pub unsafe fn png_write_from(
    sink: &mut dyn Write,
    src: *const u8,
    pitch: usize,
    width: u32,
    height: u32,
    icc: Option<&[u8]>,
    ppi: f64,
    filter: i32,
    codec: i32,
    level: i32,
    rows_per: u32,
    threads: i32,
    watch: Option<&dyn PngWatch>,
    cancel: &AtomicI32,
) -> Result<PngWritten, CoreError> {
    write_png(sink, Pixels::Rgb8, src, pitch, width, height, icc, ppi, filter, codec, level, rows_per, threads, watch, cancel)
}

/// The pixels `png_write_rich` takes: rows of samples, a pixel's opacity last
/// and not multiplied into its colours.
#[derive(Clone, Copy, Debug)]
pub enum PngPixels<'a> {
    Rgba8(&'a [u8]),
    Rgb16(&'a [u16]),
    Rgba16(&'a [u16]),
}

/// As `png_write`, for transparency and 16 bits: the same slabs, filters and
/// compressor. `pitch` counts samples, not bytes. The slab chunk is written
/// too, though `png_scan` leaves files of these kinds to the ordinary reader.
/// Rust only, not a DLL export.
#[allow(clippy::too_many_arguments)]
pub fn png_write_rich(
    sink: &mut dyn Write,
    src: PngPixels,
    pitch: usize,
    width: u32,
    height: u32,
    icc: Option<&[u8]>,
    ppi: f64,
    filter: i32,
    codec: i32,
    level: i32,
    rows_per: u32,
    threads: i32,
    cancel: &AtomicI32,
) -> Result<PngWritten, CoreError> {
    png_write_rich_watched(sink, src, pitch, width, height, icc, ppi, filter, codec, level, rows_per, threads, None, cancel)
}

/// `png_write_rich`, telling `watch` how far it is. (Its rows are all there.)
#[allow(clippy::too_many_arguments)]
pub fn png_write_rich_watched(
    sink: &mut dyn Write,
    src: PngPixels,
    pitch: usize,
    width: u32,
    height: u32,
    icc: Option<&[u8]>,
    ppi: f64,
    filter: i32,
    codec: i32,
    level: i32,
    rows_per: u32,
    threads: i32,
    watch: Option<&dyn PngWatch>,
    cancel: &AtomicI32,
) -> Result<PngWritten, CoreError> {
    let (px, bytes, sample) = match src {
        PngPixels::Rgba8(s) => (Pixels::Rgba8, s, 1),
        PngPixels::Rgb16(s) => (Pixels::Rgb16, bytes_of(s), 2),
        PngPixels::Rgba16(s) => (Pixels::Rgba16, bytes_of(s), 2),
    };
    let pitch = pitch.checked_mul(sample).ok_or_else(|| CoreError::args(format!("PNG: rows {pitch} samples apart")))?;
    fits("PNG", bytes.len(), pitch, width as usize * px.size(), height as usize)?;
    // SAFETY: `bytes` holds every row.
    unsafe { write_png(sink, px, bytes.as_ptr(), pitch, width, height, icc, ppi, filter, codec, level, rows_per, threads, watch, cancel) }
}

fn bytes_of(samples: &[u16]) -> &[u8] {
    // SAFETY: any two bytes of a u16 are bytes, and a u8 may lie anywhere.
    unsafe { std::slice::from_raw_parts(samples.as_ptr().cast(), std::mem::size_of_val(samples)) }
}

/// # Safety
/// As `png_write_from`.
#[allow(clippy::too_many_arguments)]
unsafe fn write_png(
    sink: &mut dyn Write,
    px: Pixels,
    src: *const u8,
    pitch: usize,
    width: u32,
    height: u32,
    icc: Option<&[u8]>,
    ppi: f64,
    filter: i32,
    codec: i32,
    level: i32,
    rows_per: u32,
    threads: i32,
    watch: Option<&dyn PngWatch>,
    cancel: &AtomicI32,
) -> Result<PngWritten, CoreError> {
    let w = to_i32("PNG", width)?;
    let h = to_i32("PNG", height)?;
    let rows_per = to_i32("PNG", rows_per)?;
    let icc = icc.filter(|p| !p.is_empty());
    run(|| {
        // From here on, dfv_png_write's own checks and options (png/mod.rs).
        let (w, h) = crate::check_pixels("PNG", src, pitch as isize, w as i64, h as i64, px.size() as i64)?;
        if !(0..=6).contains(&filter) {
            return Err(Fail::args(format!("PNG: there is no filter {filter}")));
        }
        let codec = match codec {
            0 => encode::Codec::Auto,
            1 => encode::Codec::Huffman,
            2 => encode::Codec::Zlib,
            3 => encode::Codec::Stored,
            _ => return Err(Fail::args(format!("PNG: there is no codec {codec}"))),
        };
        if level < -9 || icc.is_some_and(|p| p.len() >= 1 << 31) {
            return Err(Fail::args("PNG: bad slab height, level or colour profile"));
        }
        let ppm = ppi / 0.0254;
        let opts = encode::Options {
            filter: filter as u8,
            codec,
            threads,
            rows_per: rows_per as usize,
            icc,
            ppm: if ppm.is_finite() && ppm >= 0.5 && ppm < 2147483647.0 { ppm.round() as u32 } else { 0 },
            watch,
            ..encode::Options::default()
        };
        let opts = if level >= 0 {
            opts.effort(level)
        } else {
            encode::Options { level: -level, strategy: zl::Z_DEFAULT_STRATEGY, tune: [0; 4], ..opts }
        };
        let source = encode::Source { px, ptr: src, pitch: pitch as isize, w, h };
        let hooks = hooks(cancel, None);
        if !hooks.poll(0.0) {
            return Err(Fail::new(CANCELLED, "cancelled"));
        }
        let mut poll = |_: Option<f64>| hooks.poll(0.0);
        let mut write = |bytes: &[u8]| sink.write_all(bytes);
        let stats = match encode::encode(&source, &opts, &mut write, &mut poll) {
            Ok(stats) => stats,
            Err(encode::Stop::Cancelled) => return Err(Fail::new(CANCELLED, "cancelled")),
            Err(encode::Stop::Io(e)) => return Err(Fail::io(&e, e.to_string())),
            Err(encode::Stop::Bad(message)) => return Err(Fail::args(message)),
            Err(encode::Stop::Failed) => return Err(Fail::new(ERR_INTERNAL, "a PNG worker stopped unexpectedly")),
            Err(encode::Stop::NoMemory) => {
                return Err(Fail::new(ERR_MEMORY, "There is not enough free memory to save this PNG file."))
            }
        };
        sink.flush().map_err(|e| Fail::io(&e, e.to_string()))?;
        Ok(PngWritten { bytes: stats.bytes, lz_slabs: stats.lz_slabs as u32 })
    })
}

/// Do two byte ranges share any byte?
fn overlap(a: &[u8], b: &[u8]) -> bool {
    let (a0, b0) = (a.as_ptr() as usize, b.as_ptr() as usize);
    a0 < b0 + b.len() && b0 < a0 + a.len()
}

/// Resize a crop of 8-bit RGB (`dfv_resize_rgb8`, tiles of the export's choosing).
///
/// `src` holds `src_h` rows of `src_w` pixels, `src_stride` bytes apart; its
/// edge is the picture's edge. `crop` = (x, y, w, h) in source pixels
/// (fractions allowed) becomes the whole of `dst`, `dst_h` rows of `dst_w`
/// pixels `dst_stride` apart. `filter` 0 Lanczos3 .. 7 nearest; `flags` 1 =
/// average in linear light. A cancelled resize leaves `dst` unfinished.
#[allow(clippy::too_many_arguments)]
pub fn resize_rgb8(
    src: &[u8],
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    crop: [f64; 4],
    dst: &mut [u8],
    dst_stride: usize,
    dst_w: u32,
    dst_h: u32,
    filter: i32,
    flags: u32,
    threads: i32,
    cancel: &AtomicI32,
) -> Result<(), CoreError> {
    let (sw, sh) = (to_i32("resize: source", src_w)?, to_i32("resize: source", src_h)?);
    let (dw, dh) = (to_i32("resize: output", dst_w)?, to_i32("resize: output", dst_h)?);
    fits("resize: source", src.len(), src_stride, src_w as usize * 3, src_h as usize)?;
    fits("resize: output", dst.len(), dst_stride, dst_w as usize * 3, dst_h as usize)?;
    if overlap(src, dst) {
        return Err(CoreError::args("resize: the source and the output overlap"));
    }
    // SAFETY: both buffers hold what the sizes need (checked) and do not
    // overlap; `cancel` is a live atomic with the layout of an i32.
    let code = unsafe {
        dfv_resize_rgb8(
            src.as_ptr(),
            src_stride as isize,
            sw,
            sh,
            crop[0],
            crop[1],
            crop[2],
            crop[3],
            dst.as_mut_ptr(),
            dst_stride as isize,
            dw,
            dh,
            filter,
            flags,
            threads,
            0,
            0,
            cancel.as_ptr() as *const i32,
            None,
            std::ptr::null_mut(),
        )
    };
    if code == OK {
        Ok(())
    } else {
        Err(failed(code))
    }
}

/// Told how much of a call is done, 0 to 1, by the threads that do it.
pub type Told<'a> = &'a (dyn Fn(f64) + Sync);

fn hooks<'a>(cancel: &AtomicI32, told: Option<Told<'a>>) -> Hooks<'a> {
    Hooks { cancel, progress: None, user: std::ptr::null_mut(), told }
}

/// The rows of a source of `src_h` that `resize_rows` reads for the output's
/// rows `rows`, when its `dst_h` rows are made from the stretch `y .. y + h`.
pub fn resize_source_rows(src_h: u32, y: f64, h: f64, dst_h: u32, rows: (u32, u32)) -> (u32, u32) {
    resize::source_rows(src_h, y, h.min(src_h as f64 - y), dst_h, rows)
}

/// `resize_rgb8` with Lanczos3, for the output's rows `rows` only: they come
/// out as in the whole. `dst` is the whole output; its other rows are left
/// alone. `told` how much of these rows is done.
///
/// # Safety
/// `src` is where row 0 of the source is or would be; the rows that
/// `resize_source_rows` names must be there to be read. They lie outside `dst`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn resize_rows(
    src: *const u8,
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    crop: [f64; 4],
    dst: &mut [u8],
    dst_stride: usize,
    dst_w: u32,
    dst_h: u32,
    rows: (u32, u32),
    flags: u32,
    threads: i32,
    cancel: &AtomicI32,
    told: Option<Told>,
) -> Result<(), CoreError> {
    let source = (src, src_stride as isize, to_i32("resize: source", src_w)?, to_i32("resize: source", src_h)?);
    let (dw, dh) = (to_i32("resize: output", dst_w)?, to_i32("resize: output", dst_h)?);
    fits("resize: output", dst.len(), dst_stride, dst_w as usize * 3, dst_h as usize)?;
    let output = (dst.as_mut_ptr(), dst_stride as isize, dw, dh);
    let code = run(|| resize::checked(source, crop, output, Some(rows), 0, flags, threads, (0, 0), &hooks(cancel, told)))?;
    if code == OK { Ok(()) } else { Err(failed(code)) }
}

/// `resize_rows` with the weights worked out once, for a picture whose rows
/// come one after another (P6-R5z).
pub struct Resizer {
    ready: resize::Ready,
    job: resize::Job,
    src: (u32, u32),
    dst: (u32, u32),
}

impl Resizer {
    /// `crop` of a source of `src` pixels becomes an output of `dst`.
    pub fn new(src: (u32, u32), [x, y, w, h]: [f64; 4], dst: (u32, u32), flags: u32) -> Result<Resizer, CoreError> {
        for side in [src.0, src.1, dst.0, dst.1] {
            to_i32("resize", side)?;
        }
        let inside = w > 0.0 && h > 0.0 && x >= 0.0 && y >= 0.0 && x + w <= src.0 as f64 && y + h <= src.1 as f64;
        if !inside || dst.0 == 0 || dst.1 == 0 || flags & !resize::FLAG_LINEAR != 0 {
            return Err(CoreError::args("resize: no such box, size or flag"));
        }
        let job = resize::Job { level: crate::cpu::level(), filter: 0, linear: flags & resize::FLAG_LINEAR != 0, threads: 1, tile: (0, 0) };
        let ready = run(|| resize::Ready::lanczos(src, resize::Crop { x, y, w, h }, dst, &job).map_err(|_| Fail::new(ERR_MEMORY, crate::pool::NO_MEMORY)))?;
        Ok(Resizer { ready, job, src, dst })
    }

    /// The source rows that the output rows `rows` are made from.
    pub fn source_rows(&self, rows: (u32, u32)) -> (u32, u32) {
        self.ready.source_rows(rows)
    }

    /// The output's rows `rows`, as they are in the whole, made on this thread alone.
    ///
    /// # Safety
    /// `src` is where row 0 of the source is or would be, `dst` the same of the output. The
    /// rows that `source_rows` names can be read, and `rows` of the output be written: they lie
    /// outside the source, and nobody else has them meanwhile.
    pub unsafe fn rows(
        &self,
        (src, src_stride): (*const u8, usize),
        (dst, dst_stride): (*mut u8, usize),
        rows: (u32, u32),
        cancel: &AtomicI32,
    ) -> Result<(), CoreError> {
        if rows.0 >= rows.1 || rows.1 > self.dst.1 {
            return Err(CoreError::args("resize: no such rows"));
        }
        // (So it asks for no thread of the pool, whose tasks may wait for these rows.)
        let _here = crate::pool::InCallback::enter();
        let from = resize::Strided::new(src as *mut u8, src_stride as isize, self.src.0, self.src.1);
        let to = resize::Strided::new(dst, dst_stride as isize, self.dst.0, self.dst.1);
        run(|| self.ready.rows(from, to, rows, &self.job, &hooks(cancel, None)).map_err(Fail::from))
    }
}

/// Affine resample of 8-bit RGB with Catmull-Rom (`dfv_affine_rgb8`).
///
/// `m` maps an output pixel index to a source one (pixel k centred on k):
/// `sx = m0*x + m1*y + m2`, `sy = m3*x + m4*y + m5`. `flags` 2 = black
/// outside the source instead of its edge colour. Sizes as `resize_rgb8`.
#[allow(clippy::too_many_arguments)]
pub fn affine_rgb8(
    src: &[u8],
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_stride: usize,
    dst_w: u32,
    dst_h: u32,
    m: &[f64; 6],
    flags: u32,
    threads: i32,
    cancel: &AtomicI32,
) -> Result<(), CoreError> {
    affine_rgb8_told(src, src_stride, src_w, src_h, dst, dst_stride, dst_w, dst_h, m, flags, threads, cancel, None)
}

/// `affine_rgb8`, with `told` how much is done.
#[allow(clippy::too_many_arguments)]
pub fn affine_rgb8_told(
    src: &[u8],
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_stride: usize,
    dst_w: u32,
    dst_h: u32,
    m: &[f64; 6],
    flags: u32,
    threads: i32,
    cancel: &AtomicI32,
    told: Option<Told>,
) -> Result<(), CoreError> {
    let (sw, sh) = (to_i32("affine: source", src_w)?, to_i32("affine: source", src_h)?);
    let (dw, dh) = (to_i32("affine: output", dst_w)?, to_i32("affine: output", dst_h)?);
    fits("affine: source", src.len(), src_stride, src_w as usize * 3, src_h as usize)?;
    fits("affine: output", dst.len(), dst_stride, dst_w as usize * 3, dst_h as usize)?;
    if overlap(src, dst) {
        return Err(CoreError::args("affine: the source and the output overlap"));
    }
    let source = (src.as_ptr(), src_stride as isize, sw, sh);
    let output = (dst.as_mut_ptr(), dst_stride as isize, dw, dh);
    let code = run(|| affine::checked(source, output, Some(m), flags, threads, &hooks(cancel, told)))?;
    if code == OK { Ok(()) } else { Err(failed(code)) }
}

/// A zlib inflate stream that is ended when dropped.
struct Inflate {
    strm: Box<z::z_stream>,
}

impl Inflate {
    /// `window_bits` as for zlib's inflateInit2: 15 for a zlib stream, -15 for raw deflate.
    fn new(window_bits: i32) -> Result<Inflate, CoreError> {
        // All-zero is a valid z_stream (null pointers, no allocator callbacks).
        let mut strm: Box<z::z_stream> = Box::new(unsafe { std::mem::zeroed() });
        // SAFETY: a zeroed, boxed stream, as zlib's init wants.
        let r = unsafe {
            z::inflateInit2_(&mut *strm, window_bits, z::zlibVersion(), std::mem::size_of::<z::z_stream>() as i32)
        };
        match r {
            z::Z_OK => Ok(Inflate { strm }),
            z::Z_MEM_ERROR => Err(no_memory()),
            _ => Err(CoreError::new(ERR_INTERNAL, format!("internal error in dfv_core: inflateInit2 gave {r}"))),
        }
    }

    /// Inflate from `input[*used..]` into `out[*made..]` once; moves both on.
    fn step(&mut self, input: &[u8], used: &mut usize, out: &mut [u8], made: &mut usize) -> i32 {
        let s = &mut *self.strm;
        let ins = (input.len() - *used).min(u32::MAX as usize);
        let outs = (out.len() - *made).min(u32::MAX as usize);
        s.next_in = input[*used..].as_ptr() as *mut u8;
        s.avail_in = ins as u32;
        s.next_out = out[*made..].as_mut_ptr();
        s.avail_out = outs as u32;
        // SAFETY: the pointers and counts describe live parts of `input` and `out`.
        let r = unsafe { z::inflate(s, z::Z_NO_FLUSH) };
        *used += ins - s.avail_in as usize;
        *made += outs - s.avail_out as usize;
        r
    }
}

impl Drop for Inflate {
    fn drop(&mut self) {
        // SAFETY: the stream was set up by inflateInit2_.
        unsafe {
            z::inflateEnd(&mut *self.strm);
        }
    }
}

fn no_memory() -> CoreError {
    CoreError::new(ERR_MEMORY, "There is not enough free memory for this.")
}

fn damaged(why: &str) -> CoreError {
    CoreError::new(ERR_DATA, format!("The compressed data is damaged ({why})."))
}

/// A zlib stream (2-byte header, Adler-32 at the end) to bytes. The stream
/// must be whole; bytes after its end are ignored. Output past `cap` bytes
/// is refused (`NO_ROOM`) without being held, so a stream made to inflate to
/// gigabytes costs at most `cap`.
pub fn inflate_zlib(data: &[u8], cap: usize) -> Result<Vec<u8>, CoreError> {
    let mut inf = Inflate::new(15)?;
    let mut out: Vec<u8> = Vec::new();
    let (mut used, mut made) = (0usize, 0usize);
    loop {
        if made == out.len() {
            // Room for one byte past `cap`, to tell "exactly cap" from "more".
            let limit = cap.saturating_add(1);
            if made >= limit {
                return Err(CoreError::new(NO_ROOM, format!("The compressed data holds more than {cap} bytes.")));
            }
            let grow = (out.len().max(1 << 16)).min(limit - made);
            out.try_reserve_exact(grow).map_err(|_| no_memory())?;
            out.resize(made + grow, 0);
        }
        let before = (used, made);
        match inf.step(data, &mut used, &mut out, &mut made) {
            z::Z_STREAM_END => break,
            z::Z_OK | z::Z_BUF_ERROR => {
                // No progress with room left: the input ran out before the stream's end.
                if (used, made) == before && made < out.len() {
                    return Err(damaged("it is cut short"));
                }
            }
            z::Z_MEM_ERROR => return Err(no_memory()),
            z::Z_NEED_DICT => return Err(damaged("it asks for a preset dictionary")),
            _ => return Err(damaged("it cannot be unpacked")),
        }
    }
    if made > cap {
        return Err(CoreError::new(NO_ROOM, format!("The compressed data holds more than {cap} bytes.")));
    }
    out.truncate(made);
    Ok(out)
}

/// Raw deflate (no zlib header) into `out`, which has room for the size the
/// caller expects. Inflating stops at the end of the deflate data (whatever
/// follows it, an Adler-32 or not, is ignored), when `out` is full, or when
/// the input runs out; the answer is how many bytes were written (bytes of
/// `out` past them may have been used as scratch), so a cut
/// stream gives fewer than `out.len()` and the caller decides. Data that is
/// not deflate is `ERR_DATA`.
pub fn inflate_raw_into(data: &[u8], out: &mut [u8]) -> Result<usize, CoreError> {
    let mut inf = Inflate::new(-15)?;
    let (mut used, mut made) = (0usize, 0usize);
    loop {
        if made == out.len() {
            return Ok(made);
        }
        let before = (used, made);
        match inf.step(data, &mut used, out, &mut made) {
            z::Z_STREAM_END => return Ok(made),
            z::Z_OK | z::Z_BUF_ERROR => {
                if (used, made) == before {
                    return Ok(made); // no progress: the input has run out
                }
            }
            z::Z_MEM_ERROR => return Err(no_memory()),
            _ => return Err(damaged("it cannot be unpacked")),
        }
    }
}
