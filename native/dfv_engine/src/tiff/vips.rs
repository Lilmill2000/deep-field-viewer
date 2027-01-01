//! `_plan_vips` and `_load_vips` for a TIFF (imaging.py:1227-1272,
//! 1548-1635; P5-7, PHASE5_DESIGN 4.8): what Python reads with libvips when
//! `_tiff_plan` declines the page (a colour model other than grey or RGB, a
//! palette, one bit a pixel, planes stored apart, a picture stored turned,
//! strips over 4,096 rows tall, too few strips listed, a first piece its
//! codecs can't decode) and `_vips_ok` holds. Read here as libvips reads it
//! through libtiff, then brought to 8-bit RGB as `_to_srgb8` brings it.
//!
//! What libvips makes of each page (found by reading pages of every kind
//! here with the `.venv`'s libvips 8.18 and comparing every pixel; the
//! make.py fixtures check each kind):
//! - grey at 1, 2 and 4 bits: `v * 255 / (2^bits - 1)`, one 8-bit band; at
//!   8 and 16 bits the samples; MinIsWhite turned over (`max - v`);
//! - RGB at 8 and 16 bits; an alpha sample after the colour ones (the one
//!   `_vips_ok` lets through); associated (premultiplied) alpha is undone at
//!   the load, in single precision and cut towards zero:
//!   `trunc(c * (max / a))`, at most `max`, 0 where `a` is 0;
//! - a palette at 1, 2, 4, 8 or 16 bits: the colour map's entries, `>> 8`
//!   when any is over 255 (else as they are) for 8 bits or fewer, as they
//!   are (16-bit) for 16 (and, for 8 bits or fewer with every entry under
//!   256, the warning "assuming 8-bit palette"); one grey band when every
//!   entry's red, green and blue are equal as stored. A map of other than `3 * 2^bits` entries:
//!   libtiff drops the tag and libvips can't open the file ("is not a known
//!   file format"), so Python's next reader, the whole-TIFF read, has it;
//! - YCbCr samples not subsampled and not JPEG: as they are (no conversion);
//! - JPEG pieces (compression 7) as libtiff's JPEG codec decodes them, with
//!   JPEGTables: libjpeg-turbo (`tiff::jpeg::turbo_piece`), YCbCr to RGB for a
//!   YCbCr page, grey as it is;
//! - CMYK (JPEG pieces too: the components as they are, the planes apart or
//!   not), by the page's own profile or libvips' (`colour::cmyk`), whose word
//!   on the profile is the load's warning: 8- and 16-bit unsigned samples as
//!   they are, any other type cut to 8 bits first (`uchar`: a float of 0 to
//!   1 is all but no ink, and Python shows it so). With alpha or any fifth
//!   sample the load fails, and the whole-TIFF read has it, the plain way;
//! - separated pages that are not CMYK (an InkSet other than 1, or fewer than
//!   four samples): "multiband", which `_to_srgb8` shows as the first three
//!   samples, or the first alone as grey, `>> 8` for up to four 16-bit
//!   unsigned ones and cut to 8 bits for the rest;
//! - more than 32 bits a sample: "samples out of range" at the header, and
//!   the whole-TIFF read has it;
//! - more than one sample a pixel at fewer than 8 bits: libvips refuses it
//!   at the header ("samples_per_pixel not a whole number of bytes"), and
//!   the whole-TIFF read has it.
//!
//! Then `_to_srgb8`: alpha laid on PAGE (white) in the image's own numbers,
//! `(c * a + max * (max - a)) / max` in whole numbers; 16-bit samples
//! `>> 8`; one band made three. The header: `bits` 8, 16 or 32 (libvips'
//! chars, its shorts, the rest), `grey` when one band is left besides alpha,
//! the ppi as libvips takes it from libtiff (single precision, per
//! millimetre, then `round(xres * 25.4, 4)` when over 26), the orientation 2
//! to 8, how "TIFF via libvips", streamable.
//!
//! The strips are decoded as libtiff decodes them, from the byte counts it
//! goes by (`libtiff.rs`: the file's, or its own where the file's can't
//! be): what is short or missing is an error at the load, not black
//! (tifffile's way), with libtiff's words; then `_load_again` reads the file
//! whole (tifffile, here `whole::plan_whole`) and shows that, or gives the
//! damaged-file text with libtiff's words (`_damaged`). Warnings: libtiff's
//! on the tags' order, on the byte counts and on the size of a JPEG strip,
//! and libjpeg's first warning on a JPEG piece, are what libvips logs, taken
//! as `_load_vips` takes them.
//!
//! JPEG tiles libvips decodes itself, with libjpeg: one that can't be read
//! is an error ("decompress error tile 0 x 16", its column and row), and
//! what libjpeg warned of is not logged. Here a cut or damaged one is told
//! as a strip's is, and one smaller than its tile is drawn at its corner
//! with libtiff's words for such a strip (libvips packs its rows together).
//!
//! Any other tile that can't be read is no error to libvips 8.18, and
//! nothing is logged: one that is not stored (a byte count of 0, as sparse files
//! leave tiles out) or lies past the end is zeros, and one that fails to
//! decode is whatever the tile's buffer held, another tile's pixels as
//! often as not. The first is followed here. The second can't be (what the
//! buffer held depends on the order the tiles were read in) and is damage
//! nobody is told of: here it is as far as it decoded, then zeros, with
//! `DAMAGED_PART`.
//!
//! Strips (not the planes of a page, nor JPEG pieces) are decoded a part at a
//! time (`stream.rs`; P6-F6): the rows at the top are there early, and a page
//! in one strip takes no more memory than its picture. Fax pages (`inside.rs`)
//! keep every row that can be read: libtiff's would end at the first that
//! can't, or leave it to a warning. CIELab is `lab.rs`'.
//!
//! A page that doesn't fit into the memory is read band by band (`vips/rows.rs`).
//!
//! Not followed here (the whole-TIFF read is asked, `whole.rs`): the other
//! colour models, JPEG pieces on an RGB page
//! or with alpha, or of YCbCr planes apart, grey below 8 bits with alpha,
//! MinIsWhite with alpha, 16-bit YCbCr, palettes with extra samples; and of
//! separated pages: associated alpha (libvips divides the inks by it), an
//! InkSet tag libtiff passes over, JPEG pieces of 2 or more than 4 inks
//! together, or of samples that are not 8-bit unsigned.

mod rows;

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use super::ifd::{FileSource, Ifd, Numbers, Source};
use super::jpeg::{self as tiff_jpeg, Colour, Fit};
use super::libtiff::{self, Counts};
use super::lab::{self, Lab};
use super::samples::{self, Dtype, Num};
use super::stream::Stream;
use super::strips::Codec;
use super::tall::{Done, Nobody};
use super::{facts, on_threads, spec_for, whole, Page, PieceData, Pieces, Spec, Told};
use crate::budget::{available_ram, Budget, LevelPlan};
use crate::colour::cmyk::Inks;
use crate::error::{Error, ErrorKind};
use crate::first_look::open_failed;
use crate::jpeg::rare;
use crate::mapped::Mapped;
use crate::messages;
use crate::sink::{upright_at, upright_size};
use crate::store::{holding, unpacked_whole, Header, Plan, RowsDone, Whole};
use crate::text::round4;
use crate::{sane_ppi, BAND, RAM_SHARE};

/// What `_to_srgb8`'s callers name the reader.
pub const HOW: &str = "TIFF via libvips";

/// Why the page is not read here.
pub(super) enum Refused {
    /// libvips refuses it at the header: Python's next reader (the
    /// whole-TIFF read) is asked.
    Header(String),
    /// A page libvips reads that is not followed here: the whole-TIFF read is
    /// asked, as for `Header`.
    Later(String),
    /// No reader would do better.
    Error(Error),
}

/// libvips' image of the page, as stored.
#[derive(Clone, Debug)]
enum Colours {
    /// Grey at `bits` (1 to 16), MinIsWhite turned over.
    Grey { bits: u32, invert: bool },
    /// Three samples as they are (RGB, or YCbCr libvips does not convert).
    Three,
    /// Indices into a colour map: `table` holds red, green and blue, `n`
    /// entries each, already as libvips scales them; `mono`: one band.
    Palette { table: Vec<u16>, n: usize, mono: bool },
    /// Four inks, brought to 8-bit RGB by the page's own profile or libvips'.
    Inks(Arc<Inks>),
    /// Inks libvips does not take for CMYK: the first samples as they are.
    Multiband,
    /// CIELab, by the page's white (`lab.rs`: not as libvips has it).
    Lab(Lab),
    /// Inks with alpha, or more than four: `_to_srgb8` can't lay them on the
    /// page, and the load fails with these words (`_load_again` reads the
    /// file whole, the plain way).
    NoPage(String),
    /// What libvips doesn't read, by rows (`rows_of_whole`).
    Whole(Arc<whole::Lines>),
}

#[derive(Clone, Debug)]
struct Model {
    colours: Colours,
    /// libvips' ushort (16-bit) image rather than uchar.
    wide: bool,
    /// Samples a pixel as decoded (all planes together).
    spp: usize,
    /// The alpha sample's index, and whether it is associated.
    alpha: Option<(usize, bool)>,
}

impl Model {
    /// libvips' bands besides alpha.
    fn bands(&self) -> usize {
        match &self.colours {
            Colours::Grey { .. } => 1,
            Colours::Palette { mono: true, .. } => 1,
            Colours::Multiband => self.spp,
            Colours::Lab(lab) if lab.grey() => 1,
            _ => 3,
        }
    }

    fn max(&self) -> u64 {
        if self.wide {
            65535
        } else {
            255
        }
    }
}

/// libtiff's JPEG codec for the page's pieces.
#[derive(Clone, Debug)]
struct JpegRoad {
    tables: Option<Vec<u8>>,
    colour: Colour,
    bands: u8,
    /// The first component's sampling libtiff holds every piece to.
    sampling: Option<(u8, u8)>,
    /// libtiff's warning when it took that from the first piece.
    said: Option<String>,
}

/// The sampling libtiff goes by: 1 x 1 for grey; for YCbCr the page's
/// YCbCrSubSampling, or without one 2 x 2, put right from the first piece's
/// frame header (`JPEGFixupTagsSubsampling`), with a warning.
fn jpeg_sampling(src: &FileSource, p: &Page, stored: &Counts) -> (Option<(u8, u8)>, Option<String>) {
    if p.photometric != 6 {
        return (Some((1, 1)), None);
    }
    if let Some(tag) = &p.subsampling {
        return match tag[..] {
            [h @ 1..=4, v @ 1..=4] => (Some((h as u8, v as u8)), None),
            _ => (None, None),
        };
    }
    let usual = (2u8, 2u8);
    let first = match (stored.offsets.first(), stored.counts.first()) {
        (Some(&o), Some(&c)) => {
            let mut head = Vec::new();
            // The tables and the frame header; a colour profile may be in front.
            if !room(&mut head, c.min(src.size.saturating_sub(o)).min(1 << 22) as usize) {
                return (None, None);
            }
            let n = src.read_at(o, &mut head).unwrap_or(0);
            tiff_jpeg::sampling_factors(&head[..n])
        }
        _ => None,
    };
    let Some(got) = first.filter(|g| g.len() == 3) else { return (Some(usual), None) };
    let fits = |n: u8| matches!(n, 1 | 2 | 4);
    if got[1..] != [(1, 1), (1, 1)] || !fits(got[0].0) || !fits(got[0].1) {
        return (Some(usual), Some(SAMPLING_UNKNOWN.to_string()));
    }
    if got[0] == usual {
        return (Some(usual), None);
    }
    let (h, v) = got[0];
    let said = format!("Auto-corrected former TIFF subsampling values [2,2] to match subsampling values inside JPEG compressed data [{h},{v}]");
    (Some((h, v)), Some(said))
}

/// `JPEGFixupTagsSubsampling`'s warning on a first piece whose components
/// are sampled as no YCbCrSubSampling can say.
const SAMPLING_UNKNOWN: &str = "Subsampling values inside JPEG compressed data have no TIFF equivalent, auto-correction of TIFF subsampling values failed";

/// The plan for a page `_tiff_plan` declined and `_vips_ok` let through:
/// the header as libvips gives it, the pixels at the load.
pub(super) fn plan(src: &FileSource, ifd: &Ifd, p: &Page, header: &Header, budget: Budget) -> Result<(Header, Plan), Refused> {
    let f = facts(p);
    let bits = p.bits.unwrap_or(0);
    let spp = p.spp as usize;
    let Some(dt) = f.dtype else { return Err(Refused::Later("its samples have no type".into())) };
    if p.imagedepth != 1 {
        return Err(Refused::Later("its page is a stack of pictures (ImageDepth)".into()));
    }
    let jpeg = p.compression == 7;
    if bits > 32 {
        return Err(Refused::Header("tiff2vips: samples out of range".into()));
    }
    if (spp > 1 || p.photometric == 5) && bits < 8 {
        // (As libvips 8.18 refuses each such page it was given.)
        return Err(Refused::Header("tiff2vips: samples_per_pixel not a whole number of bytes".into()));
    }
    let planes = if p.planar == 2 && spp > 1 { spp } else { 1 };
    if planes > 1 && dt == (Dtype { num: Num::F, size: 2 }) {
        // Its planes are put together as if they were 32-bit floats: noise.
        return Err(Refused::Later("16-bit floats with their planes apart, which libvips reads wrongly".into()));
    }
    let alpha_at = f.alpha.map(|a| a as usize);
    let alpha = alpha_at.map(|a| (a, f.premultiplied));
    let only_alpha = |colours: usize| spp == colours || (spp == colours + 1 && alpha_at == Some(colours));
    let wide = bits == 16;
    let mut palette_said = None;
    let colours = match p.photometric {
        0 | 1 => {
            if !matches!(bits, 1 | 2 | 4 | 8 | 16) || !matches!(dt.num, Num::U | Num::Bool) || !only_alpha(1) {
                return Err(Refused::Later(format!("grey of {bits}-bit samples, {spp} a pixel")));
            }
            if spp > 1 && (bits < 8 || p.photometric == 0) {
                return Err(Refused::Later("grey with alpha below 8 bits or MinIsWhite".into()));
            }
            Colours::Grey { bits: bits as u32, invert: p.photometric == 0 }
        }
        2 => {
            if !matches!(bits, 8 | 16) || dt.num != Num::U || !only_alpha(3) {
                return Err(Refused::Later(format!("RGB of {bits}-bit samples, {spp} a pixel")));
            }
            Colours::Three
        }
        3 => {
            if spp != 1 || !matches!(bits, 1 | 2 | 4 | 8 | 16) || !matches!(dt.num, Num::U | Num::Bool) {
                return Err(Refused::Later(format!("a palette of {bits}-bit samples, {spp} a pixel")));
            }
            let n = 1usize << bits;
            let map = match ifd.numbers(src, 320) {
                Ok(Numbers::Whole(v)) => v,
                Ok(_) => Vec::new(),
                Err(e) => return Err(Refused::Error(Error::value(e.to_string()))),
            };
            if map.len() != 3 * n {
                // libtiff drops the tag ("Incorrect count for ColorMap"), and
                // libvips' tiffload can't open the file.
                return Err(Refused::Header("is not a known file format".into()));
            }
            let mono = (0..n).all(|i| map[i] == map[n + i] && map[n + i] == map[2 * n + i]);
            let shift = if bits <= 8 && map.iter().any(|&v| v > 255) { 8 } else { 0 };
            if bits <= 8 && shift == 0 {
                palette_said = Some(EIGHT_BIT_PALETTE);
            }
            let table = map.iter().map(|&v| (v >> shift).min(65535) as u16).collect();
            Colours::Palette { table, n, mono }
        }
        6 if jpeg => {
            if spp != 3 || bits != 8 {
                return Err(Refused::Later("JPEG YCbCr of other than three 8-bit samples".into()));
            }
            Colours::Three
        }
        6 => {
            if p.subsampled() || spp != 3 || bits != 8 {
                return Err(Refused::Later("YCbCr subsampled, or of other than three 8-bit samples".into()));
            }
            Colours::Three
        }
        5 => {
            let cmyk = spp >= 4 && inkset(src, ifd)? == 1;
            if cmyk && spp > 4 {
                // libvips takes any fifth sample for alpha, and PAGE's three
                // colours do not fit the inks.
                Colours::NoPage(format!("linear: vector must have 1 or {} elements", spp - 1))
            } else if p.extrasamples.contains(&1) {
                return Err(Refused::Later("inks with associated alpha".into()));
            } else if cmyk {
                Colours::Inks(Arc::new(Inks::new(p.icc.as_deref()).map_err(Refused::Error)?))
            } else {
                Colours::Multiband
            }
        }
        // (Of other samples: the whole-TIFF read says so.)
        8..=10 => match Lab::of(src, ifd, p, dt).map_err(|e| Refused::Error(Error::value(e.to_string())))? {
            Some(lab) => Colours::Lab(lab),
            None => return Err(Refused::Header(format!("CIELab of {spp} samples of {bits} bits"))),
        },
        other => return Err(Refused::Later(format!("photometric interpretation {other}"))),
    };
    let mut road = if jpeg {
        let ok = match (p.photometric, spp / planes) {
            (1, _) => spp == 1,
            (6, comps) => comps == 3,
            // (Pillow's: red, green and blue as they are, with the tables in the page's JPEGTables.)
            (2, comps) => spp == 3 && comps == 3,
            // (Four components are what libvips asks of a JPEG tile of inks.)
            (5, comps) => dt == Dtype::U8 && (comps == 4 || (matches!(comps, 1 | 3) && !p.tiled())),
            _ => false,
        };
        if !ok {
            return Err(Refused::Later("JPEG pieces on a page other than grey, RGB, YCbCr or CMYK".into()));
        }
        let tables = match ifd.value(src, 347) {
            Ok(super::ifd::Value::Bytes(b)) => Some(b),
            _ => None,
        };
        let colour = if p.photometric == 6 { Colour::Ycc } else { Colour::Rgb };
        Some(JpegRoad { tables, colour, bands: (spp / planes) as u8, sampling: None, said: None }) // (its sampling below)
    } else {
        None
    };
    let model = Model { colours, wide, spp, alpha };
    let spec = if jpeg {
        Spec {
            codec: Codec::Jpeg,
            dtype: Dtype::U8,
            bits: 8,
            spp: spp / planes,
            little: p.little,
            predictor: 1,
            reverse: false,
            jpeg: None,
            libtiff: true,
            lzma: super::strips::Dictionaries::ANY,
        }
    } else {
        Spec { libtiff: true, ..spec_for(p, dt, bits, spp / planes).map_err(Refused::Later)? }
    };
    let (seg_h, piece_w) = if p.tiled() { (p.tilelength, p.tilewidth) } else { (p.rowsperstrip.min(p.height), p.width) };
    if seg_h == 0 || piece_w == 0 || seg_h > u32::MAX as u64 || piece_w > u32::MAX as u64 {
        return Err(Refused::Later("its strips or tiles have no rows, or are too big".into()));
    }
    let across = p.width.div_ceil(piece_w);
    let turn = f.turn as u8;
    let (w, h) = (p.width as u32, p.height as u32);
    let whole_header = header.clone();
    let mut header = header.clone();
    let (uw, uh) = upright_size(turn, w, h);
    header.width = uw;
    header.height = uh;
    header.turn = turn;
    header.bits = match (dt.size, dt.num) {
        (1, _) => 8,
        (2, Num::U | Num::I) => 16,
        _ => 32, // (libvips' 16-bit floats are 32-bit ones)
    };
    header.grey = model.bands() == 1;
    // (A profile of Lab numbers no longer describes what is made of them.)
    header.icc = if lab::is_lab(p.photometric) { None } else { p.icc.as_deref().map(crate::room::profile) };
    header.ppi = libvips_ppi(src, ifd);
    header.band_h = BAND;
    header.streamable = true;
    header.how = HOW.to_string();
    let chunks = p.height.div_ceil(seg_h);
    let (per_row, per_piece) = (spec.coded_len(1, piece_w as usize) as u64, spec.coded_len(seg_h as usize, piece_w as usize) as u64);
    let stored = libtiff::counts(ifd, p, chunks * across * planes as u64, per_row, per_piece, src.size).map_err(Refused::Header)?;
    if let Some(road) = &mut road {
        (road.sampling, road.said) = jpeg_sampling(src, p, &stored);
    }
    let straight = Straight::of(&model, &spec, p.tiled(), planes);
    let task = task_memory(&stored, &spec, straight, jpeg, (seg_h, p.width, piece_w), spp);
    // The store turns a picture stored turned from a frame of its own.
    let frame = w as u128 * h as u128 * 3;
    let turned = if turn != 1 { frame } else { 0 };
    let tasks = tasks_for(budget, frame + turned, task, chunks);
    let decode = VipsTiff {
        file: header.file.clone(),
        ram: budget.ram,
        stored,
        straight,
        tasks,
        width: w,
        height: h,
        seg_h: seg_h as u32,
        piece_w: piece_w as u32,
        across: across as u32,
        tiled: p.tiled(),
        planes,
        spec,
        model,
        jpeg: road,
        unsorted: ifd.unsorted,
        palette_said,
        turn,
        again: Again { ifd: ifd.clone(), page: p.clone(), header: whole_header, budget },
        how: Mutex::new(None),
    };
    let scratch = turned + task * tasks as u128;
    // (`load_again` has them with all of their samples in memory.)
    let again = if matches!(decode.model.colours, Colours::NoPage(_)) { w as u128 * h as u128 * (spp * dt.size + 3) as u128 } else { 0 };
    let small = LevelPlan::new(uw, uh, budget.ram, false).top > 0 || holding() && unpacked_whole(&header, frame, scratch + again, budget).is_err();
    if small && again > 0 {
        return Err(Refused::Later("inks with a channel more, of which little fits into the memory".into()));
    }
    if let Some((way, band_h, scratch)) = small.then(|| rows::Way::of(&decode, task, budget)).flatten() {
        header.band_h = band_h;
        let fill = rows::ByRows::new(decode, way).map_err(Refused::Error)?;
        return Ok((header, Plan::Bands { fill: Box::new(fill), scratch }));
    }
    Ok((header, Plan::Whole { decode: Box::new(decode), scratch }))
}

/// A page that only the whole-TIFF read has (`whole.rs`: planes in tiles, inks or colours
/// with a channel more) and that is too big for the memory: its rows, the same pixels.
/// None: they can't be had so.
pub(super) fn rows_of_whole(src: &FileSource, ifd: &Ifd, p: &Page, header: &Header, budget: Budget) -> Result<Option<(Header, Plan)>, whole::Refused> {
    let (f, bits) = (facts(p), p.bits.unwrap_or(0));
    let Some(dt) = f.dtype else { return Ok(None) };
    let Some(lines) = whole::Lines::of(src, ifd, p, dt, bits)? else { return Ok(None) };
    let planes = if p.planar == 2 && p.spp > 1 { p.spp } else { 1 };
    let jpeg = if matches!(p.compression, 6 | 7) { Some(whole::jpeg_pieces(src, ifd, p, planes, bits, dt)?) } else { None };
    let spec = whole::spec_of(p, dt, bits, planes, jpeg.as_ref())?;
    let (seg_h, piece_w) = if p.tiled() { (p.tilelength, p.tilewidth) } else { (p.rowsperstrip.min(p.height), p.width) };
    let sides = [p.width, p.height, seg_h, piece_w].map(u32::try_from);
    let [Ok(width), Ok(height), Ok(rows), Ok(cols)] = sides else { return Ok(None) };
    let across = width.div_ceil(cols);
    let pieces = height.div_ceil(rows) as u64 * across as u64 * planes;
    let (row, piece) = (spec.coded_len(1, cols as usize) as u64, spec.coded_len(rows as usize, cols as usize) as u64);
    let Ok(stored) = libtiff::counts(ifd, p, pieces, row, piece, src.size) else { return Ok(None) };
    let (spp, turn, planes) = (p.spp as usize, f.turn as u8, planes as usize);
    let mut to = header.clone();
    if !lines.keep_profile() {
        to.icc = None;
    }
    let model = Model { colours: Colours::Whole(Arc::new(lines)), wide: false, spp, alpha: None };
    let straight = Straight::of(&model, &spec, p.tiled(), planes);
    let task = task_memory(&stored, &spec, straight, jpeg.is_some(), (seg_h, p.width, piece_w), spp);
    (to.width, to.height) = upright_size(turn, width, height);
    (to.turn, to.bits, to.streamable) = (turn, if p.photometric == 3 { 8 } else { bits.min(u8::MAX as u64) as u8 }, true);
    to.how = format!("{}{} TIFF", super::depth_words(bits, dt), super::compression_name(p.compression));
    let decode = VipsTiff {
        file: header.file.clone(),
        ram: budget.ram,
        stored,
        straight,
        tasks: 1,
        width,
        height,
        seg_h: rows,
        piece_w: cols,
        across,
        tiled: p.tiled(),
        planes,
        spec,
        model,
        jpeg: jpeg.map(|j| JpegRoad { tables: j.tables, colour: j.colour, bands: j.bands, sampling: None, said: None }),
        unsorted: false,
        palette_said: None,
        turn,
        again: Again { ifd: ifd.clone(), page: p.clone(), header: header.clone(), budget },
        how: Mutex::new(None),
    };
    let Some((way, band_h, scratch)) = rows::Way::of(&decode, task, budget) else { return Ok(None) };
    to.band_h = band_h;
    Ok(Some((to, Plan::Bands { fill: Box::new(rows::ByRows::new(decode, way)?), scratch })))
}

/// InkSet (tag 332) as libtiff has it: 1 (CMYK) when the file says nothing, or
/// something no InkSet is (two values, one past 16 bits).
fn inkset(src: &FileSource, ifd: &Ifd) -> Result<u64, Refused> {
    match ifd.numbers(src, 332) {
        Ok(Numbers::Whole(v)) if v.len() == 1 && v[0] <= u16::MAX as u64 => Ok(v[0]),
        Ok(_) => Ok(1),
        Err(e) => Err(Refused::Error(Error::value(e.to_string()))),
    }
}

/// Where a row of pieces is decoded, so that nothing is copied that need
/// not be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Straight {
    /// Each piece in a buffer, then into the row's samples (tiles, planes
    /// stored apart), then to RGB.
    No,
    /// A strip is the row's samples.
    Samples,
    /// The same of 1-bit grey: they stay eight to a byte (a fax page's are
    /// mostly runs of white).
    Bits,
    /// A strip is the picture's rows: 8-bit RGB as it stands.
    Picture,
}

impl Straight {
    fn of(m: &Model, spec: &Spec, tiled: bool, planes: usize) -> Straight {
        if tiled || planes > 1 {
            Straight::No
        } else if matches!(m.colours, Colours::Three) && m.spp == 3 && spec.dtype.size == 1 {
            Straight::Picture
        } else if matches!(m.colours, Colours::Grey { bits: 1, .. }) && spec.bits == 1 && m.spp == 1 && spec.predictor == 1 && !spec.reverse {
            Straight::Bits
        } else {
            Straight::Samples
        }
    }
}

/// What a task holds of its own (a row of pieces, `seg_h` rows): the row's
/// samples, a piece's, what the codec unpacks a piece into first, and the
/// copy of a stored piece (a JPEG with the page's tables put in, or bits the
/// other way round). libjpeg's own rows are not counted.
fn task_memory(stored: &Counts, spec: &Spec, straight: Straight, jpeg: bool, (seg_h, width, piece_w): (u64, u64, u64), spp: usize) -> u128 {
    let in_parts = in_parts(spec, straight, jpeg, seg_h);
    // (A strip in parts: `PART` bytes of it, or a row.)
    let seg_h = if in_parts { rows_of(spec, width as usize) as u64 } else { seg_h };
    let samples = seg_h as u128 * width as u128 * spp as u128 * spec.dtype.size as u128;
    let piece = seg_h as u128 * piece_w as u128 * spec.spp as u128 * spec.dtype.size as u128;
    let mut held = match straight {
        Straight::No => samples + piece,
        Straight::Samples => samples,
        Straight::Bits => samples / 8 + seg_h as u128,
        Straight::Picture => 0,
    };
    if spec.in_two_steps() && straight != Straight::Bits {
        held += piece;
    }
    held += match spec.codec {
        Codec::Picture(of) => of.memory() as u128,
        _ if in_parts => Stream::memory(spec) as u128,
        _ => 0,
    };
    if jpeg || spec.reverse {
        held += stored.most() as u128;
    }
    held
}

/// Decoded bytes of a strip between two looks at whether to stop.
const PART: usize = 1 << 18;

/// Whether the strips are decoded a part at a time (`stream.rs`).
fn in_parts(spec: &Spec, straight: Straight, jpeg: bool, seg_h: u64) -> bool {
    !jpeg && straight != Straight::No && Stream::takes(spec) && (seg_h > BAND as u64 / 4 || straight == Straight::Bits)
}

/// The rows of a part.
fn rows_of(spec: &Spec, width: usize) -> usize {
    (PART / spec.samples_len(1, width).max(1)).clamp(1, BAND as usize)
}

/// Rows of pieces decoded at once: as many as there is room for beside the
/// frame (`task` bytes each, in the share of memory a whole-file decoder
/// gets), at most a worker each, at least one. A picture held reduced (its
/// frame is not in memory) leaves the share's half for them.
fn tasks_for(budget: Budget, frame: u128, task: u128, chunks: u64) -> usize {
    let share = (budget.ram as f64 * RAM_SHARE) as u128;
    let room = if frame <= share { share - frame } else { share / 2 };
    let fit = room / task.max(1);
    (budget.workers as u128).min(chunks as u128).min(fit).max(1) as usize
}

/// The ppi libvips gives a TIFF: libtiff's XResolution in single
/// precision, per millimetre by the unit (inch, centimetre, or none: as it
/// is), then `_plan_vips`' `round(xres * 25.4, 4)`, kept when over 26
/// (25.4, one a millimetre, is libvips' "not recorded").
fn libvips_ppi(src: &FileSource, ifd: &Ifd) -> Option<f64> {
    let x = match ifd.numbers(src, 282).ok()? {
        Numbers::Absent => 1.0f32,
        n => {
            // A RATIONAL's numerator and denominator (libtiff: 0 when either is).
            let v = n.floats()?;
            let x = match v.as_slice() {
                [num, den, ..] if *den != 0.0 => num / den,
                [_, _, ..] => 0.0,
                [one] => *one,
                [] => return None,
            };
            if !x.is_finite() || x <= 0.0 {
                1.0
            } else {
                x as f32
            }
        }
    };
    let unit = match ifd.numbers(src, 296).ok()? {
        Numbers::Absent => 2.0,
        n => n.floats().and_then(|v| v.first().copied()).unwrap_or(2.0),
    };
    let mm = if unit == 2.0 {
        (x as f64 / 25.4) as f32
    } else if unit == 3.0 {
        (x as f64 / 10.0) as f32
    } else {
        x
    };
    let ppi = round4(mm as f64 * 25.4);
    if ppi > 26.0 {
        sane_ppi(ppi)
    } else {
        None
    }
}

/// What `_load_again` needs to read the file whole.
struct Again {
    ifd: Ifd,
    page: Page,
    header: Header,
    budget: Budget,
}

/// The page read at the load as libvips reads it.
struct VipsTiff {
    file: PathBuf,
    ram: u64,
    stored: Counts,
    straight: Straight,
    /// Rows of pieces decoded at once, at most (`tasks_for`).
    tasks: usize,
    width: u32,
    height: u32,
    seg_h: u32,
    piece_w: u32,
    across: u32,
    tiled: bool,
    planes: usize,
    spec: Spec,
    model: Model,
    jpeg: Option<JpegRoad>,
    unsorted: bool,
    /// libvips' own warning on the colour map.
    palette_said: Option<&'static str>,
    turn: u8,
    again: Again,
    how: Mutex<Option<String>>,
}

/// Why a row of pieces did not decode.
enum Failed {
    /// No memory for it: nothing is said of the file.
    Memory,
    /// libtiff's words.
    Said(String),
}

/// What was warned of while a row of pieces was read.
#[derive(Default)]
struct Said<'a> {
    lines: Vec<String>,
    /// A tile did not decode (libvips tells nobody).
    tile_lost: bool,
    /// How a picture in the file's strips is decoded (`inside.rs`).
    cancel: Option<&'a AtomicI32>,
    workers: usize,
}

/// What was warned of while the pieces were read, as far as
/// `VipsTiff::warning` needs it: a picture can have a warning on each of
/// millions of pieces.
#[derive(Clone, Debug, Default, PartialEq)]
struct Heard {
    /// The first of any kind, and the first that does not count warnings
    /// ("read gave 2 warnings"), with the row of pieces.
    first: Option<(usize, String)>,
    told: Option<(usize, String)>,
    /// One of them was of data lost.
    lost: bool,
}

impl Heard {
    fn add(&mut self, r: usize, said: Said) {
        self.lost |= said.tile_lost;
        for l in said.lines {
            if rare::harmless(&l) {
                continue;
            }
            self.lost |= rare::lost(&l);
            if !l.contains("warnings") && self.told.as_ref().is_none_or(|(at, _)| r < *at) {
                self.told = Some((r, l.clone()));
            }
            if self.first.as_ref().is_none_or(|(at, _)| r < *at) {
                self.first = Some((r, l));
            }
        }
    }
}

impl Whole for VipsTiff {
    fn spreads(&self) -> bool {
        true
    }

    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &Nobody)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        if let Colours::NoPage(why) = &self.model.colours {
            // (25 Dec 2026: Python tells `why` as damage, which it isn't; what is found
            // wrong with the file still is told: GATE1 1.4, 86.)
            let said = self.load_again(out, why)?;
            return Ok(said.or_else(|| self.warning(Heard::default())));
        }
        match self.read(out, cancel, workers, rows)? {
            Ok(heard) => Ok(self.warning(heard)),
            Err(why) => {
                rows.again();
                self.load_again(out, &why)
            }
        }
    }

    fn how(&self) -> Option<String> {
        self.how.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl VipsTiff {
    /// Every row of pieces decoded and brought to 8-bit RGB into `out`
    /// (stored rows), a row of pieces a task. Inner Err: libtiff's words for
    /// the first strip (top to bottom, as libvips reads) that failed. Ok:
    /// what was warned of. `cancel` is looked at before every row of pieces
    /// and, as bringing inks to RGB takes its time, before every row.
    fn read(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Result<Heard, String>, Error> {
        let data = Arc::new(Mapped::open_all(&self.file, self.ram, "TIFF")?);
        let pieces = self.pieces(PieceData::Mapped(data));
        if let Colours::Inks(inks) = &self.model.colours {
            inks.ready(workers, cancel)?;
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let rows_of = |r: usize| (self.seg_h as usize).min(h - r * self.seg_h as usize);
        let chunks = h.div_ceil(self.seg_h as usize);
        let per_plane = chunks * self.across as usize;
        let row_out = w * 3;
        let band = self.seg_h as usize * row_out;
        let work = Mutex::new(out.chunks_mut(band).enumerate());
        let failed: Mutex<Option<(usize, String)>> = Mutex::new(None);
        let heard = Mutex::new(Heard::default());
        let no_memory = AtomicBool::new(false);
        let cancelled = || cancel.load(Ordering::Relaxed) != 0;
        let marks = Done::new(h, self.seg_h as usize, rows);
        let threads = workers.max(1).min(chunks).min(self.tasks);
        // (One picture in one strip is decoded on all of them.)
        let each = if threads == 1 { workers.max(1) } else { 1 };
        let in_parts = in_parts(&self.spec, self.straight, self.jpeg.is_some(), self.seg_h as u64);
        on_threads(threads, || {
            let (mut raw, mut buf, mut scratch) = (Vec::new(), Vec::new(), Vec::new());
            loop {
                let next = work.lock().unwrap_or_else(|p| p.into_inner()).next();
                let Some((r, dst)) = next else { return };
                if no_memory.load(Ordering::Relaxed) || cancelled() {
                    return;
                }
                // Rows past a failure are not needed (libvips stops there).
                if failed.lock().unwrap_or_else(|p| p.into_inner()).as_ref().is_some_and(|f| f.0 < r) {
                    continue;
                }
                let rows = rows_of(r);
                let px = self.model.spp * self.spec.dtype.size;
                let need = rows * w * px;
                let mut said = Said { cancel: Some(cancel), workers: each, ..Said::default() };
                let mut finished = false;
                let done = if in_parts {
                    finished = true;
                    self.strip(&pieces, r, dst, (&mut raw, &mut scratch), &mut said, |n| marks.add(r, n))
                } else if self.straight == Straight::Picture {
                    self.chunk(&pieces, r, per_plane, &mut dst[..need], &mut buf, &mut scratch, &mut said)
                } else if !room(&mut raw, need) {
                    Err(Failed::Memory)
                } else {
                    self.chunk(&pieces, r, per_plane, &mut raw[..need], &mut buf, &mut scratch, &mut said)
                };
                match done {
                    Ok(()) => {
                        if said.tile_lost || !said.lines.is_empty() {
                            heard.lock().unwrap_or_else(|p| p.into_inner()).add(r, said);
                        }
                        if finished {
                            continue;
                        }
                        if self.straight != Straight::Picture {
                            for (y, d) in dst.chunks_exact_mut(row_out).enumerate().take(rows) {
                                if cancelled() {
                                    return;
                                }
                                self.row(&raw[y * w * px..(y + 1) * w * px], d);
                            }
                        }
                        marks.add(r, rows);
                    }
                    Err(Failed::Memory) => no_memory.store(true, Ordering::Relaxed),
                    Err(Failed::Said(words)) => {
                        let mut slot = failed.lock().unwrap_or_else(|p| p.into_inner());
                        if slot.as_ref().is_none_or(|g| r < g.0) {
                            *slot = Some((r, words));
                        }
                    }
                }
            }
        });
        if cancelled() {
            return Err(Error::cancelled());
        }
        if no_memory.into_inner() {
            return Err(Error::memory(messages::NO_MEMORY_TO_READ));
        }
        if let Some((_, words)) = failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
            return Ok(Err(words));
        }
        Ok(Ok(heard.into_inner().unwrap_or_else(|p| p.into_inner())))
    }

    /// Strip `r` a part at a time (`stream.rs`) to `dst`, the picture's rows
    /// in RGB; `rows` hears how many more there are. What `piece` says of a
    /// strip is said of this one.
    fn strip(&self, pieces: &Pieces, r: usize, dst: &mut [u8], (raw, scratch): (&mut Vec<u8>, &mut Vec<u8>), said: &mut Said, rows: impl Fn(usize)) -> Result<(), Failed> {
        let (data, (y, _, height, cols)) = self.strip_data(pieces, r, 0, said)?;
        let (spec, top) = (&self.spec, y as usize);
        let want = spec.coded_len(height, cols);
        let libtiff = |e: String| self.failed(&e, r);
        let mut stream = Stream::new(spec, data, height, cols).map_err(libtiff)?;
        let (most, row, row_out) = (rows_of(spec, cols), spec.samples_len(1, cols), cols * 3);
        let bits = self.straight == Straight::Bits;
        let mut got = 0;
        for y in (0..height).step_by(most) {
            if said.cancel.is_some_and(|c| c.load(Ordering::Relaxed) != 0) {
                return Ok(()); // (`read` sees it too)
            }
            let n = most.min(height - y);
            let out = &mut dst[y * row_out..(y + n) * row_out];
            let (coded, samples) = (spec.coded_len(n, cols), n * row);
            if bits {
                if !room(raw, coded) {
                    return Err(Failed::Memory);
                }
                let made = stream.read(&mut raw[..coded]).map_err(libtiff)?;
                got += made;
                raw[made..coded].fill(0);
                self.bits(&raw[..coded], out, cols);
            } else {
                let picture = self.straight == Straight::Picture;
                if (!picture && !room(raw, samples)) || (spec.in_two_steps() && !room(scratch, samples)) {
                    return Err(Failed::Memory);
                }
                let into = if picture { &mut *out } else { &mut raw[..samples] };
                got += self.part(&mut stream, n, cols, into, scratch).map_err(libtiff)?;
                if !picture {
                    raw[..samples].chunks_exact(row).zip(out.chunks_exact_mut(row_out)).for_each(|(s, d)| self.row(s, d));
                }
            }
            rows(n);
        }
        let warned = stream.end().map_err(libtiff)?;
        self.heard(warned, got, want, top, said).map_err(Failed::Said)
    }

    /// The strip `r` of a plane in the file, and its `Pieces::shape`.
    fn strip_data<'a>(&self, pieces: &'a Pieces, r: usize, plane: usize, said: &mut Said) -> Result<(&'a [u8], (u32, u32, usize, usize)), Failed> {
        let words = |words: String| self.failed(&words, r);
        let shape @ (y, _, height, cols) = pieces.shape(r);
        let before = if plane > 0 { Some(y) } else { (y > 0).then(|| y.saturating_sub(self.seg_h)) };
        let i = plane * self.height.div_ceil(self.seg_h) as usize + r;
        let (at, count) = self.stored.piece(i, before, &mut said.lines).map_err(Failed::Said)?;
        let file = match &pieces.data {
            PieceData::Mapped(m) | PieceData::Released(m) => &m[..],
            PieceData::Reads(_) => return Err(words("the file is not mapped".into())),
        };
        let Some(mut data) = file.get(at as usize..(at + count) as usize) else { return Err(words("the file has changed".into())) };
        if self.spec.codec == Codec::None {
            let want = self.spec.coded_len(height, cols);
            libtiff::dump_mode(y as usize, data.len() as u64, want as u64).map_err(Failed::Said)?;
            data = &data[..want];
        }
        Ok((data, shape))
    }

    /// The next `n` rows of a strip into `into`, zeros where there are none left: how
    /// many bytes there were.
    fn part(&self, stream: &mut Stream, n: usize, cols: usize, into: &mut [u8], scratch: &mut [u8]) -> Result<usize, String> {
        let spec = &self.spec;
        let two = spec.in_two_steps();
        let (coded, len) = (spec.coded_len(n, cols), into.len());
        let to = if two { &mut scratch[..] } else { &mut *into };
        let made = stream.read(&mut to[..coded])?;
        to[made..len].fill(0);
        spec.finish(made, n, cols, scratch, into);
        Ok(made)
    }

    /// Why the strips `r` can't be read, by the codec's word for it.
    fn failed(&self, said: &str, r: usize) -> Failed {
        match said {
            tiff_jpeg::NO_ROOM => Failed::Memory,
            _ => Failed::Said(libtiff_words(self.spec.codec, said, r * self.seg_h as usize)),
        }
    }

    /// The pieces, in `data`. (`self.stored` says where they are.)
    fn pieces(&self, data: PieceData) -> Pieces {
        Pieces {
            data,
            offsets: Vec::new(),
            counts: Vec::new(),
            width: self.width,
            height: self.height,
            seg_h: self.seg_h,
            piece_w: self.piece_w,
            across: self.across,
            tiled: self.tiled,
            spec: self.spec,
            told: Told::default(),
        }
    }

    /// `rows` rows of a piece `cols` wide, in `buf`, to where they belong among the
    /// samples of the picture's rows, `raw`: from column `x` on.
    fn put(&self, plane: usize, x: usize, (rows, cols): (usize, usize), buf: &[u8], raw: &mut [u8]) {
        let (w, spp, pspp, size) = (self.width as usize, self.model.spp, self.spec.spp, self.spec.dtype.size);
        let cc = cols.min(w.saturating_sub(x));
        for row in 0..rows {
            let src = &buf[row * cols * pspp * size..];
            let dst = &mut raw[row * w * spp * size..(row + 1) * w * spp * size];
            if pspp == spp {
                let at = x * spp * size;
                dst[at..at + cc * spp * size].copy_from_slice(&src[..cc * spp * size]);
            } else {
                for c in 0..cc {
                    let at = ((x + c) * spp + plane) * size;
                    dst[at..at + size].copy_from_slice(&src[c * size..(c + 1) * size]);
                }
            }
        }
    }

    /// What a decoded piece from row `row` on comes to: its warning, and
    /// whether it is short of rows. Of a fax page what is damaged is no
    /// error: the other rows are shown, and its reader is told.
    fn heard(&self, warned: Option<String>, got: usize, want: usize, row: usize, said: &mut Said) -> Result<(), String> {
        let fax = matches!(self.spec.codec, Codec::Fax(_));
        if got < want {
            if !self.tiled && !fax {
                return Err(short_words(self.spec.codec, row, want - got));
            }
            said.tile_lost = true;
        }
        if fax {
            said.tile_lost |= warned.is_some();
        } else {
            said.lines.extend(warned);
        }
        Ok(())
    }

    /// 1-bit samples, eight to a byte, to 8-bit RGB.
    fn bits(&self, src: &[u8], dst: &mut [u8], cols: usize) {
        let turned = matches!(self.model.colours, Colours::Grey { invert: true, .. });
        for (src, dst) in src.chunks_exact(cols.div_ceil(8)).zip(dst.chunks_exact_mut(cols * 3)) {
            samples::bits(src, dst, turned);
        }
    }

    /// Row of pieces `r` (every plane, every tile across) into `raw`, the
    /// picture's rows there as samples; what is warned of on the way into
    /// `said`.
    #[allow(clippy::too_many_arguments)]
    fn chunk(
        &self,
        pieces: &Pieces,
        r: usize,
        per_plane: usize,
        raw: &mut [u8],
        buf: &mut Vec<u8>,
        scratch: &mut Vec<u8>,
        said: &mut Said,
    ) -> Result<(), Failed> {
        let h = self.height as usize;
        let size = self.spec.dtype.size;
        let pspp = self.spec.spp;
        for plane in 0..self.planes {
            for tx in 0..self.across as usize {
                let j = r * self.across as usize + tx;
                let i = plane * per_plane + j;
                let shape = pieces.shape(j);
                let (y, x, rows, cols) = shape;
                let n = rows * cols * pspp * size;
                if self.straight != Straight::No {
                    // The strip's samples are the row's.
                    self.piece(pieces, i, shape, plane, &mut raw[..n], scratch, said)?;
                    continue;
                }
                if said.cancel.is_some_and(|c| c.load(Ordering::Relaxed) != 0) {
                    return Ok(()); // (Who asked for the rows sees it too.)
                }
                if !room(buf, n) {
                    return Err(Failed::Memory);
                }
                let buf = &mut buf[..n];
                self.piece(pieces, i, shape, plane, buf, scratch, said)?;
                // Into the chunk's rows (as `whole::piece_into`).
                self.put(plane, x as usize, (rows.min(h - y as usize), cols), buf, raw);
            }
        }
        Ok(())
    }

    /// Piece `i` (its top row, its left column, its rows and columns)
    /// decoded into `buf`. A tile that fails is no error unless it is a JPEG
    /// (the module's notes): zeros.
    #[allow(clippy::too_many_arguments)]
    fn piece(
        &self,
        pieces: &Pieces,
        i: usize,
        (y, x, rows, cols): (u32, u32, usize, usize),
        plane: usize,
        buf: &mut [u8],
        scratch: &mut Vec<u8>,
        said: &mut Said,
    ) -> Result<(), Failed> {
        let words = |words: String| if words == tiff_jpeg::NO_ROOM { Failed::Memory } else { Failed::Said(words) };
        // Where libtiff stands: at the strip before's first row.
        let before = if plane > 0 { Some(y) } else { (y > 0).then(|| y.saturating_sub(self.seg_h)) };
        let (at, count) = match self.stored.piece(i, before, &mut said.lines) {
            Ok(place) => place,
            // (Left out, as GDAL does it: black.)
            Err(_) if matches!(self.model.colours, Colours::Whole(_)) && self.stored.left_out(i) => {
                buf.fill(0);
                return Ok(());
            }
            Err(_) if self.tiled && self.jpeg.is_some() => return Err(words("unable to fetch from region".into())),
            Err(_) if self.tiled => {
                // `TIFFReadTile` clears the buffer.
                buf.fill(0);
                return Ok(());
            }
            Err(e) => return Err(words(e)),
        };
        let file = match &pieces.data {
            PieceData::Mapped(m) | PieceData::Released(m) => &m[..],
            PieceData::Reads(_) => return Err(words("the file is not mapped".into())),
        };
        // (`piece` has it within the file.)
        let Some(data) = file.get(at as usize..(at + count) as usize) else { return Err(words("the file has changed".into())) };
        match self.unpacked(data, (y, rows, cols), buf, scratch, said).map_err(words) {
            Err(Failed::Said(_)) if self.tiled && self.jpeg.is_some() => Err(words(format!("decompress error tile {x} x {y}"))),
            Err(Failed::Said(_)) if self.tiled => {
                buf.fill(0);
                said.tile_lost = true;
                Ok(())
            }
            done => done,
        }
    }

    /// `piece`'s decoding. Err: libtiff's words.
    fn unpacked(&self, data: &[u8], (y, rows, cols): (u32, usize, usize), buf: &mut [u8], scratch: &mut Vec<u8>, said: &mut Said) -> Result<(), String> {
        let row = y as usize;
        if let Some(road) = &self.jpeg {
            let last = !self.tiled && row + rows >= self.height as usize;
            // (libvips' own reader of JPEG tiles does not look at the sampling.)
            let fit = Fit::Libtiff { last, sampling: road.sampling.filter(|_| !self.tiled) };
            let heard = tiff_jpeg::turbo_piece(data, road.tables.as_deref(), road.bands, road.colour, fit, rows, cols, scratch, buf)?;
            said.lines.extend(heard);
            return Ok(());
        }
        let codec = self.spec.codec;
        let want = self.spec.coded_len(rows, cols);
        let data = if codec == Codec::None {
            // `DumpModeDecode`: no more than the byte count, however much lies there.
            match libtiff::dump_mode(row, data.len() as u64, want as u64) {
                Ok(()) => &data[..want],
                Err(_) if self.tiled => data,
                Err(words) => return Err(words),
            }
        } else {
            data
        };
        let mut warn = None;
        let idle = AtomicI32::new(0);
        let (cancel, workers) = (said.cancel.unwrap_or(&idle), said.workers.max(1));
        let spec = &self.spec;
        let decoded = spec.decode_by(data, rows, cols, scratch, buf, |data, out| spec.codec_decode(data, (rows, cols), out, &mut warn, cancel, workers));
        let (got, want) = decoded.map_err(|e| if e == tiff_jpeg::NO_ROOM { e } else { libtiff_words(codec, &e, row) })?;
        self.heard(warn, got, want, row, said)
    }

    /// `row`, of samples that nobody needs afterwards.
    fn line(&self, src: &mut [u8], dst: &mut [u8]) {
        match &self.model.colours {
            Colours::Whole(lines) => lines.row(src, dst),
            _ => self.row(src, dst),
        }
    }

    /// One row of decoded samples to 8-bit RGB.
    fn row(&self, src: &[u8], dst: &mut [u8]) {
        let dt = self.spec.dtype;
        match &self.model.colours {
            Colours::Inks(inks) if dt == Dtype::U8 => inks.rgb8(src, false, dst),
            Colours::Inks(inks) if dt == Dtype::U16 => inks.rgb16(src, dst),
            Colours::Inks(inks) => {
                // (What is not 16-bit is cut to 8 bits before the inks are
                // looked up, as libvips' pixels show.)
                const PART: usize = 256;
                let mut cut = [0u8; PART * 4];
                for (s, d) in src.chunks(PART * 4 * dt.size).zip(dst.chunks_mut(PART * 3)) {
                    for (s, c) in s.chunks_exact(dt.size).zip(&mut cut) {
                        *c = uchar(dt, s);
                    }
                    inks.rgb8(&cut[..d.len() / 3 * 4], false, d);
                }
            }
            Colours::Multiband => multiband(dt, self.model.spp, src, dst),
            Colours::Lab(lab) => lab.flat(src, dst),
            _ => to_rgb(&self.model, dt.size, src, dst),
        }
    }
}

/// A sample as an 8-bit one, as libvips gives it: cut to 0 to 255, then
/// towards zero; 0 for what is not a number. Two oddities its pixels show are
/// kept: 32-bit unsigned numbers from 2^31 on give 0, and a 16-bit float that
/// is not a number counts as an infinity of its sign.
fn uchar(dt: Dtype, s: &[u8]) -> u8 {
    match (dt.num, dt.size) {
        (Num::U, 1) => s[0],
        (Num::U, 4) => i32::from_le_bytes([s[0], s[1], s[2], s[3]]).clamp(0, 255) as u8,
        (Num::F, 2) if s[1] & 0x7C == 0x7C => if s[1] < 0x80 { 255 } else { 0 },
        _ => samples::value(dt, s) as u8,
    }
}

/// `_to_srgb8` on libvips' "multiband" image of `spp` samples a pixel:
/// `colourspace` takes up to four 16-bit unsigned ones for grey or RGB
/// (`>> 8`), and leaves the rest or fails, which Python passes over; then
/// the cast, and the first three bands or the first one three times.
fn multiband(dt: Dtype, spp: usize, src: &[u8], dst: &mut [u8]) {
    let one = |s: &[u8]| if dt == Dtype::U16 && spp <= 4 { s[1] } else { uchar(dt, s) };
    for (px, d) in src.chunks_exact(spp * dt.size).zip(dst.chunks_exact_mut(3)) {
        if spp < 3 {
            d.fill(one(px));
        } else {
            for (s, d) in px.chunks_exact(dt.size).zip(d) {
                *d = one(s);
            }
        }
    }
}

/// Decoded samples (`size` bytes each, machine order) to 8-bit RGB: libvips'
/// image of them, then `_to_srgb8`.
fn to_rgb(m: &Model, size: usize, src: &[u8], dst: &mut [u8]) {
    let max = m.max();
    let sample = |px: &[u8], k: usize| -> u64 {
        if size == 2 {
            u16::from_le_bytes([px[2 * k], px[2 * k + 1]]) as u64
        } else {
            px[k] as u64
        }
    };
    let nb = m.bands();
    for (px, d) in src.chunks_exact(m.spp * size).zip(dst.chunks_exact_mut(3)) {
        let mut c = [0u64; 3];
        match &m.colours {
            Colours::Grey { bits, invert } => {
                let top = (1u64 << bits) - 1;
                let mut v = sample(px, 0).min(top);
                if *invert {
                    v = top - v;
                }
                c[0] = if *bits < 8 { v * 255 / top } else { v };
            }
            Colours::Three => {
                for (k, ck) in c.iter_mut().enumerate() {
                    *ck = sample(px, k);
                }
            }
            // (`line`, `row` and `decode` have these.)
            Colours::Inks(_) | Colours::Multiband | Colours::NoPage(_) | Colours::Lab(_) | Colours::Whole(_) => {}
            Colours::Palette { table, n, .. } => {
                let at = (sample(px, 0) as usize).min(n - 1);
                for (k, ck) in c.iter_mut().enumerate() {
                    *ck = table[k * n + at] as u64;
                }
            }
        }
        if let Some((ai, assoc)) = m.alpha {
            let a = sample(px, ai);
            for ck in c.iter_mut().take(nb) {
                if assoc {
                    // (In single precision and cut, as libvips' pixels show.)
                    *ck = if a == 0 { 0 } else { ((*ck as f32 * (max as f32 / a as f32)) as u64).min(max) };
                }
                *ck = (*ck * a + max * (max - a)) / max;
            }
        }
        if m.wide {
            for ck in c.iter_mut().take(nb) {
                *ck >>= 8;
            }
        }
        if nb == 1 {
            d.fill(c[0] as u8);
        } else {
            d.copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8]);
        }
    }
}

impl VipsTiff {
    /// `_load_vips`' warning: libtiff's on the tags' order and on the byte
    /// counts and libvips' on the palette (heard when the load opens the
    /// file), then those on the pieces.
    fn warning(&self, heard: Heard) -> Option<String> {
        if heard.lost {
            return Some(messages::DAMAGED_PART.to_string());
        }
        let mut said: Vec<String> = Vec::new();
        if self.unsorted {
            said.push(TAGS_UNSORTED.to_string());
        }
        said.extend(self.stored.few.map(str::to_string));
        said.extend(self.stored.said.map(str::to_string));
        said.extend(self.jpeg.as_ref().and_then(|j| j.said.clone()));
        said.extend(self.palette_said.map(str::to_string));
        if let Colours::Inks(inks) = &self.model.colours {
            said.extend(inks.said().map(str::to_string)); // (heard as the picture is brought to sRGB)
        }
        said.extend(heard.told.or(heard.first).map(|(_, l)| l));
        if said.is_empty() {
            return None;
        }
        Some(in_words(said.iter().find(|l| !l.contains("warnings")).unwrap_or(&said[0])))
    }

    /// `_load_again(why)` for a TIFF: the whole-TIFF read's picture in place
    /// of libvips', or `_damaged(why)`.
    fn load_again(&self, out: &mut [u8], why: &str) -> Result<Option<String>, Error> {
        let a = &self.again;
        // Python asks for the free memory afresh here.
        let budget = Budget { ram: a.budget.ram.min(available_ram()), ..a.budget };
        let file = File::open(&self.file).map_err(|e| open_failed(&e, &self.file))?;
        let size = file.metadata().map_err(|e| open_failed(&e, &self.file))?.len();
        let src = FileSource { file, size };
        let (other, plan) = match whole::plan_whole(&src, &a.ifd, &a.page, &a.header, budget) {
            Ok(planned) => planned,
            // (Not the file's fault.)
            Err(whole::Refused::Error(e)) if matches!(e.kind, ErrorKind::Memory | ErrorKind::TooBig) => return Err(e),
            // `_plan_whole_tiff` raises: libvips' words.
            Err(_) => return Err(rare::vips_damaged(why)),
        };
        let (sw, sh) = (self.width, self.height);
        let (uw, uh) = upright_size(self.turn, sw, sh);
        if (other.width, other.height) != (uw, uh) {
            return Err(rare::vips_damaged(why));
        }
        let Plan::Whole { decode, .. } = plan else { return Err(rare::vips_damaged(why)) };
        let warning = if self.turn == 1 {
            // Upright already: straight into the frame (3.4, memory).
            decode.decode(out, &AtomicI32::new(0), 1).map_err(|_| rare::vips_damaged(why))?
        } else {
            let mut pic = Vec::new();
            if !room(&mut pic, uw as usize * uh as usize * 3) {
                return Err(Error::memory(messages::NO_MEMORY_TO_READ));
            }
            let warning = decode.decode(&mut pic, &AtomicI32::new(0), 1).map_err(|_| rare::vips_damaged(why))?;
            // The store turns what is decoded here upright: each pixel goes
            // where that turn takes it from (the whole read's is upright).
            for y in 0..sh {
                for x in 0..sw {
                    let (uy, ux) = upright_at(self.turn, y, x, sw, sh);
                    let s = ((uy * uw + ux) * 3) as usize;
                    let d = ((y * sw + x) * 3) as usize;
                    out[d..d + 3].copy_from_slice(&pic[s..s + 3]);
                }
            }
            warning
        };
        *self.how.lock().unwrap_or_else(|p| p.into_inner()) = Some(other.how.clone());
        let said = rare::vips_words(why);
        if warning.is_some() {
            return Ok(warning);
        }
        if rare::not_damage(&said) || matches!(self.model.colours, Colours::NoPage(_)) {
            return Ok(None);
        }
        Ok(Some(if !said.is_empty() && !rare::lost(&said) { messages::damaged_read(&said) } else { messages::DAMAGED_PART.to_string() }))
    }
}


/// The note on a picture that was read all the same, after libvips' line.
pub(super) fn in_words(line: &str) -> String {
    let line = rare::vips_words(line);
    if line.is_empty() { messages::DAMAGED_PART.to_string() } else { messages::damaged_read(&line) }
}

/// At least `n` bytes in `v`; false: no memory for them.
fn room(v: &mut Vec<u8>, n: usize) -> bool {
    if v.len() < n {
        if v.try_reserve_exact(n - v.len()).is_err() {
            return false;
        }
        v.resize(n, 0);
    }
    true
}

/// libtiff's warning for tags out of order (`TIFFReadDirectoryCheckOrder`).
pub const TAGS_UNSORTED: &str = "Invalid TIFF directory; tags are not sorted in ascending order";

/// libvips' warning on a colour map of 8 bits or fewer whose entries are
/// all under 256 (it takes them as 8-bit values).
pub const EIGHT_BIT_PALETTE: &str = "assuming 8-bit palette";

/// libtiff's words for a codec that failed on a strip starting at `row`
/// (checked against libvips 8.18: LZW on strips of 0xFF bytes and on the
/// damage of `bench`-style probes, 2026-12-21; deflate on crafted strips,
/// `strips::libtiff_inflate`; PackBits fails only short, `short_words`).
fn libtiff_words(codec: Codec, said: &str, row: usize) -> String {
    match codec {
        Codec::Lzw => "Using code not yet in table".to_string(),
        Codec::Deflate if said.starts_with(super::strips::LIBTIFF_ZLIB.trim_end()) => said.to_string(),
        Codec::Deflate => format!("Decoding error at scanline {row}, {said}"),
        Codec::PackBits => format!("Not enough data for scanline {row}"),
        _ => said.to_string(),
    }
}

/// libtiff's words for a strip that decoded `short` bytes short.
fn short_words(codec: Codec, row: usize, short: usize) -> String {
    match codec {
        Codec::PackBits => format!("Not enough data for scanline {row}"),
        _ => format!("Not enough data at scanline {row} (short {short} bytes)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(colours: Colours, wide: bool, spp: usize, alpha: Option<(usize, bool)>) -> Model {
        Model { colours, wide, spp, alpha }
    }

    fn one(m: &Model, size: usize, px: &[u8]) -> [u8; 3] {
        let mut d = [0u8; 3];
        to_rgb(m, size, px, &mut d);
        d
    }

    #[test]
    fn to_srgb8_as_libvips() {
        // Associated alpha: libvips' unpremultiply in single precision, cut
        // towards zero (checked against libvips 8.18 on all 65,536 pairs),
        // then the flatten on white.
        let m = model(Colours::Three, false, 4, Some((3, true)));
        // c 100, a 200: trunc(100 * 1.275) = 127; (127 * 200 + 255 * 55) / 255 = 154.
        assert_eq!(one(&m, 1, &[100, 100, 100, 200]), [154; 3]);
        assert_eq!(one(&m, 1, &[9, 0, 255, 0]), [255; 3]);
        // Unassociated: the flatten alone.
        let m = model(Colours::Three, false, 4, Some((3, false)));
        // (100 * 200 + 255 * 55) / 255 = 133; 255 * 55 / 255 = 55.
        assert_eq!(one(&m, 1, &[100, 0, 255, 200]), [133, 55, 255]);
        // 16-bit: flatten on 65,535, then the top byte.
        let m = model(Colours::Three, true, 4, Some((3, false)));
        let px: Vec<u8> = [40000u16, 1, 65535, 30000].iter().flat_map(|v| v.to_le_bytes()).collect();
        let c0 = (40000u64 * 30000 + 65535 * 35535) / 65535;
        let c1 = (30000u64 + 65535 * 35535) / 65535;
        assert_eq!(one(&m, 2, &px), [(c0 >> 8) as u8, (c1 >> 8) as u8, 255]);
        // Grey below 8 bits: v * 255 / top; MinIsWhite turned over.
        assert_eq!(one(&model(Colours::Grey { bits: 4, invert: false }, false, 1, None), 1, &[5]), [85; 3]);
        assert_eq!(one(&model(Colours::Grey { bits: 1, invert: true }, false, 1, None), 1, &[1]), [0; 3]);
        assert_eq!(one(&model(Colours::Grey { bits: 16, invert: true }, true, 1, None), 2, &[0x34, 0x12]), [0xED; 3]);
        // A palette's entries, as libvips scaled them.
        let p = model(Colours::Palette { table: vec![1, 2, 3, 4, 5, 6], n: 2, mono: false }, false, 1, None);
        assert_eq!(one(&p, 1, &[1]), [2, 4, 6]);
        assert_eq!(p.bands(), 3);
    }
}
