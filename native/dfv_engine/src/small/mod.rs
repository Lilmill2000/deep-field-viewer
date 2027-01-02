//! The small formats Python decodes whole with its array readers
//! (SPEED_PLAN 1.6; T17): `_plan_array` (imaging.py:1217-1225) through
//! `formats.decode` (formats.py:1448-1490) and the first reader
//! `formats.READERS` names for each kind:
//!
//! | kind | Python's first reader | here |
//! |---|---|---|
//! | qoi | imagecodecs' `qoi_decode` (the reference qoi.h) | `qoi.rs` |
//! | bmp | imagecodecs' `bmp_decode` (its bmp.c) | `bmp.rs` |
//! | tga | imagecodecs' `tga_decode` (its tga.c) | `tga.rs` |
//! | pnm | Pillow's PpmImagePlugin | `pnm.rs` |
//! | jpegxl | imagecodecs' `jpegxl_decode` (libjxl) | `crate::jxl` (libjxl), at load |
//! | heif | Windows' codecs (`_read_wic`) | `heif.rs`: most pictures by `heic.rs` and `heic_any.rs`, the rest by the system's codec |
//! | raw, raw? | Windows' codecs (`_read_wic`) | `crate::raw` (P6-F10); the system's codec where that says so |
//!
//! Each port follows the first reader exactly, including where it gives up.
//! When it gives up, Python goes on to the kind's next reader: for QOI, BMP
//! and TGA that is Pillow, ported in `pil.rs` (P5-6), and when every reader
//! has given up the answer is `_unreadable(kind, said)` with each one's
//! words, as Python's (libvips, tried after, reads none of these kinds in
//! the app's build: its "not a known file format" is left out of the words).
//! A picture or file over the memory share is TooBig and pixels with no
//! memory a MemoryError, whichever reader finds it: Python's answer, which
//! no other reader changes (PHASE5_DESIGN 6.1 row 6). A file only Pillow
//! recognises (`Kind::Pillow`: a headerless DIB, a TGA under another name)
//! is read by `pil.rs` alone. The kinds Windows' codecs read keep their own
//! rules (`wic.rs`), which only Windows has.
//!
//! The pixels are decoded at open, as Python's are, and brought to 8-bit
//! RGB by a port of `formats.to_rgb8` for 8-bit samples (and `_to8` for the
//! 16-bit grey of `pnm`): grey spread over three channels, transparency laid
//! on PAGE (white). (A HEIC whose boxes foresee its picture is decoded at
//! load instead, straight into the frame: `heif::plan`, `heic.rs`. So is
//! every JPEG XL: `crate::jxl`.)
//!
//! `vips.rs` reads GIF and WebP, which Python reads with libvips.
//!
//! JPEG XR, ICO and CUR, and the other rare kinds of `formats.READERS`,
//! are read in `crate::rare` (P5-8).

#[cfg(target_os = "macos")]
mod apple;
pub mod bmp;
#[cfg(windows)]
mod crew;
mod heic;
mod heic_any;
pub mod heic_strips;
pub mod heif;
pub mod hevc;
pub mod hevc_decoder;
#[cfg(not(any(windows, target_os = "macos")))]
mod libheif;
#[cfg(windows)]
mod mf;
pub mod nsgif;
pub mod nv12;
pub mod pil;
pub(crate) mod place;
pub mod pnm;
pub mod qoi;
#[cfg(feature = "bundled-hevc")]
mod soft_hevc;
pub mod tga;
#[cfg(any(target_os = "macos", all(test, windows)))]
mod videotoolbox;
pub mod vips;
#[cfg(any(target_os = "macos", all(test, windows)))]
mod waited;
pub mod webp;
#[cfg(windows)]
pub mod wic;

/// Whole HEIC pictures by what the system itself has (`heif.rs` says what a
/// file here offers).
#[cfg(target_os = "macos")]
use self::apple as system;
#[cfg(not(any(windows, target_os = "macos")))]
use self::libheif as system;
#[cfg(windows)]
use self::wic as system;

use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::Mutex;

use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::mapped::{Mapped, SLURP_FLOOR};
use crate::messages;
use crate::sniff::Kind;
use crate::store::{Fill, Header, Plan, Whole};
use crate::{BAND, PAGE, RAM_SHARE};

/// Samples as a reader hands them back: (rows, columns, channels) with 1 to 4
/// channels, a second or fourth being transparency.
pub enum Samples {
    U8(Vec<u8>),
    /// 16-bit whole numbers (Pillow's mode "I" brought to uint16).
    U16(Vec<u16>),
}

/// What a reader hands back (`formats.Decoded`).
pub struct Decoded {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub samples: Samples,
    pub warning: Option<String>,
}

/// Why a reader gave no picture.
#[derive(Debug)]
pub enum Refused {
    /// The reader's words for the file (`plain(exc)`): the next reader has its
    /// go, and these are put in `_unreadable`'s list.
    Said(String),
    /// Pillow's reader for the kind did not recognise the file: its words
    /// are "cannot identify image file" and the path (`pil::cannot_identify`).
    Unidentified,
    /// Python's own answer, which no other reader changes (TooBig,
    /// MemoryError: PHASE5_DESIGN 6.1 row 6).
    Error(Error),
}

/// Python's own answer, or the engine's: no other reader changes it.
impl From<Error> for Refused {
    fn from(e: Error) -> Refused {
        Refused::Error(e)
    }
}

pub type Read = Result<Decoded, Refused>;

pub(crate) fn said(why: impl Into<String>) -> Refused {
    Refused::Said(why.into())
}

/// The first `keep` channels of each pixel of `have`.
pub(crate) fn keep_channels<T: Copy>(v: &mut Vec<T>, have: usize, keep: usize) {
    let n = v.len() / have;
    for i in 1..n {
        v.copy_within(i * have..i * have + keep, i * keep);
    }
    v.truncate(n * keep);
}

/// `formats.to_rgb8` for what the readers here hand back. Returns the
/// pixels and the bits per sample of the source.
pub fn to_rgb8(d: &Decoded) -> Result<(Vec<u8>, u8), Error> {
    let n = d.width * d.height;
    let c = d.channels;
    let mut out = crate::room::filled(n * 3)?;
    let (bits, to8): (u8, Box<dyn Fn(usize) -> u8 + '_>) = match &d.samples {
        Samples::U8(v) => (8, Box::new(move |i| v[i])),
        // _to8 for uint16 using the whole type: a >> 8.
        Samples::U16(v) => (16, Box::new(move |i| (v[i] >> 8) as u8)),
    };
    let alpha = c == 2 || c == 4;
    let colours = if alpha { c - 1 } else { c };
    for p in 0..n {
        let base = p * c;
        let px = &mut out[p * 3..p * 3 + 3];
        for k in 0..3 {
            px[k] = to8(base + if colours == 1 { 0 } else { k });
        }
        if alpha {
            // (ink * a + page * (255 - a) + 127) // 255, in 16 bits
            let a = to8(base + c - 1) as u32;
            for k in 0..3 {
                px[k] = ((px[k] as u32 * a + PAGE[k] as u32 * (255 - a) + 127) / 255) as u8;
            }
        }
    }
    Ok((out, bits))
}

/// The file, mapped: a mapping that fails and a file too big to read
/// instead are `_slurp`'s TooBig and MemoryError (formats.py:476-485), a
/// file that can't be opened or read the OS error's own kind: Python's
/// answer (PHASE5_DESIGN 6.1 row 5).
fn map_file(file: &Path, budget: Budget, kind: &str) -> Result<Mapped, Refused> {
    Mapped::open_all(file, budget.ram, kind).map_err(unmapped)
}

fn unmapped(e: Error) -> Refused {
    Refused::Error(if e.kind == ErrorKind::Memory { e } else { e.final_() })
}

/// `_slurp`: the file mapped, and its size checked (`slurp_room`).
pub(crate) fn slurp(file: &Path, budget: Budget, kind: &str, _final_room: bool) -> Result<Mapped, Refused> {
    // (Read at the load, by those that leave the pixels to it.)
    let data = Mapped::open_later(file, budget.ram, kind).map_err(unmapped)?;
    slurp_room(&data, budget, kind)?;
    Ok(data)
}

/// `_slurp`'s refusal of a file bigger than the memory that can be spared
/// (formats.py:476-485): TooBig, Python's answer (PHASE5_DESIGN 6.1 row 6).
/// Only imagecodecs' readers (and Windows') slurp; Pillow reads the file.
fn slurp_room(data: &Mapped, budget: Budget, kind: &str) -> Result<(), Refused> {
    let limit = (budget.ram as f64 * RAM_SHARE).max(SLURP_FLOOR as f64);
    if data.len() as f64 > limit {
        return Err(Refused::Error(Error::too_big(messages::slurp_too_big(kind, data.len() as u64)).final_()));
    }
    Ok(())
}

/// `_check_room(width, height, native, budget, kind)` (formats.py:233-238):
/// TooBig, Python's answer. For a reader that goes on to decode the file, though
/// it is only being opened: a look ends here (`how::decodes`).
pub(crate) fn check_room(width: usize, height: usize, native: usize, budget: Budget, kind: &str) -> Result<(), Refused> {
    check_need(width, height, with_rgb(native), 0, budget, kind)
}

/// `check_room` where the pixels are read at the load, or by a reader that
/// says itself what it takes.
pub(crate) fn fits_room(width: usize, height: usize, native: usize, budget: Budget, kind: &str) -> Result<(), Refused> {
    fits_need(width, height, with_rgb(native), 0, budget, kind).map(drop)
}

/// The bytes of a pixel of `native` bytes and of the RGB made of it.
fn with_rgb(native: usize) -> usize {
    if native == 3 { 3 } else { native + 3 }
}

/// `_check_need(width, height, per_pixel, budget, kind, per_row)`. A look ends
/// here, as in `check_room`.
pub(crate) fn check_need(width: usize, height: usize, per_pixel: usize, per_row: usize, budget: Budget, kind: &str) -> Result<(), Refused> {
    let need = fits_need(width, height, per_pixel, per_row, budget, kind)?;
    decodes(width, height, need)
}

/// `how::decodes` for the readers here.
pub(crate) fn decodes(width: usize, height: usize, bytes: u128) -> Result<(), Refused> {
    crate::how::decodes(width, height, bytes, 0, false).map_err(Refused::Error)
}

fn fits_need(width: usize, height: usize, per_pixel: usize, per_row: usize, budget: Budget, kind: &str) -> Result<u128, Refused> {
    let need = width as u128 * height as u128 * per_pixel as u128 + height as u128 * per_row as u128;
    let room = budget.ram as f64 * RAM_SHARE;
    if need as f64 > room {
        return Err(Refused::Error(Error::too_big(messages::check_need(kind, width as u64, height as u64, need as f64, room)).final_()));
    }
    Ok(need)
}

/// HEIC is read on this PC (`kinds::KindRow::ready` asks). A function, as on
/// Linux the answer comes at run time: libheif is loaded when it is there.
pub fn heif_ready() -> bool {
    hevc_decoder::ready() || system::ready()
}

/// What messages call the system's own codecs.
pub(crate) const SYSTEM: &str = if cfg!(windows) { "Windows codecs" } else { "the system's codec" };

/// A camera RAW by the system's own codec, and its `how`: what `raw` turns to
/// for a file flashraw doesn't read. Linux has none.
pub(crate) fn raw_by_system(data: &Mapped, ext: &str, budget: Budget) -> Result<(Decoded, String), Refused> {
    #[cfg(windows)]
    return wic::read_wic(data, ext, budget);
    #[cfg(target_os = "macos")]
    return apple::read_raw(data, ext, budget);
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (data, ext, budget);
        Err(said("this system has no codec of its own for camera RAW"))
    }
}

/// The kinds read here.
pub fn reads(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Qoi
            | Kind::Bmp
            | Kind::Tga
            | Kind::Pnm
            | Kind::Pillow
            | Kind::JpegXl
            | Kind::Heif
            | Kind::Raw
            | Kind::RawMaybe
    )
}

/// `_plan_array` for the kinds read here: the whole picture decoded at
/// open (HEIC: `heif::plan`). `Ok(None)` for a kind not read here.
/// `formats.decode`'s readers for the kind in their order, each one's words
/// kept for `_unreadable` when all fail; TooBig and MemoryError end it.
pub(crate) fn plan_array(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    if !reads(kind) {
        return Ok(None);
    }
    if matches!(kind, Kind::Raw | Kind::RawMaybe) {
        if let Some(planned) = crate::raw::plan(path, kind, budget)? {
            return Ok(Some(planned));
        }
    }
    let mut header = Header::new(path, kind);
    if kind == Kind::Heif {
        return heif::plan(header, budget).map(Some);
    }
    if kind == Kind::JpegXl {
        return crate::jxl::plan(header, budget).map(Some);
    }
    let ext = crate::sniff::extension(&header.file);
    // The name the reader gives the file in its refusals: `_read_wic`'s for
    // the kinds Windows' codecs read.
    let name = match kind {
        Kind::Raw | Kind::RawMaybe => heif::kind_from_ext(&ext).unwrap_or("picture"),
        _ => kind.display_name().unwrap_or("picture"),
    };
    let file = header.file.clone();
    let mut said: Vec<String> = Vec::new();
    let got = (|| -> Result<Got, Refused> {
        let data = map_file(&file, budget, name)?;
        // A reader's go: the pixels, or its words kept and the next one's go.
        let mut words = |label: &str, r: Result<Got, Refused>| -> Result<Option<Got>, Refused> {
            match r {
                // formats.decode's ValueError, the next reader's turn
                Ok(Got::Decoded(d, _)) if d.width == 0 || d.height == 0 => {
                    said.push(format!("{label}: the picture has no pixels"));
                    Ok(None)
                }
                Ok(got) => Ok(Some(got)),
                Err(Refused::Said(why)) => {
                    said.push(format!("{label}: {why}"));
                    Ok(None)
                }
                Err(Refused::Unidentified) => {
                    said.push(format!("{label}: {}", pil::cannot_identify(&file)));
                    Ok(None)
                }
                Err(other) => Err(other),
            }
        };
        let codec = match kind {
            Kind::Qoi => {
                slurp_room(&data, budget, name)?;
                qoi::read(&data, budget).map(|d| Got::Decoded(d, "QOI via imagecodecs".into()))
            }
            Kind::Bmp => {
                // (One of which bands are read is never held whole, where a
                // picture may be held reduced.)
                if !(crate::how::asked().held && bmp::info(&data).is_ok_and(|info| bmp::bands_read(&info))) {
                    slurp_room(&data, budget, name)?;
                }
                match bmp::checked(&data, budget) {
                    Ok(info) if bmp::bands_read(&info) => return Ok(Got::BmpBands(BmpBands { data, info })),
                    Ok(info) => bmp::decoded(&data, &info, budget).map(|d| Got::Decoded(d, "BMP via imagecodecs".into())),
                    Err(e) => Err(e),
                }
            }
            Kind::Tga => (|| {
                // Its look at the header comes before the file is slurped.
                tga::size_check(&data)?;
                slurp_room(&data, budget, name)?;
                Ok(Got::Decoded(tga::read(&data, budget)?, "TGA via imagecodecs".into()))
            })(),
            Kind::Raw | Kind::RawMaybe => {
                slurp_room(&data, budget, name)?;
                // (The one reader for it.)
                return raw_by_system(&data, &ext, budget).map(|(d, how)| Got::Decoded(d, how));
            }
            Kind::Pnm => Err(Refused::Said(String::new())), // Pillow only
            Kind::Pillow => Err(Refused::Said(String::new())),
            _ => unreachable!("reads() lists the kinds"),
        };
        if !matches!(kind, Kind::Pnm | Kind::Pillow) {
            if let Some(got) = words("imagecodecs", codec)? {
                return Ok(got);
            }
            crate::work::next_reader();
        }
        let pillow = match kind {
            Kind::Pnm => pnm::read(&data, budget).map(|d| Got::Decoded(d, "PPM via Pillow".into())),
            _ => pil::read(&file, &data, budget).map(|(d, format)| Got::Decoded(d, format!("{format} via Pillow"))),
        };
        if let Some(got) = words("Pillow", pillow)? {
            return Ok(got);
        }
        Err(Refused::Said(String::new()))
    })();
    let (decoded, how) = match got {
        Ok(Got::Decoded(d, how)) => (d, how),
        Ok(Got::BmpBands(bands)) => {
            // `bmp::info` refuses a picture with no pixels.
            header.width = bands.info.width as u32;
            header.height = bands.info.height as u32;
            header.bits = 8;
            header.grey = false;
            header.icc = None;
            header.ppi = None;
            header.band_h = BAND;
            header.how = "BMP via imagecodecs".to_string();
            // The rules `with_plan` puts the whole decode through (its
            // `Plan::Whole`, scratch 0), so that a picture there is no room
            // for gets the same answer as before, but where one may be held
            // reduced, or read as it is saved.
            if !crate::how::asked().held {
                crate::store::whole_fits(&header, 0, budget)?;
            }
            return Ok(Some((header, Plan::Bands { fill: Box::new(bands), scratch: 0 })));
        }
        Err(Refused::Said(why)) => {
            // Every reader gave up: Python's `_unreadable(kind, said)`.
            // (Nothing is said of a file that may not be a picture at all.)
            said.extend((kind == Kind::Raw).then_some(why));
            return Err(Error::unreadable(unreadable(kind, name), said).final_());
        }
        Err(Refused::Unidentified) => return Err(Error::unreadable(unreadable(kind, name), said).final_()),
        Err(Refused::Error(e)) => return Err(e),
    };
    if decoded.width == 0 || decoded.height == 0 {
        // formats.decode's "the picture has no pixels", and no reader after
        // it: only the readers that are not followed by another get here
        // (the system's codecs); `_unreadable`, final (PHASE5_DESIGN 6.1 row 17).
        said.push(format!("{SYSTEM}: the picture has no pixels"));
        return Err(Error::unreadable(unreadable(kind, name), said).final_());
    }
    header.icc = None;
    header.ppi = None;
    header.how = how;
    whole_from_decoded(header, decoded).map(Some)
}

/// The plan for a picture decoded at open: `to_rgb8`, then handed over at
/// load (Python's `{"kind": "array"}`). The header's size, bits, grey and
/// bands come from the pixels; its profile, ppi and `how` stay as given.
pub(crate) fn whole_from_decoded(mut header: Header, decoded: Decoded) -> Result<(Header, Plan), Error> {
    let decoded = match crate::rare::with_more(&mut header, decoded) {
        Ok(plan) => return Ok((header, plan)),
        Err(plain) => plain,
    };
    let (rgb, bits) = to_rgb8(&decoded)?;
    header.width = decoded.width as u32;
    header.height = decoded.height as u32;
    header.bits = bits;
    header.grey = decoded.channels <= 2;
    header.band_h = BAND;
    let whole = Pixels { pixels: Mutex::new(Some(rgb)), warning: decoded.warning };
    Ok((header, Plan::Whole { decode: Box::new(whole), scratch: 0 }))
}

/// `_unreadable(kind)`'s reason (formats.py:1405-1445). HEIC's is
/// `wic::heic_unreadable`, a camera RAW's `raw::unreadable`.
fn unreadable(kind: Kind, name: &str) -> String {
    match kind {
        Kind::RawMaybe => messages::NOT_A_PICTURE.to_string(),
        Kind::Raw | Kind::Pillow => messages::unreadable_kind(kind.display_name()),
        _ => messages::unreadable_kind(Some(name)),
    }
}

/// What `plan_array`'s reader gives: the pixels decoded at open, or a BMP
/// read as bands at load.
enum Got {
    Decoded(Decoded, String),
    BmpBands(BmpBands),
}

/// An uncompressed 24 or 32-bit BMP read band by band from its mapping
/// (PHASE4_DESIGN 6.3; `bmp::bands_read`).
struct BmpBands {
    data: Mapped,
    info: bmp::Info,
}

impl Fill for BmpBands {
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        let (y0, y1) = (y0 as usize, y1 as usize);
        bmp::fill_rows(&self.data, &self.info, rows, stride, y0, y1);
        // The file's rows are read once: out of the working set with them
        // (they stay in the file cache).
        let (start, len) = bmp::stored_span(&self.info, y0, y1);
        self.data.release(start, len);
        Ok(())
    }

    fn workers(&self, cap: usize) -> usize {
        crate::work::workers_for_in(self.info.width * self.info.height * 3, crate::work::COPY_BYTES, cap)
    }
}

/// A picture decoded at open: handed over at load (Python's `{"kind": "array"}`).
pub(crate) struct Pixels {
    pub(crate) pixels: Mutex<Option<Vec<u8>>>,
    pub(crate) warning: Option<String>,
}

impl Whole for Pixels {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        /// (A page that is written to for the first time takes longer than what is written.)
        const PIECE: usize = 1 << 20;
        let pixels = self.pixels.lock().unwrap_or_else(|p| p.into_inner()).take();
        let Some(pixels) = pixels else { return Err(Error::internal("the pixels were handed over already")) };
        if out.len() != pixels.len() {
            return Err(Error::internal("the pixels and the frame differ in size"));
        }
        let pieces: Vec<Mutex<(&mut [u8], &[u8])>> = out.chunks_mut(PIECE).zip(pixels.chunks(PIECE)).map(Mutex::new).collect();
        crate::work::run_tasks(pieces.len(), workers.min(4), cancel, |i| {
            let (to, from) = &mut *pieces[i].lock().unwrap_or_else(|p| p.into_inner());
            to.copy_from_slice(from);
            Ok(())
        })?;
        Ok(self.warning.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparency_on_white_as_numpy_does() {
        let d = Decoded {
            width: 3,
            height: 1,
            channels: 4,
            samples: Samples::U8(vec![10, 20, 30, 255, 10, 20, 30, 0, 200, 100, 0, 128]),
            warning: None,
        };
        let (rgb, bits) = to_rgb8(&d).unwrap();
        assert_eq!(bits, 8);
        // (200*128 + 255*127 + 127)//255 = 227, (100*128 + 32385 + 127)//255 = 177, (0 + 32385 + 127)//255 = 127
        assert_eq!(rgb, vec![10, 20, 30, 255, 255, 255, 227, 177, 127]);
        let g = Decoded { width: 2, height: 1, channels: 2, samples: Samples::U8(vec![50, 255, 50, 0]), warning: None };
        assert_eq!(to_rgb8(&g).unwrap().0, vec![50, 50, 50, 255, 255, 255]);
        let w = Decoded { width: 1, height: 1, channels: 1, samples: Samples::U16(vec![0x1234]), warning: None };
        assert_eq!(to_rgb8(&w).unwrap(), (vec![0x12, 0x12, 0x12], 16));
    }
}
