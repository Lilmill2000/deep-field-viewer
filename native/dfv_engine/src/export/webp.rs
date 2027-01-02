//! WebP (PHASE5_DESIGN 5.1, P5-10): libwebp set as Python sets it (libvips'
//! webpsave with `formats.webp_settings`), and its file: VP8X, the profile,
//! the frame, and libvips' Exif block, which alone holds the ppi. Byte for
//! byte Python's, given the same pixels. (Of a picture with EXIF or XMP of its
//! own those stand there.)
//!
//! With loss, on every thread: libwebp's own functions, called a row of
//! macroblocks at a time (`third_party/shim/webp_shim.c`), in three stages:
//!   1. RGB to YUV and the analysis, blocks of rows, as they are loaded;
//!   2. the modes and levels (`wave`): a row two macroblocks behind the one
//!      above; and the count of each row's symbols;
//!   3. the frame's header, and the symbols of blocks of rows, each a part of
//!      one long number, which `Joined` adds up into the file.
//!
//! Without loss libwebp has the whole picture; most of its steps are done by
//! every thread (`third_party/shim/webp_lossless.c`).
//!
//! Of RGBA (the rich road) the opacity is kept as it is: without loss with the
//! colours, also those that nobody sees; with loss in a chunk of its own,
//! which that encoder makes too (`opacity`).

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io::SeekFrom;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, Once};

use crate::clib::webp::*;
use crate::error::Error;
use crate::export::extra::Out;
use crate::export::follow::Source;
use crate::export::formats::{webp_settings, Setting};
use crate::export::geometry::View;
use crate::export::jpeg::{in_order_when, is_cancelled, refusal, Stop};
use crate::export::progress::{Meter, Told};
use crate::export::{target, Refusal};
use crate::meta::{wrap, Meta};
use crate::{jxl, messages, work};



/// VP8X's flags: some pixels are see-through; an animation.
pub(super) const ALPHA: u8 = 0x10;
pub(super) const MOVES: u8 = 0x02;

/// Python's words for a picture libwebp gives up on (formats.py:2562).
pub const GAVE_UP: &str = "The WebP encoder gave up on this picture: it is too big or too detailed for lossy WebP. \
                           Tick Lossless, or use JPEG or AVIF, or save a smaller size.";
/// The same without loss: libvips' own words.
pub const UNABLE: &str = "unable to call webpsave\n  webpsave: unable to encode";

/// How a picture is encoded (`formats.webp_settings`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub lossless: bool,
    /// libwebp's: with loss its quality, without the time it takes.
    pub quality: f32,
    pub method: c_int,
    /// `--test-webp-refuse`: it ends as if libwebp had given up.
    pub refuse: bool,
}

impl Settings {
    pub fn new(quality: i64, lossless: bool) -> Settings {
        let (mut q, mut effort) = (0, 0);
        for (name, value) in webp_settings(quality.clamp(1, 100), lossless) {
            match (name, value) {
                ("Q", Setting::Int(v)) => q = v,
                ("effort", Setting::Int(v)) => effort = v,
                _ => {}
            }
        }
        Settings { lossless, quality: q as f32, method: effort as c_int, refuse: false }
    }

    /// `new`, or with `own` of libwebp's own quality.
    pub fn asked(quality: i64, own: bool, lossless: bool) -> Settings {
        let settings = Settings::new(quality, lossless);
        if own && !lossless { Settings { quality: quality.clamp(1, 100) as f32, ..settings } } else { settings }
    }
}

/// What goes into the file beside the picture.
#[derive(Clone, Copy)]
pub struct Tags<'a> {
    pub icc: Option<&'a [u8]>,
    pub ppi: f64,
    /// The picture's EXIF, with the ppi in it, and XMP.
    pub meta: &'a Meta,
}

/// Write `pixels` as a WebP file to `part` (a long path). Nothing is left of
/// it after a failure or a cancel.
pub fn write(part: &Path, pixels: &View, settings: Settings, tags: Tags, threads: usize, cancel: &AtomicI32) -> Result<(), Refusal> {
    write_from(part, pixels, settings, tags, threads, cancel, &|_| ()).map_err(|stop| refusal(stop, cancel))
}

/// `write` from any source of rows, which are read once each.
pub(super) fn write_from(
    part: &Path,
    pixels: &dyn Source,
    settings: Settings,
    tags: Tags,
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
) -> Result<(), Stop> {
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    let mut file = File::create(part).map_err(Stop::Io)?;
    let written = encode(&mut file, pixels, settings, tags, threads, cancel, told);
    // (The handle is closed before the file is removed.)
    drop(file);
    written.inspect_err(|_| target::remove(part))
}

/// The Exif block libvips makes for a picture that brings none (libexif's
/// order), after its "Exif\0\0": the resolution, and what every Exif has.
pub(super) fn exif(width: u32, height: u32, ppi: f64) -> [u8; 180] {
    /// Where the two resolutions are, and the second list of entries.
    const X: u32 = 0x56;
    const Y: u32 = 0x5E;
    const SUB: u32 = 0x66;
    let mut b = Vec::with_capacity(180);
    b.extend_from_slice(b"II*\0\x08\0\0\0");
    let entry = |b: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32| {
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&kind.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b.extend_from_slice(&value.to_le_bytes());
    };
    b.extend_from_slice(&6u16.to_le_bytes());
    entry(&mut b, 0x0112, 3, 1, 1); // Orientation
    entry(&mut b, 0x011A, 5, 1, X); // XResolution
    entry(&mut b, 0x011B, 5, 1, Y);
    entry(&mut b, 0x0128, 3, 1, 2); // ResolutionUnit: inch
    entry(&mut b, 0x0213, 3, 1, 1); // YCbCrPositioning
    entry(&mut b, 0x8769, 4, 1, SUB);
    b.extend_from_slice(&[0; 4]);
    // (libvips holds the resolution in pixels a millimetre.)
    let v = ppi / 25.4 * 25.4;
    // libexif starts with 72, which libvips leaves when that is near enough.
    let (n, d) = if (72.0 - v).abs() <= 0.0001 { (72, 1) } else { ((v * 1000.0) as i64 as u32, 1000u32) };
    for _ in 0..2 {
        b.extend_from_slice(&n.to_le_bytes());
        b.extend_from_slice(&d.to_le_bytes());
    }
    b.extend_from_slice(&6u16.to_le_bytes());
    entry(&mut b, 0x9000, 7, 4, u32::from_le_bytes(*b"0210")); // ExifVersion
    entry(&mut b, 0x9101, 7, 4, 0x0003_0201); // ComponentsConfiguration
    entry(&mut b, 0xA000, 7, 4, u32::from_le_bytes(*b"0100")); // FlashpixVersion
    entry(&mut b, 0xA001, 3, 1, 0xFFFF); // ColorSpace
    entry(&mut b, 0xA002, 4, 1, width);
    entry(&mut b, 0xA003, 4, 1, height);
    b.extend_from_slice(&[0; 4]);
    b.try_into().unwrap_or([0; 180])
}

/// `n` zeroes, or None without memory.
pub(super) fn room<T: Copy>(n: usize) -> Option<Vec<T>> {
    let layout = std::alloc::Layout::array::<T>(n).ok()?;
    if layout.size() == 0 {
        return Some(Vec::new());
    }
    if !jxl::leaves_room(layout.size()) {
        return None;
    }
    // SAFETY: not of size 0, and of the layout a Vec of `n` has; all-zero
    // bytes are a value of every number type this is used for.
    unsafe {
        let p = std::alloc::alloc_zeroed(layout) as *mut T;
        (!p.is_null()).then(|| Vec::from_raw_parts(p, n, n))
    }
}

pub(super) fn no_memory() -> Stop {
    Stop::Words(Error::memory(messages::NO_MEMORY_SAVE))
}

fn gave_up(lossless: bool, error: c_int) -> Stop {
    if ERROR_MEMORY.contains(&error) {
        no_memory()
    } else if lossless {
        Stop::Words(Error::internal(UNABLE))
    } else {
        Stop::Words(Error::value(GAVE_UP))
    }
}

/// `pixels` as a WebP file into `out`, which is empty.
pub(super) fn encode(
    out: &mut dyn Out,
    pixels: &dyn Source,
    settings: Settings,
    tags: Tags,
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
) -> Result<(), Stop> {
    ready()?;
    if settings.refuse {
        return Err(gave_up(settings.lossless, 0));
    }
    let (w, h) = (pixels.width(), pixels.height());
    let alpha = pixels.shape().channels == 4;
    if !(1..=16383).contains(&w) || !(1..=16383).contains(&h) {
        return Err(gave_up(settings.lossless, 0));
    }
    let head = head(w, h, if alpha { ALPHA } else { 0 }, &tags)?;
    let mut chunk = head.len() as u64;
    out.write_all(&head).map_err(Stop::Io)?;
    let size = if settings.lossless {
        lossless(out, pixels, settings, threads, cancel, told)?
    } else if alpha {
        chunk += opacity(out, pixels, settings, threads, cancel, &|x| told(OPACITY * x))?;
        lossy(out, pixels, settings, threads, cancel, &|x| told(OPACITY + (1.0 - OPACITY) * x))?
    } else {
        lossy(out, pixels, settings, threads, cancel, told)?
    };
    let after = tail(w, h, &tags, &mut |_| Ok(())).map_err(Stop::Io)?;
    let all = chunk + 8 + size + size % 2 + after;
    // (Neither can happen under WebP's 16,383 px a side.)
    let (Ok(size), Ok(all)) = (u32::try_from(size), u32::try_from(all - 8)) else {
        return Err(gave_up(settings.lossless, 0));
    };
    let mut finish = || {
        out.seek(SeekFrom::Start(chunk + 8 + size as u64))?;
        out.write_all(&[0][..size as usize % 2])?;
        tail(w, h, &tags, &mut |part| out.write_all(part))?;
        for (at, n) in [(4, all), (chunk + 4, size)] {
            out.seek(SeekFrom::Start(at))?;
            out.write_all(&n.to_le_bytes())?;
        }
        Ok(())
    };
    finish().map_err(Stop::Io)?;
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    Ok(())
}

/// The chunks of one frame of an animation (`anim`), on this thread: `pixels` in
/// colours alone, or with the opacity too.
pub(super) fn frame(pixels: &dyn Source, settings: Settings, cancel: &AtomicI32) -> Result<Vec<u8>, Stop> {
    ready()?;
    let mut out = crate::room::Written::default();
    let mut chunk = 0;
    let size = if settings.lossless {
        lossless(&mut out, pixels, settings, 1, cancel, &|_| ())?
    } else {
        if pixels.shape().channels == 4 {
            chunk = opacity(&mut out, pixels, settings, 1, cancel, &|_| ())? as usize;
        }
        lossy(&mut out, pixels, settings, 1, cancel, &|_| ())?
    };
    let (mut made, end) = (out.bytes, chunk + 8 + (size as usize).next_multiple_of(2));
    made.try_reserve(end.saturating_sub(made.len())).map_err(|_| no_memory())?;
    made.resize(end, 0);
    made[chunk + 4..chunk + 8].copy_from_slice(&(size as u32).to_le_bytes());
    Ok(made)
}

/// The file's start, up to the profile; `more`: other flags than these tell.
pub(super) fn head(w: u32, h: u32, more: u8, tags: &Tags) -> Result<Vec<u8>, Stop> {
    let mut head = Vec::new();
    head.try_reserve_exact(64 + tags.icc.map_or(0, <[u8]>::len)).map_err(|_| no_memory())?;
    head.extend_from_slice(b"RIFF\0\0\0\0WEBPVP8X\x0A\0\0\0");
    let has = |it: bool, flag: u8| if it { flag } else { 0 };
    head.extend_from_slice(&[0x08 | more | has(tags.icc.is_some(), 0x20) | has(tags.meta.xmp.is_some(), 0x04), 0, 0, 0]);
    head.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    head.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    if let Some(icc) = tags.icc {
        head.extend_from_slice(b"ICCP");
        head.extend_from_slice(&(icc.len() as u32).to_le_bytes());
        head.extend_from_slice(icc);
        head.resize(head.len().next_multiple_of(2), 0);
    }
    Ok(head)
}

/// `put` gets the chunks that stand last in the file, in pieces: how long they are.
pub(super) fn tail(w: u32, h: u32, tags: &Tags, put: &mut dyn FnMut(&[u8]) -> std::io::Result<()>) -> std::io::Result<u64> {
    let own = [&b"Exif\0\0"[..], &exif(w, h, tags.ppi)].concat();
    let mut long = 0;
    for (head, block, fill) in wrap::webp(tags.meta.exif.as_deref().unwrap_or(&own), tags.meta.xmp.as_deref()) {
        long += (head.len() + block.len() + fill.len()) as u64;
        [&head, block, fill].into_iter().try_for_each(&mut *put)?;
    }
    Ok(long)
}

/// libwebp knows whom to ask for memory, and there is some.
fn ready() -> Result<(), Stop> {
    static ROOM: Once = Once::new();
    // SAFETY: only sets whom to ask.
    ROOM.call_once(|| unsafe { dfv_webp_set_room(Some(jxl::has_room)) });
    if jxl::leaves_room(0) { Ok(()) } else { Err(no_memory()) }
}

/// A piece of memory that several threads write to, each its own part.
#[derive(Clone, Copy)]
pub(super) struct Shared<T>(pub(super) *mut T);
// SAFETY: a pointer; whoever writes through it says why that is sound.
unsafe impl<T> Send for Shared<T> {}
unsafe impl<T> Sync for Shared<T> {}

impl<T> Shared<T> {
    /// # Safety
    /// `at` must lie inside the memory.
    pub(super) unsafe fn at(&self, at: usize) -> *mut T {
        // SAFETY: the caller's.
        unsafe { self.0.add(at) }
    }
}

/// Numbers for the threads at work: whoever holds one is the only one.
pub(super) struct Numbers(Mutex<Vec<usize>>);

impl Numbers {
    pub(super) fn new(n: usize) -> Numbers {
        Numbers(Mutex::new((0..n).rev().collect()))
    }

    /// `f` with a number of its own. (There are as many as threads.)
    pub(super) fn with<T>(&self, f: impl FnOnce(usize) -> T) -> T {
        let lock = || self.0.lock().unwrap_or_else(|p| p.into_inner());
        let n = lock().pop().unwrap_or_else(|| unreachable!("more threads than numbers"));
        let r = f(n);
        lock().push(n);
        r
    }
}

// ---- with loss -----------------------------------------------------------------------------

/// Macroblocks a side in pixels, and what the levels of one take.
const MB: usize = 16;
const LEVELS: usize = 400;

/// `webp_shim.c`'s encoder, let go with it.
struct Frame(*mut c_void);
// SAFETY: its functions say which of them may run side by side.
unsafe impl Sync for Frame {}
unsafe impl Send for Frame {}

impl Frame {
    /// (So that a closure holds the encoder, not its bare address.)
    fn at(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: made by dfv_webp_open, and nothing uses it any more.
        unsafe { dfv_webp_close(self.0) }
    }
}

/// Blocks of rows of macroblocks, `rows` each, for `threads` threads; of at
/// most about `most` macroblocks.
fn blocks(mb_w: usize, mb_h: usize, threads: usize, most: usize) -> (usize, usize) {
    let rows = (mb_h / (threads * 4)).min(most / mb_w).clamp(1, 16);
    (rows, mb_h.div_ceil(rows))
}

/// The threads a picture with loss is encoded on at most: a row of macroblocks
/// waits for the one above it. On 12, 20 and 28 an 18 MP photo took 146, 131
/// and 126 ms, and 0.77, 1.05 and 1.19 s of CPU; one of 78 MP 460, 444 and
/// 522 ms, and 4.1, 4.9 and 5.4 s (2026-12-22, medians on a busy PC).
const MOST: usize = 12;

/// How far the picture is after the first and the second of the three stages:
/// what they take of an 18 MP photo's time on 8 threads.
const STAGES: (f64, f64) = (0.25, 0.9);

/// The `VP8 ` chunk after its header; returns its size.
fn lossy(out: &mut dyn Out, pixels: &dyn Source, settings: Settings, threads: usize, cancel: &AtomicI32, told: Told) -> Result<u64, Stop> {
    let (w, h) = (pixels.width() as usize, pixels.height() as usize);
    let (mb_w, mb_h) = (w.div_ceil(MB), h.div_ceil(MB));
    // (A small picture isn't worth waking threads for.)
    let threads = threads.min(MOST).clamp(1, 1 + mb_w * mb_h / 1024).min(mb_h);
    let half = w.div_ceil(2);
    let (luma, chroma) = (w * h, half * h.div_ceil(2));
    let mut yuv: Vec<u8> = room(luma + 2 * chroma).ok_or_else(no_memory)?;
    let mut levels: Vec<i16> = room(mb_w * mb_h * LEVELS).ok_or_else(no_memory)?;
    let planes = Shared(yuv.as_mut_ptr());
    let mut error = 0;
    // SAFETY: the planes and the levels have the sizes asked for, and outlive
    // the encoder, but for the planes (see below).
    let frame = Frame(unsafe {
        let p = planes.0;
        let (u, v) = (p.add(luma), p.add(luma + chroma));
        let (q, m) = (settings.quality, settings.method);
        dfv_webp_open(w as c_int, h as c_int, q, m, p, u, v, w as c_int, half as c_int, levels.as_mut_ptr(), threads as c_int + 1, &mut error)
    });
    if frame.at().is_null() {
        return Err(gave_up(false, error));
    }

    // 1. A block's first row of macroblocks is analysed with the row of
    // pixels above it: by whichever of the two blocks is the later.
    let (rows, n) = blocks(mb_w, mb_h, threads, usize::MAX);
    let numbers = Numbers::new(threads);
    let met: Vec<AtomicBool> = (0..=n).map(|k| AtomicBool::new(k == 0 || k == n)).collect();
    let in_block = |k: usize| (k * rows * MB, ((k + 1) * rows * MB).min(h));
    let ready = |k: usize| pixels.ready(in_block(k).0 as u32, in_block(k).1 as u32);
    pixels.pass(&mut (0..n).map(|k| (in_block(k).0 as u32, in_block(k).1 as u32)));
    let analyse = |k: usize| {
        let (y0, y1) = in_block(k);
        pixels.need(y0 as u32, y1 as u32)?;
        let rgb = pixels.rows(y0 as u32, y1 as u32);
        numbers.with(|me| {
            let row = |r: usize| {
                if r < mb_h {
                    // SAFETY: the pixels of this row and the one above are
                    // there; no other thread has this number.
                    unsafe { dfv_webp_analyse(frame.at(), me as c_int, r as c_int) }
                }
            };
            // SAFETY: the block's own rows of the three planes, whole pairs of
            // rows but for the picture's last.
            let done = unsafe {
                let (y, uv) = (planes.at(y0 * w), luma + y0 / 2 * half);
                let (u, v) = (planes.at(uv), planes.at(uv + chroma));
                let step = pixels.shape().channels as c_int;
                dfv_webp_yuv(rgb.as_ptr(), step, pixels.stride(), w as c_int, (y1 - y0) as c_int, y, u, v, w as c_int, half as c_int)
            };
            pixels.read(y0 as u32, y1 as u32);
            if done == 0 {
                return Ok(false);
            }
            (k * rows + 1..((k + 1) * rows).min(mb_h)).for_each(row);
            for edge in [k, k + 1] {
                if met[edge].swap(true, Ordering::AcqRel) {
                    row(edge * rows);
                }
            }
            Ok(true)
        })
    };
    in_order_when(n, threads * 2, threads, cancel, &ready, &|| pixels.wait(), analyse, |k, ok| {
        told(STAGES.0 * (k + 1) as f64 / n as f64);
        if ok { Ok(()) } else { Err(no_memory()) }
    })?;
    // SAFETY: every row is analysed.
    unsafe { dfv_webp_segments(frame.at()) };

    // 2.
    let rows_told = |x: f64| told(STAGES.0 + (STAGES.1 - STAGES.0) * x);
    if !wave(&frame, mb_w, mb_h, threads, cancel, &rows_told) {
        return Err(if is_cancelled(cancel) { Stop::Cancelled } else { no_memory() });
    }
    // SAFETY: every row is added up.
    unsafe { dfv_webp_settle(frame.at()) };
    // (Nothing reads them any more.)
    drop(yuv);

    // 3. Task 0 is the header, k + 1 the block k. (Of noise, 2048 macroblocks
    // are a megabyte, and a thread has two of these under way.)
    let (rows, n) = blocks(mb_w, mb_h, threads, 2048);
    enum Done {
        Header(Shared<u8>, usize, c_int),
        Rows(Part),
    }
    let code = |me: usize, k: usize, range: u32| {
        let (y0, y1) = (k * rows, ((k + 1) * rows).min(mb_h));
        let mut part = Part { begins: range, ends: 0, buf: null_mut(), doubled: 0 };
        // SAFETY: all rows are chosen and settled; no other thread has `me`.
        part.ends =
            unsafe { dfv_webp_code(frame.at(), me as c_int, y0 as c_int, y1 as c_int, &mut part.begins, &mut part.buf, &mut part.doubled) };
        part
    };
    let work = |task: usize| {
        if task == 0 {
            let (mut head, mut size) = (std::ptr::null(), 0);
            // SAFETY: once, after the symbols are settled; only reads what the
            // coding reads. The bytes are the encoder's, which outlives this.
            let error = unsafe { dfv_webp_head(frame.at(), &mut head, &mut size) };
            return Ok(Done::Header(Shared(head as *mut u8), size, error));
        }
        Ok(Done::Rows(numbers.with(|me| code(me, task - 1, 0))))
    };
    let mut joined = Joined::default();
    let mut written = 0;
    in_order_when(n + 1, threads * 2, threads, cancel, &|_| true, &|| Ok(()), work, |task, done| {
        let mut part = match done {
            Done::Header(head, size, error) => {
                if error != 0 || size < 20 {
                    return Err(gave_up(false, error));
                }
                // SAFETY: `size` bytes of the encoder's, which is still there.
                let head = unsafe { std::slice::from_raw_parts(head.0, size) };
                written = size as u64 - 20;
                // (Without RIFF's own header; and the size comes last.)
                return out.write_all(&head[12..]).map_err(Stop::Io);
            }
            Done::Rows(part) => part,
        };
        if part.ends != 0 && part.begins != joined.range {
            part = code(threads, task - 1, joined.range);
        }
        if part.ends == 0 {
            return Err(no_memory());
        }
        let bytes = joined.add(&part).ok_or_else(no_memory)?;
        written += bytes.len() as u64;
        told(STAGES.1 + (1.0 - STAGES.1) * task as f64 / n as f64);
        out.write_all(bytes).map_err(Stop::Io)
    })?;
    let last = joined.end().ok_or_else(no_memory)?;
    out.write_all(last).map_err(Stop::Io)?;
    written += last.len() as u64;
    // (libwebp counts the byte that makes the size even with the frame.)
    out.write_all(&[0][..(written % 2) as usize]).map_err(Stop::Io)?;
    drop(levels);
    Ok(written.next_multiple_of(2))
}

/// The modes and levels of all rows, and their count. False when cancelled,
/// or without memory.
fn wave(frame: &Frame, mb_w: usize, mb_h: usize, threads: usize, cancel: &AtomicI32, told: Told) -> bool {
    /// Macroblocks between two looks at the row above.
    const STEP: usize = 8;
    // How many of each row's macroblocks are done; `mb_w + 1`: counted too.
    let done: Vec<AtomicUsize> = (0..mb_h).map(|_| AtomicUsize::new(0)).collect();
    let next = AtomicUsize::new(0);
    let rows = Meter::new(told, mb_h as u64);
    let stop = AtomicBool::new(false);
    let stopped = || {
        if is_cancelled(cancel) {
            stop.store(true, Ordering::Relaxed);
        }
        stop.load(Ordering::Relaxed)
    };
    // How many rows' counts are added up, in order, by one thread at a time.
    let (added, adding) = (AtomicUsize::new(0), Mutex::new(()));
    let add_up = |_one: &MutexGuard<()>| loop {
        let at = added.load(Ordering::Relaxed);
        if at >= mb_h || done[at].load(Ordering::Acquire) <= mb_w {
            break;
        }
        // SAFETY: the row is counted, and those above are added up.
        unsafe { dfv_webp_tally(frame.at(), at as c_int) };
        added.store(at + 1, Ordering::Release);
    };
    work::spread(threads, threads, |me| loop {
        let row = next.fetch_add(1, Ordering::Relaxed);
        if row >= mb_h || stopped() {
            break;
        }
        // (Until they are added up, the counts of noise take as much as the
        // picture. Where a thread is held up at that, or before, the others
        // could be through with all rows; the lowest one never waits here.)
        while row >= added.load(Ordering::Acquire) + 2 * threads {
            if stopped() {
                return;
            }
            std::thread::yield_now();
            if let Ok(one) = adding.try_lock() {
                add_up(&one);
            }
        }
        for x0 in (0..mb_w).step_by(STEP) {
            let x1 = (x0 + STEP).min(mb_w);
            let mut looks = 0u32;
            while row > 0 && done[row - 1].load(Ordering::Acquire) < (x1 + 1).min(mb_w) {
                if stopped() {
                    return;
                }
                looks += 1;
                if looks < 64 {
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
            }
            if stopped() {
                return;
            }
            // SAFETY: the row above is done as far as this reads it, and no
            // other thread has this row or this number.
            unsafe { dfv_webp_choose(frame.at(), me as c_int, row as c_int, x0 as c_int, x1 as c_int) };
            done[row].store(x1, Ordering::Release);
        }
        // SAFETY: this row and the one above are chosen.
        if unsafe { dfv_webp_count(frame.at(), me as c_int, row as c_int) } == 0 {
            stop.store(true, Ordering::Relaxed);
            return;
        }
        done[row].store(mb_w + 1, Ordering::Release);
        rows.add(1);
        if let Ok(one) = adding.try_lock() {
            add_up(&one);
        }
    });
    if stop.load(Ordering::Relaxed) {
        return false;
    }
    // (What a thread left because another was at it.)
    add_up(&adding.lock().unwrap_or_else(|p| p.into_inner()));
    true
}

/// The symbols of a block of rows: a number of 8 + `doubled` bits, from the
/// top of `buf`; and the coder's range before and after. `ends` 0: no memory.
struct Part {
    begins: u32,
    ends: u32,
    buf: *mut u8,
    doubled: u64,
}
// SAFETY: memory of its own.
unsafe impl Send for Part {}

impl Part {
    fn bytes(&self) -> &[u8] {
        if self.buf.is_null() {
            return &[];
        }
        // SAFETY: as dfv_webp_code leaves it.
        unsafe { std::slice::from_raw_parts(self.buf, (self.doubled as usize + 8).div_ceil(8)) }
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        // SAFETY: the shim's own memory, or null.
        unsafe { dfv_webp_free(self.buf.cast()) }
    }
}

/// The parts added up into libwebp's one arithmetic-coded number.
struct Joined {
    /// The range after the last part: the next must begin with it.
    range: u32,
    /// The bits before the next part.
    at: u64,
    /// The number's bytes that may still change; what was handed out is
    /// taken off at the next call.
    bytes: Vec<u8>,
    /// How many of them are handed out, and how many before them.
    out: usize,
    before: u64,
}

impl Default for Joined {
    fn default() -> Joined {
        Joined { range: 255, at: 0, bytes: Vec::new(), out: 0, before: 0 }
    }
}

impl Joined {
    /// Adds the next part; returns the bytes that are certain with it.
    fn add(&mut self, part: &Part) -> Option<&[u8]> {
        self.bytes.drain(..self.out);
        self.before += self.out as u64;
        let (from, shift) = ((self.at / 8 - self.before) as usize, self.at % 8);
        let new = part.bytes();
        let size = from + new.len() + 1;
        self.bytes.try_reserve(size.saturating_sub(self.bytes.len())).ok()?;
        self.bytes.resize(size.max(self.bytes.len()), 0);
        // What is there already ends within the part's first two bytes.
        let mut left = 0u8;
        for (i, &b) in new.iter().chain(&[0]).enumerate() {
            let v = ((left as u16) << 8 | b as u16) >> shift;
            left = b;
            let (sum, over) = self.bytes[from + i].overflowing_add(v as u8);
            self.bytes[from + i] = sum;
            if over {
                self.carry(from + i);
            }
        }
        self.at += part.doubled;
        self.range = part.ends;
        // The next part can still carry into the bytes before it: through
        // any that are 255, into the one before those.
        let sure = (self.at / 8 - self.before) as usize;
        let last = self.bytes[..sure].iter().rposition(|&b| b != 255).unwrap_or(0);
        self.out = last;
        Some(&self.bytes[..last])
    }

    /// One more in the byte before `at`.
    fn carry(&mut self, at: usize) {
        for b in self.bytes[..at].iter_mut().rev() {
            *b = b.wrapping_add(1);
            if *b != 0 {
                break;
            }
        }
    }

    /// The number's last bytes, as VP8BitWriterFinish ends it: some zeroes
    /// with even odds, and no 255 at the end.
    fn end(&mut self) -> Option<&[u8]> {
        self.bytes.drain(..self.out);
        self.before += self.out as u64;
        let bits = if self.at == 0 { 17 } else { 16 - (self.at - 1) % 8 };
        let mut range = self.range;
        for _ in 0..bits {
            range = 1 + ((range - 1) >> 1);
            while range < 128 {
                range <<= 1;
                self.at += 1;
            }
        }
        let size = ((self.at - 1) / 8 + 1 - self.before) as usize;
        self.bytes.try_reserve(size.saturating_sub(self.bytes.len())).ok()?;
        self.bytes.resize(size, 0);
        while self.bytes.last() == Some(&255) {
            self.bytes.pop();
        }
        self.out = self.bytes.len();
        Some(&self.bytes)
    }
}

// ---- without loss --------------------------------------------------------------------------

/// Where libwebp writes, and whom it asks whether to go on.
struct Sink<'a> {
    out: &'a mut dyn Out,
    /// How much came, RIFF's header with it; and the chunk's size, as its
    /// own header says it.
    size: u64,
    chunk: u32,
    error: Option<std::io::Error>,
    cancel: &'a AtomicI32,
    told: Told<'a>,
}

unsafe extern "C" fn sink(data: *const u8, size: usize, picture: *const Picture) -> c_int {
    // SAFETY: the `Sink` of the encode under way, used by this thread alone;
    // `size` bytes of libwebp's.
    let (sink, data) = unsafe { (&mut *(dfv_webp_user(picture) as *mut Sink), if size == 0 { &[] } else { std::slice::from_raw_parts(data, size) }) };
    let mut data = data;
    if sink.size == 0 {
        // (Both headers and the frame's first bytes come at once.)
        let Some((header, _)) = data.split_first_chunk::<20>() else { return 0 };
        sink.chunk = u32::from_le_bytes([header[16], header[17], header[18], header[19]]);
        data = &data[12..];
    }
    sink.size += size as u64;
    // (All of it comes at once: a slow disk isn't waited for.)
    for part in data.chunks(1 << 22) {
        if is_cancelled(sink.cancel) {
            return 0;
        }
        if let Err(e) = sink.out.write_all(part) {
            sink.error = Some(e);
            return 0;
        }
    }
    1
}

unsafe extern "C" fn go_on(percent: c_int, picture: *const Picture) -> c_int {

    // SAFETY: as `sink`.
    let sink = unsafe { &*(dfv_webp_user(picture) as *const Sink) };
    // (0 when it only asks.)
    if percent > 0 {
        let k = PERCENTS.partition_point(|p| p.0 <= percent).clamp(1, PERCENTS.len() - 1);
        let ((p0, x0), (p1, x1)) = (PERCENTS[k - 1], PERCENTS[k]);
        (sink.told)(x0 + (x1 - x0) * ((percent - p0) as f64 / (p1 - p0) as f64).min(1.0));
    }
    !is_cancelled(sink.cancel) as c_int
}

/// How far a photo is at libwebp's percents, which count its steps alike: of an
/// 18 MP one's time, between that on 8 threads and on one. They are predictors,
/// colours, what is said again and where, histograms, bits. (A picture of few
/// colours has other steps, and its bar isn't as even.)
const PERCENTS: [(c_int, f64); 9] = [(2, 0.02), (18, 0.24), (34, 0.25), (66, 0.4), (72, 0.64), (78, 0.76), (85, 0.93), (99, 0.99), (100, 1.0)];

/// `work(arg, i)` for `i` in `0..n`.
unsafe extern "C" fn spread(threads: c_int, work: unsafe extern "C" fn(*mut c_void, c_int), arg: *mut c_void, n: c_int) {
    let arg = Shared(arg as *mut u8);

    let go = |i: usize| {
        // SAFETY: the shim's own function and what it takes; `i` differ.
        unsafe { work(arg.at(0).cast(), i as c_int) }
    };
    work::spread(n.max(0) as usize, threads.max(1) as usize, go);
}

/// The `VP8L` chunk after its header; returns its size.
fn lossless(out: &mut dyn Out, pixels: &dyn Source, settings: Settings, threads: usize, cancel: &AtomicI32, told: Told) -> Result<u64, Stop> {
    let (w, h) = (pixels.width() as usize, pixels.height() as usize);
    let mut argb: Vec<u32> = room(w * h).ok_or_else(no_memory)?;
    let packed = Shared(argb.as_mut_ptr());
    const ROWS: usize = 64;
    let rows = |k: usize| (k * ROWS, ((k + 1) * ROWS).min(h));
    let n = h.div_ceil(ROWS);
    let threads = threads.clamp(1, 1 + w * h / (1 << 20));
    pixels.pass(&mut (0..n).map(|k| (rows(k).0 as u32, rows(k).1 as u32)));
    let pack = |k: usize| {
        let (y0, y1) = rows(k);
        pixels.need(y0 as u32, y1 as u32)?;
        let rgb = pixels.rows(y0 as u32, y1 as u32);
        if pixels.shape().channels == 4 {
            for (y, row) in (y0..y1).zip(rgb.chunks(pixels.stride())) {
                // SAFETY: the block's own rows.
                let to = unsafe { std::slice::from_raw_parts_mut(packed.at(y * w), w) };
                for (to, p) in to.iter_mut().zip(row.chunks_exact(4)) {
                    *to = u32::from_be_bytes([p[3], p[0], p[1], p[2]]);
                }
            }
        } else {
            // SAFETY: the block's own rows.
            unsafe { dfv_webp_argb(rgb.as_ptr(), pixels.stride(), w as c_int, (y1 - y0) as c_int, packed.at(y0 * w)) };
        }
        pixels.read(y0 as u32, y1 as u32);
        Ok(())
    };
    let ready = |k: usize| pixels.ready(rows(k).0 as u32, rows(k).1 as u32);
    in_order_when(n, threads * 2, threads, cancel, &ready, &|| pixels.wait(), pack, |k, ()| {
        told(PERCENTS[0].1 * (k + 1) as f64 / n as f64);
        Ok(())
    })?;
    let mut to = Sink { out, size: 0, chunk: 0, error: None, cancel, told };
    // SAFETY: `w` x `h` pixels, and a `Sink` that is there until this returns.
    let error = unsafe {
        let (user, cover) = (&raw mut to as *mut c_void, pixels.shape().channels == 4);
        dfv_webp_lossless(argb.as_mut_ptr(), w as c_int, h as c_int, cover as c_int, settings.quality, settings.method, sink, go_on, user, spread, threads as c_int)
    };
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    if let Some(e) = to.error {
        return Err(Stop::Io(e));
    }
    let size = to.chunk as u64;
    if error != 0 || size == 0 || to.size != 20 + size.next_multiple_of(2) {
        return Err(gave_up(true, error));
    }
    Ok(size)
}

/// What of a save with loss its opacity takes.
const OPACITY: f64 = 0.5;

/// The `ALPH` chunk of a picture with loss, whose opacity has none; returns its
/// size with its header.
fn opacity(out: &mut dyn Out, pixels: &dyn Source, settings: Settings, threads: usize, cancel: &AtomicI32, told: Told) -> Result<u64, Stop> {
    let (w, h) = (pixels.width() as usize, pixels.height() as usize);
    let threads = threads.clamp(1, 1 + w * h / (1 << 18));
    let mut plane: Vec<u8> = room(w * h).ok_or_else(no_memory)?;
    let rows = Shared(plane.as_mut_ptr());
    work::spread(h, threads, |y| {
        let row = pixels.rows(y as u32, y as u32 + 1);
        // SAFETY: each row once.
        let to = unsafe { std::slice::from_raw_parts_mut(rows.at(y * w), w) };
        to.iter_mut().zip(row.chunks_exact(4)).for_each(|(to, p)| *to = p[3]);
    });
    let mut argb: Vec<u32> = room(w * h).ok_or_else(no_memory)?;
    let mut to = Sink { out, size: 0, chunk: 0, error: None, cancel, told };
    let (mut filter, mut packed, mut size) = (0, null_mut(), 0);
    // SAFETY: both have `w` x `h`, and the `Sink` is there until this returns.
    let error = unsafe {
        let (user, m) = (&raw mut to as *mut c_void, settings.method);
        let (a, argb) = (plane.as_mut_ptr(), argb.as_mut_ptr());
        dfv_webp_alpha(a, argb, w as c_int, h as c_int, m, go_on, user, spread, threads as c_int, &mut filter, &mut packed, &mut size)
    };
    // (Lets go of it.)
    let packed = Part { begins: 0, ends: 0, buf: packed, doubled: 0 };
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    if error != 0 {
        return Err(gave_up(false, error));
    }
    let (packing, data) = if size < plane.len() {
        // SAFETY: as it was given.
        (1, unsafe { std::slice::from_raw_parts(packed.buf, size) })
    } else {
        (0, &plane[..])
    };
    let head = (1 + data.len() as u32).to_le_bytes();
    for part in [b"ALPH", &head[..], &[packing | (filter as u8) << 2], data, &[0][..(1 + data.len()) % 2]] {
        out.write_all(part).map_err(Stop::Io)?;
    }
    Ok(8 + (1 + data.len() as u64).next_multiple_of(2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Error as IoError, Seek, Write};

    /// A disk with room for `left` more bytes.
    struct Full(Cursor<Vec<u8>>, usize);

    impl Write for Full {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.1 = self.1.checked_sub(b.len()).ok_or_else(|| IoError::from(std::io::ErrorKind::StorageFull))?;
            self.0.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Full {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn a_full_disk_is_said() {
        let (w, h) = (900, 700);
        let px: Vec<u8> = (0..w * h * 3).map(|i| ((i / 3 % w) / 5 + (i * i) % 23) as u8).collect();
        let view = View { data: &px, stride: w * 3, w: w as u32, h: h as u32 };
        let never = AtomicI32::new(0);
        let meta = Meta { xmp: Some(b"<a/>\n".to_vec()), ..Meta::NONE };
        let tags = Tags { icc: None, ppi: 96.0, meta: &meta };
        for lossless in [false, true] {
            let settings = Settings::new(90, lossless);
            let mut whole = Cursor::new(Vec::new());
            encode(&mut whole, &view, settings, tags, 4, &never, &|_| ()).unwrap_or_else(|_| panic!("{settings:?}"));
            let size = whole.into_inner().len();
            for room in [0, 1, 40, size / 2, size - 1] {
                match encode(&mut Full(Cursor::new(Vec::new()), room), &view, settings, tags, 4, &never, &|_| ()) {
                    Err(Stop::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::StorageFull),
                    _ => panic!("{settings:?}: a disk with {room} bytes held {size}"),
                }
            }
        }
    }

    #[test]
    fn settings_are_python_s() {
        assert_eq!(Settings::new(90, false), Settings { lossless: false, quality: 92.0, method: 2, refuse: false });
        assert_eq!(Settings::new(400, true), Settings { lossless: true, quality: 0.0, method: 2, refuse: false });
    }

    /// The carry of a later part runs through bytes of 255, and none of
    /// those is handed out before it is certain.
    #[test]
    fn parts_are_added_as_numbers() {
        // SAFETY: the shim's own allocator, which `Part` gives it back to.
        let part = |bytes: &[u8], doubled: u64| unsafe {
            let mut p = Part { begins: 255, ends: 255, buf: null_mut(), doubled };
            let buf = dfv_webp_malloc(bytes.len()) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, bytes.len());
            p.buf = buf;
            p
        };
        let mut j = Joined::default();
        assert_eq!(j.add(&part(&[1, 255, 255, 255, 7], 32)), Some(&[1u8, 255, 255][..0]));
        // 32 bits on: the 7 and this 250 make 257.
        assert_eq!(j.add(&part(&[250, 3, 9], 16)), Some(&[2u8, 0, 0, 0, 1][..]));
    }
}
