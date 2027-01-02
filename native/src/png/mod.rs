//! PNG, written and read back on every core.
//!
//! The writer cuts the picture into slabs of rows, filters and deflates each
//! on its own thread, and stores every slab as its own IDAT chunk; a private
//! `dfSL` chunk records the slab height. The file is an ordinary PNG to any
//! other program. The reader finds the slabs (scan) and decodes any one of
//! them on its own (read_slab), so the app can load them in parallel.

pub mod decode;
pub mod encode;
pub mod filter;
pub mod huff;
pub mod read;
pub mod scan;
pub mod zl;

#[cfg(test)]
mod tests;

use crate::pool::{Hooks, Progress};
use crate::{check_image, guard, Fail, CANCELLED, ERR_ARGS, ERR_DATA, ERR_INTERNAL, ERR_MEMORY, NOT_SLABBED, OK};
use std::ffi::{c_char, c_void, CStr};
use std::io::Write;
use std::sync::atomic::AtomicI32;

pub use scan::PngInfo;

/// Deletes the file it holds unless told the file was finished.
struct Unfinished(Option<String>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Write 8-bit RGB pixels as a PNG.
///
/// path      UTF-8 file name; NULL encodes without writing (for timing).
/// pixels    top-left pixel; rows are `pitch` bytes apart (so a crop of a bigger image works).
/// icc       ICC profile or NULL (then an sRGB chunk is written).
/// ppi       pixels per inch for pHYs; no chunk when it is not a number PNG can hold.
/// filter    0 None, 1 Sub, 2 Up, 3 Average, 4 Paeth, 5 adaptive per row, 6 adaptive (sampled).
///           1 writes files the first (Sub-only) reader accepts: dfSL version 1.
/// codec     0 auto (Huffman-only or zlib, chosen per slab), 1 Huffman-only, 2 zlib, 3 stored.
/// level     effort 1 (fastest) .. 9 (smallest) for the slabs zlib compresses; 0 = default (5).
///           Negative: plain zlib level -level with its default strategy (for comparisons).
/// rows_per  rows in a slab; 0 = the app's rule (a multiple of 128 rows, about 4 MB).
/// threads   most threads of the shared pool to use at once.
/// cancel    NULL, or an int the caller sets non-zero (from any thread) to stop.
/// progress  NULL, or a callback run on the calling thread after each slab, and every
///           20 ms or so while it waits; non-zero from it also stops the write.
/// bytes_out, lz_slabs_out   NULL, or receive the file size and how many slabs zlib took.
///
/// Returns 0, 1 when cancelled, or a negative error (see dfv_last_error):
/// -5 when the working memory could not be had (from 2.3; before, the
/// process ended). A file that was not finished is deleted.
///
/// # Safety
/// The pointers must be NULL where that is allowed, or valid for the sizes given.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_png_write(
    path: *const c_char,
    pixels: *const u8,
    pitch: isize,
    width: i32,
    height: i32,
    icc: *const u8,
    icc_len: usize,
    ppi: f64,
    filter: i32,
    codec: i32,
    level: i32,
    rows_per: i32,
    threads: i32,
    cancel: *const i32,
    progress: Option<Progress>,
    user: *mut c_void,
    bytes_out: *mut u64,
    lz_slabs_out: *mut u32,
) -> i32 {
    guard(|| {
        let (w, h) = check_image("PNG", pixels, pitch, width as i64, height as i64)?;
        if !(0..=filter::ADAPTIVE_FAST as i32).contains(&filter) {
            return Err(Fail::args(format!("PNG: there is no filter {filter}")));
        }
        let codec = match codec {
            0 => encode::Codec::Auto,
            1 => encode::Codec::Huffman,
            2 => encode::Codec::Zlib,
            3 => encode::Codec::Stored,
            _ => return Err(Fail::args(format!("PNG: there is no codec {codec}"))),
        };
        if rows_per < 0 || level < -9 || (icc.is_null() && icc_len != 0) || icc_len >= 1 << 31 {
            return Err(Fail::args("PNG: bad slab height, level or colour profile"));
        }
        let path = if path.is_null() {
            None
        } else {
            Some(CStr::from_ptr(path).to_str().map_err(|_| Fail::args("PNG: the file name is not UTF-8"))?.to_owned())
        };
        // pHYs holds whole pixels per metre in 31 bits; a resolution outside
        // that is left out rather than written wrong.
        let ppm = ppi / 0.0254;
        let opts = encode::Options {
            filter: filter as u8,
            codec,
            threads,
            rows_per: rows_per as usize,
            icc: if icc.is_null() || icc_len == 0 { None } else { Some(std::slice::from_raw_parts(icc, icc_len)) },
            ppm: if ppm.is_finite() && ppm >= 0.5 && ppm < 2147483647.0 { ppm.round() as u32 } else { 0 },
            ..encode::Options::default()
        };
        let opts = if level >= 0 {
            opts.effort(level)
        } else {
            encode::Options { level: -level, strategy: zl::Z_DEFAULT_STRATEGY, tune: [0; 4], ..opts }
        };
        let src = encode::Source { px: filter::Pixels::Rgb8, ptr: pixels, pitch, w, h };
        let hooks = Hooks { cancel: cancel as *const AtomicI32, progress, user, told: None };
        // A stop asked for before the call: not even an empty file is made.
        if !hooks.poll(0.0) {
            return Ok(CANCELLED);
        }
        let mut unfinished = Unfinished(None);
        let mut file = match &path {
            Some(p) => {
                let f = std::fs::File::create(p).map_err(|e| Fail::io(&e, format!("{p}: {e}")))?;
                unfinished.0 = Some(p.clone());
                Some(f)
            }
            None => None,
        };
        let mut percent = 0.0;
        let mut poll = |done: Option<f64>| {
            percent = done.unwrap_or(percent);
            hooks.poll(percent)
        };
        let mut sink = |bytes: &[u8]| match file.as_mut() {
            Some(f) => f.write_all(bytes),
            None => Ok(()),
        };
        let stats = match encode::encode(&src, &opts, &mut sink, &mut poll) {
            Ok(stats) => stats,
            Err(encode::Stop::Cancelled) => return Ok(CANCELLED),
            Err(encode::Stop::Io(e)) => return Err(Fail::io(&e, e.to_string())),
            Err(encode::Stop::Bad(message)) => return Err(Fail::args(message)),
            Err(encode::Stop::Failed) => return Err(Fail::new(ERR_INTERNAL, "a PNG worker stopped unexpectedly")),
            // The file begun is deleted (Unfinished), and the caller may try a way that needs less.
            Err(encode::Stop::NoMemory) => {
                return Err(Fail::new(ERR_MEMORY, "There is not enough free memory to save this PNG file."))
            }
        };
        if let Some(mut f) = file.take() {
            f.flush().map_err(|e| Fail::io(&e, e.to_string()))?;
        }
        unfinished.0 = None;
        if !bytes_out.is_null() {
            *bytes_out = stats.bytes;
        }
        if !lz_slabs_out.is_null() {
            *lz_slabs_out = stats.lz_slabs as u32;
        }
        Ok(OK)
    })
}

/// Look for the slabs of a PNG written by dfv_png_write (or by the app's
/// first, Python, writer).
///
/// file, len   the whole file (mapped or read into memory).
/// info        receives the header facts.
/// slabs, cap  room for `cap` pairs of (offset, length), each the IDAT payload
///             of one slab; NULL / 0 to ask only how many there are
///             (info.n_slabs). No more than `cap` pairs are written.
///
/// Returns 0 for a slab file; 2 for anything else that should be opened the
/// ordinary way (an ordinary PNG, not a PNG, a file that ends early, a dfSL
/// chunk that does not match the IDATs; dfv_last_error says which); negative
/// for bad arguments.
///
/// # Safety
/// `file` must be readable for `len` bytes, `info` writable, `slabs` writable for `cap` pairs.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_png_scan(file: *const u8, len: usize, info: *mut PngInfo, slabs: *mut u64,
                                      cap: usize) -> i32 {
    guard(|| {
        if file.is_null() || info.is_null() || (slabs.is_null() && cap != 0) || len > isize::MAX as usize {
            return Err(Fail::args("PNG scan: a pointer is NULL or the length is impossible"));
        }
        match scan::scan(std::slice::from_raw_parts(file, len)) {
            scan::Scan::Slabs(found, list) => {
                *info = found;
                for (i, (offset, length)) in list.iter().take(cap).enumerate() {
                    *slabs.add(2 * i) = *offset;
                    *slabs.add(2 * i + 1) = *length;
                }
                Ok(OK)
            }
            scan::Scan::NotOurs(why) => Err(Fail::new(NOT_SLABBED, why)),
        }
    })
}

/// Decode one slab of a PNG found by dfv_png_scan.
///
/// file, len        the whole file, as given to dfv_png_scan.
/// offset, length   the slab's pair from dfv_png_scan.
/// first            non-zero for the image's first slab (its IDAT starts with the 2-byte zlib header).
/// rows, width      the slab's size in pixels.
/// out, pitch       where the RGB rows go, `pitch` bytes apart.
///
/// The chunk's CRC is checked before anything is decoded, and the slab must
/// inflate to exactly `rows` lines: a damaged file gives -4, never wrong
/// pixels. (Rows of `out` may have been written by then.) Safe to call from
/// many threads at once. Returns 0, -4 for damaged data, -2 for bad arguments,
/// -5 when the memory to unpack the slab into could not be had.
///
/// # Safety
/// `file` must be readable for `len` bytes; `out` writable for `rows` rows of
/// `width` pixels, `pitch` bytes apart.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_png_read_slab(
    file: *const u8,
    len: usize,
    offset: u64,
    length: u64,
    first: i32,
    rows: i32,
    width: i32,
    out: *mut u8,
    pitch: isize,
) -> i32 {
    guard(|| {
        let (width, rows) = check_image("PNG slab", out, pitch, width as i64, rows as i64)?;
        if file.is_null() || len > isize::MAX as usize {
            return Err(Fail::args("PNG slab: the file pointer is NULL or the length is impossible"));
        }
        let damaged = |what: &str| Fail::new(ERR_DATA, format!("This PNG file is damaged ({what})."));
        let file = std::slice::from_raw_parts(file, len);
        let mut data = decode::checked_idat(file, offset, length)
            .map_err(|_| damaged("a block of pixel data fails its checksum"))?;
        if first != 0 {
            data = decode::after_zlib_header(data).map_err(|_| damaged("the pixel data does not start as it should"))?;
        }
        match decode::read_slab(data, first != 0, rows, width, out, pitch) {
            Ok(()) => Ok(OK),
            Err(decode::SlabError::Args) => Err(Fail::new(ERR_ARGS, "PNG slab: the slab is too big")),
            Err(decode::SlabError::Filter) => Err(damaged("a row uses a filter that cannot be there")),
            Err(decode::SlabError::Memory) => {
                Err(Fail::new(ERR_MEMORY, "There is not enough free memory to open this PNG file."))
            }
            Err(_) => Err(damaged("a block of pixel data does not unpack to the size it should")),
        }
    })
}

/// Free the calling thread's decode scratch memory (one slab's worth; it is
/// otherwise kept until the thread ends).
#[cfg_attr(feature = "exports", no_mangle)]
pub extern "C" fn dfv_png_release_scratch() {
    guard(|| {
        decode::release_scratch();
        Ok(OK)
    });
}
