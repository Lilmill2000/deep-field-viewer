//! PNG (PHASE2_DESIGN §5.2): dfv_core's writer, called as `native.png_write`
//! calls `dfv_png_write` for the app's export (native.py:284-322;
//! formats.py:2004-2036): filter 5, codec 0 (auto), effort
//! `PNG_EFFORT` = 5, rows_per 0, `threads` = `max(1, threads)`. The same
//! in-crate encoder with the same options, so the file is Python's, byte
//! for byte, given the same pixels.
//!
//! `write_rich` is the same for the rich road (PHASE6_DESIGN 6.3): pictures
//! with transparency or 16 bits.
//!
//! The writer writes the `.part` file only. On any failure or cancel the
//! file is closed and then removed (`save_pixels`, imaging.py:2573-2580).

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::AtomicI32;

use dfv_core::api::{self, CoreError, PngPixels, PngWatch, PngWritten};

use crate::error::{Error, ErrorKind};
use crate::export::follow::Source;
use crate::export::formats::PNG_EFFORT;
use crate::export::geometry::View;
use crate::export::jpeg::Stop;
use crate::export::progress::{Meter, Told};
use crate::export::{target, Refusal};
use crate::messages;
use crate::rich::{Picture, Samples};

/// `dfv_png_write`'s filter argument for the app's files (5: the best of
/// each row's filters).
pub(super) const FILTER: i32 = 5;
/// Codec 0: zlib where it pays, Huffman alone where it doesn't.
pub(super) const CODEC: i32 = 0;

/// What Python makes of a writer's refusal. `ERR_IO` is native.py's
/// `OSError("The PNG file could not be written: ...")`; `ERR_MEMORY` is the
/// MemoryError after which `write_png` falls back to its own Python writer,
/// which native doesn't have; any other code is native.py's ValueError with
/// dfv_core's words.
pub(super) fn refusal(e: CoreError, cancel: &AtomicI32) -> Refusal {
    if e.code == dfv_core::CANCELLED || cancel.load(std::sync::atomic::Ordering::Acquire) != 0 {
        return Refusal::Cancelled;
    }
    match e.code {
        dfv_core::ERR_IO => Refusal::Words(Error::new(
            ErrorKind::Os,
            format!("The PNG file could not be written: {}", e.message),
        )),
        dfv_core::ERR_MEMORY => Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE)),
        _ => Refusal::Words(Error::value(e.message)),
    }
}

/// What a stop of the PNG writer comes to.
pub(super) fn refused(stop: Stop, cancel: &AtomicI32) -> Refusal {
    match stop {
        Stop::Core(e) => refusal(e, cancel),
        other => super::jpeg::refusal(other, cancel),
    }
}

/// The encoder's side of a `Source`.
struct Rows<'a> {
    pixels: &'a dyn Source,
    done: Meter<'a>,
}

impl PngWatch for Rows<'_> {
    fn need(&self, y0: usize, y1: usize) -> bool {
        self.pixels.need(y0 as u32, y1 as u32).is_ok()
    }
    fn read(&self, y0: usize, y1: usize) {
        // (With the row above, which the filters look at.)
        self.pixels.read(y0.saturating_sub(1) as u32, y1 as u32);
    }
    fn done(&self, bytes: usize) {
        self.done.add(bytes as u64);
    }
}

/// The same where every row is there, and stays.
struct Done<'a>(Meter<'a>);

impl PngWatch for Done<'_> {
    fn done(&self, bytes: usize) {
        self.0.add(bytes as u64);
    }
}

/// Write `pixels` as a PNG to `part` (a long path), with `icc` embedded (None:
/// the sRGB chunk) and `ppi` in pHYs. Returns the file's size.
pub fn write(
    part: &Path,
    pixels: &View,
    icc: Option<&[u8]>,
    ppi: f64,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<u64, Refusal> {
    write_from(part, pixels, icc, ppi, &[], threads, cancel, &|_| ()).map_err(|stop| refused(stop, cancel))
}

/// `write` from any source of rows that need not be waited for, with the chunks
/// `details` (`meta::wrap::png`). On any stop the part is closed and removed
/// before this returns.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_from(
    part: &Path,
    pixels: &dyn Source,
    icc: Option<&[u8]>,
    ppi: f64,
    details: &[u8],
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
) -> Result<u64, Stop> {
    let (w, h) = (pixels.width(), pixels.height());
    // The slabs, as dfv_core cuts them.
    let slab = api::png_rows_per(w);
    finished(part, details, cancel, |sink| {
        pixels.pass(&mut (0..h).step_by(slab as usize).map(|y| (y.saturating_sub(1), h.min(y + slab))));
        let rows = Rows { pixels, done: Meter::new(told, h as u64 * (w as u64 * 3 + 1)) };
        // SAFETY: a `Source`'s rows may be read where they are from `need` on, until `read`.
        unsafe {
            api::png_write_from(
                sink,
                pixels.first_row(),
                pixels.stride(),
                w,
                h,
                icc.filter(|p| !p.is_empty()),
                ppi,
                FILTER,
                CODEC,
                PNG_EFFORT as i32,
                slab,
                pool_threads(threads),
                Some(&rows),
                cancel,
            )
        }
    })
}

/// As `write`, for the part `area` (x, y, w, h) of a rich picture: RGB or RGBA
/// in 8 or 16 bits, sample for sample. (PNG has no float: the caller brings
/// such a picture to 16 bits first.)
pub fn write_rich(
    part: &Path,
    picture: &Picture,
    area: [u32; 4],
    icc: Option<&[u8]>,
    ppi: f64,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<u64, Refusal> {
    write_rich_told(part, picture, area, icc, ppi, &[], threads, cancel, &|_| ())
}

/// `write_rich` with the chunks `details` (`meta::wrap::png`).
#[allow(clippy::too_many_arguments)]
pub(super) fn write_rich_told(
    part: &Path,
    picture: &Picture,
    area: [u32; 4],
    icc: Option<&[u8]>,
    ppi: f64,
    details: &[u8],
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
) -> Result<u64, Refusal> {
    picture.check("PNG", area).map_err(Refusal::Words)?;
    let [x, y, w, h] = area;
    let row = picture.width as usize * picture.channels();
    let start = y as usize * row + x as usize * picture.channels();
    let pixels = match (&picture.samples, picture.alpha) {
        (Samples::U8(s), false) => {
            let view = View { data: &s[start..], stride: row, w, h };
            return write_from(part, &view, icc, ppi, details, threads, cancel, told).map_err(|stop| refused(stop, cancel));
        }
        (Samples::U8(s), true) => PngPixels::Rgba8(&s[start..]),
        (Samples::U16(s), false) => PngPixels::Rgb16(&s[start..]),
        (Samples::U16(s), true) => PngPixels::Rgba16(&s[start..]),
        (Samples::F32(_), _) => return Err(Refusal::Words(Error::internal("PNG: a float picture"))),
    };
    let icc = icc.filter(|p| !p.is_empty());
    let raw = h as u64 * (w as u64 * picture.channels() as u64 * picture.bits() as u64 / 8 + 1);
    let done = Done(Meter::new(told, raw));
    finished(part, details, cancel, |sink| {
        let (effort, threads) = (PNG_EFFORT as i32, pool_threads(threads));
        api::png_write_rich_watched(sink, pixels, row, w, h, icc, ppi, FILTER, CODEC, effort, 0, threads, Some(&done), cancel)
    })
    .map_err(|stop| refused(stop, cancel))
}

/// A frame of an animation (`anim`) as a PNG file in memory, made on this thread:
/// `picture` has 8 bits.
pub(super) fn in_memory(picture: &Picture, icc: Option<&[u8]>, ppi: f64, cancel: &AtomicI32) -> Result<Vec<u8>, Refusal> {
    let mut out = crate::room::Written::default();
    let Samples::U8(px) = &picture.samples else { return Err(Refusal::Words(Error::internal("PNG: a frame of 8 bits"))) };
    let (w, h, icc, effort) = (picture.width, picture.height, icc.filter(|p| !p.is_empty()), PNG_EFFORT as i32);
    if picture.alpha {
        api::png_write_rich(&mut out, PngPixels::Rgba8(px), w as usize * 4, w, h, icc, ppi, FILTER, CODEC, effort, 0, 1, cancel)
    } else {
        api::png_write(&mut out, px, w as usize * 3, w, h, icc, ppi, FILTER, CODEC, effort, 0, 1, cancel)
    }
    .map_err(|e| refusal(e, cancel))?;
    Ok(out.bytes)
}

fn pool_threads(threads: usize) -> i32 {
    threads.clamp(1, i32::MAX as usize) as i32
}

/// The file, with the short pieces at its start and its end gathered, so that
/// each is not a call of its own; the slabs go straight through. In place: a
/// `BufWriter` whose memory is refused ends the program and leaves the file.
struct Sink<'a> {
    file: File,
    held: [u8; 4 << 10],
    n: usize,
    /// Chunks to put in before the last one that comes before the pixels.
    details: &'a [u8],
}

impl Write for Sink<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // (dfv_core hands over each of those chunks by itself.)
        if !self.details.is_empty() && bytes.get(4..8) == Some(b"dfSL") {
            let details = std::mem::take(&mut self.details);
            self.write_all(details)?;
        }
        if bytes.len() > self.held.len() - self.n {
            self.flush()?;
        }
        if bytes.len() > self.held.len() {
            return self.file.write(bytes);
        }
        self.held[self.n..][..bytes.len()].copy_from_slice(bytes);
        self.n += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let n = std::mem::take(&mut self.n);
        self.file.write_all(&self.held[..n])
    }
}

/// The file `part`, written by `write` (which flushes it), and its size; gone
/// again if that fails.
fn finished(
    part: &Path,
    details: &[u8],
    cancel: &AtomicI32,
    write: impl FnOnce(&mut dyn Write) -> Result<PngWritten, CoreError>,
) -> Result<u64, Stop> {
    // A stop asked for before the call: dfv_png_write makes no file at all.
    if cancel.load(std::sync::atomic::Ordering::Acquire) != 0 {
        return Err(Stop::Cancelled);
    }
    let file = File::create(part).map_err(|e| {
        // dfv_png_write's own words for a file it can't make: "{path}: {error}".
        let words = format!("{}: {e}", part.to_string_lossy());
        let code = if crate::sys::no_memory(&e) { dfv_core::ERR_MEMORY } else { dfv_core::ERR_IO };
        Stop::Core(CoreError { code, message: words })
    })?;
    let mut sink = Sink { file, held: [0; 4 << 10], n: 0, details };
    let result = write(&mut sink);
    // The handle is closed before the file is removed or replaced.
    drop(sink);
    match result {
        Ok(done) => Ok(done.bytes + details.len() as u64),
        Err(e) => {
            target::remove(part);
            Err(Stop::Core(e))
        }
    }
}
