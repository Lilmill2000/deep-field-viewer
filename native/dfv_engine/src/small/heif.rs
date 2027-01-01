//! HEIC and HEIF on every system (PHASE5_DESIGN 4.2, P5-2; PHASE6_DESIGN 3
//! and 5.1, P6-S4): what the file's boxes say of its picture, and the picture
//! itself, by whatever this system decodes it with.
//!
//! The boxes (`isobmff.rs`) give the profile, as Python's libvips header does,
//! and, for the files whose picture they foresee ([`heic_facts`]: 8-bit
//! colour, no alpha, a turn and crop Windows is known to apply), the size at
//! open. None of that asks the system for anything: `info` tells it everywhere.
//!
//! Who decodes what (rules 9, 11 and 12 of 5.1), the first that can:
//!
//! | the picture | read by |
//! |---|---|
//! | foreseen, 8-bit 4:2:0 ([`heic::plan`]) | `heic.rs`; the system's codec; |
//! | more than 8 bits, or grey, where a decoder here takes it | `heic_any.rs` |
//! | any other | the system's codec, at load if it is foreseen, else at open; `heic_any.rs` |
//!
//! `heic.rs` and `heic_any.rs` have the coded pictures decoded by whom
//! `hevc_decoder.rs` names, one after the other when one fails: Windows' own
//! decoder or macOS', the bundled one where the program has it, on Linux libheif's.
//! Whatever is read so is decoded at load, straight into the frame ([`HeicWhole`]).
//! On macOS `heic_any.rs` reads whatever else a decoder here takes as well, as on Linux, and
//! ImageIO is asked last, for all of it ([`TAKES_ALL`]; until P6-N3e it came first).
//!
//! | system | whole pictures (`system`) |
//! |---|---|
//! | Windows | `wic.rs`: Windows' HEIF codec |
//! | macOS | `apple.rs`: ImageIO |
//! | Linux | `libheif.rs`: none, its libheif decodes the coded pictures only |
//!
//! Each file of that column offers the same functions, so that nothing here asks
//! for the system: `NAME`; `ready`, whether this PC has it, asked at run time;
//! `heic_into`, a picture that was foreseen, straight into the frame's rows, told whether the header has a profile;
//! `heic_at_open`, any other, once there is known to be room, before it is decoded (a look ends there);
//! and `heic_unreadable`, the words where nobody could.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

use super::hevc_decoder::{roads, Format};
use super::{fits_room, heic, heic_any, hevc, system, Refused};
use crate::budget::Budget;
use crate::colour::adobe_rgb;
use crate::colour::nclx::UNSPECIFIED;
use crate::error::{Error, ErrorKind};
use crate::isobmff::{Heif, Property};
use crate::mapped::Mapped;
use crate::messages;
use crate::meta::Meta;
use crate::sniff::Kind;
use crate::store::{Header, Plan, RowsDone, Whole};
use crate::BAND;

/// Why no frame came back.
#[derive(Debug)]
pub enum Failed {
    /// A COM call failed with this HRESULT (`wic_decode failed (HRESULT ..)`).
    Hresult(&'static str, i32),
    /// ole32.dll or the factory is not there.
    NoCom(String),
    /// A frame format this port does not follow, or a container it does not name; anything a decoder here can't do.
    NotPorted(String),
    /// The caller's room check refused the picture: its words (`_check_room`'s TooBig).
    TooBig(String),
    /// The pixels could not be given memory (Python's MemoryError).
    Memory,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Hresult(what, hr) => write!(f, "{what} failed (HRESULT 0x{:08X})", *hr as u32),
            Failed::NoCom(why) | Failed::NotPorted(why) | Failed::TooBig(why) => f.write_str(why),
            Failed::Memory => f.write_str("not enough memory"),
        }
    }
}

/// A decoded picture in an HEVC decoder's buffer, at least as large as asked for.
pub struct Nv12<'a> {
    /// Rows of luma `stride` bytes apart, and rows of U, V pairs as far apart.
    pub y: &'a [u8],
    pub uv: &'a [u8],
    pub stride: usize,
}

/// Rows of samples `stride` samples apart, from the first shown.
#[derive(Clone, Copy)]
pub struct Plane<'a> {
    pub samples: Samples<'a>,
    pub stride: usize,
}

#[derive(Clone, Copy)]
pub enum Samples<'a> {
    U8(&'a [u8]),
    /// The value in the low bits.
    U16(&'a [u16]),
}

/// A decoded picture as its decoder lays it out: 8-bit 4:2:0 always as NV12, 10-bit
/// 4:2:0 as Windows has it (two bytes a sample, the value in the high bits) or, like
/// all else, in planes (for grey one, and two empty ones).
pub enum Coded<'a> {
    Nv12(Nv12<'a>),
    P010(Nv12<'a>),
    Planes([Plane<'a>; 3]),
}

/// What is done with a decoded picture: it is handed over with the number
/// (0, 1, 2 ...) of the `Decoder::give` that gave it in.
pub type Take<'a> = dyn FnMut(usize, Coded) -> Result<(), Failed> + 'a;

/// 8-bit 4:2:0 of `w` x `h` pixels in planes, as NV12: `luma` is its rows, `stride` bytes
/// apart, left where they are; `row` gives those of U (1) and V (2), paired in `to`.
#[cfg(any(feature = "bundled-hevc", all(unix, not(target_os = "macos"))))]
pub(super) fn paired<'b, 'a>((w, h): (usize, usize), luma: &'b [u8], stride: usize, row: impl Fn(usize, usize) -> &'a [u8], to: &'b mut Vec<u8>) -> Result<Coded<'b>, Failed> {
    let (wide, rows) = (2 * w.div_ceil(2), h.div_ceil(2));
    if stride < wide {
        return Err(Failed::NotPorted("the HEVC decoder laid a picture out in a way this reader does not know".to_string()));
    }
    to.clear();
    to.try_reserve_exact(stride * rows).map_err(|_| Failed::Memory)?;
    for y in 0..rows {
        // (Row by row, so that new memory is gone through once.)
        to.resize(stride * (y + 1), 0);
        for ((px, &u), &v) in to[stride * y..][..wide].chunks_exact_mut(2).zip(row(1, y)).zip(row(2, y)) {
            px.copy_from_slice(&[u, v]);
        }
    }
    Ok(Coded::Nv12(Nv12 { y: luma, uv: to, stride }))
}

/// The name messages give a file by its extension (`_read_wic`'s).
pub fn kind_from_ext(ext: &str) -> Option<&'static str> {
    if crate::sniff::RAW_EXTS.contains(&ext) {
        Some("camera RAW")
    } else if ext == ".heic" {
        Some("HEIC")
    } else if ext == ".heif" {
        Some("HEIF")
    } else {
        None
    }
}

/// What a HEIC file's boxes foresee of the picture Windows' codec gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeicFacts {
    /// The size Windows' codec gives: the coded picture's, turned and cropped.
    pub width: u32,
    pub height: u32,
    /// For a grid that is neither turned nor cropped: the rows of each row
    /// of its tiles, which Windows decodes together.
    pub tile_rows: Option<u32>,
}

/// Whether an HEVC item's stream is 8-bit colour (what Windows' codec gives
/// as "32bpp BGR", the layout this reader foresees).
fn eight_bit_colour(file: &Heif, item: u32) -> bool {
    let Some(h) = file.hvcc(item) else { return false };
    let pixi_ok = file.pixi(item).is_none_or(|bits| bits.len() == 3 && bits.iter().all(|&b| b == 8));
    (1..=3).contains(&h.chroma_format) && h.bit_depth_luma == 8 && h.bit_depth_chroma == 8 && pixi_ok
}

/// What the system's codec takes for the `w` x `h` picture of `file` besides the
/// picture and its samples, for those who have to know before it is decoded
/// (`how`). An HEVC decoder holds several pictures of the size that is coded, a
/// tile's or the whole. Measured with Windows' (2026-12-22, 0.3 to 12
/// megapixels): 42 bytes a pixel; 86 where a colour has more than 8 bits (its codec
/// held 82 for 12 megapixels in one piece, 2026-12-24); the small ones 5 to 60 MB.
/// macOS' ImageIO isn't measured yet: the same are taken.
/// (`Road::holds` has the figures of the decoders that are asked for tiles.)
pub(super) fn decoder_memory(file: Option<&Heif>, w: usize, h: usize) -> u64 {
    const LEAST: u64 = 60 << 20;
    let coded = file.and_then(|file| {
        let item = file.primary_item()?;
        let one = if item.kind == *b"grid" { *file.references_from(b"dimg", item.id).first()? } else { item.id };
        let (w, h) = file.ispe(one)?;
        // (Transparency is a picture of its own.)
        let pictures = if file.has_alpha(item.id) { 2 } else { 1 };
        Some((w as u64 * h as u64 * pictures, eight_bit_colour(file, one)))
    });
    let (pixels, eight) = coded.unwrap_or((w as u64 * h as u64, false));
    pixels.saturating_mul(if eight { 42 } else { 86 }).max(LEAST)
}

/// What Windows' codec is promised for its own copies of a `w` x `h` picture that it
/// reads whole: twice its pixels at four bytes (18 megapixels in tiles took 160 MB).
pub(super) fn codec_copies(w: usize, h: usize) -> u128 {
    w as u128 * h as u128 * 8
}

/// The picture Windows' codec gives for the primary item of `file`, when
/// the boxes foresee it; None when they do not, and the file is decoded at
/// open as Python decodes it.
///
/// Foreseen: an `hvc1` item, or a `grid` of `hvc1` tiles of one size, all
/// 8-bit colour, with no alpha picture; its properties `ispe` (and `pixi`,
/// `hvcC`, `colr` and any that are not essential), then at most one `clap`
/// of whole pixels inside the picture, then `irot` and `imir`. Windows'
/// codec applies the crop and the turn, so its picture is upright (checked
/// 2026-12-20 on two iPhone files, one turned, and on files with each
/// `irot`, `imir` and `clap` added): Python's turn is 1.
///
/// Not foreseen either when anything outside the `meta` box is wrong or
/// unusual ([`Heif::outside_meta`]: trailing bytes, a cut last box, two
/// `meta` boxes): libheif still gives such a file's profile, but what
/// Windows' codec makes of the rest is left to it, at open, as in Python.
pub fn heic_facts(file: &Heif) -> Option<HeicFacts> {
    if file.handler != *b"pict" || file.outside_meta.is_some() {
        return None;
    }
    let item = file.primary_item()?;
    if file.has_alpha(item.id) {
        return None;
    }
    let (mut width, mut height, tile_h) = match &item.kind {
        b"hvc1" => {
            if !eight_bit_colour(file, item.id) {
                return None;
            }
            let (w, h) = file.ispe(item.id)?;
            (w, h, None)
        }
        b"grid" => {
            let grid = file.grid(item.id).ok()??;
            let tiles = file.references_from(b"dimg", item.id);
            if tiles.len() as u64 != grid.rows as u64 * grid.columns as u64 {
                return None;
            }
            let size = file.ispe(*tiles.first()?)?;
            for &t in &tiles {
                let tile = file.item(t)?;
                if tile.kind != *b"hvc1" || !eight_bit_colour(file, t) || file.ispe(t)? != size {
                    return None;
                }
            }
            // The tiles must cover the picture, and no tile row or column may lie wholly outside it.
            let (cover_w, cover_h) = (size.0 as u64 * grid.columns as u64, size.1 as u64 * grid.rows as u64);
            let (w, h) = (grid.width as u64, grid.height as u64);
            if w > cover_w || h > cover_h || cover_w - w >= size.0 as u64 || cover_h - h >= size.1 as u64 {
                return None;
            }
            if file.ispe(item.id).is_some_and(|s| s != (grid.width, grid.height)) {
                return None;
            }
            (grid.width, grid.height, Some(size.1))
        }
        _ => return None,
    };
    let mut turned = false;
    let mut cropped = false;
    for (p, essential) in file.properties_of(item.id) {
        match p {
            Property::Ispe { .. } | Property::Pixi(_) | Property::HvcC(_) | Property::Colr(_) => {}
            Property::Clap { width: cw, height: ch, horiz_off, vert_off } => {
                if turned || cropped {
                    return None;
                }
                let whole = |f: (u32, u32)| (f.1 != 0 && f.0 % f.1 == 0).then(|| f.0 / f.1);
                let (Some(cw), Some(ch)) = (whole(*cw), whole(*ch)) else { return None };
                if horiz_off.1 == 0 || vert_off.1 == 0 || cw == 0 || ch == 0 || cw > width || ch > height {
                    return None;
                }
                let left = (width as f64 - cw as f64) / 2.0 + horiz_off.0 as f64 / horiz_off.1 as f64;
                let top = (height as f64 - ch as f64) / 2.0 + vert_off.0 as f64 / vert_off.1 as f64;
                if left < 0.0 || top < 0.0 || left + cw as f64 > width as f64 || top + ch as f64 > height as f64 {
                    return None;
                }
                (width, height) = (cw, ch);
                cropped = true;
            }
            Property::Irot(angle) => {
                if angle % 2 == 1 {
                    (width, height) = (height, width);
                }
                turned = turned || *angle != 0;
            }
            Property::Imir(_) => turned = true,
            _ if essential => return None,
            _ => {}
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    let tile_rows = tile_h.filter(|_| !turned && !cropped);
    Some(HeicFacts { width, height, tile_rows })
}

/// The system's codec also shows, nearly as this engine does, whatever `heic_any.rs` reads: so
/// that comes first for all it can, and the codec is asked when no decoder here can. So it is
/// with ImageIO, which takes 1 to 1.5 s for 24 megapixels where VideoToolbox takes less than
/// 0.3; Windows' codec is as fast as its decoder, and knows neither HDR nor what EXIF says
/// of the colours.
pub(super) const TAKES_ALL: bool = cfg!(target_os = "macos");

/// A picture this engine puts together itself.
pub(super) enum Own {
    Tiles(heic::Picture),
    Any(Box<heic_any::Picture>),
}

/// What came of trying to.
enum Tried {
    /// With a warning, perhaps.
    Done(Option<String>),
    /// By nobody: whose words were what is in the list.
    Failed,
}

impl Own {
    pub fn size(&self) -> (usize, usize) {
        match self {
            Own::Tiles(p) => p.size(),
            Own::Any(p) => p.size(),
        }
    }

    /// Whoever can decode it, one after the other.
    fn decode(&self, data: &[u8], out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone, said: &mut Vec<String>) -> Result<Tried, Error> {
        let who = match self {
            Own::Tiles(_) => roads(&[Format::PLAIN]),
            Own::Any(p) => p.roads(),
        };
        if who.is_empty() {
            said.push(format!("{OWN}: {NOBODY}"));
        }
        for road in who {
            let mut once = || match self {
                Own::Tiles(p) => p.decode(road, data, out, cancel, workers, rows),
                Own::Any(p) => p.decode(road, data, out, cancel, workers, rows),
            };
            let mut got = once();
            // (As `heic::decode_apart`: memory may have been short for a moment that nobody saw, and
            // the next reader shows the picture with other pixels.)
            if !road.always_says_why() && matches!(got, Err(heic::Stopped::Failed(ref f)) if !matches!(f, Failed::Memory)) {
                rows.again();
                got = once();
            }
            match got {
                Ok(()) => return Ok(Tried::Done(if let Own::Any(p) = self { p.warning.map(String::from) } else { None })),
                Err(heic::Stopped::Cancelled) => return Err(Error::cancelled()),
                Err(heic::Stopped::Failed(Failed::Memory)) => return Err(Error::memory(messages::NO_MEMORY_TO_READ)),
                Err(heic::Stopped::Failed(f)) => said.push(format!("{OWN}: {f}")),
            }
            // The next draws all of it again, or says what is wrong.
            crate::work::next_reader();
            rows.again();
        }
        Ok(Tried::Failed)
    }
}

/// `ask` the system's codec, when this engine's readers have `said` why they couldn't. (On a Mac it is given less time for a
/// picture whose data macOS' decoder has found damaged: there it may never answer.)
pub(super) fn after<T>(said: &[String], ask: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "macos")]
    return super::waited::doubting(said.iter().any(|s| s.contains(super::videotoolbox::DAMAGED)), ask);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = said;
        ask()
    }
}

/// The name of this engine's reader in a list of who said what.
pub(super) const OWN: &str = "Deep Field Viewer";
pub(super) const NOBODY: &str = "nothing on this system decodes a picture coded like this one";

/// A HEIC picture decoded at load, straight into the frame (PHASE5_DESIGN
/// 4.1, 4.2): the module's notes say by whom.
pub(crate) struct HeicWhole {
    data: Arc<Mapped>,
    own: Option<Own>,
    /// The system's codec foresees it.
    facts: Option<HeicFacts>,
    /// `Road::holds`, `decoder_memory`.
    holds: u64,
    /// `Whole::needs`.
    needs: u64,
    /// "HEIC" or "HEIF".
    label: &'static str,
    /// The header has a profile.
    profile: bool,
    /// The last time the system's codec read it where this engine was to.
    by_system: AtomicBool,
}

/// The picture of a HEIC file's bytes as this engine decodes it itself, with
/// nothing to fall back on: by `heic.rs`, or if `alone` by `heic_any.rs` as where
/// the system has no codec; its width, height and RGB, or why it failed; None for a
/// file that `heic.rs` leaves to others. For tests and checks: a `Store` does not
/// say which way a picture came.
#[doc(hidden)]
pub fn heic_own(data: &[u8], workers: usize, alone: bool) -> Option<Result<(usize, usize, Vec<u8>), String>> {
    let own = if alone {
        match heic_any::Picture::read(data, None) {
            Ok(p) => Own::Any(Box::new(p)),
            Err(why) => return Some(Err(why)),
        }
    } else {
        let boxes = Heif::parse(data).ok()?;
        heic_facts(&boxes)?;
        Own::Tiles(heic::plan(&boxes, false)?)
    };
    let (w, h) = own.size();
    let mut out = vec![0u8; w * h * 3];
    let mut said = Vec::new();
    Some(match own.decode(data, &mut out, &AtomicI32::new(0), workers, &NoRows, &mut said) {
        Ok(Tried::Done(_)) => Ok((w, h, out)),
        Ok(Tried::Failed) => Err(said.join("; ")),
        Err(e) => Err(e.reason),
    })
}

/// Holds a `RowsDone` that is not told anything (a plain `decode`).
pub(super) struct NoRows;

impl RowsDone for NoRows {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

impl Whole for HeicWhole {
    /// (Windows' decoder sets aside about three times what it uses, and all this is
    /// rather more than that: it is for planning with, and refuses nothing.)
    fn holds(&self) -> u64 {
        self.holds
    }

    fn needs(&self) -> u64 {
        self.needs
    }

    /// (On a Mac only, where the two are far apart in time: elsewhere it is called what it was at open.)
    fn how(&self) -> Option<String> {
        ((TAKES_ALL || cfg!(test)) && self.by_system.load(Ordering::Acquire)).then(|| how(self.label))
    }

    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &NoRows)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        let mut said = Vec::new();
        self.by_system.store(false, Ordering::Release);
        if let Some(own) = &self.own {
            if let Tried::Done(warning) = own.decode(&self.data, out, cancel, workers, rows, &mut said)? {
                return Ok(warning);
            }
        }
        let mut last = None;
        let of_own = self.own.as_ref().filter(|_| TAKES_ALL && self.facts.is_none()).map(|own| {
            let (width, height) = own.size();
            HeicFacts { width: width as u32, height: height as u32, tile_rows: None }
        });
        if let Some(facts) = self.facts.as_ref().or(of_own.as_ref()).filter(|_| system::ready()) {
            match after(&said, || system::heic_into(&self.data, facts, self.profile, out, cancel, rows)) {
                Ok(()) => {
                    self.by_system.store(self.own.is_some(), Ordering::Release);
                    return Ok(None);
                }
                Err(e) if !matches!(e.kind, ErrorKind::Unreadable | ErrorKind::Internal) => return Err(e),
                Err(e) => {
                    crate::work::next_reader();
                    rows.again();
                    last = Some(e);
                }
            }
            // Nobody else is left but what this engine reads alone.
            let alone;
            let own = match &self.own {
                Some(_) => None,
                None => match heic_any::Picture::read(&self.data, None) {
                    Ok(p) if p.size() == (facts.width as usize, facts.height as usize) => {
                        alone = Own::Any(Box::new(p));
                        Some(&alone)
                    }
                    Ok(_) => None,
                    Err(why) => {
                        said.push(format!("{OWN}: {why}"));
                        None
                    }
                },
            };
            if let Some(own) = own {
                if let Tried::Done(warning) = own.decode(&self.data, out, cancel, workers, rows, &mut said)? {
                    return Ok(warning);
                }
            }
        }
        // The system's words first: those that name what is missing.
        Err(match last {
            Some(mut e) if e.kind == ErrorKind::Unreadable => {
                e.said.append(&mut said);
                e
            }
            Some(e) if said.is_empty() => e,
            _ => system::heic_unreadable(said),
        })
    }
}

/// Whether nothing but EXIF says what the colours of `file`'s picture are, and
/// that they are Adobe RGB's (`colour/adobe_rgb.rs`). Such a picture is read as one
/// with that profile, by this engine only: the system's codec would take it for
/// BT.709's.
fn adobe_by_exif(data: &[u8], file: &Heif) -> bool {
    let Some(item) = file.primary_item() else { return false };
    if file.icc(item.id).is_some() || file.nclx(item.id).is_some() {
        return false;
    }
    let one = if item.kind == *b"grid" { file.references_from(b"dimg", item.id).first().copied() } else { Some(item.id) };
    let Some(record) = one.and_then(|id| file.hvcc(id)) else { return false };
    let mut sets = record.nal_units.iter().map(|&(at, len)| &data[at..at + len]);
    let sps = sets.find(|n| n.first().is_some_and(|b| b >> 1 & 63 == 33)).and_then(hevc::sps);
    let silent = |said: Option<u8>| said.is_none_or(|c| u16::from(c) == UNSPECIFIED);
    if !sps.is_some_and(|s| silent(s.primaries) && silent(s.transfer) && !roads(&[Format { chroma: s.chroma_format as u8, bits: s.bit_depth_luma as u8 }]).is_empty()) {
        return false;
    }
    adobe_rgb::said_by(Meta::read(Kind::Heif, data).exif.as_deref()) == Some(true)
}

/// The profile of the HEIC picture `data`, as `plan` gives it.
pub(crate) fn profile_of(data: &[u8]) -> Option<Vec<u8>> {
    let file = Heif::parse(data).ok()?;
    file.primary.and_then(|p| file.icc(p)).map(crate::room::profile).or_else(|| adobe_by_exif(data, &file).then(|| adobe_rgb::PROFILE.to_vec()))
}

/// Who reads the picture before the system's codec, if anybody; and whether for its
/// colours, which only EXIF tells of (`adobe_by_exif`).
pub(super) fn first(data: &[u8], boxes: Option<&Heif>, facts: Option<&HeicFacts>) -> (Option<Own>, bool) {
    let adobe = boxes.is_some_and(|b| adobe_by_exif(data, b));
    let own = boxes.filter(|_| !roads(&[Format::PLAIN]).is_empty()).zip(facts).and_then(|(b, facts)| {
        heic::plan(b, adobe).filter(|p| p.size() == (facts.width as usize, facts.height as usize))
    });
    if own.is_some() || facts.is_some() && !adobe && !TAKES_ALL {
        return (own.map(Own::Tiles), adobe);
    }
    // More than 8 bits, grey, colours that EXIF alone knows; or anything.
    let takes = |p: &heic_any::Picture| (TAKES_ALL || p.bits() > 8 || p.grey() || adobe) && !p.roads().is_empty();
    let own = heic_any::Picture::read(data, adobe.then_some(&adobe_rgb::PROFILE)).ok().filter(takes).map(|p| Own::Any(Box::new(p)));
    let adobe = adobe && own.is_some();
    (own, adobe)
}

/// The planner of the kind `heif`: the profile from the file's boxes
/// (Python's `_file_profile`); the header at open and the pixels at load
/// when this engine reads the picture itself or the boxes foresee what the
/// system's codec gives ([`heic_facts`]), else the whole decode at open, as
/// Python. What nobody can read is put in the words of the system's
/// (`heic_unreadable`); the memory checks are Python's TooBig and MemoryError.
pub(crate) fn plan(mut header: Header, budget: Budget) -> Result<(Header, Plan), Error> {
    let ext = crate::sniff::extension(&header.file);
    let kind = kind_from_ext(&ext);
    let name = kind.unwrap_or("picture");
    let of_room = |r: Refused| match r {
        Refused::Said(why) => Error::too_big(why).final_(),
        Refused::Error(e) => e,
        Refused::Unidentified => Error::internal("unidentified"),
    };
    let data = super::slurp(&header.file, budget, name, true).map_err(|r| match r {
        Refused::Said(why) => Error::unreadable(messages::unreadable_kind(header.kind.display_name()), [why]).final_(),
        r => of_room(r),
    })?;
    let data = Arc::new(data);
    let boxes = Heif::parse(&data).ok();
    let facts = boxes.as_ref().and_then(heic_facts);
    let size = facts.as_ref().map(|f| (f.width as usize, f.height as usize));
    // `_codec_header`'s check, on the size Windows' codec will give (its "32bpp BGR" is 3 channels).
    let fits = |(w, h): (usize, usize)| fits_room(w, h, 3, budget, name).map_err(of_room);
    size.map_or(Ok(()), fits)?;
    let (mut own, adobe) = first(&data, boxes.as_ref(), facts.as_ref());
    header.alpha = boxes.as_ref().is_some_and(|b| b.primary.is_some_and(|p| b.has_alpha(p)));
    header.icc = boxes.as_ref().and_then(|b| b.primary.and_then(|p| b.icc(p))).map(crate::room::profile);
    header.ppi = None;
    header.band_h = BAND;
    let label = kind.unwrap_or("HEIC");
    let read = || heic_any::Picture::read(&data, None);
    if adobe {
        header.icc = Some(adobe_rgb::PROFILE.to_vec());
    }
    let mut facts = facts.filter(|_| !adobe && !matches!(own, Some(Own::Any(_))));
    if own.is_none() && facts.is_none() && system::ready() {
        // Decoded at open, as Python decodes it.
        match system::heic_at_open(&data, &header, budget) {
            Ok((decoded, label)) => {
                header.how = how(&label);
                let (mut header, plan) = super::whole_from_decoded(header, decoded)?;
                if let Ok(p) = read() {
                    // (The codec gives 8 bits of however many there are.)
                    (header.bits, header.grey) = (p.bits(), p.grey());
                }
                return Ok((header, plan));
            }
            Err(e) if e.kind != ErrorKind::Unreadable => return Err(e),
            Err(mut e) => match read() {
                Ok(p) if !p.roads().is_empty() => {
                    crate::work::next_reader();
                    own = Some(Own::Any(Box::new(p)))
                }
                Ok(_) => {
                    e.said.push(format!("{OWN}: {NOBODY}"));
                    return Err(e);
                }
                Err(why) => {
                    e.said.push(format!("{OWN}: {why}"));
                    return Err(e);
                }
            },
        }
    }
    // (Where nobody decodes HEVC the header is told all the same, as far as the boxes say it.)
    let nobody = !system::ready() && roads(&[Format::PLAIN]).is_empty();
    if !system::ready() && own.is_none() && !(nobody && facts.is_some()) {
        facts = None;
        match read() {
            Ok(p) if !p.roads().is_empty() => own = Some(Own::Any(Box::new(p))),
            Ok(_) => return Err(system::heic_unreadable(vec![format!("{OWN}: {NOBODY}")])),
            Err(why) => return Err(system::heic_unreadable(vec![format!("{OWN}: {why}")])),
        }
    }
    let workers = budget.workers.max(1);
    let (width, height) = own.as_ref().map(Own::size).or(size).expect("read by one of the two");
    let (holds, scratch) = match &own {
        Some(Own::Tiles(p)) => (roads(&[Format::PLAIN]).first().map_or(0, |&r| p.holds(r, workers)), 0),
        Some(Own::Any(p)) => (p.holds(workers), p.planes()),
        _ => (decoder_memory(boxes.as_ref(), width, height), 0),
    };
    // (macOS' reader asks nobody.)
    let needs = if cfg!(windows) && own.is_none() { holds + codec_copies(width, height) as u64 + (16 << 20) } else { 0 };
    drop(boxes);
    fits((width, height))?;
    header.width = u32::try_from(width).map_err(|_| Error::internal("a HEIC picture this wide"))?;
    header.height = u32::try_from(height).map_err(|_| Error::internal("a HEIC picture this high"))?;
    (header.bits, header.grey) = (8, false);
    header.how = match &own {
        Some(Own::Tiles(_)) => label.to_string(),
        Some(Own::Any(p)) => {
            (header.bits, header.grey, header.alpha) = (p.bits(), p.grey(), p.alpha());
            header.icc = p.icc.as_deref().map(crate::room::profile);
            label.to_string()
        }
        _ if nobody => format!("{label}, its header only"),
        _ => how(label),
    };
    let profile = header.icc.is_some();
    Ok((header, Plan::Whole { decode: Box::new(HeicWhole { data, own, facts, holds, needs, label, profile, by_system: AtomicBool::new(false) }), scratch }))
}

/// `how` where the system's codec reads a picture called `kind`.
pub(super) fn how(kind: &str) -> String {
    format!("{kind} via {}", system::NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_names_follow_read_wic() {
        assert_eq!(kind_from_ext(".cr2"), Some("camera RAW"));
        assert_eq!(kind_from_ext(".heic"), Some("HEIC"));
        assert_eq!(kind_from_ext(".heif"), Some("HEIF"));
        assert_eq!(kind_from_ext(".hif"), None);
    }

    /// What a load is told, and when it is to be cancelled.
    struct Told<'a> {
        upto: std::sync::Mutex<Vec<Option<u32>>>,
        cancel: Option<&'a AtomicI32>,
    }

    impl RowsDone for Told<'_> {
        fn rows_done(&self, upto: u32) {
            self.upto.lock().unwrap().push(Some(upto));
            if let Some(c) = self.cancel {
                c.store(1, Ordering::Release);
            }
        }

        fn again(&self) {
            self.upto.lock().unwrap().push(None);
        }
    }

    /// photo.heic from the bench corpus as `plan` plans it; none where HEVC isn't decoded yet.
    fn photo_heic() -> Option<HeicWhole> {
        if roads(&[Format::PLAIN]).is_empty() || !system::ready() {
            eprintln!("no HEVC decoder on this system: skipped");
            return None;
        }
        let data = std::env::var_os("DFV_BENCH_DATA").map(std::path::PathBuf::from);
        let data = data.unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data"));
        let path = data.join("corpus/open/photo_heic/photo.heic");
        if !path.is_file() {
            eprintln!("photo.heic not in the corpus: skipped");
            return None;
        }
        let data = Mapped::open(&path, 8 << 30, "HEIC").unwrap();
        let boxes = Heif::parse(&data).unwrap();
        let facts = heic_facts(&boxes).unwrap();
        let tiles = heic::plan(&boxes, false).expect("photo.heic is the engine's own to decode");
        Some(HeicWhole { data: Arc::new(data), own: Some(Own::Tiles(tiles)), facts: Some(facts), holds: 0, needs: 0, label: "HEIC", profile: false, by_system: AtomicBool::new(false) })
    }

    #[test]
    fn a_failure_after_rows_were_told_is_drawn_again_by_windows() {
        let Some(mut whole) = photo_heic() else { return };
        let facts = whole.facts.clone().unwrap();
        let size = facts.width as usize * facts.height as usize * 3;
        let quiet = AtomicI32::new(0);
        // Windows' codec's picture, the engine's own way switched off.
        let Some(Own::Tiles(tiles)) = whole.own.take() else { unreachable!() };
        let mut windows = vec![0u8; size];
        whole.decode(&mut windows, &quiet, 8).unwrap();
        for (spoiled, some_rows) in [(tiles.tiles() - 1, true), (0, false)] {
            let mut bad = tiles.clone();
            bad.spoil(spoiled);
            whole.own = Some(Own::Tiles(bad));
            let told = Told { upto: Default::default(), cancel: None };
            let mut out = vec![77u8; size];
            assert_eq!(whole.decode_marking(&mut out, &quiet, 2, &told).unwrap(), None);
            assert!(out == windows, "tile {spoiled}: the whole picture is Windows' codec's");
            let told = told.upto.into_inner().unwrap();
            let at = told.iter().position(|t| t.is_none()).expect("the rows told are taken back");
            assert_eq!(at > 0, some_rows, "{told:?}");
            assert_eq!(told.last(), Some(&Some(facts.height)), "{told:?}");
        }
    }

    #[test]
    fn a_heic_load_stops_when_told_to() {
        let Some(whole) = photo_heic() else { return };
        let facts = whole.facts.clone().unwrap();
        let size = facts.width as usize * facts.height as usize * 3;
        let mut out = vec![0u8; size];
        // On a busy PC the first rows can be the last done (the decoder that has
        // them starts late), and the word to stop comes too late: once more
        // then. (Five times weren't enough on a full one; one that never
        // stops comes to the end every time, in 6 s here.)
        for _ in 0..40 {
            let cancel = AtomicI32::new(0);
            let told = Told { upto: Default::default(), cancel: Some(&cancel) };
            let e = whole.decode_marking(&mut out, &cancel, 4, &told).unwrap_err();
            assert_eq!(e.kind, crate::ErrorKind::Cancelled);
            let told = told.upto.into_inner().unwrap();
            assert!(!told.contains(&None), "a cancel is no failure: {told:?}");
            if told.last() != Some(&Some(facts.height)) {
                return;
            }
        }
        panic!("it never stopped before the end");
    }
}
