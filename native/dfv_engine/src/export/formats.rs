//! The formats a picture is saved in, and their rules (PHASE2_DESIGN §4.3,
//! §4.4): `formats.SAVE` as data (formats.py:2289-2326), `EXT_TO_KEY`,
//! `STREAMED`, `BANDED`, `saver`, `imaging.check_size`, `check_memory` and
//! `_memory_error` (imaging.py:2319-2385), and the encoder settings
//! (formats.py:2359-2512).
//!
//! Every text is Python's, word for word. What a writer needs of memory is
//! measured for those that have an arm in `working_memory`, WebP and AVIF among
//! them; for the others Python's factors count.

use std::path::Path;

use super::extra;
use super::rich::Given;
use crate::error::Error;
use crate::text::{round_half_even, size_words, thousands};
use crate::RAM_SHARE;

/// One row of `formats.SAVE` (`formats.SaveFormat`, formats.py:2252-2279).
#[derive(Debug, PartialEq)]
pub struct SaveFormat {
    pub key: &'static str,
    /// Shown in the format list.
    pub label: &'static str,
    /// The file extension written.
    pub ext: &'static str,
    /// "vips": streamed by libvips; "array": handed the pixels.
    pub saver: &'static str,
    /// Default quality (1-100) when the format is lossy, else 0.
    pub quality: u8,
    /// A lossy format that can also be saved without loss.
    pub lossless: bool,
    /// Can carry a colour profile.
    pub icc: bool,
    /// False: the lossless kind can't carry one.
    pub lossless_icc: bool,
    /// The format's own limit in pixels a side, 0 = none that matters.
    pub max_side: u64,
    /// The format's own limit on width x height, 0 = none.
    pub max_pixels: u64,
    /// The same for the lossy kind only.
    pub lossy_max_pixels: u64,
    /// What the encoder takes while it works, in times the raw pixels.
    pub memory: f64,
    /// The same for the lossless kind, where that differs.
    pub memory_lossless: f64,
    /// False: the encoder can't be stopped part-way.
    pub can_cancel: bool,
    /// Shown under the format list.
    pub note: &'static str,
}

impl SaveFormat {
    /// 'TIFF' from 'TIFF (lossless, LZW)': the format's name inside a sentence.
    pub fn name(&self) -> &'static str {
        self.label.split(" (").next().unwrap_or(self.label)
    }

    /// Whether a file of this format (lossless or not) carries a profile.
    pub fn carries_profile(&self, lossless: bool) -> bool {
        self.icc && (self.lossless_icc || !lossless)
    }

    /// Bytes the encoder needs for a picture of `raw` bytes on `threads`
    /// threads, on top of the pixels themselves.
    pub fn working_memory(&self, raw: f64, lossless: bool, threads: usize) -> f64 {
        const MB: f64 = 1e6;
        let n = threads as f64;
        match self.key {
            "jxl" => jxl_memory(raw, false, lossless, threads),
            "webp" => webp_memory(raw, lossless, threads),
            // (Of a square one: `working_memory_of` knows better.)
            "avif" => avif_memory((raw / 3.0).sqrt(), (raw / 3.0).sqrt(), lossless, threads),
            "jxr" => jxr_memory((raw / 3.0).sqrt(), raw, lossless, threads),
            // As measured (PHASE6_DESIGN 6.1, note of P6-E1), on 1 to 32
            // threads, of a photo and of noise, the most of the two.
            "pdf" | "jpeg" if !lossless => 3.0 * MB + (4.7 * MB * n).min(1.2 * raw),
            "pdf" | "png" => 5.0 * MB + (18.0 * MB * n).min(2.2 * raw),
            "tiff" => 5.0 * MB + (17.0 * MB * n).min(29.0 * MB + 9.0 * MB * n).min(2.8 * raw),
            // (What is coded is held until all of it is.)
            "jp2" => 12.0 * MB + 1.4 * raw + 1.7 * MB * n,
            "gif" => 24.0 * MB + raw / 3.0 + 0.6 * MB * n,
            "ico" => 5.0 * MB + 1.5 * MB * n,
            "bmp" | "tga" | "qoi" | "ppm" | "pgm" | "pam" | "pfm" | "fits" | "dds" => 2.0 * MB + (3.0 * MB * n).min(1.5 * raw),
            // The rarer ones, as measured (6.2, note of P6-F16). An OpenEXR's
            // blocks are 16 rows, however long they are.
            "exr" => exr_memory((raw / 3.0).sqrt(), raw, threads),
            "hdr" | "pcx" | "psd" | "sgi" => 4.0 * MB + (4.5 * MB * n).min(1.5 * raw),
            "icns" => 14.0 * MB + 1.0 * MB * n,
            "cur" => 5.0 * MB + 1.5 * MB * n,
            "wbmp" | "xbm" => 4.5 * MB + 0.1 * MB * n,
            "xpm" => 24.0 * MB + raw / 3.0 + 0.6 * MB * n + (2.2 * MB * n.min(8.0)).min(0.7 * raw),
            // Not built yet: Python's numbers.
            _ => raw * if lossless && self.memory_lossless != 0.0 { self.memory_lossless } else { self.memory },
        }
    }

    /// The same for a picture whose sides are known: libaom takes more for a
    /// narrow one, jxr-native for a wide one.
    pub fn working_memory_of(&self, width: u64, height: u64, lossless: bool, threads: usize) -> f64 {
        let raw = (width * height * 3) as f64;
        match self.key {
            "avif" => avif_memory(width as f64, height as f64, lossless, threads),
            "jxr" => jxr_memory(width as f64, raw, lossless, threads),
            "exr" => exr_memory(width as f64, raw, threads),
            _ => self.working_memory(raw, lossless, threads),
        }
    }

    /// The same for the pixels of the rich road (PHASE6_DESIGN 6.3, note of P6-E6).
    pub fn working_memory_rich(&self, px: Given, lossless: bool, threads: usize) -> f64 {
        let (as_rgb, wide) = (3.0 * px.pixels(), px.bits > 8);
        let more = |plain: f64, times: f64| plain * if wide { times } else { 1.0 };
        match self.key {
            // (Without loss libwebp has 4 bytes a pixel in any case, and so it packs opacity.)
            "webp" if lossless || !px.alpha => webp_memory(as_rgb, lossless, threads),
            "webp" => webp_memory(as_rgb, true, threads).max(webp_memory(as_rgb, false, threads) + px.pixels()),
            "avif" => more(avif_memory(px.width.into(), px.height.into(), lossless, threads), 1.46) + if px.alpha { px.bytes() / 8.0 } else { 0.0 },
            "jxl" => jxl_memory(px.bytes(), px.alpha, lossless, threads),
            _ => self.working_memory(px.bytes(), lossless, threads),
        }
    }
}

/// `working_memory` for OpenEXR, `w` pixels wide: two blocks a thread, each with
/// its bytes in the order that packs well, and packed. (Of half floats.)
fn exr_memory(w: f64, raw: f64, threads: usize) -> f64 {
    const MB: f64 = 1e6;
    2.5 * MB + ((0.6 * MB + 440.0 * w) * threads as f64).min(5.0 * raw)
}

/// `working_memory` for JPEG XL, as measured (PHASE5_DESIGN 5.4), where
/// Python's table has 2.3 and 2.5 times the pixels: libjxl works on 2048 x
/// 2048 pixels at a time, so that a small picture takes many times its size
/// and a large one hardly more than a middling one. (The most measured, of a
/// photo and of noise, to within 2%; long thin pictures take much less.)
/// (An opacity beside the colours: 1.2 and 1.11 times what grows with them.)
fn jxl_memory(raw: f64, alpha: bool, lossless: bool, threads: usize) -> f64 {
    const MB: f64 = 1e6;
    let threads = threads as f64;
    // (604 megapixels, measured on 2 threads with P6-E1: 591 and 767 MB. From 100
    // on, what is packed without loss is no longer held: `jxl::HOLD`.)
    let large = 0.18 * (raw - 300.0 * MB).max(0.0);
    if lossless {
        10.0 * MB + (22.0 * raw).min(if alpha { 312.0 } else { 260.0 } * MB) + 0.6 * raw.min(300.0 * MB) + large + 3.0 * MB * threads
    } else {
        15.0 * MB + (40.0 * raw).min(if alpha { 460.0 } else { 415.0 } * MB) + large + 4.0 * MB * threads
    }
}

/// The same for WebP (PHASE5_DESIGN 5.1). Without loss, for a picture whose
/// pixels repeat nowhere, as a photo's hardly do: 4 bytes for each as libwebp
/// packs it, 4 for where it was before and 8 for how it is said. (Of up to 16
/// colours: one more way is tried, on fewer numbers.) A smooth picture may take
/// little more than half of it, which shows only while it is encoded.
fn webp_memory(raw: f64, lossless: bool, threads: usize) -> f64 {
    const MB: f64 = 1e6;
    if lossless {
        16.0 * MB + 5.5 * raw
    } else {
        8.3 * MB + 1.755 * raw + (0.16 * MB * threads as f64).min(0.18 * raw)
    }
}

/// The same for AVIF (PHASE5_DESIGN 5.2), of a picture's sides: libaom keeps
/// what it knows of every 4 x 4 pixels under 1080 rows or columns, and of
/// every 8 x 8 from there; and its pictures have a border of 64.
fn avif_memory(w: f64, h: f64, lossless: bool, threads: usize) -> f64 {
    const MB: f64 = 1e6;
    let raw = 3.0 * w * h / MB;
    let border = 3.0 * (w + 128.0) * (h + 128.0) / MB - raw;
    // (`avif::write` never has one alone.)
    let t = threads.clamp(2, 64) as f64;
    let (a_pixel, workers) = if lossless {
        (9.1, (6.0 * t).min(35.0 + 2.7 * t) * (0.09 + (raw / 54.0).sqrt()).min(1.0))
    } else {
        (if w.min(h) < 1080.0 { 14.5 } else { 9.5 }, t * (0.3 + 0.2 * raw.min(3.0) + 0.01 * raw).min(1.4))
    };
    // What a picture taken for a screen (text, drawings, flat and smooth ones)
    // has besides: 2 bytes a pixel for its palettes' colours, and a list for
    // each 64 rows with room for 64 x 64 tiles.
    let palettes = (2.0 * (w + 64.0) + 1024.0) * (h + 64.0) / MB;
    MB * (10.0 + a_pixel * raw + 4.0 * border + palettes + workers)
}

/// The same for JPEG XR (PHASE6_DESIGN 5.3), of a picture `w` pixels wide: on
/// one thread jxr-native keeps some rows, and what is coded, of which noise makes
/// the most; on more it works on up to 256 MB of samples and coefficients at
/// once, however many there are.
pub(super) fn jxr_memory(w: f64, raw: f64, lossless: bool, threads: usize) -> f64 {
    const MB: f64 = 1e6;
    let coded = raw * if lossless { 1.55 } else { 1.3 };
    let bands = if threads > 1 { (9.5 * raw).min(235.0 * MB) } else { 0.0 };
    MB + 2300.0 * w + coded + bands
}

pub(super) const fn row(key: &'static str, label: &'static str, ext: &'static str, saver: &'static str) -> SaveFormat {
    SaveFormat {
        key,
        label,
        ext,
        saver,
        quality: 0,
        lossless: false,
        icc: false,
        lossless_icc: true,
        max_side: 0,
        max_pixels: 0,
        lossy_max_pixels: 0,
        memory: 0.0,
        memory_lossless: 0.0,
        can_cancel: true,
        note: "",
    }
}

/// `formats.SAVE`, in its order (formats.py:2289-2326).
pub static SAVE: [SaveFormat; 16] = [
    SaveFormat {
        quality: 95,
        icc: true,
        max_side: 65500,
        note: "Opens everywhere. What print labs expect.",
        ..row("jpeg", "JPEG", ".jpg", "vips")
    },
    SaveFormat { icc: true, memory: 0.3, note: "Lossless. Written on all CPU cores.", ..row("png", "PNG (lossless)", ".png", "array") },
    SaveFormat {
        icc: true,
        memory: 0.2,
        note: "Lossless. The safest choice for very large images.",
        ..row("tiff", "TIFF (lossless, LZW)", ".tif", "array")
    },
    SaveFormat {
        quality: 90,
        lossless: true,
        icc: true,
        max_side: 16383,
        lossy_max_pixels: 150_000_000,
        memory: 1.5,
        memory_lossless: 11.0,
        note: "Small files for the web. At most 16,383 px a side; lossy at most 150 megapixels.",
        ..row("webp", "WebP", ".webp", "vips")
    },
    SaveFormat {
        quality: 90,
        lossless: true,
        memory: 2.3,
        memory_lossless: 2.5,
        can_cancel: false,
        note: "Smaller than JPEG at the same quality, or lossless. Newer apps only.",
        ..row("jxl", "JPEG XL", ".jxl", "array")
    },
    SaveFormat {
        quality: 90,
        lossless: true,
        icc: true,
        lossless_icc: false,
        max_side: 16384,
        memory: 14.5,
        memory_lossless: 14.5,
        note: "Very small files. Slow to write.",
        ..row("avif", "AVIF", ".avif", "vips")
    },
    SaveFormat {
        quality: 90,
        lossless: true,
        // (Not in Python.)
        icc: true,
        memory: 11.0,
        can_cancel: false,
        note: "Used in archives, cinema and medical imaging.",
        ..row("jp2", "JPEG 2000", ".jp2", "array")
    },
    // (Not in Python: lossless and icc. Its files had no profile, and were
    // without loss at quality 100 alone.)
    SaveFormat { quality: 90, lossless: true, icc: true, max_side: 65535, memory: 0.7, can_cancel: false, ..row("jxr", "JPEG XR", ".jxr", "array") },
    SaveFormat {
        max_side: 65535,
        memory: 4.0,
        can_cancel: false,
        note: "Only 256 colours: photos will show banding.",
        ..row("gif", "GIF (256 colours)", ".gif", "array")
    },
    SaveFormat { max_side: 32767, ..row("bmp", "BMP (uncompressed)", ".bmp", "array") },
    SaveFormat { max_side: 65535, ..row("tga", "TGA (uncompressed)", ".tga", "array") },
    SaveFormat { max_pixels: 399_999_999, memory: 1.6, can_cancel: false, ..row("qoi", "QOI (lossless, fast)", ".qoi", "array") },
    row("ppm", "PPM (uncompressed)", ".ppm", "array"),
    SaveFormat { note: "8-bit RGB cube for astronomy software.", ..row("fits", "FITS (astronomy)", ".fits", "array") },
    SaveFormat {
        quality: 95,
        // (Not in Python, which made a JPEG page in no particular colours.)
        lossless: true,
        icc: true,
        max_side: 65500,
        memory: 1.5,
        can_cancel: false,
        note: "A single page at the size and PPI chosen.",
        ..row("pdf", "PDF (one page)", ".pdf", "array")
    },
    SaveFormat { note: "Shrunk onto a square 256 px icon.", ..row("ico", "ICO (Windows icon)", ".ico", "array") },
];

/// `formats.SAVE[key]`, or the row of a format that 1.1.0 didn't have, once
/// its writer is built.
pub fn save(key: &str) -> Option<&'static SaveFormat> {
    SAVE.iter().find(|f| f.key == key).or_else(|| extra::more(|f| f.key == key))
}

/// `formats.EXT_TO_KEY` (formats.py:2327-2329), in its order.
pub const EXT_TO_KEY: [(&str, &str); 25] = [
    (".jpg", "jpeg"),
    (".png", "png"),
    (".tif", "tiff"),
    (".webp", "webp"),
    (".jxl", "jxl"),
    (".avif", "avif"),
    (".jp2", "jp2"),
    (".jxr", "jxr"),
    (".gif", "gif"),
    (".bmp", "bmp"),
    (".tga", "tga"),
    (".qoi", "qoi"),
    (".ppm", "ppm"),
    (".fits", "fits"),
    (".pdf", "pdf"),
    (".ico", "ico"),
    (".jpeg", "jpeg"),
    (".jpe", "jpeg"),
    (".jfif", "jpeg"),
    (".tiff", "tiff"),
    (".fit", "fits"),
    (".fts", "fits"),
    (".j2k", "jp2"),
    (".wdp", "jxr"),
    (".hdp", "jxr"),
];

/// More names for what `SAVE` and `extra::MORE` write.
pub const MORE_EXTS: [(&str, &str); 4] = [(".heif", "heic"), (".pnm", "ppm"), (".dib", "bmp"), (".apng", "png")];

/// Formats libvips writes a strip at a time, however big (formats.py:2331).
pub const STREAMED: [&str; 3] = ["tiff", "png", "jpeg"];
/// Formats written from the array a band at a time (formats.py:2332).
pub const BANDED: [&str; 6] = ["png", "fits", "jpeg", "bmp", "tga", "ppm"];

/// `formats.format_for_path`: the SaveFormat a file name's extension asks
/// for, or None. ntpath's `splitext` looks only at the separators, not at a
/// drive ("C:.png" has the extension ".png"), and leading dots belong to
/// the name.
pub fn format_for_path(path: &Path) -> Option<&'static SaveFormat> {
    let s = path.to_string_lossy();
    let name = s.rsplit(['\\', '/']).next().unwrap_or(&s);
    let dot = name.rfind('.')?;
    if name[..dot].chars().all(|c| c == '.') {
        return None;
    }
    let ext = name[dot..].to_lowercase();
    match EXT_TO_KEY.iter().chain(&MORE_EXTS).find(|(e, _)| *e == ext) {
        Some((_, key)) => save(key),
        None => extra::more(|f| f.ext == ext),
    }
}

/// `formats.saver`: how a picture held in memory is written. JPEG is an
/// "array" format while dfv_core has its JPEG encoder, which the native
/// engine always has.
pub fn saver(fmt: &SaveFormat) -> &'static str {
    if fmt.key == "jpeg" {
        "array"
    } else {
        fmt.saver
    }
}

/// `imaging.check_size`: Err (a ValueError) when a format can't hold a
/// picture this big. `lossless`: None when it isn't decided yet.
pub fn check_size(fmt: &SaveFormat, width: u64, height: u64, lossless: Option<bool>) -> Result<(), Error> {
    let (w, h) = (width as i128, height as i128);
    let name = fmt.name();
    let lossy = match lossless {
        Some(l) => !(l && fmt.lossless),
        None => !fmt.lossless,
    };
    // (A PDF's own pages have no such limit, only the JPEGs in them.)
    let max_side = if fmt.key == "pdf" && !lossy { 0 } else { fmt.max_side };
    if max_side != 0 && width.max(height) > max_side {
        return Err(Error::value(format!(
            "{name} can't hold more than {} px on a side (this is {} x {}). Use TIFF or PNG, or a smaller size.",
            thousands(fmt.max_side as i128),
            thousands(w),
            thousands(h)
        )));
    }
    if fmt.max_pixels != 0 && w * h > fmt.max_pixels as i128 {
        return Err(Error::value(format!(
            "{name} can't hold more than {} pixels in all (this is {} x {} = {}). Use TIFF or PNG, or a smaller size.",
            thousands(fmt.max_pixels as i128),
            thousands(w),
            thousands(h),
            thousands(w * h)
        )));
    }
    if lossy && fmt.lossy_max_pixels != 0 && w * h > fmt.lossy_max_pixels as i128 {
        let instead = if fmt.lossless { "Tick Lossless, or use " } else { "Use " };
        return Err(Error::value(format!(
            "Lossy {name} can't hold more than {} million pixels (this is {} x {} = {} million): its encoder gives up \
             on pictures this big. {instead}JPEG or AVIF, or save a smaller size.",
            millions(fmt.lossy_max_pixels as f64 / 1e6),
            thousands(w),
            thousands(h),
            millions((w * h) as f64 / 1e6)
        )));
    }
    Ok(())
}

/// `f"{x:,.0f}"`: rounded half to even (on the exact binary value, as
/// Python's formatting does), with thousands separators.
fn millions(x: f64) -> String {
    thousands(round_half_even(x) as i128)
}

/// `imaging._memory_error`: the error (Python: a ValueError) for a save that needs more
/// memory than is free; it names the formats that would work.
/// `available_ram`: what `imaging.available_ram()` says.
pub fn memory_error(fmt: &SaveFormat, width: u64, height: u64, lossless: bool, need: f64, available_ram: u64) -> Error {
    let others: Vec<&str> = STREAMED
        .iter()
        .filter_map(|key| save(key))
        .filter(|other| check_size(other, width, height, None).is_ok())
        .filter(|other| !std::ptr::eq(*other, fmt))
        .map(|other| other.name())
        .collect();
    let used = match others.as_slice() {
        [] => String::new(), // (cannot happen: TIFF and PNG have no limits)
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    };
    let kind = format!("{}{}", if lossless && fmt.lossless { "lossless " } else { "" }, fmt.name());
    let spare = available_ram as f64 * RAM_SHARE;
    let short = format!("but only {} can be spared right now", size_words(spare.max(0.0)));
    Error::too_big(format!(
        "Saving this as {kind} ({} x {} px) takes about {} of memory, {short}. {used} can be written however big \
         the picture is: use {} instead, or save a smaller size.",
        thousands(width as i128),
        thousands(height as i128),
        size_words(need),
        if others.len() == 1 { "that" } else { "one of those" }
    ))
}

/// The threads a save goes on with that was to have `threads`: as many as there
/// is memory for beside a picture of this size, of what `available_ram` spares. Err
/// when that is none. (Python refused where all of them had none, and went by the
/// pixels too, which now go to a scratch file.) `STREAMED` are never refused: with
/// one thread they take next to nothing.
pub fn check_memory(fmt: &SaveFormat, width: u64, height: u64, lossless: bool, threads: usize, available_ram: u64) -> Result<usize, Error> {
    let lossless = lossless && fmt.lossless;
    let room = available_ram as f64 * RAM_SHARE;
    let needs = |threads| fmt.working_memory_of(width, height, lossless, threads);
    match (1..=threads.max(1)).rev().find(|&n| needs(n) <= room) {
        Some(threads) => Ok(threads),
        None if STREAMED.contains(&fmt.key) => Ok(1),
        None => Err(memory_error(fmt, width, height, lossless, needs(1), available_ram)),
    }
}

// ---------------------------------------------------------------------------
// Encoder settings (formats.py:2359-2512)
// ---------------------------------------------------------------------------

/// Quality from which optimised Huffman tables are worth their time (libvips' road).
pub const JPEG_OPTIMIZE_FROM: i64 = 98;
/// Pixels; a bigger picture is never given them (libvips' road).
pub const JPEG_OPTIMIZE_MAX: i64 = 50_000_000;
/// zlib level of the Python PNG writer and libvips.
pub const PNG_LEVEL: i64 = 6;
/// dfv_core's PNG writer effort, 1 (fastest) to 9 (smallest).
pub const PNG_EFFORT: i64 = 5;
/// Raw bytes from which a TIFF is written as BigTIFF.
pub const TIFF_CLASSIC_MAX: u64 = 2_800_000_000;
/// Lossless WebP: libwebp's effort setting, not a quality.
pub const WEBP_LOSSLESS_Q: i64 = 0;
/// Pixels up to which a lossless JPEG 2000 is read back before it is kept.
pub const JP2_CHECK_MAX: i64 = 64_000_000;
/// Lossy JPEG XL effort.
pub const JXL_EFFORT: i64 = 5;
/// Lossless JPEG XL effort.
pub const JXL_LOSSLESS_EFFORT: i64 = 3;
/// Lossy AVIF effort.
pub const AVIF_EFFORT: i64 = 3;
/// Lossless AVIF effort.
pub const AVIF_LOSSLESS_EFFORT: i64 = 2;
/// Side of the nine tiles jp2_level measures.
pub const JP2_SAMPLE: i64 = 768;
/// px: a JPEG XR no wider needs JXR_NARROW_LEVEL at least.
pub const JXR_NARROW: i64 = 16;
/// Just above the level where jxrlib starts subsampling the colour.
pub const JXR_NARROW_LEVEL: f64 = 0.51;

/// One quality scale for every lossy format (formats.py:2382).
pub const Q_KNOTS: [f64; 9] = [1.0, 30.0, 50.0, 70.0, 80.0, 90.0, 95.0, 98.0, 100.0];

/// Each format's own setting at the Q_KNOTS (formats.py:2383-2388).
pub const NATIVE_QUALITY: [(&str, [f64; 9]); 4] = [
    ("webp", [1.0, 35.0, 70.0, 82.0, 86.0, 92.0, 95.0, 99.0, 100.0]),
    ("avif", [1.0, 30.0, 43.0, 55.0, 66.0, 80.0, 88.0, 95.0, 100.0]),
    ("jxr", [0.02, 0.21, 0.42, 0.53, 0.62, 0.77, 0.84, 0.92, 0.98]),
    ("jxl", [15.0, 6.1, 3.75, 2.4, 1.8, 1.05, 0.55, 0.28, 0.10]),
];

/// `np.interp(x, xp, fp)` as numpy computes it (compiled_base.c,
/// `arr_interp`): the end values outside, `fp[j]` on a knot, else
/// `slope * (x - xp[j]) + fp[j]`.
pub(super) fn interp(x: f64, xp: &[f64], fp: &[f64]) -> f64 {
    let n = xp.len();
    if x < xp[0] {
        return fp[0];
    }
    if x > xp[n - 1] {
        return fp[n - 1];
    }
    // The j with xp[j] <= x < xp[j+1], or n-1 at the last knot.
    let j = xp.iter().rposition(|&k| k <= x).unwrap_or(0);
    if j == n - 1 || xp[j] == x {
        return fp[j];
    }
    let slope = (fp[j + 1] - fp[j]) / (xp[j + 1] - xp[j]);
    slope * (x - xp[j]) + fp[j]
}

/// `formats.native_quality`: the setting format `key`'s own encoder needs
/// for quality q (clamped to 1-100). None for a key without a table.
pub fn native_quality(key: &str, q: f64) -> Option<f64> {
    let table = &NATIVE_QUALITY.iter().find(|(k, _)| *k == key)?.1;
    Some(interp(q.max(1.0).min(100.0), &Q_KNOTS, table))
}

/// A setting's value, as the Python dicts hold them.
#[derive(Clone, Debug, PartialEq)]
pub enum Setting {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(&'static str),
}

impl Setting {
    /// Python's `type(v).__name__`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Setting::Int(_) => "int",
            Setting::Float(_) => "float",
            Setting::Bool(_) => "bool",
            Setting::Str(_) => "str",
        }
    }
}

/// A settings dict, in its order.
pub type Settings = Vec<(&'static str, Setting)>;

/// Python's `round(x)` of a float, as an int.
fn round_int(x: f64) -> i64 {
    round_half_even(x) as i64
}

/// `formats.jpeg_settings` (libvips' jpegsave).
pub fn jpeg_settings(q: i64, pixels: i64) -> Settings {
    vec![
        ("Q", Setting::Int(q)),
        ("subsample_mode", Setting::Str("off")),
        ("optimize_coding", Setting::Bool(q >= JPEG_OPTIMIZE_FROM && pixels <= JPEG_OPTIMIZE_MAX)),
    ]
}

/// `formats.jpeg_parallel_settings`: the same JPEG, written by
/// jpeg_parallel (quality, 4:4:4, tables always optimised).
pub fn jpeg_parallel_settings(q: i64, pixels: i64) -> Settings {
    let vips = jpeg_settings(q, pixels);
    let off = vips[1].1 == Setting::Str("off");
    vec![
        ("quality", vips[0].1.clone()),
        ("subsampling", Setting::Str(if off { "444" } else { "420" })),
        ("optimize", Setting::Bool(true)),
    ]
}

/// `formats.webp_settings`.
pub fn webp_settings(q: i64, lossless: bool) -> Settings {
    if lossless {
        return vec![
            ("lossless", Setting::Bool(true)),
            ("Q", Setting::Int(WEBP_LOSSLESS_Q)),
            ("effort", Setting::Int(2)),
        ];
    }
    vec![
        ("Q", Setting::Int(round_int(native_quality("webp", q as f64).unwrap_or(0.0)))),
        ("effort", Setting::Int(2)),
    ]
}

/// `formats.avif_settings`.
pub fn avif_settings(q: i64, lossless: bool) -> Settings {
    if lossless {
        return vec![
            ("compression", Setting::Str("av1")),
            ("lossless", Setting::Bool(true)),
            ("effort", Setting::Int(AVIF_LOSSLESS_EFFORT)),
            ("subsample_mode", Setting::Str("off")),
        ];
    }
    vec![
        ("compression", Setting::Str("av1")),
        ("Q", Setting::Int(round_int(native_quality("avif", q as f64).unwrap_or(0.0)))),
        ("effort", Setting::Int(AVIF_EFFORT)),
        ("subsample_mode", Setting::Str("off")),
    ]
}

/// `formats.jxl_distance`: libjxl's distance for this app's quality.
pub fn jxl_distance(q: i64) -> f64 {
    native_quality("jxl", q as f64).unwrap_or(0.0)
}

/// `formats.jxl_settings`.
pub fn jxl_settings(q: i64, lossless: bool) -> Settings {
    if lossless || q >= 100 {
        return vec![("lossless", Setting::Bool(true)), ("effort", Setting::Int(JXL_LOSSLESS_EFFORT))];
    }
    vec![("distance", Setting::Float(jxl_distance(q))), ("effort", Setting::Int(JXL_EFFORT))]
}

/// `formats.jxr_settings`.
pub fn jxr_settings(q: i64) -> Settings {
    let level = if q >= 100 { 1.0 } else { native_quality("jxr", q as f64).unwrap_or(0.0) };
    vec![("level", Setting::Float(level))]
}

/// `formats.pdf_settings`: the page is a JPEG, 4:4:4.
pub fn pdf_settings(q: i64) -> Settings {
    vec![("quality", Setting::Int(q)), ("subsampling", Setting::Int(0))]
}

/// `formats.tiff_strip_rows`: about 4 MB a strip, in a height the loader's
/// 128-row bands divide evenly (formats.py:2508-2512).
pub fn tiff_strip_rows(width: u64) -> u64 {
    let rows = (4u64 << 20) / (width * 3);
    if rows >= 128 {
        512.min(rows / 128 * 128)
    } else {
        let bits = 64 - rows.max(1).leading_zeros();
        16.max(1u64 << (bits - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixteen_rows_with_unique_keys_and_extensions() {
        for (i, f) in SAVE.iter().enumerate() {
            assert!(SAVE[..i].iter().all(|g| g.key != f.key && g.ext != f.ext), "{}", f.key);
            assert_eq!(EXT_TO_KEY[i].0, f.ext);
            assert_eq!(EXT_TO_KEY[i].1, f.key);
        }
        assert_eq!(save("tiff").unwrap().name(), "TIFF");
        assert_eq!(save("gif").unwrap().name(), "GIF");
        assert!(save("raw").is_none());
    }

    #[test]
    fn jpeg_side_limit_text() {
        let e = check_size(save("jpeg").unwrap(), 65501, 2, None).unwrap_err();
        assert_eq!(
            e.reason,
            "JPEG can't hold more than 65,500 px on a side (this is 65,501 x 2). Use TIFF or PNG, or a smaller size."
        );
        assert!(check_size(save("jpeg").unwrap(), 65500, 65500, None).is_ok());
    }

    #[test]
    fn strip_rows() {
        assert_eq!(tiff_strip_rows(1), 512);
        assert_eq!(tiff_strip_rows(10922), 128);
        assert_eq!(tiff_strip_rows(10923), 64);
        assert_eq!(tiff_strip_rows(1_000_000), 16);
    }
}
