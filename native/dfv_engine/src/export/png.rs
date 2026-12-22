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

use dfv_core::api::{self, CoreError, PngPixels, PngWritten};

use crate::error::{Error, ErrorKind};
use crate::export::formats::PNG_EFFORT;
use crate::export::geometry::View;
use crate::export::target;
use crate::export::{CoreWhat, NotYet, Refusal};
use crate::rich::{Picture, Samples};

/// `dfv_png_write`'s filter argument for the app's files (5: the best of
/// each row's filters).
const FILTER: i32 = 5;
/// Codec 0: zlib where it pays, Huffman alone where it doesn't.
const CODEC: i32 = 0;

/// What Python makes of a writer's refusal. `ERR_IO` is native.py's
/// `OSError("The PNG file could not be written: ...")`; `ERR_MEMORY` is the
/// MemoryError after which `write_png` falls back to its own Python writer,
/// which native doesn't have (A.3 row 4); any other code is native.py's
/// ValueError with dfv_core's words.
fn refusal(e: CoreError, cancel: &AtomicI32) -> Refusal {
    if e.code == dfv_core::CANCELLED || cancel.load(std::sync::atomic::Ordering::Acquire) != 0 {
        return Refusal::Cancelled;
    }
    match e.code {
        dfv_core::ERR_IO => Refusal::Words(Error::new(
            ErrorKind::Os,
            format!("The PNG file could not be written: {}", e.message),
        )),
        dfv_core::ERR_MEMORY => Refusal::NotYet(NotYet::Core { what: CoreWhat::PngWriter, words: e.message }),
        _ => Refusal::Words(Error::value(e.message)),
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
    let icc = icc.filter(|p| !p.is_empty());
    finished(part, cancel, |sink| {
        api::png_write(
            sink,
            pixels.data,
            pixels.stride,
            pixels.w,
            pixels.h,
            icc,
            ppi,
            FILTER,
            CODEC,
            PNG_EFFORT as i32,
            0,
            pool_threads(threads),
            cancel,
        )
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
    picture.check("PNG", area).map_err(Refusal::Words)?;
    let [x, y, w, h] = area;
    let row = picture.width as usize * picture.channels();
    let start = y as usize * row + x as usize * picture.channels();
    let pixels = match (&picture.samples, picture.alpha) {
        (Samples::U8(s), false) => {
            return write(part, &View { data: &s[start..], stride: row, w, h }, icc, ppi, threads, cancel);
        }
        (Samples::U8(s), true) => PngPixels::Rgba8(&s[start..]),
        (Samples::U16(s), false) => PngPixels::Rgb16(&s[start..]),
        (Samples::U16(s), true) => PngPixels::Rgba16(&s[start..]),
        (Samples::F32(_), _) => return Err(Refusal::Words(Error::internal("PNG: a float picture"))),
    };
    let icc = icc.filter(|p| !p.is_empty());
    finished(part, cancel, |sink| {
        api::png_write_rich(sink, pixels, row, w, h, icc, ppi, FILTER, CODEC, PNG_EFFORT as i32, 0, pool_threads(threads), cancel)
    })
}

fn pool_threads(threads: usize) -> i32 {
    threads.clamp(1, i32::MAX as usize) as i32
}

/// The file, with the short pieces at its start and its end gathered, so that
/// each is not a call of its own; the slabs go straight through. In place: a
/// `BufWriter` whose memory is refused ends the program and leaves the file.
struct Sink {
    file: File,
    held: [u8; 4 << 10],
    n: usize,
}

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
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
    cancel: &AtomicI32,
    write: impl FnOnce(&mut dyn Write) -> Result<PngWritten, CoreError>,
) -> Result<u64, Refusal> {
    // A stop asked for before the call: dfv_png_write makes no file at all.
    if cancel.load(std::sync::atomic::Ordering::Acquire) != 0 {
        return Err(Refusal::Cancelled);
    }
    let file = match File::create(part) {
        Ok(f) => f,
        Err(e) => {
            // dfv_png_write's own words for a file it can't make: "{path}: {error}".
            let words = format!("{}: {e}", part.to_string_lossy());
            return Err(refusal(CoreError { code: dfv_core::ERR_IO, message: words }, cancel));
        }
    };
    let mut sink = Sink { file, held: [0; 4 << 10], n: 0 };
    let result = write(&mut sink);
    // The handle is closed before the file is removed or replaced.
    drop(sink);
    match result {
        Ok(done) => Ok(done.bytes),
        Err(e) => {
            target::remove(part);
            Err(refusal(e, cancel))
        }
    }
}
