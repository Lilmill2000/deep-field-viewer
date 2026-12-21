//! PNG (PHASE2_DESIGN §5.2): dfv_core's writer, called as `native.png_write`
//! calls `dfv_png_write` for the app's export (native.py:284-322;
//! formats.py:2004-2036): filter 5, codec 0 (auto), effort
//! `PNG_EFFORT` = 5, rows_per 0, `threads` = `max(1, threads)`. The same
//! in-crate encoder with the same options, so the file is Python's, byte
//! for byte, given the same pixels.
//!
//! The writer writes the `.part` file only. On any failure or cancel the
//! file is closed and then removed (`save_pixels`, imaging.py:2573-2580).

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::atomic::AtomicI32;

use dfv_core::api::{self, CoreError};

use crate::error::{Error, ErrorKind};
use crate::export::formats::PNG_EFFORT;
use crate::export::geometry::View;
use crate::export::target;
use crate::export::{CoreWhat, NotYet, Refusal};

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
    let threads = threads.clamp(1, i32::MAX as usize) as i32;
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
    let mut sink = BufWriter::with_capacity(1 << 20, file);
    let result = api::png_write(
        &mut sink,
        pixels.data,
        pixels.stride,
        pixels.w,
        pixels.h,
        icc.filter(|p| !p.is_empty()),
        ppi,
        FILTER,
        CODEC,
        PNG_EFFORT as i32,
        0,
        threads,
        cancel,
    );
    // The handle is closed before the file is removed or replaced.
    let closed = sink.into_inner().map(drop).map_err(|e| e.into_error());
    match (result, closed) {
        (Ok(done), Ok(())) => Ok(done.bytes),
        (Err(e), _) => {
            target::remove(part);
            Err(refusal(e, cancel))
        }
        (Ok(_), Err(e)) => {
            target::remove(part);
            Err(refusal(CoreError { code: dfv_core::ERR_IO, message: e.to_string() }, cancel))
        }
    }
}
