//! TIFF (design §5.3; T14 and T15): a page of a classic or BigTIFF file, the
//! first unless another is asked for (`pages.rs`; P6-F6). Python's `_plan_tiff` / `_tiff_facts` / `_tiff_plan`
//! (imaging.py:883-1039), `_RawRows` (:588-637), `_tiff_filler`
//! (:1427-1459) and `_plan_whole_tiff` (:1041-1115), with tifffile's reading
//! of the IFD (`ifd.rs`), its `TiffPage.decode` and imagecodecs' codecs
//! (`lzw.rs`, `strips.rs`, `samples.rs`), and `formats.tiff_stretch`
//! (`tone.rs`).
//!
//! - Grey or RGB in strips or tiles, samples of any type tifffile reads
//!   (1 to 64 bits, signed, floats), uncompressed, LZW, deflate, PackBits,
//!   ZSTD or LZMA, predictor 1, 2 or 3: the band-by-band plan, as `_tiff_plan`.
//! - JPEG pieces (compression 7, and 6) on 8-bit grey or RGB pages, as
//!   `_tiff_plan` decodes them (`jpeg.rs`).
//! - What `_tiff_plan` leaves (palette, CMYK, YCbCr, MinIsWhite, planes
//!   stored apart, a picture stored turned, one giant strip): read whole
//!   (`whole.rs`) when libvips can't take it (`_vips_ok` false), as Python's
//!   planner order has it (`_plan_vips` comes first).
//!
//! Anything else is refused in words that are final, after the facts and the
//! incomplete check have been read as Python reads them (design §5.3, "Order
//! matters").

pub mod ifd;
pub mod inside;
pub mod jpeg;
mod lab;
pub mod lzw;
pub mod predictor;
pub mod samples;
mod scale;
pub mod strips;
pub mod pages;
mod stream;
mod tall;
pub mod tone;
pub(crate) mod view;
pub(crate) mod libtiff;
pub(crate) mod rich;
mod vips;
/// The `how` of a TIFF Python reads with libvips (`tiff/vips.rs`).
pub use vips::HOW as VIPS_HOW;
mod whole;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::budget::{Budget, LevelPlan};
use crate::colour::adobe_rgb;
use crate::error::Error;
use crate::first_look::{open_failed, read_failed};
use crate::how;
use crate::mapped::Mapped;
use crate::messages;
use crate::sniff::Kind;
use crate::store::{Fill, Header, Plan, Whole};
use crate::work::{run_tasks, stopped, with_stop};
use crate::{sane_ppi, BAND};

use self::scale::Scale;
use ifd::{FileSource, Ifd, IfdError, Numbers, Source};
use samples::{Convert, Dtype, Num};
use strips::Codec;

/// `how` for a picture read from one run of plain bytes (imaging.py:983).
pub const HOW_RAW: &str = "uncompressed TIFF";

// -- A page, as tifffile's TiffPage has it -----------------------------------------------

/// A tag value tifffile's attribute would hold.
#[derive(Clone, Debug, PartialEq)]
enum Attr {
    Absent,
    One(u64),
    /// Several values, a negative or fractional one, or one of another type:
    /// Python's `int(...)` on it fails or gives what no reader here takes.
    Odd,
}

/// What the planner needs of a page (tifffile's attributes).
#[derive(Clone, Debug)]
pub struct Page {
    pub width: u64,
    pub height: u64,
    /// BitsPerSample: None when the samples differ in depth (a tuple in tifffile).
    pub bits: Option<u64>,
    pub spp: u64,
    /// SampleFormat: None when the samples differ.
    pub sampleformat: Option<u64>,
    pub compression: u64,
    pub predictor: u64,
    pub planar: u64,
    pub fillorder: u64,
    pub photometric: u64,
    pub imagedepth: u64,
    pub tilewidth: u64,
    pub tilelength: u64,
    pub rowsperstrip: u64,
    pub offsets: Vec<u64>,
    pub counts: Vec<u64>,
    pub extrasamples: Vec<u64>,
    pub orientation: Option<u64>,
    pub icc: Option<Vec<u8>>,
    pub ppi: Option<f64>,
    /// YCbCrSubSampling (530), when present.
    pub subsampling: Option<Vec<u64>>,
    /// T4Options (292) or T6Options (293), by the compression.
    pub fax_options: u64,
    /// The JPEG 2000 in its pieces may be luminance and colour differences
    /// (`photometric` is 2 then: they are read as red, green and blue).
    pub differences: bool,
    /// The file's byte order is little-endian.
    pub little: bool,
    /// Something tifffile would hold that no reader here can take (see `Attr::Odd`).
    pub odd: Option<String>,
}

impl Page {
    pub fn tiled(&self) -> bool {
        self.tilewidth > 0
    }

    /// tifffile's `is_subsampled`: the YCbCrSubSampling tag says other than
    /// (1, 1), or there is none and the picture is YCbCr.
    pub fn subsampled(&self) -> bool {
        match &self.subsampling {
            Some(v) => v.as_slice() != [1, 1],
            None => self.photometric == 6,
        }
    }
}

/// Why a page can't be planned.
enum PageError {
    /// The file has only so many pages.
    NoPage(u32),
    /// The file can't be read as a TIFF at all: no reader would do better.
    Structure(String),
    /// A variant that isn't read here.
    Later(String),
    /// A tag's data lies past the end of the file (design §5.3).
    Past(u128),
    Io(std::io::Error),
}

impl From<std::io::Error> for PageError {
    fn from(e: std::io::Error) -> PageError {
        PageError::Io(e)
    }
}

impl From<IfdError> for PageError {
    fn from(e: IfdError) -> PageError {
        match e {
            IfdError::Structure(s) => PageError::Structure(s),
            IfdError::Variety(s) => PageError::Later(s),
            IfdError::Io(e) => PageError::Io(e),
        }
    }
}

/// The values of a tag, or why they can't be used.
fn numbers(ifd: &Ifd, src: &dyn Source, tag: u16) -> Result<Numbers, PageError> {
    match ifd.numbers(src, tag)? {
        Numbers::Past { end } => Err(PageError::Past(end)),
        n => Ok(n),
    }
}

/// A one-value attribute (tifffile's TAG_ATTRIBUTES, `valueof`).
fn attr(ifd: &Ifd, src: &dyn Source, tag: u16) -> Result<Attr, PageError> {
    Ok(match numbers(ifd, src, tag)? {
        Numbers::Absent => Attr::Absent,
        Numbers::Whole(v) if v.len() == 1 => Attr::One(v[0]),
        _ => Attr::Odd,
    })
}

/// A list attribute (offsets, counts, extra samples): whole numbers only.
fn list(ifd: &Ifd, src: &dyn Source, tag: u16) -> Result<Option<Result<Vec<u64>, ()>>, PageError> {
    Ok(match numbers(ifd, src, tag)? {
        Numbers::Absent => None,
        Numbers::Whole(v) => Some(Ok(v)),
        _ => Some(Err(())),
    })
}

/// BitsPerSample and SampleFormat: one value, or the first `spp` values when
/// they are all the same (TiffPage.__init__); None when they differ.
fn per_sample(ifd: &Ifd, src: &dyn Source, tag: u16, spp: u64, default: u64) -> Result<Result<Option<u64>, ()>, PageError> {
    Ok(match numbers(ifd, src, tag)? {
        Numbers::Absent => Ok(Some(default)),
        Numbers::Whole(v) if v.len() == 1 => Ok(Some(v[0])),
        Numbers::Whole(v) if !v.is_empty() => {
            let v = &v[..v.len().min(spp.max(1) as usize)];
            Ok(if v.iter().all(|&x| x == v[0]) { Some(v[0]) } else { None })
        }
        _ => Err(()),
    })
}

/// Read page `page` (from 0; TiffFile, then TiffPage.__init__ for the tags
/// used), and count the pages for `within`.
fn read_page(src: &dyn Source, page: u32, within: Duration) -> Result<(Ifd, Page, how::Count), PageError> {
    let lay = ifd::layout(src)?;
    let (at, pages) = pages::find(src, lay, page, within)?;
    let Some(first) = at else { return Err(PageError::NoPage(pages.pages)) };
    let ifd = ifd::first_ifd(src, ifd::Layout { first, ..lay })?;
    let mut odd: Option<String> = None;
    let mut note = |what: &str| {
        if odd.is_none() {
            odd = Some(what.to_string());
        }
    };
    let mut one = |tag: u16, default: u64, what: &str| -> Result<u64, PageError> {
        Ok(match attr(&ifd, src, tag)? {
            Attr::Absent => default,
            Attr::One(v) => v,
            Attr::Odd => {
                note(&format!("its {what} tag ({tag}) holds a value no reader here takes"));
                default
            }
        })
    };
    let width = one(256, 0, "ImageWidth")?;
    let height = one(257, 0, "ImageLength")?;
    let mut spp = one(277, 1, "SamplesPerPixel")?;
    let compression = one(259, 1, "Compression")?;
    let mut predictor = one(317, 1, "Predictor")?;
    let planar = one(284, 1, "PlanarConfiguration")?;
    let fillorder = one(266, 1, "FillOrder")?;
    let mut photometric = one(262, 0, "PhotometricInterpretation")?;
    let imagedepth = one(32997, 1, "ImageDepth")?;
    let fax_options = match compression {
        3 => one(292, 0, "T4Options")?,
        4 => one(293, 0, "T6Options")?,
        _ => 0,
    };
    let tilewidth = one(322, 0, "TileWidth")?;
    let tilelength = one(323, 0, "TileLength")?;
    let rps_tag = numbers(&ifd, src, 278)?;
    let orientation = match attr(&ifd, src, 274)? {
        Attr::Absent => None,
        Attr::One(v) => Some(v),
        Attr::Odd => {
            note("its Orientation tag (274) holds a value no reader here takes");
            None
        }
    };
    let mut bits = match per_sample(&ifd, src, 258, spp, 1)? {
        Ok(b) => b,
        Err(()) => {
            note("its BitsPerSample tag (258) holds a value no reader here takes");
            Some(1)
        }
    };
    let sampleformat = match per_sample(&ifd, src, 339, spp, 1)? {
        Ok(f) => f,
        Err(()) => {
            note("its SampleFormat tag (339) holds a value no reader here takes");
            Some(1)
        }
    };
    if compression == 1 && predictor != 1 {
        predictor = 1; // tifffile: libtiff ignores a predictor for uncompressed data
    }
    // TileOffsets, else StripOffsets, else JPEGInterchangeFormat; the same for the counts.
    let mut pick = |tags: [u16; 3], what: &str| -> Result<Vec<u64>, PageError> {
        for tag in tags {
            match list(&ifd, src, tag)? {
                None => continue,
                Some(Ok(v)) => return Ok(v),
                Some(Err(())) => {
                    note(&format!("its {what} tag ({tag}) holds values no reader here takes"));
                    return Ok(Vec::new());
                }
            }
        }
        Ok(Vec::new())
    };
    let offsets = pick([324, 273, 513], "data offsets")?;
    let mut counts = pick([325, 279, 514], "data byte counts")?;
    if let (true, Some(bits)) = (counts.is_empty(), bits) {
        // tifffile puts the whole picture's size there: one piece. (Its rows end at whole
        // bytes; tifffile has nothing at all for fewer than 8 bits.)
        let row = (width as u128).saturating_mul(spp as u128).saturating_mul(bits as u128).div_ceil(8);
        let size = [height, imagedepth].iter().fold(row, |a, &b| a.saturating_mul(b as u128)).min(u64::MAX as u128) as u64;
        let rest = src.size().saturating_sub(offsets.first().copied().unwrap_or(0));
        counts = vec![match offsets[..] {
            // How much a packed one takes nobody knows: up to the file's end, as
            // libtiff has it (what is past the picture's rows isn't looked at).
            [_] if compression != 1 && rest > 0 => rest,
            _ if compression != 1 => size.min(rest),
            _ => size,
        }];
    }
    let extrasamples = match list(&ifd, src, 338)? {
        None => Vec::new(),
        Some(Ok(v)) => v,
        Some(Err(())) => {
            note("its ExtraSamples tag (338) holds values no reader here takes");
            Vec::new()
        }
    };
    // RowsPerStrip (TiffPage.__init__): none for tiles; the picture's height
    // when absent or listed more than once; never more than the height.
    let rowsperstrip = if ifd.has(322) {
        0
    } else if ifd.has(257) {
        let rps = match &rps_tag {
            Numbers::Whole(v) if v.len() == 1 => v[0],
            Numbers::Absent => height,
            n if n.floats().is_some_and(|v| v.len() > 1) => height,
            _ => {
                note("its RowsPerStrip tag (278) holds a value no reader here takes");
                height
            }
        };
        rps.min(height)
    } else {
        match &rps_tag {
            Numbers::Whole(v) if v.len() == 1 => v[0],
            _ => u32::MAX as u64,
        }
    };
    // InterColorProfile: bytes (BYTE or UNDEFINED).
    let icc = match ifd.value(src, 34675)? {
        ifd::Value::Absent => None,
        ifd::Value::Past { end } => return Err(PageError::Past(end)),
        ifd::Value::Bytes(b) => match ifd.entry(34675).map(|e| e.typ) {
            Some(1 | 7) => Some(b),
            _ => {
                note("its InterColorProfile tag (34675) is not bytes");
                None
            }
        },
    };
    // ppi = sane_ppi(xres[0] / xres[1] * {2: 1.0, 3: 2.54}[unit]); any failure gives None.
    let subsampling = match numbers(&ifd, src, 530)? {
        Numbers::Absent => None,
        Numbers::Whole(v) => Some(v),
        _ => Some(Vec::new()),
    };
    let unit = numbers(&ifd, src, 296)?;
    let xres = numbers(&ifd, src, 282)?;
    let ppi = (|| {
        let unit = match unit {
            Numbers::Absent => 2.0,
            ref n => {
                let v = n.floats()?;
                if v.len() != 1 {
                    return None;
                }
                v[0].trunc()
            }
        };
        let factor = if unit == 2.0 {
            1.0
        } else if unit == 3.0 {
            2.54
        } else {
            return None;
        };
        let x = xres.floats()?;
        if x.len() < 2 || x[1] == 0.0 {
            return None;
        }
        sane_ppi(x[0] / x[1] * factor)
    })();
    if compression == 6 {
        // tifffile's old-style JPEG rules (libtiff's tif_dirread.c): no
        // photometric, or RGB, is YCbCr; 8 bits and 3 samples when not given.
        if !ifd.has(262) || photometric == 2 {
            photometric = 6;
        }
        if !ifd.has(258) {
            bits = Some(8);
        }
        if !ifd.has(277) && matches!(photometric, 0 | 1 | 2 | 6) {
            spp = 3;
        }
    }
    // (L* has no sign and a* and b* have one: `lab.rs` knows. They may be said to differ so.)
    let sampleformat = if lab::is_lab(photometric) { sampleformat.or(Some(1)) } else { sampleformat };
    let mut differences = false;
    if inside::pictures(compression) && matches!(photometric, 2 | 6) {
        differences = inside::jpeg_2000(compression) && (photometric == 6 || compression == 33003);
        photometric = 2;
    }
    // (Cameras write no profile when they are set to Adobe RGB: P6-C1.)
    let by_exif = matches!(photometric, 2 | 6) && !ifd.has(34675) && adobe_rgb::said_in(src, &ifd) == Some(true);
    let icc = if by_exif { Some(adobe_rgb::PROFILE.to_vec()) } else { icc };
    let page = Page {
        width,
        height,
        bits,
        spp,
        sampleformat,
        compression,
        predictor,
        planar,
        fillorder,
        photometric,
        imagedepth,
        tilewidth,
        tilelength,
        rowsperstrip,
        offsets,
        counts,
        extrasamples,
        orientation,
        icc,
        ppi,
        subsampling,
        fax_options,
        differences,
        little: ifd.layout.little,
        odd,
    };
    Ok((ifd, page, pages))
}

/// `_tiff_data_end` (imaging.py:461-480): the byte where the page's pixel
/// data ends, going by its strips or tiles, computed in floats as Python
/// does. An uncompressed strip counts as long as its rows, whatever its
/// byte count says.
pub fn data_end(p: &Page) -> u128 {
    let count = p.offsets.len().min(p.counts.len());
    if count == 0 {
        return 0;
    }
    let bits = p.bits.unwrap_or(0);
    let clip = p.compression == 1 && !p.tiled() && p.rowsperstrip != 0 && bits % 8 == 0;
    let mut per_row = 0f64;
    let mut strips = 0u64;
    if clip {
        let mut r = p.width * bits / 8;
        if p.planar == 1 {
            r *= p.spp;
        }
        per_row = r as f64;
        strips = p.height.div_ceil(p.rowsperstrip);
    }
    let mut end = 0f64;
    for i in 0..count {
        let start = p.offsets[i] as f64;
        let mut size = p.counts[i] as f64;
        if clip {
            let k = if strips == 0 { 0 } else { i as u64 % strips };
            let rows = (p.rowsperstrip as i128).min(p.height as i128 - (k as i128) * p.rowsperstrip as i128);
            size = size.min(rows as f64 * per_row);
        }
        if size > 0.0 {
            end = end.max(start + size);
        }
    }
    end as u128
}

/// What `_tiff_facts` leaves besides the header fields: colour channels, the
/// alpha sample, whether it is premultiplied, the orientation, and
/// `_vips_ok` (imaging.py:883-925).
struct Facts {
    colours: u64,
    alpha: Option<u64>,
    premultiplied: bool,
    turn: u64,
    vips_ok: bool,
    /// tifffile's `page.dtype`.
    dtype: Option<Dtype>,
}

fn facts(p: &Page) -> Facts {
    let colours = match p.photometric {
        2 | 6 => 3,
        8..=10 if p.spp >= 3 => 3,
        5 => 4,
        _ => 1,
    };
    // (One that names more samples than a pixel has says nothing of those it has.)
    let alpha = p.extrasamples.iter().position(|&e| e == 1 || e == 2).map(|i| colours + i as u64).filter(|&a| a < p.spp);
    let premultiplied = alpha.is_some_and(|a| p.extrasamples[(a - colours) as usize] == 1);
    let bits = p.bits;
    let dtype = samples::dtype(p.sampleformat, bits);
    let ours = matches!(p.photometric, 1 | 2) && dtype.is_some_and(|d| d.uif());
    let narrow = dtype.is_some_and(|d| d.narrow());
    // (32771 and 34927 are 2 and 50001 by another number.)
    let vips_ok = matches!(p.compression, 1 | 2 | 3 | 4 | 5 | 7 | 8 | 32946 | 32771 | 32773 | 34927 | 50001)
        && matches!(bits, Some(1 | 2 | 4 | 8 | 16 | 32 | 64))
        && !(p.tiled() && p.spp > 1 && p.planar != 1)
        && !(ours && (!narrow || (p.spp > colours && (alpha, p.spp) != (Some(colours), colours + 1))));
    let turn = p.orientation.unwrap_or(1);
    Facts { colours, alpha, premultiplied, turn: if (2..=8).contains(&turn) { turn } else { 1 }, vips_ok, dtype }
}

// -- Plans --------------------------------------------------------------------------------

/// A TIFF that no reader here takes: `_unreadable(kind)` with the reason, final.
fn later(kind: Kind, why: &str) -> Error {
    Error::unreadable(messages::unreadable_kind(kind.display_name()), [format!("dfv_engine: {why}")]).final_()
}

/// Why `_tiff_plan` gave no plan.
enum NoPlan {
    /// Python's `_tiff_plan` returns None (or raises, not Damaged): libvips
    /// comes next, or the whole-TIFF reader when libvips can't take it.
    Python(String),
    /// A layout or type that `_tiff_plan`'s reader here doesn't follow: as
    /// `Python` (P5-9).
    Later(String),
    /// An error no reader would do better on (Damaged, memory).
    Error(Error),
}

/// The profile that the header of the TIFF `file` gives for its first page (`Header::icc`).
pub(crate) fn profile_of(file: &Path) -> Option<Vec<u8>> {
    let fh = File::open(file).ok()?;
    let size = fh.metadata().ok()?.len();
    let page = read_page(&FileSource { file: fh, size }, 0, Duration::ZERO);
    if let Err(PageError::Io(e)) = &page {
        // (That tells the `Reading` this is in, if the drive went away.)
        read_failed(e, file);
    }
    page.ok()?.1.icc
}

/// `_plan_tiff` (imaging.py:927-947), `_tiff_plan` (:949-1039) and, for
/// what that leaves and libvips can't read, `_plan_whole_tiff`
/// (:1041-1115). Ok(None) when the file does not start like a TIFF.
pub(crate) fn plan_tiff(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    let mut header = Header::new(path, kind);
    let file = header.file.clone();
    let fh = File::open(&file).map_err(|e| open_failed(&e, &file))?;
    let size = fh.metadata().map_err(|e| open_failed(&e, &file))?.len();
    let src = FileSource { file: fh, size };
    let io = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::Interrupted if stopped() => Error::cancelled(),
        _ => read_failed(&e, &file).unwrap_or_else(|| Error::value(e.to_string())),
    };
    let mut two = [0u8; 2];
    let got = src.read_at(0, &mut two).map_err(io)?;
    if got < 2 || !matches!(&two, b"II" | b"MM" | b"EP") {
        return Ok(None); // what tifffile itself would turn down
    }
    let page = how::asked().page;
    let (ifd, p, pages) = match read_page(&src, page, pages::COUNT) {
        Ok(page) => page,
        Err(PageError::NoPage(pages)) => return Err(how::no_such_page(page, pages).final_()),
        Err(PageError::Structure(words)) => return Err(Error::value(words)),
        Err(PageError::Later(words)) => return Err(later(kind, &words)),
        Err(PageError::Past(end)) => return Err(Error::damaged(messages::incomplete("TIFF", size, end))),
        Err(PageError::Io(e)) => return Err(io(e)),
    };
    // _tiff_facts: int(bitspersample) first (a tuple fails at once) ...
    let Some(bits) = p.bits else { return Err(later(kind, "its samples differ in depth")) };
    (header.pages, header.more_pages) = (pages.pages, pages.more);
    header.height = clamp(p.height);
    header.width = clamp(p.width);
    header.bits = bits.min(u8::MAX as u64) as u8;
    header.icc = p.icc.as_deref().map(crate::room::profile);
    header.ppi = p.ppi;
    // ... then the incomplete check, before anything decides that the file is not for this reader.
    let end = data_end(&p);
    if end > size as u128 {
        return Err(Error::damaged(messages::incomplete("TIFF", size, end)));
    }
    let f = facts(&p);
    header.grey = f.colours == 1 && p.photometric != 3;
    header.alpha = f.alpha.is_some();
    header.more = rich::more(&src, &ifd, &p);
    let (w, h) = (p.width, p.height);
    if w == 0 && h == 0 && first_is_jpeg(&src, &p) {
        // tifffile takes the size from the JPEG data then (camera RAWs).
        return Err(later(kind, "its size is only in its JPEG data"));
    }
    if w == 0 || h == 0 {
        // tifffile shapes no strips for it, and no reader opens it.
        let which = if page == 0 { "first page".to_string() } else { format!("page {}", page as u64 + 1) };
        return Err(Error::value(format!("the TIFF's {which} is {w} x {h} pixels")));
    }
    if p.spp == 0 {
        return Err(Error::value("the TIFF's pixels have no samples"));
    }
    if let Some(why) = &p.odd {
        return Err(later(kind, why));
    }
    if header.width as u64 != p.width || header.height as u64 != p.height {
        return Err(later(kind, "it is wider or taller than 4,294,967,295 pixels"));
    }
    if let Some((listed, needed)) = hardly_listed(&p, size) {
        return Err(Error::damaged(messages::tiff_too_few_pieces(w, h, listed, needed)));
    }
    if cannot_hold(&p, size) {
        return Err(Error::damaged(messages::INCOMPLETE));
    }
    if far_beyond(&p) {
        return Err(Error::value("the TIFF's tiles are far larger than its picture"));
    }
    let whole_header = header.clone();
    match tiff_plan(&src, &ifd, &p, &f, &mut header, budget, Roads::default()) {
        Ok(plan) => Ok(Some((header, plan))),
        Err(NoPlan::Error(e)) => Err(e),
        Err(NoPlan::Python(why) | NoPlan::Later(why)) => {
            let mut refused = None;
            if f.vips_ok {
                // Python's next reader is libvips (`_plan_vips`); when it
                // refuses the header, or a page isn't followed there, the
                // whole-TIFF read.
                match vips::plan(&src, &ifd, &p, &whole_header, budget) {
                    Ok(planned) => return Ok(Some(planned)),
                    Err(vips::Refused::Error(e)) => return Err(e),
                    Err(vips::Refused::Later(w) | vips::Refused::Header(w)) => {
                        crate::work::next_reader();
                        refused = Some(w);
                    }
                }
            }
            match whole::plan_whole(&src, &ifd, &p, &whole_header, budget) {
                Ok(planned) => Ok(Some(planned)),
                Err(whole::Refused::Error(e)) => Err(e),
                Err(whole::Refused::Later(other) | whole::Refused::Fails(other)) => match refused {
                    Some(w) => Err(later(kind, &format!("{w}, and {other}"))),
                    None if other == why => Err(later(kind, &why)),
                    None => Err(later(kind, &format!("{why}, and {other}"))),
                },
            }
        }
    }
}

/// `work` on `n` threads of its own that share what there is to do, or on as many
/// as the system gives: one that is out of memory may refuse a thread, and then
/// the others do its part, at the last this one.
fn on_threads(n: usize, work: impl Fn() + Sync) {
    std::thread::scope(|scope| {
        for _ in 1..n {
            let _ = dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().spawn_scoped(scope, &work));
        }
        work();
    })
}

/// What a strip or a tile unpacks to, in bytes: as the file has it, and its
/// samples (of less than 8 bits one a byte).
fn piece_bytes(p: &Page) -> (u128, u128) {
    let (rows, cols) = if p.tiled() { (p.tilelength, p.tilewidth) } else { (p.rowsperstrip.min(p.height), p.width) };
    let row = (cols as u128).saturating_mul(if p.planar == 2 { 1 } else { p.spp } as u128);
    let bits = p.bits.unwrap_or(0) as u128;
    let of = |row: u128| row.saturating_mul(rows as u128);
    (of(row.saturating_mul(bits).div_ceil(8)), of(row.saturating_mul(bits.div_ceil(8))))
}

/// Bytes of samples that the file doesn't have to answer for.
const SMALL: u128 = 256 << 20;

/// Whether tiles that are large ones show next to nothing of what is in them:
/// that takes minutes to unpack, and no program makes them so.
fn far_beyond(p: &Page) -> bool {
    let all = p.tilelength as u128 * p.tilewidth as u128;
    let seen = p.tilelength.min(p.height) as u128 * p.tilewidth.min(p.width) as u128;
    p.tiled() && piece_bytes(p).1 > SMALL && all > 16 * seen
}

/// How many strips or tiles the file lists, and how many a picture of its size has, if it
/// lists next to none of them: a changed byte in the size can ask for 240 GB of scratch file,
/// and for an hour, for the sake of 12 tiles. (What is left out on purpose is listed, with no
/// bytes. Rows as they are may all be there, in strips that say less.)
fn hardly_listed(p: &Page, size: u64) -> Option<(u64, u64)> {
    let (rows, cols) = if p.tiled() { (p.tilelength, p.tilewidth) } else { (p.rowsperstrip.min(p.height), p.width) };
    let planes = if p.planar == 2 { p.spp } else { 1 };
    let needed = (p.height.div_ceil(rows.max(1)) as u128 * p.width.div_ceil(cols.max(1)) as u128).saturating_mul(planes as u128);
    let listed = p.offsets.len().max(p.counts.len()) as u128;
    let (stored, samples) = piece_bytes(p);
    let there = !p.tiled() && p.compression == 1 && needed.saturating_mul(stored) <= size as u128;
    let hardly = needed > 16 * listed.max(1) && needed.saturating_mul(samples) > 16 * SMALL && !there;
    hardly.then(|| (listed as u64, needed.min(u64::MAX as u128) as u64))
}

/// Whether a strip or tile, or all of them, is said to be larger than any of
/// the file's `size` bytes can unpack to: a changed byte in a header can ask
/// for more memory than there is, and for minutes. Small ones are read, for
/// what they hold.
fn cannot_hold(p: &Page, size: u64) -> bool {
    // (A JPEG has 65,535 rows at most, as long. Past that there is nothing but what it costs.)
    let (rows, cols) = if p.tiled() { (p.tilelength, p.tilewidth) } else { (p.rowsperstrip.min(p.height), p.width) };
    if matches!(p.compression, 6 | 7) && rows.max(cols) > 0xFFFF && piece_bytes(p).1 > 4 * SMALL {
        return true;
    }
    // Of a byte at most, by compression.
    let most = match p.compression {
        1 => 1,
        // 128 bytes in two.
        32773 => 64,
        // The longest string of 4,096 codes, in 12 bits.
        5 => 4096,
        // 258 bytes in two bits.
        8 | 32946 => 1032,
        // A block of 128 KB in four bytes.
        50000 | 34926 => 1 << 15,
        // A row in a bit, and 2,560 pixels in 14 (9 where rows start at a byte).
        3 | 4 => p.width.div_ceil(8).saturating_mul(8).max(278) as u128,
        2 | 32771 => 278,
        // 273 bytes in 14 decisions, each of a 45th of a bit at least: 7,090.
        34925 => 8192,
        _ => return false,
    };
    let ((piece, samples), longest) = (piece_bytes(p), p.counts.iter().copied().max().unwrap_or(0));
    // (Rows as they are may go on past what a strip is said to have.)
    let held = if p.compression == 1 { size.saturating_sub(p.offsets.iter().copied().min().unwrap_or(0)) } else { longest };
    if longest > 0 && samples > SMALL && piece > held as u128 * most {
        return true;
    }
    // (Those of no bytes are left out on purpose, by GDAL for one.)
    let count = p.counts.iter().filter(|&&c| c > 0).count() as u128;
    let held = if p.compression == 1 { size as u128 * 64 } else { p.counts.iter().map(|&c| c as u128).sum::<u128>() * most };
    samples.saturating_mul(count) > SMALL && piece.saturating_mul(count) > held
}

/// The refusal of a page of which not even one piece can be had: the file
/// hasn't got it, or it doesn't fit into the memory, unpacked, and once more
/// where its samples are made of what that gives.
fn piece_fits(p: &Page, size: u64, spec: &Spec, budget: Budget) -> Result<(), Error> {
    if cannot_hold(p, size) {
        return Err(Error::damaged(messages::INCOMPLETE));
    }
    let (stored, samples) = piece_bytes(p);
    let need = samples.saturating_add(if spec.in_two_steps() { stored } else { 0 });
    if need > budget.ram as u128 {
        return Err(Error::too_big(messages::check_need("TIFF", p.width, p.height, need as f64, budget.ram as f64)));
    }
    Ok(())
}

/// Whether the first listed piece starts `FF D8` (tifffile reads a page's
/// missing size from such a piece).
fn first_is_jpeg(src: &FileSource, p: &Page) -> bool {
    let (Some(&o), Some(_)) = (p.offsets.first(), p.counts.first()) else { return false };
    let mut two = [0u8; 2];
    matches!(src.read_at(o, &mut two), Ok(2)) && two == [0xFF, 0xD8]
}

/// `_tiff_plan`'s `depth` words: "" for 8 bits, "{bits}-bit float " or
/// "{bits}-bit " otherwise.
fn depth_words(bits: u64, dt: Dtype) -> String {
    if bits == 8 {
        String::new()
    } else if dt.num == Num::F {
        format!("{bits}-bit float ")
    } else {
        format!("{bits}-bit ")
    }
}

/// How the pieces of a page are decoded, or why they can't be here.
fn spec_for(p: &Page, dt: Dtype, bits: u64, spp: usize) -> Result<Spec, String> {
    if dt.num == Num::Other {
        return Err("its samples are complex numbers".into());
    }
    if dt.num == Num::F && bits == 24 && p.predictor != 1 && p.compression != 1 {
        // tifffile: "unpredicting float24 not supported"
        return Err("its 24-bit floats are stored with a predictor".into());
    }
    if let Some(codec) = inside::codec(p, dt, bits, spp)? {
        return Ok(Spec {
            codec,
            dtype: dt,
            bits: bits as u32,
            spp,
            // (These give a machine's own numbers.)
            little: true,
            predictor: 1,
            reverse: false,
            jpeg: None,
            libtiff: false,
            lzma: strips::Dictionaries::ANY,
        });
    }
    let Some(codec) = Codec::from_tiff(p.compression) else {
        return Err(format!("compression {} ({}) is not read here", p.compression, compression_name(p.compression)));
    };
    if p.subsampled() {
        // tifffile: "chroma subsampling not supported without JPEG compression"
        return Err("its colour is subsampled".into());
    }
    let predictor = if codec == Codec::None { 1 } else { p.predictor };
    match predictor {
        // (2 on floats: their bits as whole numbers, as libtiff has it and
        // libvips writes them.)
        1 | 2 => {}
        3 if dt.num == Num::F => {}
        n => return Err(format!("predictor {n} on {bits}-bit samples is not read here")),
    }
    Ok(Spec {
        codec,
        dtype: dt,
        bits: bits as u32,
        spp,
        little: p.little,
        predictor: predictor as u8,
        reverse: p.fillorder == 2,
        jpeg: None,
        libtiff: false,
        lzma: strips::Dictionaries::ANY,
    })
}

/// The spec for JPEG pieces (compression 7 or 6) on a page `_tiff_plan`
/// takes: tifffile ignores the predictor and FillOrder for JPEG, and
/// imagecodecs' libjpeg-turbo gives 8-bit grey or RGB. `jfif`: the first
/// piece is JFIF (`jpeg::is_jfif` on the file).
fn jpeg_spec_for(p: &Page, f: &Facts, dt: Dtype, bits: u64, jfif: bool) -> Result<Spec, String> {
    if bits != 8 || dt.num != Num::U || dt.size != 1 {
        return Err(format!("its JPEG pieces hold {bits}-bit samples"));
    }
    if p.spp != f.colours {
        return Err("its JPEG pieces hold samples past the colour ones".into());
    }
    // tifffile's jpeg_decode_colorspace: RGB components unless the first piece is JFIF.
    let force_rgb = p.extrasamples.is_empty() && p.photometric == 2 && !jfif;
    Ok(Spec {
        codec: Codec::Jpeg,
        dtype: dt,
        bits: 8,
        spp: p.spp as usize,
        little: p.little,
        predictor: 1,
        reverse: false,
        jpeg: Some(jpeg::JpegPage { bands: p.spp as u8, force_rgb, tiled: p.tiled() }),
        libtiff: false,
        lzma: strips::Dictionaries::ANY,
    })
}

/// `_tiff_plan` (imaging.py:949-1039): the raw path or strips and tiles.
fn tiff_plan(src: &FileSource, ifd: &Ifd, p: &Page, f: &Facts, header: &mut Header, budget: Budget, roads: Roads) -> Result<Plan, NoPlan> {
    let size = src.size;
    let (w, h) = (p.width, p.height);
    let bits = p.bits.unwrap_or(0);
    // Black and white (a drawing by fax, mostly) that has to be held reduced: libvips' road, whose it is
    // else, needs room for all of it, and can't read a part again. (`header`'s sizes fit into 32 bits.)
    let ink = bits == 1
        && p.spp == 1
        && matches!(p.photometric, 0 | 1)
        && !matches!(p.compression, 6 | 7)
        && p.predictor == 1
        && LevelPlan::new(w as u32, h as u32, budget.ram, false).top > 0;
    let simple = matches!(p.photometric, 1 | 2) && f.dtype.is_some_and(|d| d.uif()) && p.spp >= f.colours;
    if !(ink || simple) || p.imagedepth != 1 {
        return Err(NoPlan::Python(format!(
            "photometric interpretation {} with these samples is not read band by band",
            p.photometric
        )));
    }
    if p.spp > 1 && p.planar != 1 {
        return Err(NoPlan::Python("its colour planes are stored apart".into()));
    }
    if f.turn != 1 {
        return Err(NoPlan::Python(format!("it is stored turned (orientation {})", f.turn)));
    }
    let dt = f.dtype.filter(|_| !ink).unwrap_or(Dtype::U8);
    let wide = !dt.narrow();
    let spp = p.spp as usize;
    let jpeg = matches!(p.compression, 6 | 7);
    let spec = if jpeg {
        None // (decided below, once the file is mapped)
    } else {
        Some(spec_for(p, dt, bits, spp).map_err(NoPlan::Later)?)
    };
    let (colours, alpha) = (f.colours as usize, f.alpha.map(|a| a as usize));
    header.streamable = f.vips_ok;
    let depth = depth_words(bits, dt);
    let premultiplied = f.premultiplied;
    let turned = p.photometric == 0;
    let converts = move |stretch| match ink {
        true => Convert::ink(turned),
        false => Convert::new(dt, bits, spp, colours, alpha, premultiplied, stretch),
    };
    let scale = Scale { dt, colours, alpha, premultiplied };
    // Whether the decoded samples are the picture already.
    let plain = !wide && converts(None).plain();
    // Before `opening` bytes are taken only to open the file: a look ends here,
    // unless they are few. (Many files may be looked at at once.)
    let look_at = |opening: u128, scratch: u128, band_h: u32| {
        const FEW: u128 = 1 << 20;
        if opening <= FEW {
            return Ok(());
        }
        let bytes = how::long(opening.max(w as u128 * h as u128 * 3));
        let (width, height, tasks) = (w as u32, h as u32, (h as u32).div_ceil(band_h));
        how::takes(how::Decodes { width, height, full: None, bytes, scratch: how::long(scratch), tasks, spreads: true }).map_err(NoPlan::Error)
    };

    // Stored as plain numbers in one run: read with plain file reads (imaging.py:968-986).
    // (With its bits the other way round it is one strip after another.)
    let raw = spec.is_some_and(|s| s.codec == Codec::None && !s.reverse);
    if raw && !p.tiled() && p.predictor == 1 && bits == dt.size as u64 * 8 && contiguous(p) {
        let offset = p.offsets[0];
        let need = offset as u128 + h as u128 * w as u128 * spp as u128 * dt.size as u128;
        if need > size as u128 {
            return Err(NoPlan::Error(Error::damaged(messages::incomplete("TIFF", size, need))));
        }
        let scratch = if plain {
            0
        } else {
            BAND as u128 * w as u128 * spp.max(3) as u128 * if wide { 24 } else { 4 }
        };
        let stretch = if wide {
            let step = sample_step(h, w, f.colours) as u64;
            look_at(h.div_ceil(step) as u128 * w.div_ceil(step) as u128 * f.colours as u128 * STRETCHED, scratch, BAND)?;
            let sample = raw_sample(src, offset, w, h, spp, &scale, p.little, budget.workers).map_err(|e| match e.kind {
                crate::ErrorKind::Memory => NoPlan::Error(e),
                _ => NoPlan::Later(format!("its pixels can't be sampled ({})", e.reason)),
            })?;
            Some(rich::known(header, scale.stretch(&sample, budget.workers).map_err(NoPlan::Error)?, dt))
        } else {
            None
        };
        let convert = converts(stretch);
        header.band_h = BAND;
        header.how = format!("{depth}{HOW_RAW}");
        if roads.view && plain && dt.size == 1 && spp == 3 && !crate::drives::may_go_away(&header.file) {
            // The samples are the frame's already: shown from the mapping
            // (PHASE4_DESIGN 6.1). A file that can't be mapped so is read, and so is one on
            // a drive that can go away: it would leave a hole in the picture on screen, and
            // the window would wait for a share that no longer answers (P6-S6).
            if let Some(view) = Mapped::open_view(&header.file).and_then(|m| view::View::new(m, offset, w as u32, h as u32)) {
                return Ok(Plan::View { view: Box::new(view) });
            }
        }
        let fill = RawRows {
            file: header.file.clone(),
            offset,
            width: w as usize,
            size: dt.size,
            little: p.little,
            convert,
            handles: Mutex::new(Vec::new()),
        };
        return Ok(Plan::Bands { fill: Box::new(fill), scratch });
    }

    // Strips or tiles (imaging.py:988-1039).
    let seg_h = if p.tiled() { p.tilelength } else { p.rowsperstrip.min(h) };
    if seg_h == 0 {
        return Err(NoPlan::Later("its strips or tiles have no rows".into()));
    }
    let piece_w = if p.tiled() { p.tilewidth } else { w };
    let across = if p.tiled() { w.div_ceil(p.tilewidth) } else { 1 };
    let needed = h.div_ceil(seg_h) as u128 * across as u128;
    if (p.offsets.len().min(p.counts.len()) as u128) < needed {
        return Err(NoPlan::Python("it lists fewer strips or tiles than its size calls for".into()));
    }
    let lcm = lcm(seg_h, BAND as u64);
    let band_h = if lcm > 4096 {
        // (libvips' road and that of whole pages have those: only one is read
        // whole as well as here, `tall`, and only when it has to be small.)
        let small = LevelPlan::new(w as u32, h as u32, budget.ram, false).top > 0;
        if seg_h > 4096 && (p.tiled() || jpeg || (f.vips_ok && !small)) {
            return Err(NoPlan::Python("its strips are over 4,096 rows tall".into()));
        }
        BAND as u64
    } else {
        lcm
    };
    if p.tiled() && (p.tilewidth > u32::MAX as u64 || p.tilelength > u32::MAX as u64) {
        return Err(NoPlan::Later("its tiles are too big".into()));
    }
    // A strip whose length the file doesn't say is not one that was left out: it goes on to where
    // libtiff has it end, as on libvips' road, with its words. (That road has the drawings, else.)
    let mut told = Told::default();
    let repaired;
    let p = if !p.tiled() && (needed == 1 || ink) {
        let row = (w as u128 * spp as u128 * bits as u128).div_ceil(8);
        let long = |n: u128| u64::try_from(n).unwrap_or(u64::MAX);
        let as_libtiff = libtiff::counts(ifd, p, long(needed), long(row), long(row.saturating_mul(seg_h as u128)), size).map_err(NoPlan::Python)?;
        told.said = as_libtiff.said.map(vips::in_words);
        repaired = told.said.is_some().then(|| Page { offsets: as_libtiff.offsets, counts: as_libtiff.counts, ..p.clone() });
        if repaired.as_ref().is_some_and(|p| cannot_hold(p, size)) {
            return Err(NoPlan::Error(Error::damaged(messages::INCOMPLETE)));
        }
        repaired.as_ref().unwrap_or(p)
    } else {
        p
    };
    // A file larger than the smaller of RAM_SHARE of free memory and 1 GiB
    // keeps no more of itself in the working set than the pieces being
    // decoded (PHASE4_DESIGN 6.2, decision 8): small pieces are read with
    // positional reads, big ones from the mapping, let go once decoded
    // (`piece_road`, measured); a smaller file is mapped.
    let listed = p.offsets.len().min(p.counts.len()).max(1);
    let mean_piece = p.counts.iter().take(listed).sum::<u64>() / listed as u64;
    let road = match roads.pieces {
        PieceRoad::Rule => piece_road_of(&header.file, size, budget.ram, mean_piece, listed),
        road => road,
    };
    let data = match road {
        PieceRoad::Read => PieceData::Reads(Reads::new(&header.file, size).map_err(NoPlan::Error)?),
        road => {
            let m = Arc::new(Mapped::open_later(&header.file, budget.ram, "TIFF").map_err(NoPlan::Error)?);
            if road == PieceRoad::Release {
                PieceData::Released(m)
            } else {
                PieceData::Mapped(m)
            }
        }
    };
    let spec = match spec {
        Some(spec) => spec,
        None => jpeg_spec_for(p, f, dt, bits, data.jfif(&p.offsets, &p.counts)).map_err(NoPlan::Later)?,
    };
    let taller = seg_h > 4096;
    // Strips that may be read a part at a time (`tall`). (Pixels of thousands of
    // samples are refused by their size as before: they take as long as so many pictures.)
    let by_parts = !p.tiled() && band_h % seg_h != 0 && spp * dt.size as usize <= 64 && stream::Stream::takes(&spec);
    if !by_parts {
        piece_fits(p, size, &spec, budget).map_err(NoPlan::Error)?;
    }
    let reads = matches!(data, PieceData::Reads(_));
    let mut pieces = Pieces {
        data,
        offsets: p.offsets.clone(),
        counts: p.counts.clone(),
        width: w as u32,
        height: h as u32,
        seg_h: seg_h as u32,
        piece_w: piece_w as u32,
        across: across as u32,
        tiled: p.tiled(),
        spec,
        told,
    };
    pieces.dictionaries(budget, 3).map_err(NoPlan::Error)?;
    header.band_h = band_h as u32;
    header.how = format!("{depth}{} TIFF", compression_name(p.compression));
    let icc = p.icc.clone();
    let told = move |s| converts(Some(tone::as_told(s, dt, alpha.is_some(), icc.as_deref())));
    let colour = if wide { tall::Colour::Stretched(scale, Box::new(told)) } else { tall::Colour::Known(converts(None)) };
    let first_fails = |words: String| match &words[..] {
        jpeg::NO_ROOM => NoPlan::Error(Error::memory(messages::NO_MEMORY_TO_READ)),
        _ => NoPlan::Python(format!("its first piece can't be decoded ({words})")),
    };
    // `sample()` raises in `_tiff_plan`: the next reader is asked.
    let not_sampled = |e: Sampled| match e {
        Sampled::Memory => NoPlan::Error(Error::memory(messages::NO_MEMORY_TO_READ)),
        Sampled::Failed(e) => NoPlan::Python(format!("its pixels can't be sampled ({e})")),
        Sampled::Short(e) => NoPlan::Later(format!("its pixels can't be sampled ({e})")),
    };
    // The pieces that the scale is taken of are unpacked side by side, as many as a tenth of the memory holds.
    let sampling = |own: u128| (budget.ram as u128 / 10 / own.max(1)).clamp(1, budget.workers.max(1) as u128);
    let (pieces, colour) = match tall::Tall::new(pieces, colour, header, budget) {
        Err(back) => back,
        Ok((tall, scratch)) => {
            look_at(tall.opening(), scratch + tall.holds() as u128, h as u32)?;
            tall.try_first().map_err(first_fails)?;
            if taller {
                header.how.push_str(" read whole");
            }
            return Ok(Plan::Whole { decode: Box::new(tall), scratch });
        }
    };
    if let Some(scratch) = tall::InTurn::takes(&pieces, header, budget) {
        let convert = match colour {
            tall::Colour::Known(convert) => {
                look_at(scratch, scratch, BAND)?;
                convert
            }
            tall::Colour::Stretched(scale, by) => {
                let take = tall::Take::of(&pieces, &scale, taller);
                let workers = sampling(scratch).min(take.of.len().max(1) as u128);
                look_at(scratch * workers + 2_000_000 * STRETCHED, scratch, BAND)?;
                let sample = pieces.sample(&scale, Some(&take), workers as usize).map_err(not_sampled)?;
                by(rich::known(header, scale.stretch(&sample, budget.workers).map_err(NoPlan::Error)?, dt))
            }
        };
        let fill = tall::InTurn::new(pieces, convert);
        fill.try_first().map_err(first_fails)?;
        return Ok(Plan::Bands { fill: Box::new(fill), scratch });
    }
    if taller {
        return Err(NoPlan::Python("its strips are over 4,096 rows tall".into()));
    }
    if by_parts {
        piece_fits(p, size, &pieces.spec, budget).map_err(NoPlan::Error)?;
    }
    let listed = pieces.offsets.len().min(pieces.counts.len());
    let first = pieces.counts[..listed].iter().position(|&n| n != 0);
    let piece = seg_h as u128 * piece_w as u128 * spp as u128 * dt.size as u128;
    let mut scratch = piece * if plain { 1 } else if wide { 4 } else { 2 };
    if let (Some(page), Some(first)) = (spec.jpeg, first) {
        // Python's figure is libjpeg's decoded piece; the engine's decoders
        // need more of their own (the two stages hold the whole piece's
        // coefficients), counted from the first piece's header. A strip
        // that is a band's rows already is decoded straight into them,
        // with no piece of its own (`Strips::fill`'s `direct`).
        let (_, _, rows, cols) = pieces.shape(first);
        let mut read = Vec::new();
        let first_bytes = pieces.bytes(first, &mut read).map_err(NoPlan::Error)?;
        let extra = jpeg::extra_memory(page, first_bytes, rows, cols) as u128;
        let direct = !p.tiled() && plain && band_h % seg_h == 0;
        let own = if direct { 0 } else { scratch };
        scratch = scratch.max(own + extra);
    }
    // Each task's decoder: with the dictionary the pieces ask for, or a picture's.
    scratch += match spec.codec {
        Codec::Lzma => pieces.spec.lzma.each as u128,
        Codec::Picture(of) => of.memory() as u128,
        _ => 0,
    };
    let largest = pieces.counts[..listed].iter().copied().max().unwrap_or(0).min(size) as u128;
    if reads {
        // Each task's buffer for the piece's bytes, as large as the largest.
        scratch += largest;
    }
    let samples = if wide { pieces.sampled(colours) as u128 * STRETCHED } else { 0 };
    let own = scratch.max(piece * 2);
    let workers = sampling(own);
    look_at(if wide { own * workers } else { own } + samples, scratch, band_h as u32)?;
    let stretch = if wide {
        let sample = pieces.sample(&scale, None, workers as usize).map_err(not_sampled)?;
        Some(rich::known(header, scale.stretch(&sample, budget.workers).map_err(NoPlan::Error)?, dt))
    } else {
        None
    };
    let fill = Strips { pieces, convert: converts(stretch) };
    // Make sure the first listed piece decodes before committing to the plan.
    if let (false, Some(first)) = (wide, first) {
        let mut read = Vec::new();
        let piece = fill.pieces.bytes(first, &mut read).map_err(NoPlan::Error)?;
        let (_, _, rows, cols) = fill.pieces.shape(first);
        let mut buf = Vec::new();
        let n = spec.samples_len(rows, cols);
        if buf.try_reserve_exact(n).is_err() {
            return Err(NoPlan::Error(Error::memory(messages::NO_MEMORY_TO_READ)));
        }
        buf.resize(n, 0);
        if let Err(e) = fill.piece(first, piece, &mut Vec::new(), &mut buf) {
            let words = match e {
                PieceError::Memory => return Err(NoPlan::Error(Error::memory(messages::NO_MEMORY_TO_READ))),
                PieceError::Decode(words) | PieceError::Shape(words) | PieceError::Unsure(words) => words,
            };
            // `_tiff_plan` raises: `_plan_tiff` gives None and the next reader is asked.
            return Err(NoPlan::Python(format!("its first piece can't be decoded ({words})")));
        }
    }
    Ok(Plan::Bands { fill: Box::new(fill), scratch })
}

/// What a value that the stretch looks at takes: `raw_sample` or
/// `Pieces::sample`, the finite ones of it, and a step's workings.
const STRETCHED: u128 = 24;

/// The raw path's sample for `tiff_stretch` (imaging.py:973-975): every
/// `step`-th row and column, what `scale` takes of it.
#[allow(clippy::too_many_arguments)]
fn raw_sample(src: &FileSource, offset: u64, w: u64, h: u64, spp: usize, scale: &Scale, little: bool, workers: usize) -> Result<Vec<f64>, Error> {
    /// Rows that a thread takes at a time.
    const PART: usize = 32;
    let dt = scale.dt;
    let step = sample_step(h, w, scale.colours as u64);
    let row_bytes = w as usize * spp * dt.size;
    let rows = h.div_ceil(step as u64) as usize;
    let parts = rows.div_ceil(PART);
    // (Every value says the same wherever it stands: a part's go in as they come.)
    let all = Mutex::new(Vec::new());
    run_tasks(parts, workers.clamp(1, parts), &AtomicI32::new(0), |part| {
        let (mut row, mut out) = (Vec::new(), Vec::new());
        tall::grow(&mut row, row_bytes)?;
        scale.room(PART * (w as usize).div_ceil(step), &mut out)?;
        for y in (part * PART..rows.min((part + 1) * PART)).map(|k| (k * step) as u64) {
            let at = offset + y * row_bytes as u64;
            let mut got = 0;
            while got < row_bytes {
                let n = src.read_at(at + got as u64, &mut row[got..]).map_err(|e| match crate::sys::no_memory(&e) {
                    true => Error::memory(messages::NO_MEMORY_TO_READ),
                    false => Error::value(e.to_string()),
                })?;
                if n == 0 {
                    return Err(Error::value("the file ends inside its rows"));
                }
                got += n;
            }
            if !little {
                samples::swap(&mut row, dt.size);
            }
            for px in row.chunks_exact(spp * dt.size).step_by(step) {
                scale.take(px, &mut out);
            }
        }
        let mut all = all.lock().unwrap_or_else(|p| p.into_inner());
        if all.is_empty() {
            all.try_reserve_exact(out.len() * parts).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        }
        // (The first to come may be the last part, which is shorter.)
        all.try_reserve(out.len()).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        all.append(&mut out);
        Ok(())
    })?;
    Ok(all.into_inner().unwrap_or_else(|p| p.into_inner()))
}

/// `max(1, int(math.sqrt(height * width * colours / 2_000_000)))`.
fn sample_step(h: u64, w: u64, colours: u64) -> usize {
    let n = h as f64 * w as f64 * colours as f64;
    ((n / 2_000_000.0).sqrt() as usize).max(1)
}

fn clamp(v: u64) -> u32 {
    v.min(u32::MAX as u64) as u32
}

fn lcm(a: u64, b: u64) -> u64 {
    fn gcd(mut a: u64, mut b: u64) -> u64 {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    }
    a / gcd(a, b) * b
}

/// Appendix A.2: tifffile's first name for each compression, as `how` has it.
/// The names after those are for words that say what can't be read.
fn compression_name(c: u64) -> &'static str {
    match c {
        1 => "uncompressed",
        2 | 32771 => "ccittrle",
        3 => "ccittfax3",
        4 => "ccittfax4",
        5 => "lzw",
        6 => "ojpeg",
        7 => "jpeg",
        8 | 32946 => "deflate",
        32773 => "packbits",
        33003 | 33004 | 33005 | 34712 => "jpeg2000",
        34887 => "lerc",
        34925 => "lzma",
        50000 | 34926 => "zstd",
        50001 | 34927 => "webp",
        50002 | 52546 => "jpegxl",
        9 | 10 | 34661 => "jbig",
        34715 => "jbig2",
        32766 => "next",
        32809 => "thunderscan",
        32908 => "pixarfilm",
        32909 => "pixarlog",
        34676 | 34677 => "sgilog",
        34892 => "lossy jpeg of a camera's DNG",
        34933 => "png",
        34934 | 22610 => "jpeg xr",
        48124 => "jetraw",
        _ => "unknown",
    }
}

/// tifffile's `is_contiguous` for an uncompressed page: all of its data in
/// one run, in order (tiles: as wide as the picture).
fn contiguous(p: &Page) -> bool {
    let (offsets, counts) = (&p.offsets, &p.counts);
    if !matches!(p.bits, Some(8 | 16 | 32 | 64)) || (p.spp > 1 && !matches!(p.planar, 1 | 2)) {
        return false;
    }
    if p.tiled() && (p.width != p.tilewidth || p.tilelength == 0 || p.height % p.tilelength != 0 || p.tilewidth % 16 != 0 || p.tilelength % 16 != 0) {
        return false;
    }
    match offsets.len() {
        0 => false,
        1 => true,
        n => {
            if counts.len() < n - 1 {
                return false; // (tifffile raises here; the plan is refused either way)
            }
            let nbytes = p.height as u128 * p.width as u128 * p.spp as u128 * (p.bits.unwrap_or(8) / 8) as u128;
            counts.iter().map(|&c| c as u128).sum::<u128>() == nbytes
                && (0..n - 1).all(|i| counts[i] != 0 && offsets[i] as u128 + counts[i] as u128 == offsets[i + 1] as u128)
        }
    }
}

// -- Decoding pieces ----------------------------------------------------------------------

/// How a piece's bytes become samples: `TiffPage.decode` after the IFD
/// (the bit order, the codec, unpacking, the byte order, the predictor).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Spec {
    pub codec: Codec,
    pub dtype: Dtype,
    pub bits: u32,
    /// Samples a pixel in a piece: all of them, or 1 for planes stored apart.
    pub spp: usize,
    /// The file is little-endian.
    pub little: bool,
    /// 1, 2 (horizontal) or 3 (floating point).
    pub predictor: u8,
    /// FillOrder 2: the bits of each byte stored the other way round.
    pub reverse: bool,
    /// JPEG pieces (`Codec::Jpeg`): how they are decoded.
    pub jpeg: Option<jpeg::JpegPage>,
    /// Deflate and PackBits decoded as libtiff decodes them (the libvips
    /// road, `vips.rs`), not as imagecodecs does (tifffile's).
    pub libtiff: bool,
    pub lzma: strips::Dictionaries,
}

impl Spec {
    /// Samples packed below 8 bits or between whole bytes (imagecodecs'
    /// `packints_decode`), or 24-bit floats (`float24_decode`).
    fn packed(&self) -> bool {
        !matches!(self.bits, 8 | 16 | 32 | 64) && !matches!(self.codec, Codec::Picture(_))
    }

    /// The codec's bytes go to a buffer of the piece's size first, the
    /// samples are made from those.
    pub(super) fn in_two_steps(&self) -> bool {
        self.packed() || self.predictor == 3
    }

    /// 24-bit floats, widened to 32 (imagecodecs' `float24_decode`).
    fn float24(&self) -> bool {
        self.bits == 24 && self.dtype.num == Num::F
    }

    /// Bytes the codec gives for a piece of `rows` x `cols` pixels.
    pub fn coded_len(&self, rows: usize, cols: usize) -> usize {
        if self.packed() {
            rows * (cols * self.spp * self.bits as usize).div_ceil(8)
        } else {
            self.samples_len(rows, cols)
        }
    }

    /// Bytes the decoded samples of such a piece take.
    pub fn samples_len(&self, rows: usize, cols: usize) -> usize {
        rows * cols * self.spp * self.dtype.size
    }

    /// Decode `data` into `out` (`samples_len(rows, cols)` bytes, machine
    /// order), with `scratch` for what can't be decoded in place. What the
    /// codec gives short of the piece is zeros. The answer: how many bytes
    /// the codec gave, and how many it should have given.
    pub fn decode(&self, data: &[u8], rows: usize, cols: usize, scratch: &mut Vec<u8>, out: &mut [u8]) -> Result<(usize, usize), String> {
        self.decode_warned(data, rows, cols, scratch, out, &mut None)
    }

    /// The codec alone: imagecodecs' way, or libtiff's (`libtiff`), which
    /// may warn. A picture is decoded on `workers` threads, until `cancel`.
    #[allow(clippy::too_many_arguments)]
    fn codec_decode(&self, data: &[u8], (rows, cols): (usize, usize), out: &mut [u8], warn: &mut Option<String>, cancel: &AtomicI32, workers: usize) -> Result<usize, String> {
        match (self.libtiff, self.codec) {
            (_, Codec::Fax(of)) => of.decode(data, rows, cols, out, warn),
            (_, Codec::Picture(of)) => of.decode(data, rows, cols, out, cancel, workers),
            (true, Codec::Deflate) => strips::libtiff_inflate(data, out),
            (true, Codec::PackBits) => Ok(strips::libtiff_packbits(data, out, warn)),
            (_, Codec::Lzma) => strips::lzma(data, out, self.lzma),
            _ => strips::decode(self.codec, data, out),
        }
    }

    /// [`Spec::decode`], with the codec's first warning put in `warn`.
    pub fn decode_warned(
        &self,
        data: &[u8],
        rows: usize,
        cols: usize,
        scratch: &mut Vec<u8>,
        out: &mut [u8],
        warn: &mut Option<String>,
    ) -> Result<(usize, usize), String> {
        self.decode_by(data, rows, cols, scratch, out, |data, out| {
            with_stop(|stop| self.codec_decode(data, (rows, cols), out, warn, stop, 1))
        })
    }

    /// [`Spec::decode`], with `codec` for the codec alone.
    fn decode_by(
        &self,
        data: &[u8],
        rows: usize,
        cols: usize,
        scratch: &mut Vec<u8>,
        out: &mut [u8],
        codec: impl FnOnce(&[u8], &mut [u8]) -> Result<usize, String>,
    ) -> Result<(usize, usize), String> {
        if let Some(page) = self.jpeg {
            let total = self.samples_len(rows, cols);
            jpeg::decode(page, data, rows, cols, scratch, &mut out[..total])?;
            return Ok((total, total));
        }
        let reversed: Vec<u8>;
        let data = if self.reverse {
            let mut turned = Vec::new();
            turned.try_reserve_exact(data.len()).map_err(|_| jpeg::NO_ROOM.to_string())?;
            turned.extend(data.iter().map(|b| b.reverse_bits()));
            reversed = turned;
            &reversed[..]
        } else {
            data
        };
        let expected = self.coded_len(rows, cols);
        let total = self.samples_len(rows, cols);
        let out = &mut out[..total];
        if !self.in_two_steps() {
            let n = codec(data, out)?;
            out[n..].fill(0);
            self.finish(n, rows, cols, &mut [], out);
            return Ok((n, expected));
        }
        // tifffile hands the codec room for the samples (out=size*itemsize).
        if scratch.len() < total {
            if scratch.try_reserve_exact(total - scratch.len()).is_err() {
                return Err(jpeg::NO_ROOM.into());
            }
            scratch.resize(total, 0);
        }
        let room = &mut scratch[..total];
        let n = codec(data, room)?;
        room[n..].fill(0);
        self.finish(n, rows, cols, room, out);
        Ok((n, expected))
    }

    /// Makes samples of the `n` bytes the codec gave for `rows` rows, zeros
    /// behind them: they lie in `room` (`samples_len` bytes) when there are
    /// two steps, else in `out`.
    fn finish(&self, n: usize, rows: usize, cols: usize, room: &mut [u8], out: &mut [u8]) {
        let (expected, total, size) = (self.coded_len(rows, cols), self.samples_len(rows, cols), self.dtype.size);
        if !self.in_two_steps() {
            if !self.little {
                samples::swap(out, size);
            }
            if self.predictor == 2 {
                predictor::undo(out, rows, cols, self.spp, size);
            }
            return;
        }
        let room = &mut room[..total];
        if self.float24() {
            // tifffile hands float24_decode what the codec gave.
            let values = samples::float24_decode(&room[..n], self.little, out);
            out[values * 4..].fill(0);
        } else if self.packed() {
            let unpacked = samples::unpack_bits(&room[..expected.min(total)], self.bits, cols * self.spp, size, out);
            out[unpacked * size..].fill(0);
            if self.predictor == 2 {
                predictor::undo(out, rows, cols, self.spp, size);
            }
        } else {
            samples::unpredict_float(room, out, rows, cols, self.spp, size);
        }
    }
}

/// Which roads `tiff_plan` may take (tests and measurement choose; the
/// planner takes the default).
#[derive(Clone, Copy, Debug)]
struct Roads {
    /// An uncompressed RGB picture may be shown from its mapping (`Plan::View`).
    view: bool,
    /// How strips and tiles are read.
    pieces: PieceRoad,
}

impl Default for Roads {
    /// `DFV_TIFF_READS=map` or `=read` sets the strip and tile road for
    /// measuring both (PHASE4_DESIGN 6.2's MEASURE); otherwise the rule.
    fn default() -> Roads {
        let pieces = match std::env::var("DFV_TIFF_READS").as_deref() {
            Ok("map") => PieceRoad::Map,
            Ok("read") => PieceRoad::Read,
            Ok("release") => PieceRoad::Release,
            _ => PieceRoad::Rule,
        };
        Roads { view: true, pieces }
    }
}

/// Strip and tile files larger than this keep their pages out of the
/// working set whatever the free memory (PHASE4_DESIGN 6.2, decision 8).
pub const POSITIONAL_FROM: u64 = 1 << 30;

/// Whether a strip or tile file of `size` bytes keeps its pages out of the
/// working set (read by position, or mapped and let go piece by piece):
/// above the smaller of `RAM_SHARE` of free memory (`ram`) and 1 GiB.
pub fn reads_by_position(size: u64, ram: u64) -> bool {
    let share = (ram as f64 * crate::RAM_SHARE) as u64;
    size > share.min(POSITIONAL_FROM)
}

/// How a page's strips or tiles are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PieceRoad {
    /// By the size rule (`reads_by_position`).
    Rule,
    /// From a mapping, its pages kept.
    Map,
    /// From a mapping, each piece's pages let go once it is decoded.
    Release,
    /// Positional reads.
    Read,
}

/// Pieces of at least this many bytes (on average) in a big file are read
/// from the mapping and let go once decoded; smaller ones with positional
/// reads. Measured 2026-12-14 (P4-8, local console, engine_bench, warm file
/// cache): Galactic (6.4 GB, 15 MB deflate strips) 1.31 s and 27 CPU-s
/// mapped and let go, 1.55 s and 40 CPU-s read; Fornax (1.13 GB, 113 KB LZW
/// strips) 0.37 s read, 0.41 to 0.45 s mapped and let go; the same peak
/// working set either way (7.7 GB and 1.74 GB).
pub const RELEASE_PIECES_FROM: u64 = 1 << 20;

/// How a strip or tile file of `size` bytes whose pieces hold `mean_piece`
/// bytes on average is read, with `ram` free (`reads_by_position`,
/// `RELEASE_PIECES_FROM`).
fn piece_road(size: u64, ram: u64, mean_piece: u64) -> PieceRoad {
    if !reads_by_position(size, ram) {
        PieceRoad::Map
    } else if mean_piece >= RELEASE_PIECES_FROM {
        PieceRoad::Release
    } else {
        PieceRoad::Read
    }
}

/// `piece_road` for `listed` pieces of `file`. On a drive that can go away nothing is
/// mapped (P6-S6): a file that is mostly these pieces and small enough is read into
/// memory (`Mapped::open_later`), and from any other each piece is.
fn piece_road_of(file: &Path, size: u64, ram: u64, mean_piece: u64, listed: usize) -> PieceRoad {
    if !crate::drives::may_go_away(file) {
        piece_road(size, ram, mean_piece)
    } else if size <= Mapped::keeps(ram) && mean_piece.saturating_mul(listed as u64) >= size / 2 {
        PieceRoad::Map
    } else {
        PieceRoad::Read
    }
}

/// Where a page's pieces are read from.
pub(crate) enum PieceData {
    Mapped(Arc<Mapped>),
    /// Mapped, and each piece's pages leave the working set once it is
    /// decoded (`Pieces::done`).
    Released(Arc<Mapped>),
    /// Positional reads, each into the reader's own buffer.
    Reads(Reads),
}

impl PieceData {
    fn size(&self) -> u64 {
        match self {
            PieceData::Mapped(m) | PieceData::Released(m) => m.len() as u64,
            PieceData::Reads(r) => r.size,
        }
    }

    /// `jpeg::is_jfif` on the file: whether the first piece is JFIF.
    fn jfif(&self, offsets: &[u64], counts: &[u64]) -> bool {
        match self {
            PieceData::Mapped(m) | PieceData::Released(m) => jpeg::is_jfif(&m[..], offsets, counts),
            PieceData::Reads(r) => {
                let (Some(&o), Some(&c)) = (offsets.first(), counts.first()) else { return false };
                if o == 0 || c < 11 {
                    return false;
                }
                let at = o.saturating_add(6);
                let mut four = [0u8; 4];
                at.checked_add(4).is_some_and(|end| end <= r.size) && r.read_exact_at(at, &mut four).is_ok() && &four == b"JFIF"
            }
        }
    }
}

/// A file read with positional reads (`sys::read_at`), one handle a
/// thread at a time, as `RawRows` reads.
pub(crate) struct Reads {
    file: PathBuf,
    /// The size taken when the file was opened (pieces are cut to it).
    size: u64,
    handles: Mutex<Vec<File>>,
}

impl Reads {
    fn new(file: &Path, size: u64) -> Result<Reads, Error> {
        let fh = File::open(file).map_err(|e| open_failed(&e, file))?;
        Ok(Reads { file: file.to_path_buf(), size, handles: Mutex::new(vec![fh]) })
    }

    /// Fill `buf` from byte `at` on; a file that ends first is the short-read error.
    fn read_exact_at(&self, at: u64, buf: &mut [u8]) -> Result<(), Error> {
        let fh = match self.handles.lock().unwrap_or_else(|p| p.into_inner()).pop() {
            Some(fh) => fh,
            None => File::open(&self.file).map_err(|e| open_failed(&e, &self.file))?,
        };
        let mut got = 0;
        let mut result = Ok(());
        while got < buf.len() {
            match crate::sys::read_at(&fh, &mut buf[got..], at + got as u64) {
                Ok(0) => {
                    result = Err(Error::damaged(messages::TIFF_SHORT_READ));
                    break;
                }
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    result = Err(read_failed(&e, &self.file).unwrap_or_else(|| Error::damaged(messages::TIFF_SHORT_READ)));
                    break;
                }
            }
        }
        self.handles.lock().unwrap_or_else(|p| p.into_inner()).push(fh);
        result
    }
}

/// The strips or tiles of a page, in the file.
pub(crate) struct Pieces {
    data: PieceData,
    offsets: Vec<u64>,
    counts: Vec<u64>,
    width: u32,
    height: u32,
    seg_h: u32,
    /// Width of a piece: the tile width, or the picture's for strips.
    piece_w: u32,
    /// Pieces across the picture (1 for strips).
    across: u32,
    tiled: bool,
    spec: Spec,
    told: Told,
}

/// What is to be said of the file once its pieces are read.
#[derive(Default)]
pub(crate) struct Told {
    /// libtiff's words, where a strip's length is not the file's own.
    said: Option<String>,
    /// Rows are missing, or a decoder said that it had to guess: black, or wrong.
    short: AtomicBool,
}

impl Told {
    fn short(&self) {
        self.short.store(true, Ordering::Relaxed);
    }

    fn words(&self) -> Option<String> {
        if self.short.load(Ordering::Relaxed) { Some(messages::DAMAGED_PART.into()) } else { self.said.clone() }
    }
}

impl Pieces {
    /// Whether the file has nothing for piece `i` (`blank`). A sparse file
    /// has no place for it either; a strip with a place and no length is lost.
    fn left_out(&self, i: usize) -> bool {
        let none = self.counts[i] == 0;
        if none && !self.tiled && self.offsets[i] != 0 {
            self.told.short();
        }
        none
    }

    /// What the piece `i` that isn't there shows.
    fn blank(&self, i: usize, convert: &Convert) -> u8 {
        convert.nothing(self.offsets[i] != 0)
    }

    /// What the LZMA decoders may take: what the first piece asks for on each
    /// thread, and of a dictionary of no usual size what the picture, of
    /// `pixel` bytes a pixel, leaves of the memory told. (A picture may also
    /// be shown without ever being whole.)
    fn dictionaries(&mut self, budget: Budget, pixel: u64) -> Result<(), Error> {
        let first = self.counts.iter().take(self.offsets.len()).position(|&n| n != 0);
        if let (Codec::Lzma, Some(first)) = (self.spec.codec, first) {
            let each = strips::lzma_memory(self.bytes(first, &mut Vec::new())?);
            let left = budget.ram.saturating_sub(self.width as u64 * self.height as u64 * pixel);
            self.spec.lzma = strips::Dictionaries { each, most: left.max(strips::LZMA_USUAL.min(budget.ram)) };
        }
        Ok(())
    }

    /// Piece `j` of its plane: (its top row, its left column, its rows, its
    /// columns) as tifffile shapes it (strips: the last one only as tall as
    /// what is left).
    fn shape(&self, j: usize) -> (u32, u32, usize, usize) {
        let across = self.across as usize;
        let y = (j / across) as u64 * self.seg_h as u64;
        let x = (j % across) as u64 * self.piece_w as u64;
        let rows = if self.tiled { self.seg_h as u64 } else { (self.seg_h as u64).min(self.height as u64 - y.min(self.height as u64)) };
        (y.min(u32::MAX as u64) as u32, x.min(u32::MAX as u64) as u32, rows as usize, self.piece_w as usize)
    }

    /// Piece `i` is decoded: its pages leave the working set
    /// (`PieceData::Released`; nothing otherwise).
    fn done(&self, i: usize) {
        if let PieceData::Released(m) = &self.data {
            let len = m.len() as u64;
            let start = self.offsets[i].min(len);
            let end = self.offsets[i].saturating_add(self.counts[i]).min(len).max(start);
            m.release(start as usize, (end - start) as usize);
        }
    }

    /// Piece `i`'s bytes in the file: `min(count, size - offset)` of them,
    /// from the mapping, or read into `buf` (positional reads).
    fn bytes<'a>(&'a self, i: usize, buf: &'a mut Vec<u8>) -> Result<&'a [u8], Error> {
        let len = self.data.size();
        let start = self.offsets[i].min(len);
        let end = self.offsets[i].saturating_add(self.counts[i]).min(len).max(start);
        match &self.data {
            PieceData::Mapped(data) | PieceData::Released(data) => Ok(&data[start as usize..end as usize]),
            PieceData::Reads(reads) => {
                let n = (end - start) as usize;
                if buf.len() < n {
                    buf.try_reserve_exact(n - buf.len()).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
                    buf.resize(n, 0);
                }
                reads.read_exact_at(start, &mut buf[..n])?;
                Ok(&buf[..n])
            }
        }
    }

    /// The pieces `sample` takes: up to 64 of those that are stored, spread evenly.
    fn few(&self) -> Vec<usize> {
        let n = self.offsets.len().min(self.counts.len());
        let listed = || (0..n).filter(|&i| self.counts[i] != 0);
        let last = (listed().count() as u64).saturating_sub(1);
        let mut at = (0..64u64).map(|k| ((k * last) as f64 / 63.0).round_ties_even() as usize).peekable();
        let taken = |&(nth, _): &(usize, usize)| {
            let taken = at.peek() == Some(&nth);
            while at.next_if_eq(&nth).is_some() {}
            taken
        };
        listed().enumerate().filter(taken).map(|(_, i)| i).collect()
    }

    /// `_tiff_plan`'s `sample()` (imaging.py:1012-1022): values from up to
    /// 64 pieces spread evenly over the picture, each piece cut to the
    /// picture and stepped through so that about 2,000,000 values come back.
    /// (Of the pieces that fail the first says why, whatever the order.)
    /// `take`: of tall strips, which are unpacked a part at a time.
    fn sample(&self, scale: &Scale, take: Option<&tall::Take>, workers: usize) -> Result<Vec<f64>, Sampled> {
        let few = take.map_or_else(|| self.few(), |t| t.of.clone());
        let (out, failed) = (Mutex::new(Vec::new()), Mutex::new(None));
        let one = |i: usize| -> Result<Vec<f64>, Sampled> {
            let (mut scratch, mut buf, mut read, mut taken) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            let (_, _, rows, cols) = self.shape(i);
            tall::grow(&mut buf, self.spec.samples_len(rows, cols)).map_err(|_| Sampled::Memory)?;
            let data = self.bytes(i, &mut read).map_err(|e| Sampled::Failed(e.reason))?;
            let failed = |words: String| if words == jpeg::NO_ROOM { Sampled::Memory } else { Sampled::Failed(words) };
            let (got, want) = self.spec.decode(data, rows, cols, &mut scratch, &mut buf).map_err(failed)?;
            if got < want {
                return Err(Sampled::Short(format!("piece {i} decodes to {got} of its {want} bytes")));
            }
            self.pick((i, 0), few.len(), scale, &buf, &mut taken).map_err(|_| Sampled::Memory)?;
            Ok(taken)
        };
        let lock = |e: std::sync::PoisonError<_>| e.into_inner();
        let done = run_tasks(few.len(), workers, &AtomicI32::new(0), |k| match take.map_or_else(|| one(few[k]), |t| t.strip(self, few[k], scale)) {
            Ok(mut taken) => {
                let mut out = out.lock().unwrap_or_else(|p| p.into_inner());
                crate::room::more(&mut out, taken.len())?;
                out.append(&mut taken);
                Ok(())
            }
            Err(e) => {
                let mut failed = failed.lock().unwrap_or_else(lock);
                if failed.as_ref().is_none_or(|(at, _)| k < *at) {
                    *failed = Some((k, e));
                }
                Err(Error::internal("a piece that can't be sampled")) // (`failed` says why)
            }
        });
        match (failed.into_inner().unwrap_or_else(|p| p.into_inner()), done) {
            (Some((_, e)), _) => Err(e),
            (None, Err(e)) if e.kind == crate::ErrorKind::Memory => Err(Sampled::Memory),
            (None, Err(e)) => Err(Sampled::Failed(e.reason)),
            (None, Ok(())) => Ok(out.into_inner().unwrap_or_else(|p| p.into_inner())),
        }
    }

    /// What is said when piece `i` can't be decoded.
    fn failed(&self, i: usize, why: PieceError) -> Error {
        let row = (i / self.across as usize) as u64 * self.seg_h as u64;
        match why {
            PieceError::Decode(_) | PieceError::Unsure(_) => Error::damaged(messages::tiff_piece_damaged(row, self.seg_h.into(), self.height.into())),
            PieceError::Shape(words) => Error::value(words),
            PieceError::Memory => Error::memory(messages::NO_MEMORY_TO_READ),
        }
    }

    /// How many values `sample` gives, at most.
    fn sampled(&self, colours: usize) -> usize {
        let all = self.few().len() * self.seg_h as usize * self.piece_w.min(self.width) as usize * colours;
        all / (all / 2_000_000).max(1)
    }

    /// The values taken from piece `i`, one of `few`, decoded to `buf`.
    /// `first`: `buf` has its rows from that one on, all of them or some.
    fn pick(&self, (i, first): (usize, usize), few: usize, scale: &Scale, buf: &[u8], out: &mut Vec<f64>) -> Result<(), Error> {
        let px = self.spec.spp * self.spec.dtype.size;
        let (y, x, rows, cols) = self.shape(i);
        let crow = rows.min(self.height.saturating_sub(y) as usize);
        let ccol = cols.min(self.width.saturating_sub(x) as usize);
        let pixels = crow * ccol;
        let step = (few * pixels * scale.colours / 2_000_000).max(1);
        let upto = pixels.min((first + buf.len() / (cols * px).max(1)) * ccol);
        scale.room(upto.saturating_sub(first * ccol).div_ceil(step), out)?;
        for k in ((first * ccol).next_multiple_of(step)..upto).step_by(step) {
            let (r, c) = (k / ccol.max(1) - first, k % ccol.max(1));
            scale.take(&buf[(r * cols + c) * px..][..px], out);
        }
        Ok(())
    }
}

/// Why `Pieces::sample` gave no sample.
enum Sampled {
    Memory,
    /// A piece can't be read or decoded: Python's `sample()` raises.
    Failed(String),
    /// A piece decodes short (tifffile pads it): not followed here.
    Short(String),
}

// -- Reading the rows ----------------------------------------------------------------------

/// Rows stored as plain numbers in one run (`_RawRows`): positional reads,
/// one file handle a thread, straight into the rows when they are the
/// picture already. Never mapped (design §5.3, §6).
struct RawRows {
    file: PathBuf,
    offset: u64,
    width: usize,
    /// Bytes a sample.
    size: usize,
    little: bool,
    convert: Convert,
    handles: Mutex<Vec<File>>,
}

impl RawRows {
    fn handle(&self) -> Result<File, Error> {
        if let Some(fh) = self.handles.lock().unwrap_or_else(|p| p.into_inner()).pop() {
            return Ok(fh);
        }
        File::open(&self.file).map_err(|e| open_failed(&e, &self.file))
    }

    /// Fill `buf` from byte `at` on; a file that ends first is the short-read error.
    fn read(&self, fh: &File, buf: &mut [u8], at: u64) -> Result<(), Error> {
        let mut got = 0;
        while got < buf.len() {
            match crate::sys::read_at(fh, &mut buf[got..], at + got as u64) {
                Ok(0) => return Err(Error::damaged(messages::TIFF_SHORT_READ)),
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(read_failed(&e, &self.file).unwrap_or_else(|| Error::damaged(messages::TIFF_SHORT_READ)))
                }
            }
        }
        Ok(())
    }
}

impl Fill for RawRows {
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        let n = (y1 - y0) as usize;
        let row_bytes = self.width * self.convert.spp() * self.size;
        let at = self.offset + y0 as u64 * row_bytes as u64;
        let fh = self.handle()?;
        let result = if self.convert.plain() && stride == row_bytes && rows.len() >= n * row_bytes {
            self.read(&fh, &mut rows[..n * row_bytes], at)
        } else {
            let mut buf = Vec::new();
            if buf.try_reserve_exact(n * row_bytes).is_err() {
                return Err(Error::memory(messages::NO_MEMORY_TO_READ));
            }
            buf.resize(n * row_bytes, 0);
            self.read(&fh, &mut buf, at).map(|()| {
                if !self.little {
                    samples::swap(&mut buf, self.size);
                }
                for r in 0..n {
                    self.convert.row(&buf[r * row_bytes..], &mut rows[r * stride..], self.width);
                }
            })
        };
        self.handles.lock().unwrap_or_else(|p| p.into_inner()).push(fh);
        result
    }
}

/// Why a piece could not be decoded.
enum PieceError {
    /// The codec's own memory isn't there (`jpeg::NO_ROOM`).
    Memory,
    /// The codec failed: the "part of this TIFF file is damaged" error.
    Decode(String),
    /// A tile that decoded to a size numpy can't put in its shape: Python's
    /// ValueError from the reshape after decoding (imaging.py:1446).
    Shape(String),
    /// Damage Python's codec may decode without an error (to other bytes):
    /// the damage text all the same (PHASE5_DESIGN 6.1 row 23; ZSTD only:
    /// JPEG pieces zune is unsure of go to libjpeg-turbo, `tiff::jpeg`).
    Unsure(String),
}

/// Strips or tiles, each decoded on its own (`_tiff_filler`).
pub(crate) struct Strips {
    pieces: Pieces,
    convert: Convert,
}

impl Strips {
    /// Decode piece `i` into `out` (its rows x columns x samples): padded
    /// with zeros when it decodes short, as tifffile pads it, then the
    /// predictor undone.
    fn piece(&self, i: usize, data: &[u8], scratch: &mut Vec<u8>, out: &mut [u8]) -> Result<(), PieceError> {
        let p = &self.pieces;
        let (y, x, rows, cols) = p.shape(i);
        let mut warned = None;
        let (n, want) = p.spec.decode_warned(data, rows, cols, scratch, out, &mut warned).map_err(|words| {
            if words == jpeg::NO_ROOM {
                PieceError::Memory
            } else if words.starts_with(strips::ZSTD_UNSURE) {
                PieceError::Unsure(words)
            } else {
                PieceError::Decode(words)
            }
        })?;
        if n < want && p.tiled {
            // tifffile's tile reshape takes data that fills the picture's
            // remaining space as that shape; the filler's reshape to the
            // tile's shape then fails (imaging.py:1446).
            let cl = (p.height - y).min(p.seg_h) as usize;
            let cw = (p.width - x).min(p.piece_w) as usize;
            if n == p.spec.coded_len(cl, cw) || n == p.spec.coded_len(cl, cols) {
                return Err(PieceError::Shape(format!(
                    "cannot reshape array of size {} into shape ({},{},{})",
                    n / p.spec.dtype.size,
                    p.seg_h,
                    p.piece_w,
                    p.spec.spp
                )));
            }
        }
        if warned.is_some() || n < p.spec.coded_len(rows.min(p.height.saturating_sub(y) as usize), cols) {
            p.told.short();
        }
        Ok(())
    }
}

impl Fill for Strips {
    fn warning(&self) -> Option<String> {
        self.pieces.told.words()
    }

    /// Whole strips or tiles, about 2 MB of the picture.
    fn unit(&self, band_h: u32) -> u32 {
        let p = &self.pieces;
        let one = (p.seg_h as usize * p.width as usize * 3).max(1);
        (p.seg_h * ((2 << 20) / one).max(1) as u32).min(band_h)
    }

    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        let p = &self.pieces;
        let across = p.across as usize;
        let first = (y0 / p.seg_h) as usize * across;
        let last = y1.div_ceil(p.seg_h) as usize * across;
        let w = p.width as usize;
        let mut buf: Vec<u8> = Vec::new();
        let mut scratch: Vec<u8> = Vec::new();
        // The piece's bytes, when they are read rather than mapped (one
        // buffer of this task's own, PHASE4_DESIGN 6.2).
        let mut read: Vec<u8> = Vec::new();
        for i in first..last.min(p.offsets.len()) {
            if stopped() {
                return Err(Error::cancelled());
            }
            let (y, x, prow, pcol) = p.shape(i);
            let top = y.max(y0);
            let bottom = (y + prow as u32).min(y1);
            let cols = pcol.min(w.saturating_sub(x as usize));
            if p.left_out(i) {
                for r in top..bottom.max(top) {
                    let at = (r - y0) as usize * stride + x as usize * 3;
                    rows[at..at + cols * 3].fill(p.blank(i, &self.convert));
                }
                continue;
            }
            // Straight into the rows when the strip is the picture's rows already.
            let direct = !p.tiled
                && self.convert.plain()
                && stride == w * 3
                && top == y
                && bottom == y + prow as u32
                && (y - y0) as usize * stride + prow * stride <= rows.len();
            let data = p.bytes(i, &mut read)?;
            if direct {
                let at = (y - y0) as usize * stride;
                let done = self.piece(i, data, &mut scratch, &mut rows[at..at + prow * stride]);
                p.done(i);
                match done {
                    Ok(()) => continue,
                    Err(_) if stopped() => return Err(Error::cancelled()),
                    Err(e) => return Err(p.failed(i, e)),
                }
            }
            let size = p.spec.samples_len(prow, pcol);
            if buf.len() < size {
                if buf.try_reserve_exact(size - buf.len()).is_err() {
                    return Err(Error::memory(messages::NO_MEMORY_TO_READ));
                }
                buf.resize(size, 0);
            }
            let done = self.piece(i, data, &mut scratch, &mut buf);
            p.done(i);
            match done {
                Ok(()) => {}
                Err(_) if stopped() => return Err(Error::cancelled()),
                Err(e) => return Err(p.failed(i, e)),
            }
            if bottom <= top || cols == 0 {
                continue;
            }
            let px = p.spec.spp * p.spec.dtype.size;
            for r in top..bottom {
                let src = &buf[(r - y) as usize * pcol * px..];
                let at = (r - y0) as usize * stride + x as usize * 3;
                self.convert.row(src, &mut rows[at..], cols);
            }
        }
        Ok(())
    }
}

/// Whether a page is another's picture made smaller: NewSubfileType's bit 0,
/// or the old SubfileType 2.
fn reduced(page: &Ifd, src: &dyn Source) -> bool {
    let one = |tag: u16| match page.numbers(src, tag) {
        Ok(Numbers::Whole(v)) if v.len() == 1 => v[0],
        _ => 0,
    };
    match one(254) {
        0 => one(255) == 2,
        new => new & 1 != 0,
    }
}

// -- plain_tiff ---------------------------------------------------------------------------

/// `formats._plain_tiff` (formats.py:1272-1281): whether a TIFF is one
/// ordinary picture, not a camera RAW whose first page is only a small
/// preview: one page, no SubIFDs, not marked as a reduced image, no
/// DNGVersion, and not CFA or LinearRaw. Any failure to read it gives false.
pub fn plain_tiff(file: &Path) -> bool {
    let Ok(fh) = File::open(file) else { return false };
    let Ok(meta) = fh.metadata() else { return false };
    let src = FileSource { file: fh, size: meta.len() };
    plain_tiff_in(&src)
}

/// `plain_tiff` on any source.
pub fn plain_tiff_in(src: &dyn Source) -> bool {
    (|| -> Option<bool> {
        let lay = ifd::layout(src).ok()?;
        let first = ifd::first_ifd(src, lay).ok()?;
        if ifd::pages(src, &first).ok()? != 1 {
            return Some(false);
        }
        // A tag whose data can't be read is dropped, as tifffile drops it.
        let whole = |tag: u16| match first.numbers(src, tag) {
            Ok(Numbers::Whole(v)) => Some(v),
            _ => None,
        };
        let present = |tag: u16| matches!(first.value(src, tag), Ok(ifd::Value::Bytes(_)));
        // SubIFDs: any listed.
        if present(330) && first.entry(330).is_some_and(|e| e.count > 0) {
            return Some(false);
        }
        if reduced(&first, src) {
            return Some(false);
        }
        if present(50706) {
            return Some(false);
        }
        let photometric = whole(262).and_then(|v| (v.len() == 1).then(|| v[0])).unwrap_or(0);
        Some(!matches!(photometric, 32803 | 34892))
    })()
    .unwrap_or(false)
}

/// The pixels of a TIFF's first page when its data takes less than half of the file:
/// the rest may be a camera's sensor data that no directory names. None: it is most
/// of the file, or no page can be read, or it is a DNG, whose directories name all.
pub(crate) fn small_first_page(src: &dyn Source) -> Option<u64> {
    let first = ifd::first_ifd(src, ifd::layout(src).ok()?).ok()?;
    let numbers = |tag| match first.numbers(src, tag) {
        Ok(Numbers::Whole(v)) => v,
        _ => Vec::new(),
    };
    let held = [279, 325].into_iter().flat_map(numbers).fold(0u64, u64::saturating_add);
    let side = |tag| numbers(tag).first().copied().unwrap_or(0);
    (held < src.size() / 2 && !first.has(50706)).then(|| side(256).saturating_mul(side(257)))
}

/// Whether a TIFF under a camera RAW's name holds a finished picture, and no camera's
/// data: its first page is a picture of its own (not a reduced one, no colour filter,
/// no LinearRaw), nor is there sensor data in a SubIFD, and no camera is named; or
/// what a camera's or its maker's program saved: one page of finished RGB, no JPEG,
/// that is most of the file.
/// (`plain_tiff` takes none with a DNG's version or a SubIFD.)
pub(crate) fn finished(src: &dyn Source) -> bool {
    const MAKE: u16 = 271;
    const MODEL: u16 = 272;
    const JPEGS: [u64; 3] = [6, 7, 34892];
    let Some(first) = ifd::layout(src).ok().and_then(|lay| ifd::first_ifd(src, lay).ok()) else { return false };
    let numbers = |ifd: &ifd::Ifd, tag| match ifd.numbers(src, tag) {
        Ok(Numbers::Whole(v)) => v,
        _ => Vec::new(),
    };
    let sensors = |ifd: &ifd::Ifd| matches!(numbers(ifd, 262)[..], [32803 | 34892]);
    let subs = numbers(&first, 330);
    let sub = |&at: &u64| ifd::first_ifd(src, ifd::Layout { first: at, ..first.layout }).ok();
    let whole = [256, 257, 262].iter().all(|&tag| first.has(tag)) && (first.has(273) || first.has(324));
    if !whole || reduced(&first, src) || sensors(&first) || subs.iter().take(16).filter_map(sub).any(|i| sensors(&i)) {
        return false;
    }
    if !first.has(MAKE) && !first.has(MODEL) {
        return true;
    }
    let jpeg = numbers(&first, 259).first().is_some_and(|c| JPEGS.contains(c));
    subs.is_empty() && !jpeg && small_first_page(src).is_none() && numbers(&first, 262) == [2] && numbers(&first, 277) == [3] && ifd::pages(src, &first).ok() == Some(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Page {
        Page {
            width: 10,
            height: 10,
            bits: Some(8),
            spp: 3,
            sampleformat: Some(1),
            compression: 1,
            predictor: 1,
            planar: 1,
            fillorder: 1,
            photometric: 2,
            imagedepth: 1,
            tilewidth: 0,
            tilelength: 0,
            rowsperstrip: 4,
            offsets: vec![100, 220, 340],
            counts: vec![120, 120, 120],
            extrasamples: vec![],
            orientation: None,
            icc: None,
            ppi: None,
            subsampling: None,
            fax_options: 0,
            differences: false,
            little: true,
            odd: None,
        }
    }

    #[test]
    fn data_end_like_python() {
        // Uncompressed strips count as long as their rows: the last strip
        // (2 rows of 30 bytes) ends at 340 + 60, whatever its count says.
        assert_eq!(data_end(&page()), 400);
        let p = Page { compression: 5, ..page() };
        assert_eq!(data_end(&p), 460);
        let p = Page { counts: vec![120, 0, 0], ..page() };
        assert_eq!(data_end(&p), 220);
        let p = Page { counts: vec![], ..page() };
        assert_eq!(data_end(&p), 0);
        let p = Page { tilewidth: 16, tilelength: 16, rowsperstrip: 0, ..page() };
        assert_eq!(data_end(&p), 460);
    }

    #[test]
    fn facts_alpha_and_vips() {
        let f = facts(&Page { spp: 4, extrasamples: vec![2], ..page() });
        assert_eq!((f.colours, f.alpha, f.premultiplied, f.vips_ok), (3, Some(3), false, true));
        let f = facts(&Page { spp: 4, extrasamples: vec![1], ..page() });
        assert_eq!((f.alpha, f.premultiplied), (Some(3), true));
        let f = facts(&Page { spp: 4, extrasamples: vec![0], ..page() });
        assert_eq!((f.alpha, f.vips_ok), (None, false));
        let f = facts(&Page { spp: 5, extrasamples: vec![0, 2], ..page() });
        assert_eq!((f.alpha, f.vips_ok), (Some(4), false));
        let f = facts(&Page { compression: 34712, ..page() });
        assert!(!f.vips_ok);
        let f = facts(&Page { orientation: Some(9), ..page() });
        assert_eq!(f.turn, 1);
        let f = facts(&Page { orientation: Some(6), photometric: 1, spp: 1, ..page() });
        assert_eq!((f.turn, f.colours), (6, 1));
    }

    #[test]
    fn what_no_file_can_hold() {
        const MB: u64 = 1 << 20;
        // Packed so that it can't be larger, and larger all the same.
        let strip = |compression: u64, counts: Vec<u64>| Page { compression, width: 100_000, height: 1000, rowsperstrip: 1000, counts, ..page() };
        assert!(cannot_hold(&strip(8, vec![200_000]), 200 * MB) && !cannot_hold(&strip(8, vec![300_000]), 200 * MB));
        // Rows as they are go on past what the strip is said to have, but not
        // past the end of the file.
        let p = Page { offsets: vec![100 * MB], ..strip(1, vec![1]) };
        assert!(!cannot_hold(&p, 100 * MB + 300_000_000) && cannot_hold(&p, 100 * MB + 299_999_999));
        // No strip is large, but all together are; those left out are not counted.
        let all = |counts| Page { rowsperstrip: 100, ..strip(8, counts) };
        assert!(cannot_hold(&all(vec![25_000; 10]), 200 * MB) && !cannot_hold(&all(vec![30_000; 10]), 200 * MB));
        assert!(!cannot_hold(&all([vec![30_000; 5], vec![0; 5]].concat()), 200 * MB));
        assert!(cannot_hold(&Page { compression: 1, offsets: vec![8; 10], ..all(vec![100; 10]) }, 4 * MB));
        // A JPEG of more rows than one can have, as far as that is a small picture.
        let jpeg = |height| Page { compression: 7, width: 61, height, rowsperstrip: height, ..page() };
        assert!(cannot_hold(&Page { width: 1 << 27, ..jpeg(16) }, MB));
        assert!(cannot_hold(&jpeg(1 << 27), MB) && !cannot_hold(&jpeg(1 << 20), MB) && !cannot_hold(&Page { width: 60_000, ..jpeg(65_535) }, MB));
        // Next to none of the tiles are listed. Those left out are, and a small picture is read.
        let few = |width, listed| Page { width, height: 75, tilewidth: 32, tilelength: 16, compression: 1, offsets: vec![222; listed], counts: vec![270; listed], ..page() };
        assert_eq!(hardly_listed(&few(1_073_741_881, 12), 24_880), Some((12, 167_772_170)));
        assert_eq!(hardly_listed(&few(1_000_000, 12), 24_880), None);
        assert!(hardly_listed(&few(40_000_000, 390_000), MB).is_some() && hardly_listed(&few(40_000_000, 391_000), MB).is_none());
        // All the rows, one after the other, and only the first strip listed.
        let rows = Page { width: 100_000, height: 20_000, rowsperstrip: 1, compression: 1, offsets: vec![8], counts: vec![300_000], ..page() };
        assert!(hardly_listed(&rows, 6000 * MB).is_none() && hardly_listed(&rows, 5000 * MB).is_some());
        // Tiles as large as the picture and larger, up to where it is absurd.
        let tiles = |width, tilewidth| Page { width, height: 9000, tilewidth, tilelength: 16_384, ..page() };
        assert!(!far_beyond(&tiles(9000, 16_384)) && !far_beyond(&tiles(10, 512)) && far_beyond(&tiles(1000, 16_384)));
    }

    #[test]
    fn contiguous_like_tifffile() {
        let p = Page { offsets: vec![100, 220, 340], counts: vec![120, 120, 60], ..page() };
        assert!(contiguous(&p));
        let p = Page { offsets: vec![100, 221, 340], counts: vec![120, 120, 60], ..page() };
        assert!(!contiguous(&p));
        let p = Page { offsets: vec![100, 220, 340], counts: vec![120, 120, 120], ..page() };
        assert!(!contiguous(&p)); // the counts add up to more than the picture
        let p = Page { offsets: vec![100], counts: vec![1], ..page() };
        assert!(contiguous(&p));
        assert_eq!(lcm(2, 128), 128);
        assert_eq!(lcm(33, 128), 4224);
        assert_eq!(lcm(128, 128), 128);
    }
}
