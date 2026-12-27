//! The rare kinds of `formats.READERS` (PHASE5_DESIGN 4.9, P5-8): JPEG XR,
//! DDS, OpenEXR, Radiance HDR, Photoshop, PFM, PAM, ICO and CUR, PCX and
//! APNG, each read as Python reads it, by `formats.decode`'s readers for the
//! kind in their order:
//!
//! | kind | Python's readers | here |
//! |---|---|---|
//! | jpegxr | imagecodecs (WIC for 8-bit RGB, else jxrlib), WIC | `jxr.rs`: jxr-native, on Windows its own codec too; Python's channel rules |
//! | jpegls | imagecodecs (CharLS) | `crate::jls`: a plan of its own, decoded at load |
//! | dds | imagecodecs (bcdec), Pillow | `dds.rs`: bcdec's BC1-BC5 and Pillow's uncompressed layouts, ported |
//! | exr | imagecodecs (OpenEXR) | `exr.rs`: the `exr` crate, Python's channel choice |
//! | rgbe | imagecodecs | `rgbe.rs` |
//! | psd | this viewer's reader, Pillow | `psd.rs` |
//! | pfm, pam | this viewer's readers (PFM: then Pillow) | `pfm.rs`, `pam.rs` |
//! | ico, cur | this viewer's icon reader, Pillow, WIC | `icon.rs` |
//! | pcx | Pillow, then imagecodecs | `pcx.rs` |
//! | pdf | | `crate::pdf`: a plan of its own, drawn at load |
//! | jpeg2k | imagecodecs (OpenJPEG), Pillow | `jp2.rs`: a plan of its own, decoded at load |
//! | apng | imagecodecs (frame 0), Pillow | the PNG module's decoder (`apng`) |
//! | the ten old kinds, and new ones | Pillow | `legacy/`, `more.rs`: each once its reader is built |
//!
//! Each reader hands back an [`tone::Array`] and the `to_rgb8` settings of
//! Python's `Decoded`; [`tone::to_rgb8`] brings it to 8-bit RGB on the page.
//! The varieties of these kinds this version does not read (4.10's partial
//! drops: DDS compressions other than BC1-BC5, Photoshop's indexed, bitmap
//! and multichannel modes and ZIP-compressed pictures, OpenEXR compressions
//! the crate lacks) get the dropped-kind message ([`dropped`]), final. A
//! JPEG XR file cut short is Damaged (4.9's listed deviation: Python shows
//! what jxrlib decodes of it).

pub mod dds;
pub mod exr;
pub mod icon;
pub mod jp2;
pub mod jxr;
pub mod legacy;
pub mod more;
pub mod pam;
pub mod pcx;
pub mod pfm;
pub mod psd;
pub mod rgbe;
pub mod tone;

use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use crate::budget::Budget;
use crate::error::Error;
use crate::jls;
use crate::mapped::Mapped;
use crate::messages;
use crate::pdf;
use crate::rich;
use crate::small::{self, Refused};
use crate::sniff::Kind;
use crate::store::{Header, Opaque, Plan, Whole};
use crate::work::{next_reader, spread, workers_for_in, COPY_BYTES};
use crate::BAND;

pub use tone::{to_rgb8, Array, Tone, Values};

/// Makes rows of a picture in RGB, from the one of this number on; false when
/// something of them is missing.
pub type Rows = Box<dyn Fn(usize, &mut [u8]) -> bool + Send + Sync>;

/// What a rare reader hands back (`formats.Decoded`).
pub struct Got {
    pub array: Array,
    /// The pixels when they are only made at the load, straight in the frame:
    /// `array` says how many there are then, and holds none.
    pub later: Option<Rows>,
    pub tone: Tone,
    /// `Decoded.kind`: what the file is, for `how` ("Photoshop (CMYK)"); None: the kind's name.
    pub kind: Option<String>,
    /// `Decoded.via`: who really decoded it, when not the reader's usual library.
    pub via: Option<&'static str>,
    pub icc: Option<Vec<u8>>,
    pub warning: Option<String>,
    /// What is to be known of a sound file (`Header::note`): not a flaw in it.
    pub note: Option<String>,
    /// `Decoded.bits`, when the pixels no longer show it (CMYK brought to RGB).
    pub bits: Option<u8>,
    /// `Header::pages`.
    pub pages: u32,
}

impl Got {
    pub fn new(array: Array) -> Got {
        Got { array, later: None, tone: Tone::default(), kind: None, via: None, icc: None, warning: None, note: None, bits: None, pages: 1 }
    }
}

impl From<small::Decoded> for Got {
    fn from(d: small::Decoded) -> Got {
        let values = match d.samples {
            small::Samples::U8(v) => Values::U8(v),
            small::Samples::U16(v) => Values::U16(v),
        };
        Got { warning: d.warning, ..Got::new(Array { width: d.width, height: d.height, channels: d.channels, values }) }
    }
}

pub type Read = Result<Got, Refused>;

/// The kinds read here.
pub fn reads(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Dds | Kind::Exr | Kind::Rgbe | Kind::Psd | Kind::Pfm | Kind::Pam | Kind::Ico | Kind::Cur | Kind::Pcx
    ) || (kind == Kind::JpegXr && jxr::READY)
        || (kind == Kind::Pdf && pdf::READY)
        || matches!(kind, Kind::JpegLs | Kind::Jpeg2k)
        || legacy::ready(kind)
        || more::ready(kind)
}

/// The dropped-kind message for a variety of `kind` this version does not
/// read: Unreadable, final (PHASE5_DESIGN 4.10).
pub fn dropped(kind: Kind, variety: &str) -> Refused {
    let name = kind.display_name().unwrap_or("picture");
    Refused::Error(Error::unreadable(messages::dropped_kind(name, variety), Vec::<String>::new()).final_())
}

/// The error for a whole kind this version does not read.
pub fn dropped_kind(kind: Kind) -> Error {
    let name = kind.display_name().unwrap_or("picture");
    Error::unreadable(messages::dropped_kind(name, name), Vec::<String>::new()).final_()
}

/// One reader: its label in `_unreadable`'s list (`formats._READ`) and the read.
type Reader<'a> = (&'static str, Box<dyn FnOnce() -> Read + 'a>);

/// `_plan_array` for the kinds read here: `formats.decode`'s readers for
/// the kind in their order, each one's words kept for `_unreadable` when
/// all fail; TooBig, MemoryError, Damaged and the dropped-kind message end it.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    if !reads(kind) {
        return Ok(None);
    }
    if kind == Kind::Pdf {
        return pdf::plan(path, kind, budget);
    }
    let mut header = Header::new(path, kind);
    if kind == Kind::Jpeg2k {
        return jp2::plan(header, budget).map(Some);
    }
    if kind == Kind::JpegLs {
        return jls::plan(header, budget).map(Some);
    }
    if kind == Kind::JpegXr {
        // (8-bit colour at the load; the rest is an array, as below.)
        header = match jxr::straight(header, budget)? {
            Ok(plan) => return Ok(Some(plan)),
            Err(header) => header,
        };
    }
    let file = header.file.clone();
    let name = kind.display_name().unwrap_or("picture");
    // Every reader here reads the file whole: mapped once. A mapping that
    // fails is the OS error's own kind, final (PHASE5_DESIGN 6.1 row 5).
    let data = Arc::new(Mapped::open_all(&file, budget.ram, name).map_err(|e| match e.kind {
        crate::ErrorKind::Memory => e,
        _ => e.final_(),
    })?);
    let d: &[u8] = &data;
    let readers: Vec<Reader<'_>> = match kind {
        Kind::JpegXr => jxr::readers(d, budget),
        Kind::Dds => vec![
            ("imagecodecs", Box::new(|| dds::read_codec(d, budget))),
            ("Pillow", Box::new(|| dds::read_pillow(&file, d, budget))),
        ],
        Kind::Exr => vec![("imagecodecs", Box::new(|| exr::read(d, budget, &|| data.release(0, d.len()))))],
        Kind::Rgbe => vec![("imagecodecs", Box::new(|| rgbe::read(d, budget)))],
        Kind::Psd => vec![
            ("this viewer's Photoshop reader", Box::new(|| psd::read(d, budget))),
            ("Pillow", Box::new(|| psd::read_pillow(&file, d, budget))),
        ],
        Kind::Pfm => vec![
            ("this viewer's PFM reader", Box::new(|| pfm::read(d, budget))),
            ("Pillow", Box::new(|| pfm::read_pillow(&file, d, budget))),
        ],
        Kind::Pam => vec![("this viewer's PAM reader", Box::new(|| pam::read(d, budget)))],
        Kind::Ico | Kind::Cur => vec![
            ("this viewer's icon reader", Box::new(|| icon::read(d, budget))),
            ("Pillow", Box::new(|| icon::read_pillow(&file, d, budget))),
            #[cfg(windows)]
            ("Windows codecs", Box::new(|| icon::read_wic(d, budget))),
        ],
        Kind::Pcx => vec![("Pillow", Box::new(|| pcx::read(&file, d, budget)))],
        k if legacy::ready(k) => vec![("this viewer's reader", Box::new(|| legacy::read(kind, &file, &data, budget)))],
        k if more::ready(k) => vec![("this viewer's reader", Box::new(|| more::read(kind, &file, d, budget)))],
        _ => unreachable!("reads() lists the kinds"),
    };
    let mut said: Vec<String> = Vec::new();
    for (i, (label, read)) in readers.into_iter().enumerate() {
        if i > 0 {
            next_reader();
        }
        match read() {
            Ok(got) => {
                let a = &got.array;
                if a.width == 0 || a.height == 0 {
                    // formats.decode's ValueError: the next reader's turn
                    said.push(format!("{label}: the picture has no pixels"));
                    continue;
                }
                header.width = a.width as u32;
                header.height = a.height as u32;
                header.bits = got.bits.unwrap_or_else(|| tone::bits_of(a, got.tone));
                header.grey = a.channels <= 2;
                header.alpha = matches!(a.channels, 2 | 4);
                header.more = rich::rare::more(a);
                header.icc = got.icc;
                header.pages = got.pages;
                header.note = got.note;
                if kind == Kind::Cur {
                    header.spot = icon::spot(d, header.width, header.height);
                }
                header.band_h = BAND;
                header.how = format!("{} via {}", got.kind.as_deref().unwrap_or(name), got.via.unwrap_or(label));
                // The mapping is let go here, but for rows made at the load; an
                // array waits for that, which brings it to 8-bit RGB in the
                // frame's own rows.
                let whole = ArrayPixels { array: Mutex::new(Some(got.array)), later: got.later, tone: got.tone, warning: got.warning, opaque: header.opaque.clone() };
                return Ok(Some((header, Plan::Whole { decode: Box::new(whole), scratch: 0 })));
            }
            Err(Refused::Said(why)) => said.push(format!("{label}: {why}")),
            Err(Refused::Unidentified) => said.push(format!("{label}: {}", small::pil::cannot_identify(&file))),
            // TooBig, MemoryError, Damaged and the dropped-kind message: the answer
            Err(Refused::Error(e)) => return Err(e.final_()),
        }
    }
    // Every reader gave up: Python's `_unreadable(kind, said)`.
    Err(Error::unreadable(messages::unreadable_kind(Some(name)), said).final_())
}

/// A rare reader's array, brought to 8-bit RGB (`to_rgb8`) at the load
/// straight into the frame's rows, then let go: the picture is never held
/// twice in 8-bit RGB (Python's `_allocate` keeps `to_rgb8`'s own array).
struct ArrayPixels {
    array: Mutex<Option<Array>>,
    later: Option<Rows>,
    tone: Tone,
    warning: Option<String>,
    opaque: Opaque,
}

impl Whole for ArrayPixels {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        let array = self.array.lock().unwrap_or_else(|p| p.into_inner()).take();
        let Some(a) = array else { return Err(Error::internal("the pixels were handed over already")) };
        let out_len = out.len();
        if out_len != a.width * a.height * 3 {
            return Err(Error::internal("the pixels and the frame differ in size"));
        }
        if let Some(rows) = &self.later {
            let whole = legacy::make(out, a.width * 3, workers, cancel, rows);
            if cancel.load(Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            return Ok((!whole).then(|| messages::DAMAGED_PART.to_string()));
        }
        match &a.values {
            // (Bytes without an opacity are shown as they are: nothing to work out.)
            Values::U8(v) if a.channels % 2 == 1 && matches!(self.tone, Tone { depth: None | Some(8), linear: None | Some(false), .. }) => {
                let parts: Vec<_> = out.chunks_mut(3 << 20).zip(v.chunks(a.channels << 20)).map(Mutex::new).collect();
                spread(parts.len(), workers_for_in(out_len, COPY_BYTES, workers), |i| {
                    let (out, from) = &mut *parts[i].lock().unwrap_or_else(|p| p.into_inner());
                    if a.channels == 3 {
                        out.copy_from_slice(from);
                    } else {
                        out.chunks_exact_mut(3).zip(*from).for_each(|(px, &v)| px.fill(v));
                    }
                });
            }
            _ => {
                let through = tone::to_rgb8_spread(&a, self.tone, out, workers, cancel)?;
                if matches!(a.channels, 2 | 4) && !through {
                    self.opaque.tell();
                }
            }
        }
        Ok(self.warning.clone())
    }

    fn rich(&self, floats: bool, budget: Budget, cancel: &AtomicI32) -> Option<Result<rich::Got, Error>> {
        let mut array = self.array.lock().unwrap_or_else(|p| p.into_inner());
        array.as_ref().and_then(rich::rare::more).filter(|_| self.warning.is_none())?;
        rich::rare::picture(&mut array, self.tone, floats, budget, cancel).transpose()
    }
}

/// How a PNM of so many channels is shown: a colour one in Pillow's way.
pub(crate) fn tone_of_pnm(channels: usize) -> Tone {
    Tone { rounded: channels == 3, ..Tone::default() }
}

/// The plan for a picture of `small`'s readers that has transparency or more
/// than 8 bits: held as it is until the load, as the rare kinds are, so that a
/// save can have them (`Whole::rich`). Any other is handed back.
pub(crate) fn with_more(header: &mut Header, d: small::Decoded) -> Result<Plan, small::Decoded> {
    if matches!((&d.samples, d.channels), (small::Samples::U8(_), 1 | 3)) {
        return Err(d);
    }
    let values = match d.samples {
        small::Samples::U8(v) => Values::U8(v),
        small::Samples::U16(v) => Values::U16(v),
    };
    let tone = if header.kind == Kind::Pnm { tone_of_pnm(d.channels) } else { Tone::default() };
    let array = Array { width: d.width, height: d.height, channels: d.channels, values };
    header.width = d.width as u32;
    header.height = d.height as u32;
    header.bits = tone::bits_of(&array, tone);
    header.grey = d.channels <= 2;
    header.alpha = matches!(d.channels, 2 | 4);
    header.more = rich::rare::more(&array);
    header.band_h = BAND;
    let whole = ArrayPixels { array: Mutex::new(Some(array)), later: None, tone, warning: d.warning, opaque: header.opaque.clone() };
    Ok(Plan::Whole { decode: Box::new(whole), scratch: 0 })
}

/// `_check_room(width, height, native, budget, kind)` (formats.py:233-238).
pub(crate) fn check_room(width: usize, height: usize, native: usize, budget: Budget, kind: &str) -> Result<(), Refused> {
    small::check_room(width, height, native, budget, kind)
}

/// `_slurp`'s size check (formats.py:476-485) for the imagecodecs readers.
pub(crate) fn slurp_room(data: &[u8], budget: Budget, kind: &str) -> Result<(), Refused> {
    let limit = (budget.ram as f64 * crate::RAM_SHARE).max(crate::mapped::SLURP_FLOOR as f64);
    if data.len() as f64 > limit {
        return Err(Refused::Error(Error::too_big(messages::slurp_too_big(kind, data.len() as u64)).final_()));
    }
    Ok(())
}

/// `formats.incomplete(kind, have, need)`: Damaged (formats.py:1529-1534).
pub(crate) fn incomplete(kind: &str, have: u64, need: u128) -> Refused {
    Refused::Error(Error::damaged(messages::incomplete(kind, have, need)))
}

/// A vector of `n` zeroes, or Python's MemoryError.
pub(crate) fn zeroed<T: Clone + Default>(n: usize) -> Result<Vec<T>, Refused> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ)))?;
    v.resize(n, T::default());
    Ok(v)
}

pub(crate) fn le32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_made_at_the_load_end_as_cancelled() {
        let pixels = || ArrayPixels {
            array: Mutex::new(Some(Array { width: 2, height: 2, channels: 3, values: Values::U8(Vec::new()) })),
            later: Some(Box::new(|_, out| {
                out.fill(7);
                true
            })),
            tone: Tone::default(),
            warning: None,
            opaque: Opaque::default(),
        };
        let mut out = [0; 12];
        assert_eq!(pixels().decode(&mut out, &AtomicI32::new(0), 1).unwrap(), None);
        assert_eq!(out, [7; 12]);
        assert_eq!(pixels().decode(&mut out, &AtomicI32::new(1), 1).unwrap_err().kind, crate::ErrorKind::Cancelled);
    }
}
