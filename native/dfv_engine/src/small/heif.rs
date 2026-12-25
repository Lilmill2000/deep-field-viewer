//! HEIC and HEIF on every system (PHASE5_DESIGN 4.2, P5-2; PHASE6_DESIGN 3
//! and 5.1, P6-S4): what the file's boxes say of its picture, and the picture
//! itself, by whatever this system decodes it with.
//!
//! The boxes (`isobmff.rs`) give the profile, as Python's libvips header does,
//! and, for the files whose picture they foresee ([`heic_facts`]: 8-bit
//! colour, no alpha, a turn and crop Windows is known to apply), the size at
//! open. None of that asks the system for anything: `info` tells it everywhere.
//!
//! The picture of a file that is foreseen is decoded at load, straight into the
//! frame ([`HeicWhole`]), first by the engine's own tile layer (`heic.rs`),
//! which has an HEVC decoder decode the coded pictures, then, where that can't
//! or fails, by the system's own codec for the whole picture. Any other file is
//! that codec's, at open.
//!
//! | system | HEVC decoder (`hevc_decoder`) | whole pictures (`system`) |
//! |---|---|---|
//! | Windows | `mf.rs`: Media Foundation's | `wic.rs`: Windows' HEIF codec |
//! | macOS | `soft_hevc.rs`, to come | `apple.rs`: ImageIO, to come |
//! | Linux | `soft_hevc.rs`, to come | `libheif.rs`: the system's libheif, to come |
//!
//! What is to come (F11) refuses in words. Each file of a column offers the
//! same functions, so that nothing here or in `heic.rs` asks for the system:
//!
//! - an HEVC decoder: `READY`, `with_session`, and `Session` and `Decoder` with
//!   the functions of `mf.rs`, which hand over [`Nv12`] pictures;
//! - a system's codec: `NAME`; `ready`, whether this PC has it, asked at run time;
//!   `heic_into`, a picture that was foreseen, straight into the frame's rows;
//!   `heic_at_open`, any other, once `check_room` has let it (a look ends there).

use std::sync::atomic::{AtomicI32, Ordering};

use super::{fits_room, heic, hevc_decoder, system, Refused};
use crate::budget::Budget;
use crate::error::Error;
use crate::isobmff::{Heif, Property};
use crate::mapped::Mapped;
use crate::messages;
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
    /// Rows of luma `stride` bytes apart, then from `uv` on rows of U, V
    /// pairs as far apart.
    pub bytes: &'a [u8],
    pub stride: usize,
    pub uv: usize,
}

/// What is done with a decoded picture: it is handed over with the number
/// (0, 1, 2 ...) of the `Decoder::give` that gave it in.
pub type Take<'a> = dyn FnMut(usize, Nv12) -> Result<(), Failed> + 'a;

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

/// What decoding the `w` x `h` picture of `file` takes besides the picture and
/// its samples, for those who have to know before it is decoded (`how`). An
/// HEVC decoder holds several pictures of the size that is coded, a tile's or
/// the whole. Measured with Windows' (2026-12-22, 0.3 to 12 megapixels): 42
/// bytes a pixel, 68 where a colour has more than 8 bits; the small ones 5 to
/// 60 MB. (For another system's decoder: its own numbers.)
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
    pixels.saturating_mul(if eight { 42 } else { 68 }).max(LEAST)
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

/// A HEIC picture decoded at load, straight into the frame (PHASE5_DESIGN
/// 4.1, 4.2): by the engine itself where it can (`tiles`, `heic.rs`), else, and
/// when that fails, by the system's codec, whole, from the top.
pub(crate) struct HeicWhole {
    data: Mapped,
    facts: HeicFacts,
    tiles: Option<heic::Picture>,
    /// `decoder_memory`.
    holds: u64,
}

/// The picture of a HEIC file's bytes as this engine decodes it itself
/// (`small/heic.rs`), with nothing to fall back on: its width, height and
/// RGB, or why it failed; None for a file it leaves to the system's codec.
/// For tests and checks: a `Store` does not say which way a picture came.
#[doc(hidden)]
pub fn heic_own(data: &[u8], workers: usize) -> Option<Result<(usize, usize, Vec<u8>), String>> {
    let boxes = Heif::parse(data).ok()?;
    heic_facts(&boxes)?;
    let own = heic::plan(&boxes)?;
    let (w, h) = own.size();
    let mut out = vec![0u8; w * h * 3];
    Some(match own.decode(data, &mut out, &AtomicI32::new(0), workers, &NoRows) {
        Ok(()) => Ok((w, h, out)),
        Err(heic::Stopped::Cancelled) => Err("cancelled".to_string()),
        Err(heic::Stopped::Failed(f)) => Err(f.to_string()),
    })
}

/// Holds a `RowsDone` that is not told anything (a plain `decode`).
struct NoRows;

impl RowsDone for NoRows {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

impl Whole for HeicWhole {
    fn holds(&self) -> u64 {
        self.holds
    }

    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &NoRows)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        if let Some(tiles) = &self.tiles {
            match tiles.decode(&self.data, out, cancel, workers, rows) {
                Ok(()) => return Ok(None),
                Err(heic::Stopped::Cancelled) => return Err(Error::cancelled()),
                // The system's codec draws all of it again, or says what is wrong.
                Err(heic::Stopped::Failed(_)) => rows.again(),
            }
        }
        system::heic_into(&self.data, &self.facts, out, cancel, rows).map(|()| None)
    }
}

/// The planner of the kind `heif`: the profile from the file's boxes
/// (Python's `_file_profile`); the header at open and the pixels at load
/// when the boxes foresee the picture ([`heic_facts`]), else the whole
/// decode at open, as Python. What the system's codec fails on it puts in
/// words of its own; the memory checks are Python's TooBig and MemoryError.
pub(crate) fn plan(mut header: Header, budget: Budget) -> Result<(Header, Plan), Error> {
    let ext = crate::sniff::extension(&header.file);
    let kind = kind_from_ext(&ext);
    let name = kind.unwrap_or("picture");
    let data = super::slurp(&header.file, budget, name, true).map_err(|r| match r {
        Refused::Said(why) => Error::unreadable(messages::unreadable_kind(header.kind.display_name()), [why]).final_(),
        Refused::Error(e) => e,
        Refused::Unidentified => Error::internal("unidentified"),
    })?;
    let boxes = Heif::parse(&data).ok();
    let icc = boxes.as_ref().and_then(|b| b.primary.and_then(|p| b.icc(p))).map(<[u8]>::to_vec);
    let alpha = boxes.as_ref().is_some_and(|b| b.primary.is_some_and(|p| b.has_alpha(p)));
    let facts = boxes.as_ref().and_then(heic_facts);
    let size = facts.as_ref().map(|f| (f.width as usize, f.height as usize));
    let tiles = boxes.as_ref().filter(|_| hevc_decoder::READY && facts.is_some()).and_then(heic::plan).filter(|p| Some(p.size()) == size);
    let holds = size.map_or(0, |(w, h)| decoder_memory(boxes.as_ref(), w, h));
    drop(boxes);
    header.alpha = alpha;
    header.icc = icc;
    header.ppi = None;
    header.band_h = BAND;
    header.how = how(kind.unwrap_or("HEIC"));
    if let Some(facts) = facts {
        // `_codec_header`'s check, on the size Windows' codec will give (its "32bpp BGR" is 3 channels).
        fits_room(facts.width as usize, facts.height as usize, 3, budget, name).map_err(|r| match r {
            Refused::Said(why) => Error::too_big(why).final_(),
            Refused::Error(e) => e,
            Refused::Unidentified => Error::internal("unidentified"),
        })?;
        header.width = facts.width;
        header.height = facts.height;
        header.bits = 8;
        header.grey = false;
        return Ok((header, Plan::Whole { decode: Box::new(HeicWhole { data, facts, tiles, holds }), scratch: 0 }));
    }
    // Decoded at open, as Python decodes it.
    let (decoded, label) = system::heic_at_open(&data, &header, budget)?;
    header.how = how(&label);
    Ok(super::whole_from_decoded(header, decoded))
}

/// Who reads a picture called `kind`; on a system that can't yet, nobody: only
/// its header is known.
fn how(kind: &str) -> String {
    if super::heif_ready() {
        format!("{kind} via {}", system::NAME)
    } else {
        format!("{kind}, its header only")
    }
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
        if !hevc_decoder::READY || !system::ready() {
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
        let tiles = heic::plan(&boxes);
        assert!(tiles.is_some(), "photo.heic is the engine's own to decode");
        Some(HeicWhole { data, facts, tiles, holds: 0 })
    }

    #[test]
    fn a_failure_after_rows_were_told_is_drawn_again_by_windows() {
        let Some(mut whole) = photo_heic() else { return };
        let size = whole.facts.width as usize * whole.facts.height as usize * 3;
        let quiet = AtomicI32::new(0);
        // Windows' codec's picture, the engine's own way switched off.
        let tiles = whole.tiles.take().unwrap();
        let mut windows = vec![0u8; size];
        whole.decode(&mut windows, &quiet, 8).unwrap();
        for (spoiled, some_rows) in [(tiles.tiles() - 1, true), (0, false)] {
            let mut bad = tiles.clone();
            bad.spoil(spoiled);
            whole.tiles = Some(bad);
            let told = Told { upto: Default::default(), cancel: None };
            let mut out = vec![77u8; size];
            assert_eq!(whole.decode_marking(&mut out, &quiet, 2, &told).unwrap(), None);
            assert!(out == windows, "tile {spoiled}: the whole picture is Windows' codec's");
            let told = told.upto.into_inner().unwrap();
            let at = told.iter().position(|t| t.is_none()).expect("the rows told are taken back");
            assert_eq!(at > 0, some_rows, "{told:?}");
            assert_eq!(told.last(), Some(&Some(whole.facts.height)), "{told:?}");
        }
    }

    #[test]
    fn a_heic_load_stops_when_told_to() {
        let Some(whole) = photo_heic() else { return };
        let size = whole.facts.width as usize * whole.facts.height as usize * 3;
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
            if told.last() != Some(&Some(whole.facts.height)) {
                return;
            }
        }
        panic!("it never stopped before the end");
    }
}
