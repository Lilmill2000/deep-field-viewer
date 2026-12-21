//! The JPEG kinds the main path does not take (PHASE5_DESIGN 4.8, P5-7):
//! 12- and 16-bit samples, lossless (SOF3), arithmetic coding (SOF9 to
//! SOF11), and whatever libjpeg refuses at the header (hierarchical SOF5-7
//! and SOF13-15, a damaged header). They are read as Python reads them,
//! with libjpeg-turbo 3.1.0 (`turbo.rs`) standing in for each of Python's
//! readers, all of which are libjpeg-turbo:
//!
//! 1. **libvips' header** (`_plan_vips`, imaging.py:1227-1272): libjpeg's
//!    `jpeg_read_header`; libvips takes 8, 12 and 16 bits a sample and
//!    refuses any other precision with libjpeg's words ("Unsupported JPEG
//!    data precision 10", probed with pyvips 2026-12-21 on lossless files
//!    of 2 to 16 bits). The turn, profile and resolution are the header
//!    walk's (`segments.rs`), as on the main path.
//! 2. **libvips' decode** (`_load_vips`): its libjpeg has no arithmetic
//!    decoder ("Sorry, arithmetic coding is not implemented") and reads 8
//!    bits a sample only ("Unsupported JPEG data precision 12"). What it
//!    reads (an 8-bit lossless file) is libjpeg's RGB or grey, with Python's
//!    warning rules on libjpeg's first warning. Where it fails,
//!    `_load_again` (imaging.py:1661-1715): the array readers (below) read
//!    the file whole; their picture is put in place *as they give it*, when
//!    its size is the store's (upright) size, else the damaged-file error
//!    with libvips' words. So a 12-bit file stored turned 2 to 4 is shown
//!    unturned, and one turned 5 to 8 and not square is refused, as in
//!    Python. The warning: the array reader's, else `DAMAGED_READ` with
//!    libvips' words unless they say "unsupported" (12- and 16-bit files
//!    get none; arithmetic-coded ones are "slightly damaged (Sorry,
//!    arithmetic coding is not implemented)", Python's words).
//! 3. **The array readers** (`formats.decode`, `READERS["jpeg"]`: Pillow,
//!    then imagecodecs), at open when libvips' header refused the file:
//!    - Pillow opens 8-bit files of 1, 3 or 4 components only ("cannot
//!      identify image file '...'"), and feeds libjpeg the file 64 KiB at a
//!      time (`ImageFile.MAXBLOCK`); libjpeg's arithmetic decoder can't
//!      wait for more, so an arithmetic-coded scan that runs past the bytes
//!      handed over so far, or past the end of the file, fails ("broken
//!      data stream when reading image file"): Python reads arithmetic-coded
//!      files of up to about 64 KiB only (`pillow_starves`, probed).
//!    - imagecodecs (`_codec_jpeg`, formats.py:746-764): its header read
//!      (`jpeg_info`, libjpeg's words), the room check, then only files
//!      whose first frame header says more than 8 bits; grey or RGB, brought
//!      to 8 bits by `to_rgb8` with that depth; `INCOMPLETE` when no end
//!      marker follows the frame header.
//!
//! Pillow turns its picture upright by its own reading of the EXIF
//! orientation (`formats.py:1174`; `pillow_turn`), imagecodecs does not.
//!
//! Two components (a colour space libjpeg has no name for): libvips gives
//! the components as they are and Python shows the first; read here
//! (`first_component`) when libvips decodes the file and the first
//! component is at full size.
//!
//! What is not read here: CMYK and YCCK files that need the colour table
//! road (P5-7 step 1, waiting on reference D2), and two-component files
//! whose first component is subsampled: left for later.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use crate::budget::Budget;
use crate::error::Error;
use crate::jpeg::segments::JpegHeader;
use crate::jpeg::turbo::{Facts, Layout, Turbo};
use crate::mapped::Mapped;
use crate::messages;
use crate::sink::{upright_at, upright_size};
use crate::small::{self, pil, Refused};
use crate::sniff::Kind;
use crate::store::{Header, Plan, Whole};
use crate::text::py_strip;
use crate::{BAND, RAM_SHARE};

/// Python's names for the readers (the native `how` keeps them until P5-9).
pub const VIPS: &str = "JPEG via libvips";
pub const PILLOW: &str = "JPEG via Pillow";
pub const CODECS: &str = "JPEG via imagecodecs";

/// libjpeg's JERR_ARITH_NOTIMPL, as libvips' libjpeg (built without an
/// arithmetic decoder) says it.
pub const ARITH_NOT_BUILT: &str = "Sorry, arithmetic coding is not implemented";

/// Pillow's words when libjpeg gives up (`IMAGING_CODEC_BROKEN`).
pub const PILLOW_BROKEN: &str = "broken data stream when reading image file";

/// Pillow's words for a segment the file ends inside (`ImageFile._safe_read`).
pub const PILLOW_TRUNCATED: &str = "Truncated File Read";

/// Pillow's words when it opened a JPEG whose markers end before a scan
/// (`ImageFile.load` with no tile).
pub const PILLOW_NO_TILE: &str = "cannot load this image";

/// What libvips says when its source runs out (`source_fill_input_buffer`):
/// a strict open (`fail_on="error"`) stops on it (probed with pyvips 8.18,
/// 2026-12-21: a JPEG cut in its headers gives these words strict, and
/// libjpeg's own error when not).
pub const VIPS_RAN_OUT: &str = "premature end of JPEG image";

/// imagecodecs' words for a deep JPEG of other than 1 or 3 channels
/// (`_codec_jpeg`).
pub const CODEC_CHANNELS: &str = "only grey and RGB JPEGs of this depth are read";

/// What Pillow hands libjpeg at a time (`ImageFile.MAXBLOCK`).
const PILLOW_BLOCK: usize = 65536;

/// TurboJPEG's own refusal of a colour space it has no name for.
const NO_COLOUR_SPACE: &str = "Could not determine colorspace of JPEG image";

/// `_slurp`'s floor (formats.py:476-485).
const SLURP_FLOOR: f64 = (1u64 << 28) as f64;

fn later(why: impl Into<String>) -> Error {
    Error::unreadable(messages::unreadable_kind(Kind::Jpeg.display_name()), [format!("dfv_engine: {}", why.into())]).fallback()
}

/// Whether a frame is one the main path leaves to this reader: not
/// baseline, extended or progressive Huffman, not 8 bits a sample, or of
/// two components. (CMYK at 8 bits stays the main path's to refuse.)
pub(crate) fn takes(sof: u8, precision: u8, bands: u8) -> bool {
    !matches!(sof, 0xC0..=0xC2) || precision != 8 || bands == 2
}

/// Arithmetic-coded frames.
fn arithmetic(sof: u8) -> bool {
    matches!(sof, 0xC9..=0xCB | 0xCD..=0xCF)
}

/// The headers as libvips' libjpeg reads them: built without arithmetic
/// coding, it skips a DAC segment (the conditioning tables) as it skips an
/// APPn one, where libjpeg-turbo here reads it ("Bogus DAC index"; probed
/// with pyvips on arithmetic-coded files cut in that segment). Each DAC
/// marker before the first scan becomes APP15's, which libvips skips too.
fn vips_view(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let mut dac = Vec::new();
    let mut at = 2;
    while data.get(at) == Some(&0xFF) {
        while data.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        let Some(&marker) = data.get(at + 1) else { break };
        match marker {
            0x01 | 0xD0..=0xD8 => {
                at += 2;
                continue;
            }
            0xD9 | 0xDA => break,
            0xCC => dac.push(at + 1),
            _ => {}
        }
        let Some(len) = data.get(at + 2..at + 4).map(|b| (b[0] as usize) << 8 | b[1] as usize) else { break };
        at += 2 + len.max(2);
    }
    if dac.is_empty() {
        return std::borrow::Cow::Borrowed(data);
    }
    let mut copy = data.to_vec();
    for i in dac {
        copy[i] = 0xEF;
    }
    std::borrow::Cow::Owned(copy)
}

/// libvips' header read: libjpeg's facts, or its words.
fn vips_header(data: &[u8]) -> Result<Facts, String> {
    let mut t = Turbo::new()?;
    let f = match t.header(&vips_view(data)) {
        Ok(f) => f,
        Err(words) if words.ends_with(NO_COLOUR_SPACE) => t.facts(),
        Err(words) => return Err(words),
    };
    if f.width == 0 || f.height == 0 {
        return Err("JPEG datastream contains no image".into());
    }
    if !matches!(f.precision, 8 | 12 | 16) {
        return Err(format!("Unsupported JPEG data precision {}", f.precision));
    }
    Ok(f)
}

/// libvips' words for headers whose source ran out, read without failing on
/// damage (`fail_on="none"`, the open Python tries last): libjpeg's, unless
/// libvips' count of libjpeg's warnings got to 100 first, which it treats
/// as an error with the words of that warning. Each time the source is
/// asked for bytes past the end is one ("premature end of JPEG image"), and
/// it hands over a made-up end marker (`FF D9`, two bytes). Only a segment
/// libjpeg copies byte by byte for libvips can take that many: the markers
/// libvips keeps (APP1, APP2, APP13); one it skips is skipped in one go.
/// Probed with pyvips 8.18 on segments cut 143 to 65,497 bytes short: 195
/// short ends on the extra-bytes warning, 196 on libjpeg's words, 197 and
/// more on libvips' (2026-12-21).
fn vips_lax_words(data: &[u8], libjpeg: String) -> String {
    let Some(at) = cut_in_kept_segment(data) else { return libjpeg };
    // The bytes as libjpeg is given them: the file's, then FF D9 again and again.
    let byte = |p: usize| data.get(p).copied().unwrap_or(if (p - data.len()) % 2 == 0 { 0xFF } else { 0xD9 });
    let length = (byte(at) as usize) << 8 | byte(at + 1) as usize;
    let end = at + 2 + length.saturating_sub(2);
    let Some(past) = end.checked_sub(data.len()).filter(|&n| n > 0) else { return libjpeg };
    // The made-up pairs read by the segment's end; then the next marker:
    // one more pair, after the odd D9 left over (an extra byte: a warning).
    let fills = past.div_ceil(2);
    if fills + 1 >= 100 {
        return VIPS_RAN_OUT.to_string();
    }
    if past % 2 == 1 && fills + 2 == 100 {
        return "Corrupt JPEG data: 1 extraneous bytes before marker 0xd9".to_string();
    }
    libjpeg
}

/// Where the length of the segment the file ends in starts, when that is a
/// segment libvips keeps (APP1, APP2, APP13) and the headers before it are
/// clean (libjpeg's walk: fill bytes before a marker, no length for SOI,
/// RSTn and TEM).
fn cut_in_kept_segment(data: &[u8]) -> Option<usize> {
    let mut at = 2;
    loop {
        if data.get(at) != Some(&0xFF) {
            return None;
        }
        while data.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        let marker = *data.get(at + 1)?;
        at += 2;
        match marker {
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 => return None,
            _ => {}
        }
        let kept = matches!(marker, 0xE1 | 0xE2 | 0xED);
        let Some(len) = data.get(at..at + 2).map(|b| (b[0] as usize) << 8 | b[1] as usize) else {
            return kept.then_some(at);
        };
        if at + len > data.len() {
            return kept.then_some(at);
        }
        if marker == 0xDA || len < 2 {
            return None;
        }
        at += len;
    }
}

/// Components of a frame as libjpeg sees them, from TurboJPEG's colour space.
fn layout_of(colorspace: i32, bands: u8) -> Option<Layout> {
    use turbojpeg_sys as tj;
    match colorspace {
        c if c == tj::TJCS_TJCS_GRAY as i32 => Some(Layout::Grey),
        c if c == tj::TJCS_TJCS_RGB as i32 || c == tj::TJCS_TJCS_YCbCr as i32 => Some(Layout::Rgb),
        c if c == tj::TJCS_TJCS_CMYK as i32 || c == tj::TJCS_TJCS_YCCK as i32 => Some(Layout::Cmyk),
        _ => match bands {
            1 => Some(Layout::Grey),
            3 => Some(Layout::Rgb),
            _ => None,
        },
    }
}

/// The plan for a JPEG the main path leaves here (`whole::plan_whole_from`).
/// `jpeg`: the header walk, when it got through.
pub(crate) fn plan(mut header: Header, data: Arc<Mapped>, jpeg: Option<&JpegHeader>, budget: Budget) -> Result<(Header, Plan), Error> {
    let facts = match vips_header(&data) {
        Ok(f) => f,
        Err(words) => {
            // `_plan_vips` failed: `_plan_array`, at open. libvips' words
            // come from its strict open and from the lax one Python tries
            // last (imaging.py:770-797): when the source ran out in the
            // headers, the strict one stops there, with words of its own.
            let mut said = Vec::new();
            let words = if crate::jpeg::turbo::header_ran_out(&vips_view(&data)) {
                said.push(format!("libvips: {VIPS_RAN_OUT}"));
                vips_lax_words(&data, words)
            } else {
                words
            };
            if !said.contains(&format!("libvips: {words}")) {
                said.push(format!("libvips: {words}"));
            }
            match array_read(&data, &header.file, budget)? {
                Ok(pic) => {
                    header.width = pic.width;
                    header.height = pic.height;
                    header.turn = 1;
                    header.icc = None;
                    header.ppi = None;
                    header.bits = pic.bits;
                    header.grey = pic.grey;
                    header.how = pic.how.to_string();
                    header.band_h = BAND;
                    header.streamable = false;
                    let warning = pic.warning.clone();
                    return Ok((header, Plan::Whole { decode: Box::new(Ready { rgb: Mutex::new(Some(pic.rgb)), warning }), scratch: 0 }));
                }
                Err(lines) => {
                    said.extend(lines);
                    return Err(Error::unreadable(messages::unreadable_kind(Kind::Jpeg.display_name()), said).final_());
                }
            }
        }
    };
    // libvips opened it. The facts it gives beyond libjpeg's are the walk's.
    let Some(jpeg) = jpeg else {
        return Err(later("a JPEG whose header libjpeg reads and the engine's walk does not"));
    };
    let Some(frame) = jpeg.frame.as_ref() else {
        return Err(later("a JPEG with no frame header before its scan"));
    };
    if (frame.width, frame.height) != (facts.width, facts.height) {
        return Err(later("a JPEG whose frame header libjpeg and the engine's walk read differently"));
    }
    let layout = layout_of(facts.colorspace, frame.bands);
    let road = if arithmetic(frame.sof) {
        Road::Again(ARITH_NOT_BUILT.to_string())
    } else if facts.precision != 8 {
        Road::Again(format!("Unsupported JPEG data precision {}", facts.precision))
    } else {
        Road::Vips
    };
    let eight = facts.precision == 8;
    let first = match layout {
        Some(_) => None,
        // A colour space libjpeg has no name for: libvips gives the
        // components as they are, and Python shows the first (`_to_srgb8`).
        // Read here for two components, when libvips decodes the file and
        // the first is at full size (no upsampling to follow).
        None if frame.bands == 2 && road == Road::Vips && frame.sof != 0xC3 => {
            let full = frame.sampling.first().copied();
            let most = frame.sampling.iter().fold((1, 1), |m, s| (m.0.max(s.0), m.1.max(s.1)));
            match (full, first_quant(&data, frame)) {
                (Some(s), Some(q)) if s == most => Some(q),
                _ => return Err(later("a JPEG of two components whose first is subsampled, or without its quantisation table")),
            }
        }
        None if road != Road::Vips && frame.bands == 2 => None,
        None => return Err(later(format!("a JPEG of {} components in a colour space libjpeg has no name for", frame.bands))),
    };
    if layout == Some(Layout::Cmyk) && eight {
        // libvips' CMYK conversion, or Pillow's CMYK: the colour table road
        // (P5-7 step 1) and the CMYK rule of 4.8 wait for reference D2.
        return Err(later("a CMYK or YCCK JPEG (waits for the colour table road, PHASE5_DESIGN 4.8)"));
    }
    let facts_walk = &jpeg.facts;
    let (uw, uh) = upright_size(facts_walk.turn, frame.width, frame.height);
    header.width = uw;
    header.height = uh;
    header.turn = facts_walk.turn;
    header.icc = facts_walk.icc.clone();
    header.ppi = facts_walk.ppi;
    // The bits the reader that gets the picture says: libvips' 8, else the
    // array reader's (Pillow 8, imagecodecs the frame's depth).
    header.bits = facts.precision;
    header.grey = frame.bands == 1;
    header.how = VIPS.to_string();
    header.band_h = BAND;
    header.streamable = true;
    let scratch = if header.turn != 1 { frame.width as u128 * frame.height as u128 * 3 } else { 0 };
    let rare = RareJpeg {
        data,
        file: header.file.clone(),
        road,
        layout,
        first,
        width: frame.width,
        height: frame.height,
        turn: header.turn,
        budget,
        how: Mutex::new(None),
    };
    Ok((header, Plan::Whole { decode: Box::new(rare), scratch }))
}

/// How the load goes (step 2 of the module's notes).
#[derive(Clone, Debug, PartialEq)]
enum Road {
    /// libvips decodes it (8 bits a sample, Huffman-coded).
    Vips,
    /// libvips fails with these words: `_load_again`.
    Again(String),
}

/// A picture an array reader gave: as stored, 8-bit RGB.
struct Pic {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    how: &'static str,
    bits: u8,
    grey: bool,
    warning: Option<String>,
}

/// The decoder of a file libvips opened.
struct RareJpeg {
    data: Arc<Mapped>,
    file: PathBuf,
    road: Road,
    /// None: two components (`first`).
    layout: Option<Layout>,
    /// Two components: the first one's quantisation table, natural order.
    first: Option<[u16; 64]>,
    /// As stored.
    width: u32,
    height: u32,
    turn: u8,
    budget: Budget,
    /// The reader that gave the pixels, when not libvips.
    how: Mutex<Option<String>>,
}

impl Whole for RareJpeg {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, _workers: usize) -> Result<Option<String>, Error> {
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        let why = match &self.road {
            Road::Vips => match self.vips_decode(out) {
                Ok(warned) => return Ok(warned.and_then(|w| vips_warning(&w))),
                Err(words) => words,
            },
            Road::Again(why) => why.clone(),
        };
        let done = self.again(out, &why);
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        done
    }

    fn how(&self) -> Option<String> {
        self.how.lock().unwrap().clone()
    }
}

impl RareJpeg {
    /// libvips' 8-bit decode, as stored, into the frame: RGB or grey, or a
    /// two-component file's first component. RGB and grey are written
    /// straight into `out` (PHASE5_DESIGN 3.4, memory), grey spread over the
    /// three samples in place; what a failed decode left there is written
    /// over by `again`.
    fn vips_decode(&self, out: &mut [u8]) -> Result<Option<String>, String> {
        let n = self.width as usize * self.height as usize;
        match (self.layout, self.first) {
            (Some(layout), _) if layout.channels() <= 3 && n * 3 == out.len() => {
                let ch = layout.channels();
                let warned = Turbo::new()?.decode8(&self.data, &mut out[..n * ch], self.width as usize * ch, layout)?;
                if ch == 1 {
                    // Back to front: pixel i's three samples start at 3i >= i.
                    for i in (0..n).rev() {
                        let v = out[i];
                        out[3 * i..3 * i + 3].fill(v);
                    }
                }
                Ok(warned)
            }
            (Some(layout), _) => {
                let (rgb, warned) = decode8(&self.data, layout, self.width, self.height)?;
                out.copy_from_slice(&rgb);
                Ok(warned)
            }
            (None, Some(q)) => {
                let (rgb, warned) = first_component(&self.data, &q, self.width, self.height)?;
                out.copy_from_slice(&rgb);
                Ok(warned)
            }
            (None, None) => Err("no decoder for this file".into()),
        }
    }

    /// `_load_again(why)` for a JPEG: the array readers' picture put in
    /// place as they give it, or the damaged-file error.
    fn again(&self, out: &mut [u8], why: &str) -> Result<Option<String>, Error> {
        let (uw, uh) = upright_size(self.turn, self.width, self.height);
        let pic = match array_read(&self.data, &self.file, self.budget) {
            Ok(Ok(pic)) if (pic.width, pic.height) == (uw, uh) => pic,
            // No reader got through, or the picture is not the store's size:
            // libvips again without fail_on fails as before.
            _ => return Err(vips_damaged(why)),
        };
        let (sw, sh) = (self.width, self.height);
        if self.turn == 1 {
            out.copy_from_slice(&pic.rgb);
        } else {
            // The store turns what is decoded here upright: put each pixel
            // where that turn takes it from, so the picture ends up as the
            // reader gave it (unturned).
            for y in 0..sh {
                for x in 0..sw {
                    let (uy, ux) = upright_at(self.turn, y, x, sw, sh);
                    let s = ((uy * uw + ux) * 3) as usize;
                    let d = ((y * sw + x) * 3) as usize;
                    out[d..d + 3].copy_from_slice(&pic.rgb[s..s + 3]);
                }
            }
        }
        *self.how.lock().unwrap() = Some(pic.how.to_string());
        let said = vips_words(why);
        if pic.warning.is_some() {
            return Ok(pic.warning);
        }
        if not_damage(&said) {
            return Ok(None);
        }
        Ok(Some(if !said.is_empty() && !lost(&said) { messages::damaged_read(&said) } else { messages::DAMAGED_PART.to_string() }))
    }
}

/// The picture of an array read at open (`_plan_array`).
struct Ready {
    rgb: Mutex<Option<Vec<u8>>>,
    warning: Option<String>,
}

impl Whole for Ready {
    fn decode(&self, out: &mut [u8], _cancel: &AtomicI32, _workers: usize) -> Result<Option<String>, Error> {
        let rgb = self.rgb.lock().unwrap().take().ok_or_else(|| Error::internal("a JPEG's pixels were taken twice"))?;
        if rgb.len() != out.len() {
            return Err(Error::internal(messages::JPEG_RUN_WRONG_SIZE));
        }
        out.copy_from_slice(&rgb);
        Ok(self.warning.clone())
    }
}

/// libjpeg's 8-bit decode to RGB (grey spread over the three), as stored.
fn decode8(data: &[u8], layout: Layout, w: u32, h: u32) -> Result<(Vec<u8>, Option<String>), String> {
    let mut t = Turbo::new()?;
    let ch = layout.channels();
    let mut px = vec![0u8; w as usize * h as usize * ch];
    let warned = t.decode8(data, &mut px, w as usize * ch, layout)?;
    Ok((spread(px, ch), warned))
}

/// libjpeg's zigzag order: the natural index of the k-th coefficient.
const NATURAL: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54,
    47, 55, 62, 63,
];

/// The quantisation table of the frame's first component, natural order,
/// as last defined before the first scan (libjpeg latches it there).
fn first_quant(data: &[u8], frame: &crate::jpeg::segments::FrameInfo) -> Option<[u16; 64]> {
    let sof = find_sof(data)?;
    let tq = *data.get(sof + 4 + 6 + 2)?;
    let _ = frame;
    let mut table = None;
    let mut i = 2;
    while i + 4 <= data.len() && data[i] == 0xFF {
        let m = data[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if m == 0xDA || m == 0xD9 {
            break;
        }
        if m == 0x01 || (0xD0..=0xD8).contains(&m) {
            i += 2;
            continue;
        }
        let end = i + 2 + ((data[i + 2] as usize) << 8 | data[i + 3] as usize);
        if end > data.len() {
            return None;
        }
        if m == 0xDB {
            let mut j = i + 4;
            while j < end {
                let (pq, t) = (data[j] >> 4, data[j] & 15);
                let wide = pq != 0;
                let size = if wide { 128 } else { 64 };
                if j + 1 + size > end {
                    return None;
                }
                if t == tq {
                    let mut q = [0u16; 64];
                    for (k, &n) in NATURAL.iter().enumerate() {
                        q[n] = if wide { (data[j + 1 + 2 * k] as u16) << 8 | data[j + 2 + 2 * k] as u16 } else { data[j + 1 + k] as u16 };
                    }
                    table = Some(q);
                }
                j += 1 + size;
            }
        }
        i = end;
    }
    table
}

/// Where the first frame header's marker is.
fn find_sof(data: &[u8]) -> Option<usize> {
    let mut i = 2;
    while i + 4 <= data.len() && data[i] == 0xFF {
        let m = data[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
            return Some(i);
        }
        if m == 0xDA || m == 0xD9 {
            return None;
        }
        if m == 0x01 || (0xD0..=0xD8).contains(&m) {
            i += 2;
            continue;
        }
        i += 2 + ((data[i + 2] as usize) << 8 | data[i + 3] as usize);
    }
    None
}

/// A two-component file's first component at full size, as libjpeg decodes
/// it with no colour conversion: libjpeg's coefficients (`turbo.rs`), its
/// dequantisation and its `islow` IDCT (zune's vendored copy, exact), spread
/// over red, green and blue.
fn first_component(data: &[u8], q: &[u16; 64], w: u32, h: u32) -> Result<(Vec<u8>, Option<String>), String> {
    let (w, h) = (w as usize, h as usize);
    let (wb, hb) = (w.div_ceil(8), h.div_ceil(8));
    let stride = wb * 8;
    let mut plane = vec![0i16; stride * hb * 8];
    let idct = zune_jpeg::dfv::idct();
    let mut each = |row: usize, blocks: &[i16]| {
        if row >= hb {
            return;
        }
        for (bx, block) in blocks.chunks_exact(64).take(wb).enumerate() {
            let mut c = [0i32; 64];
            for k in 0..64 {
                c[k] = block[k] as i32 * q[k] as i32;
            }
            idct(&mut c, &mut plane[row * 8 * stride + bx * 8..], stride);
        }
    };
    let warned = crate::jpeg::turbo::component_blocks(data, 0, &mut each)?;
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for &v in &plane[y * stride..y * stride + w] {
            let v = v.clamp(0, 255) as u8;
            rgb.extend_from_slice(&[v, v, v]);
        }
    }
    Ok((rgb, warned))
}

/// Grey samples spread over red, green and blue (RGB as it is).
fn spread(px: Vec<u8>, ch: usize) -> Vec<u8> {
    if ch == 3 {
        return px;
    }
    px.iter().flat_map(|&v| [v, v, v]).collect()
}

/// `formats.decode` for a JPEG: Pillow, then imagecodecs. The picture, or
/// each reader's words; Python's own errors (TooBig) as errors.
fn array_read(data: &[u8], file: &Path, budget: Budget) -> Result<Result<Pic, Vec<String>>, Error> {
    let mut said = Vec::new();
    match pillow_read(data, file)? {
        Ok(pic) => return Ok(Ok(pic)),
        Err(words) => said.push(format!("Pillow: {words}")),
    }
    let limit = (budget.ram as f64 * RAM_SHARE).max(SLURP_FLOOR);
    if data.len() as f64 > limit {
        return Err(Error::too_big(messages::slurp_too_big("JPEG", data.len() as u64)).final_());
    }
    match codec_read(data, budget)? {
        Some(Ok(pic)) => return Ok(Ok(pic)),
        Some(Err(words)) => said.push(format!("imagecodecs: {words}")),
        None => {}
    }
    Ok(Err(said))
}

/// Pillow's JPEG reader: its header parse (`pillow_open`: 8-bit frames of
/// 1, 3 or 4 components), then libjpeg fed 64 KiB at a time.
fn pillow_read(data: &[u8], file: &Path) -> Result<Result<Pic, String>, Error> {
    match pillow_open(data) {
        PilOpen::Unidentified => return Ok(Err(pil::cannot_identify(file))),
        PilOpen::Failed(words) => return Ok(Err(words.into())),
        PilOpen::Opened { scan: false, .. } => return Ok(Err(PILLOW_NO_TILE.into())),
        PilOpen::Opened { layers: 4, .. } => {
            return Err(later("a CMYK JPEG Pillow reads (waits for the CMYK rule of PHASE5_DESIGN 4.8)"))
        }
        PilOpen::Opened { .. } => {}
    }
    // libjpeg decodes the frame it reads (the first; Pillow's size is that
    // of the last frame header it passed, the same in any file libjpeg reads).
    let frame = crate::jpeg::segments::read_header(data).ok().and_then(|j| j.frame);
    let Some(frame) = frame.filter(|f| f.precision == 8 && matches!(f.bands, 1 | 3)) else {
        return Err(later("a JPEG Pillow opens whose frame the engine's header walk reads otherwise"));
    };
    if arithmetic(frame.sof) && pillow_starves(data) {
        return Ok(Err(PILLOW_BROKEN.into()));
    }
    let layout = if frame.bands == 1 { Layout::Grey } else { Layout::Rgb };
    match decode8(data, layout, frame.width, frame.height) {
        Ok((rgb, _)) => {
            let turn = pillow_turn(data);
            let (width, height) = upright_size(turn, frame.width, frame.height);
            let rgb = if turn == 1 { rgb } else { upright_rgb(&rgb, turn, frame.width, frame.height) };
            Ok(Ok(Pic { width, height, rgb, how: PILLOW, bits: 8, grey: frame.bands == 1, warning: None }))
        }
        Err(_) => Ok(Err(PILLOW_BROKEN.into())),
    }
}

/// What Pillow 13.0.0 makes of a JPEG's markers: `JpegImageFile._open`,
/// then `ImageFile.__init__`'s check (a mode and a size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PilOpen {
    /// Opened: its frame's layers (1, 3 or 4, 8 bits), and whether the loop
    /// got to a scan's marker (a tile to load).
    Opened { layers: u8, scan: bool },
    /// `UnidentifiedImageError`: a SyntaxError, IndexError or struct.error
    /// in `_open`, or no frame (Pillow's other readers decline it too).
    Unidentified,
    /// An OSError out of `_open`, which `Image.open` lets through.
    Failed(&'static str),
}

/// `JpegImageFile._open`'s marker loop, with each segment handler's reads
/// and the checks that can fail in them (JpegImagePlugin.py:39-413).
fn pillow_open(data: &[u8]) -> PilOpen {
    use PilOpen::{Failed, Opened, Unidentified};
    if !data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Unidentified;
    }
    let be16 = |b: &[u8], at: usize| b.get(at..at + 2).map(|x| u16::from_be_bytes([x[0], x[1]]) as usize);
    let mut pos = 3;
    let next = |pos: &mut usize| {
        let b = data.get(*pos).copied();
        *pos += b.is_some() as usize;
        b
    };
    // One segment: `n = i16(fp.read(2)) - 2`, then `_safe_read(fp, n)`.
    let segment = |pos: &mut usize| -> Result<&[u8], PilOpen> {
        let n = be16(data, *pos).ok_or(Unidentified)? as isize - 2;
        *pos += 2;
        if n <= 0 {
            return Ok(&[]);
        }
        let n = n as usize;
        let s = data.get(*pos..*pos + n).ok_or(Failed(PILLOW_TRUNCATED))?;
        *pos += n;
        Ok(s)
    };
    let (mut layers, mut size, mut icc): (Option<u8>, (usize, usize), Vec<&[u8]>) = (None, (0, 0), Vec::new());
    let mut scan = false;
    let mut s = Some(0xFFu8);
    while let Some(first) = s {
        if first != 0xFF {
            s = next(&mut pos);
            continue;
        }
        let Some(second) = next(&mut pos) else { break };
        let marker = 0xFF00 | second as u16;
        match marker {
            0xFFC0..=0xFFFE => {
                let handled = match marker {
                    // SOF (and DHP, which Pillow reads as one)
                    0xFFC0..=0xFFC3 | 0xFFC5..=0xFFC7 | 0xFFC9..=0xFFCB | 0xFFCD..=0xFFCF | 0xFFDE => {
                        segment(&mut pos).and_then(|seg| {
                            let (Some(w), Some(h)) = (be16(seg, 3), be16(seg, 1)) else { return Err(Unidentified) };
                            size = (w, h);
                            if seg[0] != 8 {
                                return Err(Unidentified); // "cannot handle N-bit layers"
                            }
                            match seg.get(5).copied() {
                                Some(n @ (1 | 3 | 4)) => layers = Some(n),
                                _ => return Err(Unidentified), // "cannot handle N-layer images"
                            }
                            if !icc.is_empty() {
                                icc.sort();
                                if icc[0].len() < 14 {
                                    return Err(Unidentified); // icclist[0][13]
                                }
                                icc.clear();
                            }
                            // The components, three bytes each: a short last one is an IndexError.
                            if (seg.len() - 6) % 3 != 0 {
                                return Err(Unidentified);
                            }
                            Ok(())
                        })
                    }
                    0xFFDB => segment(&mut pos).and_then(|mut seg| {
                        while let Some(&v) = seg.first() {
                            let len = 1 + if v / 16 == 0 { 64 } else { 128 };
                            if seg.len() < len {
                                return Err(Unidentified); // "bad quantization table marker"
                            }
                            seg = &seg[len..];
                        }
                        Ok(())
                    }),
                    0xFFE0..=0xFFEF => segment(&mut pos).and_then(|seg| pillow_app(marker, seg, &mut icc)),
                    0xFFC4 | 0xFFCC | 0xFFDA | 0xFFDC | 0xFFDD | 0xFFDF | 0xFFFE => segment(&mut pos).map(|_| ()),
                    _ => Ok(()), // JPG, RSTn, SOI, EOI, JPGn: no handler
                };
                if let Err(e) = handled {
                    return e;
                }
                if marker == 0xFFDA {
                    scan = true;
                    break;
                }
                s = next(&mut pos);
            }
            0xFFFF => s = Some(0xFF),
            0xFF00 => s = next(&mut pos),
            _ => return Unidentified, // "no marker found"
        }
    }
    match layers {
        Some(layers) if size.0 > 0 && size.1 > 0 => Opened { layers, scan },
        _ => Unidentified,
    }
}

/// Pillow's APPn handler past its reads: the parses that can fail.
fn pillow_app<'a>(marker: u16, seg: &'a [u8], icc: &mut Vec<&'a [u8]>) -> Result<(), PilOpen> {
    let short = |len: usize| if seg.len() < len { Err(PilOpen::Unidentified) } else { Ok(()) };
    match marker {
        // JFIF's version (`i16(s, 5)`); the rest is in a try.
        0xFFE0 if seg.starts_with(b"JFIF") => short(7),
        0xFFE1 => Ok(()),
        0xFFE2 if seg.starts_with(b"FPXR\0") => Ok(()),
        0xFFE2 if seg.starts_with(b"ICC_PROFILE\0") => {
            icc.push(seg);
            Ok(())
        }
        0xFFED if seg.starts_with(b"Photoshop 3.0\0") => {
            // Image resource blocks: struct.error ends the walk quietly, an
            // IndexError (the name's length past the end) does not.
            let mut at = 14usize;
            while seg.get(at..at + 4) == Some(b"8BIM") {
                at += 4;
                let Some(code) = seg.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]])) else { return Ok(()) };
                at += 2;
                let Some(&name) = seg.get(at) else { return Err(PilOpen::Unidentified) };
                at += 1 + name as usize;
                at += at & 1;
                let Some(size) = seg.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize) else {
                    return Ok(());
                };
                at += 4;
                // ResolutionInfo's numbers, read from the block (14 bytes).
                if code == 0x03ED && size.min(seg.len().saturating_sub(at)) < 14 {
                    return Ok(());
                }
                at = at.saturating_add(size);
                at += at & 1;
            }
            Ok(())
        }
        0xFFEE if seg.starts_with(b"Adobe") => short(7),
        _ => Ok(()),
    }
}

/// 8-bit RGB stored `w` x `h` and turned `turn`, put upright.
fn upright_rgb(rgb: &[u8], turn: u8, w: u32, h: u32) -> Vec<u8> {
    let (uw, _) = upright_size(turn, w, h);
    let mut up = vec![0u8; rgb.len()];
    for y in 0..h {
        for x in 0..w {
            let (uy, ux) = upright_at(turn, y, x, w, h);
            let (s, d) = (((y * w + x) * 3) as usize, ((uy * uw + ux) * 3) as usize);
            up[d..d + 3].copy_from_slice(&rgb[s..s + 3]);
        }
    }
    up
}

/// Pillow's EXIF orientation for a JPEG (`getexif().get(0x0112, 1)`, then
/// 2 to 8 or 1; Pillow 13): every APP1 before the scan that starts
/// `Exif\0\0`, the first whole and each later one without those six bytes
/// (`JpegImagePlugin.APP`), then `Exif\0\0` taken off the front once or
/// twice (`Exif.load`) and IFD0 read. So a block whose `Exif` header is
/// written twice still turns the picture in Pillow, where libvips does not.
pub fn pillow_turn(data: &[u8]) -> u8 {
    let mut exif: Option<Vec<u8>> = None;
    let mut i = 2;
    while i + 4 <= data.len() && data[i] == 0xFF {
        let m = data[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if matches!(m, 0xD0..=0xD8 | 0x01) {
            i += 2;
            continue;
        }
        if matches!(m, 0xDA | 0xD9) {
            break;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        let Some(p) = data.get(i + 4..i + 2 + len.max(2)) else { break };
        if m == 0xE1 && p.starts_with(b"Exif\0\0") {
            match exif.as_mut() {
                Some(e) => e.extend_from_slice(&p[6..]),
                None => exif = Some(p.to_vec()),
            }
        }
        i += 2 + len.max(2);
    }
    let Some(e) = exif else { return 1 };
    let mut tiff = &e[..];
    for _ in 0..2 {
        if let Some(rest) = tiff.strip_prefix(b"Exif\0\0") {
            tiff = rest;
        }
    }
    match crate::jpeg::segments::exif_tags(tiff).orientation {
        Some(t @ 2..=8) => t as u8,
        _ => 1,
    }
}

/// Whether libjpeg's arithmetic decoder, fed as Pillow feeds it, runs out
/// of bytes in a scan (it can't suspend: JERR_CANT_SUSPEND, "broken data
/// stream"). Pillow hands over the file 64 KiB at a time, a new block only
/// when libjpeg stops for more where it can (in the segments between
/// scans). A scan's data, up to and taking in the marker after it (the
/// decoder reads into it: the encoder leaves off the trailing zeros), must
/// lie in what was handed over when its SOS segment was read, and in the
/// file.
pub fn pillow_starves(data: &[u8]) -> bool {
    let len = data.len();
    // What Pillow has handed over once libjpeg has read up to `pos`.
    let reach = |pos: usize| (pos.div_ceil(PILLOW_BLOCK).max(1) * PILLOW_BLOCK).min(len);
    let mut i = 2;
    loop {
        let Some(p) = next_marker(data, i, false) else { return true };
        let m = data[p + 1];
        match m {
            0xD9 => return false,
            0x01 | 0xD0..=0xD8 => i = p + 2,
            _ => {
                if p + 4 > len {
                    return true;
                }
                let end = p + 2 + ((data[p + 2] as usize) << 8 | data[p + 3] as usize);
                if end > len {
                    return true;
                }
                if m != 0xDA {
                    i = end;
                    continue;
                }
                let next = next_marker(data, end, true);
                let need = next.map_or(len + 1, |q| q + 2);
                if need > reach(end) {
                    return true;
                }
                i = next.expect("need is within the file");
            }
        }
    }
}

/// The next marker from `from`: `FF` and a byte that is not `00` or `FF`
/// (and, in a scan's data, not a restart marker).
fn next_marker(data: &[u8], from: usize, in_scan: bool) -> Option<usize> {
    let mut i = from;
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = data[i + 1];
        if m == 0xFF {
            i += 1;
        } else if m == 0x00 || (in_scan && (0xD0..=0xD7).contains(&m)) {
            i += 2;
        } else {
            return Some(i);
        }
    }
    None
}

/// `_codec_jpeg`'s look for the first frame header (formats.py:750-755):
/// its depth and where it is.
fn codec_depth(data: &[u8]) -> (Option<u8>, usize) {
    let mut at = 2usize;
    while at + 9 < data.len() && data[at] == 0xFF {
        let m = data[at + 1];
        if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
            return (Some(data[at + 4]), at);
        }
        at += 2 + ((data[at + 2] as usize) << 8 | data[at + 3] as usize);
    }
    (None, at)
}

/// imagecodecs' JPEG reader (`_read_codec("jpeg")`): None when it declines.
fn codec_read(data: &[u8], budget: Budget) -> Result<Option<Result<Pic, String>>, Error> {
    let mut t = Turbo::new().map_err(Error::internal)?;
    let f = match t.header(data) {
        Ok(f) => f,
        Err(words) if words.ends_with(NO_COLOUR_SPACE) => t.facts(),
        Err(words) => return Ok(Some(Err(words))),
    };
    let channels = match layout_of(f.colorspace, 0) {
        Some(l) => l.channels(),
        None => 2,
    };
    let item = if f.precision > 8 { 2 } else { 1 };
    small::check_room(f.width as usize, f.height as usize, channels * item, budget, "JPEG").map_err(|r| match r {
        Refused::Error(e) => e,
        _ => Error::internal("the room check said something else"),
    })?;
    let (depth, at) = codec_depth(data);
    let Some(depth) = depth.filter(|&d| d > 8) else { return Ok(None) };
    if channels != 1 && channels != 3 {
        return Ok(Some(Err(CODEC_CHANNELS.into())));
    }
    let layout = if channels == 1 { Layout::Grey } else { Layout::Rgb };
    let (w, h) = (f.width as usize, f.height as usize);
    let n = w * h * channels;
    let samples: Vec<u16> = if f.precision <= 12 {
        let mut px = vec![0i16; n];
        if let Err(words) = t.decode12(data, &mut px, w * channels, layout) {
            return Ok(Some(Err(words)));
        }
        px.into_iter().map(|v| v.max(0) as u16).collect()
    } else {
        let mut px = vec![0u16; n];
        if let Err(words) = t.decode16(data, &mut px, w * channels, layout) {
            return Ok(Some(Err(words)));
        }
        px
    };
    // to_rgb8 with the depth: 16 bits `a >> 8`, else `min(a >> (depth - 8), 255)`.
    let shift = depth.min(16) - 8;
    let to8 = |v: u16| (v >> shift).min(255) as u8;
    let px: Vec<u8> = samples.into_iter().map(to8).collect();
    let rgb = spread(px, channels);
    let whole = data.get(at..).is_some_and(|rest| rest.windows(2).any(|p| p == [0xFF, 0xD9]));
    Ok(Some(Ok(Pic {
        width: f.width,
        height: f.height,
        rgb,
        how: CODECS,
        bits: depth,
        grey: channels == 1,
        warning: if whole { None } else { Some(messages::INCOMPLETE.to_string()) },
    })))
}

/// `_vips_words`: the last line, without the names of libvips' parts and
/// of the file in front (imaging.py:649-656).
pub fn vips_words(text: &str) -> String {
    let line = text
        .lines()
        .map(py_strip)
        .filter(|l| !l.is_empty() && !l.trim_matches(|c| c == '(' || c == ')').chars().all(|c| c.is_ascii_digit() || c == '.'))
        .last()
        .unwrap_or("");
    let mut line = line.to_string();
    // "C:\folder\file.jpg: "
    if let Some(colon) = line.find(':') {
        let (head, rest) = line.split_at(colon);
        let drive = head.len() == 1 && head.chars().all(|c| c.is_ascii_alphabetic());
        let path_part = if drive {
            rest[1..].find(':').map(|c| &line[..colon + 1 + c])
        } else {
            Some(head)
        };
        if let Some(p) = path_part {
            if p.contains('\\') || p.contains('/') {
                let cut = p.len() + 1;
                line = py_strip(&line[cut..]).to_string();
            }
        }
    }
    if let Some(colon) = line.find(':') {
        let head = &line[..colon];
        let word = !head.is_empty() && head.chars().all(|c| c.is_alphanumeric() || c == '_');
        let named = head == "VIPS"
            || head.starts_with("Vips") && head.len() > 4
            || head.find("load").is_some_and(|i| i > 0)
            || head.ends_with("2vips") && head.len() > 5
            || head.starts_with("vips2") && head.len() > 5
            || head.trim_matches('_').contains('_')
            || matches!(head, "heif" | "webp" | "jxl");
        if word && named {
            line = py_strip(&line[colon + 1..]).to_string();
        }
    }
    py_strip(&line).to_string()
}

/// `_HARMLESS`: what libjpeg says that tells nothing about the pixels.
pub(crate) fn harmless(line: &str) -> bool {
    let l = line.to_lowercase();
    let gave = l.find("read gave ").is_some_and(|i| {
        let rest = &l[i + 10..];
        let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        digits > 0 && rest[digits..].starts_with(" warnings")
    });
    gave || [
        "invalid sos parameters",
        "unknown jfif revision",
        "unknown adobe color transform",
        "inconsistent progression sequence",
        "bad icc marker",
        "too many scanlines",
        "extraneous bytes before marker 0xd9",
    ]
    .iter()
    .any(|w| l.contains(w))
}

/// `_LOST`: rows drawn from data that is missing or wrong.
pub(crate) fn lost(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("corrupt jpeg data") || l.contains("premature end of jpeg")
}

pub(crate) fn not_damage(said: &str) -> bool {
    let l = said.to_lowercase();
    messages::NOT_DAMAGE.iter().any(|w| l.contains(w))
}

/// `_load_vips`' warning (strict) for what libjpeg warned of, its first
/// warning being what TurboJPEG gives (as libvips logs it).
fn vips_warning(warned: &str) -> Option<String> {
    if warned.is_empty() || harmless(warned) {
        return None;
    }
    if lost(warned) {
        return Some(messages::DAMAGED_PART.to_string());
    }
    let line = vips_words(warned);
    Some(if line.is_empty() { messages::DAMAGED_PART.to_string() } else { messages::damaged_read(&line) })
}

/// `ImageStore._damaged(why)` with libvips' words (imaging.py:1651-1659).
pub fn vips_damaged(why: &str) -> Error {
    let said = vips_words(why);
    let said = if said.is_empty() { messages::NO_REASON_GIVEN.to_string() } else { said };
    if not_damage(&said) {
        return Error::unreadable(messages::VARIETY_CANT_DECODE, [format!("libvips: {said}")]);
    }
    Error::damaged(messages::damaged_said(&said))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_as_python_takes_them() {
        assert_eq!(vips_words("jpegload: Corrupt JPEG data: bad Huffman code"), "Corrupt JPEG data: bad Huffman code");
        assert_eq!(vips_words("VipsJpeg: Premature end of JPEG file\n"), "Premature end of JPEG file");
        assert_eq!(vips_words(r"C:\pics\a.jpg: out of order"), "out of order");
        assert_eq!(vips_words("Sorry, arithmetic coding is not implemented"), ARITH_NOT_BUILT);
        assert_eq!(vips_words("first\nsecond\n(42)\n"), "second");
        assert!(harmless("read gave 3 warnings"));
        assert!(harmless("Corrupt JPEG data: 2 extraneous bytes before marker 0xd9"));
        assert!(!harmless("Corrupt JPEG data: 2 extraneous bytes before marker 0xc4"));
        assert!(lost("Premature end of JPEG file"));
        assert_eq!(vips_warning("Premature end of JPEG file"), Some(messages::DAMAGED_PART.into()));
        assert_eq!(vips_warning("Warning: unknown JFIF revision number 3.01"), None);
        assert_eq!(vips_warning("Bogus thing"), Some(messages::damaged_read("Bogus thing")));
        assert_eq!(vips_damaged("Unsupported JPEG data precision 12").reason, messages::VARIETY_CANT_DECODE);
        assert_eq!(vips_damaged(ARITH_NOT_BUILT).reason, messages::damaged_said(ARITH_NOT_BUILT));
    }

    #[test]
    fn pillow_feeds_64_kib_at_a_time() {
        // SOI, a COM segment of `pad`, SOS of 8 bytes, `scan` bytes of data, EOI.
        let file = |pad: usize, scan: usize, eoi: bool| {
            let mut f = vec![0xFF, 0xD8, 0xFF, 0xFE];
            f.extend(((pad + 2) as u16).to_be_bytes());
            f.extend(std::iter::repeat_n(0x20, pad));
            f.extend([0xFF, 0xDA, 0x00, 0x08, 1, 1, 0, 0, 63, 0]);
            f.extend(std::iter::repeat_n(0x11, scan));
            if eoi {
                f.extend([0xFF, 0xD9]);
            }
            f
        };
        let head = 2 + 4 + 100 + 10;
        assert!(!pillow_starves(&file(100, 1000, true)));
        assert!(pillow_starves(&file(100, 1000, false)), "no end marker: the decoder reads past the file");
        // The scan's data and the end marker fill the first block exactly.
        assert!(!pillow_starves(&file(100, PILLOW_BLOCK - head - 2, true)));
        assert!(pillow_starves(&file(100, PILLOW_BLOCK - head - 1, true)));
        // A scan that starts in the second block has that block to run in.
        let pad = PILLOW_BLOCK;
        let head2 = 2 + 4 + pad + 10;
        assert!(!pillow_starves(&file(pad, 2 * PILLOW_BLOCK - head2 - 2, true)));
        assert!(pillow_starves(&file(pad, 2 * PILLOW_BLOCK - head2 - 1, true)));
    }

    #[test]
    fn codec_depth_as_formats() {
        let mut f = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0, 0, 0xFF, 0xC1, 0x00, 0x0B, 12, 0, 1, 0, 1, 1, 1, 0x11, 0];
        assert_eq!(codec_depth(&f), (Some(12), 8));
        f[9] = 0xC4;
        assert_eq!(codec_depth(&f).0, None);
    }

    /// SOI, one segment `marker` of `len` (its length field) holding `body`.
    fn seg(marker: u8, len: u16, body: &[u8]) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, marker];
        v.extend_from_slice(&len.to_be_bytes());
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn pillow_opens_as_its_jpeg_plugin_does() {
        use PilOpen::*;
        let sof = |bits: u8, layers: u8| {
            let mut v = vec![0xFF, 0xC0, 0, (8 + 3 * layers) as u8, bits, 0, 4, 0, 4, layers];
            for c in 0..layers {
                v.extend_from_slice(&[c + 1, 0x11, 0]);
            }
            v
        };
        let sos = [0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0x3F, 0];
        let file = |parts: &[&[u8]]| [&[0xFF, 0xD8][..]].iter().chain(parts).flat_map(|p| p.iter().copied()).collect::<Vec<u8>>();
        assert_eq!(pillow_open(&file(&[&sof(8, 3), &sos])), Opened { layers: 3, scan: true });
        // Markers that end before a scan: opened, nothing to load.
        assert_eq!(pillow_open(&file(&[&sof(8, 1)])), Opened { layers: 1, scan: false });
        // A segment the file ends inside: Pillow's OSError; its length cut: struct.error.
        assert_eq!(pillow_open(&seg(0xE0, 16, b"JFIF\0")), Failed(PILLOW_TRUNCATED));
        assert_eq!(pillow_open(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00]), Unidentified);
        // No frame, or one Pillow can't handle.
        assert_eq!(pillow_open(&seg(0xFE, 4, b"hi")), Unidentified);
        assert_eq!(pillow_open(&file(&[&sof(12, 3), &sos])), Unidentified);
        assert_eq!(pillow_open(&file(&[&sof(8, 2), &sos])), Unidentified);
        // A JFIF segment too short for its version; a marker Pillow doesn't know.
        assert_eq!(pillow_open(&file(&[&[0xFF, 0xE0, 0, 6, b'J', b'F', b'I', b'F'], &sof(8, 3), &sos])), Unidentified);
        assert_eq!(pillow_open(&file(&[&[0xFF, 0x10], &sof(8, 3), &sos])), Unidentified);
        // Fill bytes and stuffed zeros between segments are passed over.
        assert_eq!(pillow_open(&file(&[&[0xFF, 0xFF], &[0xFF, 0x00], &sof(8, 3), &sos])), Opened { layers: 3, scan: true });
    }

    #[test]
    fn libvips_stops_at_its_hundredth_warning() {
        use crate::jpeg::turbo::NO_IMAGE;
        let no_image = || NO_IMAGE.to_string();
        // An APP2 (kept) segment 197, 196 and 195 bytes short; 65,497 when
        // the file ends at its marker; an APP0 (skipped) one far short.
        assert_eq!(vips_lax_words(&seg(0xE2, 199, b""), no_image()), VIPS_RAN_OUT);
        assert_eq!(vips_lax_words(&seg(0xE2, 198, b""), no_image()), NO_IMAGE);
        assert_eq!(vips_lax_words(&seg(0xE2, 197, b""), no_image()), "Corrupt JPEG data: 1 extraneous bytes before marker 0xd9");
        assert_eq!(vips_lax_words(&[0xFF, 0xD8, 0xFF, 0xE1], no_image()), VIPS_RAN_OUT);
        assert_eq!(vips_lax_words(&seg(0xE0, 60000, b"JFIF"), no_image()), NO_IMAGE);
        // libvips' libjpeg skips DAC segments.
        let dac = seg(0xCC, 4, &[0x00, 0x10]);
        assert_eq!(vips_view(&dac)[3], 0xEF);
    }
}
