//! The writers beyond JPEG, PNG, TIFF, WebP, AVIF and JPEG XL, and the table
//! of everything a picture is saved as (PHASE6_DESIGN 6.1 and 6.2). Each
//! writer's file has its own `READY`: filling one in changes nothing here.
//!
//! A writer is handed the finished pixels and a place to write to. The file,
//! its `.part` name and its removal after a failure are `save`'s business, so
//! a test can write to memory.

mod bits;
pub mod bmp;
mod dds;
mod exr;
pub mod fits;
pub mod gif;
mod hdr;
pub mod heic;
mod icns;
pub mod ico;
pub mod jls;
pub mod jp2;
pub mod jxr;
pub mod more;
mod pcx;
pub mod pdf;
pub mod pnm;
mod psd;
pub mod qoi;
pub mod quant;
mod runs;
mod sgi;
pub mod tga;
mod xpm;

use std::fs::File;
use std::io::{self, Seek, Write};
use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::{Mutex, PoisonError};

use super::formats::{self, SaveFormat};
use super::geometry::View;
use super::{jpeg, target, NotYet, Refusal, WRITERS};
use crate::error::Error;
use crate::messages;
use crate::meta::Meta;
use crate::rich::Picture;
use crate::room::Buffered;

/// Where a writer writes: a file, or memory in a test (`io::Cursor<Vec<u8>>`).
pub trait Out: Write + Seek + Send {}
impl<T: Write + Seek + Send> Out for T {}

/// The pixels to write.
#[derive(Clone, Copy)]
pub enum Pixels<'a> {
    /// 8-bit RGB.
    Plain(View<'a>),
    /// With transparency or more bits. Only a format whose row `keeps` one of
    /// them is handed this.
    Rich(&'a Picture),
}

/// What a writer is handed.
#[derive(Clone, Copy)]
pub struct Page<'a> {
    pub pixels: Pixels<'a>,
    /// The profile to put in, for a format that takes one (`SaveFormat::icc`).
    pub icc: Option<&'a [u8]>,
    /// Pixels per inch.
    pub ppi: f64,
    /// 1 to 100 on the scale all formats share (`formats::Q_KNOTS`).
    pub quality: i64,
    /// It is the encoder's own number instead (`Request::own_quality`).
    pub own_quality: bool,
    pub lossless: bool,
    /// Ready to be put in (`Meta::for_saving`), for a format that `keeps` it.
    pub meta: &'a Meta,
    pub threads: usize,
    /// Other than 0: stop, with `Refusal::Cancelled`.
    pub cancel: &'a AtomicI32,
    /// Told how many rows are done, from any thread, for the progress bar.
    pub rows_done: &'a (dyn Fn(u32) + Sync),
}

impl<'a> Page<'a> {
    /// `pixels` with nothing special asked: the start for `Page { .. }` in tests.
    pub fn new(pixels: Pixels<'a>) -> Page<'a> {
        static NEVER: AtomicI32 = AtomicI32::new(0);
        static NOTHING: Meta = Meta::NONE;
        Page {
            pixels,
            icc: None,
            ppi: 96.0,
            quality: 90,
            own_quality: false,
            lossless: false,
            meta: &NOTHING,
            threads: 1,
            cancel: &NEVER,
            rows_done: &|_| (),
        }
    }

    /// The pixels, for a writer that has only the plain road.
    pub fn plain(&self) -> Result<View<'a>, Refusal> {
        match self.pixels {
            Pixels::Plain(view) => Ok(view),
            Pixels::Rich(_) => Err(Refusal::Words(Error::internal("this format takes 8-bit RGB only"))),
        }
    }
}

/// One format's writer.
pub type Writer = fn(&Page, &mut dyn Out) -> Result<(), Refusal>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alpha {
    /// Put on white.
    No,
    /// On or off for each pixel.
    OnOff,
    Yes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Colours {
    All,
    /// 256 of them, chosen for the picture.
    Palette,
    Grey,
    BlackAndWhite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Several {
    /// One picture: the first.
    First,
    Animation,
    Pages,
}

/// What a file of a format keeps of a picture (6.2). For the profile see
/// `SaveFormat::icc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keeps {
    pub alpha: Alpha,
    /// The most bits a sample: 8, 10, 16 or 32 (float).
    pub bits: u8,
    pub colours: Colours,
    /// EXIF, XMP and IPTC, or some of them (`details::places`).
    pub meta: bool,
    /// The resolution (`Page::ppi`).
    pub ppi: bool,
    pub several: Several,
    /// An icon: the picture is put on squares, the largest at most so many
    /// pixels a side.
    pub square: Option<u32>,
}

/// What every format keeps at least.
const PLAIN: Keeps =
    Keeps { alpha: Alpha::No, bits: 8, colours: Colours::All, meta: false, ppi: false, several: Several::First, square: None };
const RGBA: Keeps = Keeps { alpha: Alpha::Yes, ..PLAIN };

/// One format that a picture is saved in.
pub struct Row {
    /// The key of its `SaveFormat`.
    pub key: &'static str,
    /// The `READY` of its writer. (`ready` asks for the six written elsewhere too.)
    pub ready: bool,
    /// None: one of the six written by `export`'s own files.
    pub write: Option<Writer>,
    pub keeps: Keeps,
}

const fn own(key: &'static str, keeps: Keeps) -> Row {
    Row { key, ready: false, write: None, keeps }
}

const fn row(key: &'static str, ready: bool, write: Writer, keeps: Keeps) -> Row {
    Row { key, ready, write: Some(write), keeps }
}

/// Every save kind, in the order of `formats::SAVE` and then `MORE`.
pub static TABLE: [Row; 32] = [
    own("jpeg", Keeps { meta: true, ppi: true, ..PLAIN }),
    own("png", Keeps { bits: 16, meta: true, ppi: true, several: Several::Animation, ..RGBA }),
    own("tiff", Keeps { bits: 32, meta: true, ppi: true, several: Several::Pages, ..RGBA }),
    own("webp", Keeps { meta: true, ppi: true, several: Several::Animation, ..RGBA }),
    own("jxl", Keeps { bits: 32, meta: true, ..RGBA }),
    own("avif", Keeps { bits: 10, meta: true, ppi: true, ..RGBA }),
    row("jp2", jp2::READY, jp2::write, Keeps { bits: 16, meta: true, ppi: true, ..RGBA }),
    row("jxr", jxr::READY, jxr::write, Keeps { bits: 32, meta: true, ppi: true, ..RGBA }),
    row(
        "gif",
        gif::READY,
        gif::write,
        Keeps { alpha: Alpha::OnOff, colours: Colours::Palette, meta: true, several: Several::Animation, ..PLAIN },
    ),
    row("bmp", bmp::READY, bmp::write, Keeps { ppi: true, ..PLAIN }),
    row("tga", tga::READY, tga::write, RGBA),
    row("qoi", qoi::READY, qoi::write, RGBA),
    row("ppm", pnm::READY, pnm::ppm, Keeps { bits: 16, ..PLAIN }),
    row("fits", fits::READY, fits::write, PLAIN),
    row("pdf", pdf::READY, pdf::write, Keeps { ppi: true, several: Several::Pages, ..PLAIN }),
    row("ico", ico::READY, ico::write, Keeps { square: Some(ico::SIZES[0] as u32), ..RGBA }),
    row("heic", heic::READY, heic::write, Keeps { meta: true, ..PLAIN }),
    row("pgm", pnm::READY, pnm::pgm, Keeps { bits: 16, colours: Colours::Grey, ..PLAIN }),
    row("pam", pnm::READY, pnm::pam, Keeps { bits: 16, ..RGBA }),
    row("pfm", pnm::READY, pnm::pfm, Keeps { bits: 32, ..PLAIN }),
    row("exr", more::READY.exr, more::exr, Keeps { bits: 32, ..RGBA }),
    row("hdr", more::READY.hdr, more::hdr, Keeps { bits: 32, ..PLAIN }),
    row("psd", more::READY.psd, more::psd, Keeps { bits: 16, meta: true, ppi: true, ..RGBA }),
    row("dds", more::READY.dds, more::dds, RGBA),
    row("icns", more::READY.icns, more::icns, Keeps { square: Some(1024), ..RGBA }),
    row("cur", more::READY.cur, more::cur, Keeps { square: Some(ico::SIZES[0] as u32), ..RGBA }),
    row("pcx", more::READY.pcx, more::pcx, Keeps { ppi: true, ..PLAIN }),
    row("sgi", more::READY.sgi, more::sgi, RGBA),
    row("wbmp", more::READY.wbmp, more::wbmp, Keeps { colours: Colours::BlackAndWhite, ..PLAIN }),
    row("xbm", more::READY.xbm, more::xbm, Keeps { colours: Colours::BlackAndWhite, ..PLAIN }),
    row("xpm", more::READY.xpm, more::xpm, Keeps { alpha: Alpha::OnOff, colours: Colours::Palette, ..PLAIN }),
    row("jls", more::READY.jls, more::jls, Keeps { bits: 16, ..PLAIN }),
];

/// The formats 1.1.0 didn't have, beside `formats::SAVE` (which stays as
/// Python has it), with the limits of the formats themselves.
pub static MORE: [SaveFormat; 16] = [
    SaveFormat { quality: 90, icc: true, ..formats::row("heic", "HEIC", ".heic", "array") },
    formats::row("pgm", "PGM (grey, uncompressed)", ".pgm", "array"),
    formats::row("pam", "PAM (uncompressed)", ".pam", "array"),
    formats::row("pfm", "PFM (float)", ".pfm", "array"),
    SaveFormat { note: "Linear light, for compositing and 3D software.", ..formats::row("exr", "OpenEXR (float)", ".exr", "array") },
    SaveFormat { note: "Linear light, for lighting 3D scenes.", ..formats::row("hdr", "Radiance HDR", ".hdr", "array") },
    SaveFormat {
        max_side: 30_000,
        icc: true,
        note: "Opens in Photoshop. At most 30,000 px a side.",
        ..formats::row("psd", "Photoshop (one layer)", ".psd", "array")
    },
    SaveFormat { note: "Textures for games and 3D software.", ..formats::row("dds", "DDS (uncompressed)", ".dds", "array") },
    SaveFormat { icc: true, note: "Fitted onto square icons of 16 to 1,024 px.", ..formats::row("icns", "ICNS (Apple icon)", ".icns", "array") },
    SaveFormat { note: "Fitted onto square pointers of up to 256 px.", ..formats::row("cur", "CUR (Windows pointer)", ".cur", "array") },
    // (The bytes of a row, an even number, are held in 16 bits.)
    SaveFormat { max_side: 65_534, note: "For very old software.", ..formats::row("pcx", "PCX", ".pcx", "array") },
    SaveFormat { max_side: 65_535, note: "For old graphics workstations.", ..formats::row("sgi", "SGI", ".sgi", "array") },
    SaveFormat { note: "Black and white dots only.", ..formats::row("wbmp", "WBMP (black and white)", ".wbmp", "array") },
    SaveFormat { note: "Black and white dots only.", ..formats::row("xbm", "XBM (black and white)", ".xbm", "array") },
    SaveFormat { note: "Only 256 colours: photos may look grainy.", ..formats::row("xpm", "XPM (256 colours)", ".xpm", "array") },
    SaveFormat { max_side: 65_535, ..formats::row("jls", "JPEG-LS (lossless)", ".jls", "array") },
];

/// Whether one of `MORE` is built. A constant, so that a program without any
/// doesn't carry their rows.
const SOME_MORE: bool = {
    let (mut some, mut i) = (false, formats::SAVE.len());
    while i < TABLE.len() {
        some |= TABLE[i].ready;
        i += 1;
    }
    some
};

/// The row of `MORE` that `wanted` picks, once its writer is built: until then
/// nothing offers the format. (`formats::save` and `format_for_path` ask this.)
pub(super) fn more(wanted: impl Fn(&SaveFormat) -> bool) -> Option<&'static SaveFormat> {
    if !SOME_MORE {
        return None;
    }
    MORE.iter().find(|f| wanted(f) && ready(f.key))
}

/// The table's row for a save key.
pub fn of(key: &str) -> Option<&'static Row> {
    TABLE.iter().find(|r| r.key == key)
}

/// The side of the largest icon in a file made of a picture of `w` x `h`
/// pixels; None: the format has no icons.
pub fn icon_side(key: &str, w: u32, h: u32) -> Option<u32> {
    let side = w.max(h).min(of(key)?.keeps.square?);
    Some(if key == "icns" { icns::largest(side) } else { side })
}

/// Whether pictures can be saved in this format now.
pub fn ready(key: &str) -> bool {
    WRITERS.contains(&key) || of(key).is_some_and(|r| r.ready)
}

/// Write `page` in format `key`, one of the table's own writers, to the
/// `.part` file. Nothing is left of it after a failure or a cancel.
pub fn save(part: &Path, key: &'static str, page: &Page) -> Result<(), Refusal> {
    let Some(write) = of(key).filter(|r| r.ready).and_then(|r| r.write) else { return Err(not_yet(key)) };
    write_part(part, |out| write(page, out))
}

/// The same into memory: `held` is the file then.
pub(super) fn save_in_memory(held: &Mutex<Vec<u8>>, key: &'static str, page: &Page) -> Result<(), Refusal> {
    let Some(write) = of(key).filter(|r| r.ready).and_then(|r| r.write) else { return Err(not_yet(key)) };
    let about = match page.pixels {
        Pixels::Plain(view) => view.w as usize * view.h as usize * 3,
        Pixels::Rich(picture) => picture.samples.bytes().len(),
    };
    // (Asked for at once: a `Vec` that grows ends the program when it is refused.)
    let mut file = Vec::new();
    file.try_reserve_exact(about + (1 << 16)).map_err(|_| Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE)))?;
    let mut out = io::Cursor::new(file);
    write(page, &mut out)?;
    *held.lock().unwrap_or_else(PoisonError::into_inner) = out.into_inner();
    Ok(())
}

/// What `write` writes, as the `.part` file: gone after a failure.
fn write_part(part: &Path, write: impl FnOnce(&mut dyn Out) -> Result<(), Refusal>) -> Result<(), Refusal> {
    let mut out = match File::create(part).and_then(|file| Buffered::new(1 << 20, file)) {
        Ok(out) => out,
        Err(e) => {
            target::remove(part);
            return Err(io_refusal(e));
        }
    };
    let written = write(&mut out).and_then(|()| out.flush().map_err(io_refusal));
    // The file is closed before it is removed or replaced. One that is given up is cut to
    // nothing first, and what is in the buffer isn't written. (Windows drops the pages of a
    // file that isn't on the disk yet, 50 ms and more for 500 MB, when it is removed: of
    // several files one after the other, but of files that are cut at the same time.)
    if written.is_err() {
        let out = out.given_up();
        // (Elsewhere `remove` sees to that.)
        #[cfg(windows)]
        let _ = out.set_len(0);
        drop(out);
        target::remove(part);
    } else {
        drop(out);
    }
    written
}

/// The refusal for a write that failed.
pub(crate) fn io_refusal(e: io::Error) -> Refusal {
    Refusal::Words(jpeg::io_error(&e))
}

/// The answer of a writer that isn't built.
fn not_yet(key: &'static str) -> Refusal {
    let format = formats::SAVE.iter().chain(&MORE).find(|f| f.key == key);
    Refusal::NotYet(NotYet::Format(format.map_or(key, |f| f.name())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_row_for_every_save_format() {
        let formats: Vec<&SaveFormat> = formats::SAVE.iter().chain(&MORE).collect();
        assert_eq!(TABLE.iter().map(|r| r.key).collect::<Vec<_>>(), formats.iter().map(|f| f.key).collect::<Vec<_>>());
        for (i, f) in formats.iter().enumerate() {
            assert!(formats[..i].iter().all(|g| g.key != f.key && g.ext != f.ext), "{}", f.key);
            // One of 1.1.0's sixteen is always known, a new one once it can be written.
            let known = (i < formats::SAVE.len() || ready(f.key)).then_some(f.key);
            assert_eq!(formats::save(f.key).map(|g| g.key), known);
            assert_eq!(formats::format_for_path(Path::new(&format!("a{}", f.ext))).map(|g| g.key), known);
        }
        for key in WRITERS {
            assert!(ready(key) && of(key).unwrap().write.is_none(), "{key}");
        }
    }

    #[test]
    fn a_writer_that_is_not_built_says_so_and_leaves_no_file() {
        let part = std::env::temp_dir().join(format!("dfv-extra-{}.part", std::process::id()));
        let view = View { data: &[0; 3], stride: 3, w: 1, h: 1 };
        for r in TABLE.iter().filter(|r| !ready(r.key)) {
            let page = Page::new(Pixels::Plain(view));
            assert!(matches!(save(&part, r.key, &page), Err(Refusal::NotYet(NotYet::Format(_)))), "{}", r.key);
            assert!(!part.exists());
        }
    }
}
