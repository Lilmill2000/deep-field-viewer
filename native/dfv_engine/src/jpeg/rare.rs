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
//! Reading a damaged file, where libvips and TurboJPEG go different ways
//! (P5-7 review, `tail.rs`): libvips never looks past the last row's data of
//! a one-scan file, so TurboJPEG is given such a file up to there; libvips
//! fails a strict read when its source runs out, or at libjpeg's hundredth
//! warning; and when the array readers fail as well, it reads the file again
//! as far as it goes (`_load_vips(strict=False)`), with `DAMAGED_PART`.
//!
//! Memory: a picture the array readers put in the frame is decoded there;
//! what libjpeg and imagecodecs' road hold besides is in the plan's scratch
//! (`working`), Pillow's own check (`_check_need`) runs before its decode,
//! and every buffer the size of the picture is asked for with `try_reserve`.
//!
//! Pillow turns its picture upright by its own reading of the EXIF
//! orientation (`formats.py:1174`; `pillow_turn`), imagecodecs does not.
//!
//! Two components (a colour space libjpeg has no name for): libvips gives
//! the components as they are and Python shows the first; read here
//! (`first_component`) when libvips decodes the file and the first
//! component is at full size.
//!
//! CMYK and YCCK: libjpeg's four samples, YCCK turned to CMYK, say how much
//! paper shows (libvips and Pillow both take every such file so, whatever
//! its Adobe marker says). libvips brings them to sRGB by the file's profile
//! or its own (`colour::cmyk::Inks`), Pillow by its plain rule.
//!
//! What is not read here: two-component files whose first component is
//! subsampled. (No program writes them.)

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use crate::budget::{available_ram, Budget};
use crate::colour::cmyk::{self, Inks};
use crate::error::Error;
use crate::jpeg::segments::{read_header_loose, FrameInfo, JpegHeader};
use crate::jpeg::tail::{finishes, one_scan, tail, Tail};
use crate::jpeg::turbo::{self, Facts, Layout, Turbo, Warned};
use crate::mapped::Mapped;
use crate::messages;
use crate::sink::{upright_at, upright_size};
use crate::small::{self, pil, Refused};
use crate::sniff::Kind;
use crate::store::{holding, Header, Plan, Whole};
use crate::text::py_strip;
use crate::work::next_reader;
use crate::{BAND, RAM_SHARE};

/// Python's names for the readers.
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

/// What libvips says when the file runs out:
/// a strict open (`fail_on="error"`) stops on it (probed with pyvips 8.18,
/// 2026-12-21: a JPEG cut in its headers gives these words strict, and
/// libjpeg's own error when not).
pub const VIPS_RAN_OUT: &str = "premature end of JPEG image";

/// imagecodecs' words for a deep JPEG of other than 1 or 3 channels
/// (`_codec_jpeg`).
pub const CODEC_CHANNELS: &str = "only grey and RGB JPEGs of this depth are read";

/// Pillow's words for a file whose data ends before the end marker (it
/// counts the bytes left as well: `ImageFile.load`).
pub const PILLOW_CUT: &str = "image file is truncated";

/// `formats._PILLOW_ROW`: what Pillow keeps for a row besides its pixels.
const PILLOW_ROW: usize = 16;

/// What Pillow hands libjpeg at a time (`ImageFile.MAXBLOCK`).
const PILLOW_BLOCK: usize = 65536;

/// TurboJPEG's own refusal of a colour space it has no name for.
const NO_COLOUR_SPACE: &str = "Could not determine colorspace of JPEG image";

/// `_slurp`'s floor (formats.py:476-485).
const SLURP_FLOOR: f64 = (1u64 << 28) as f64;

fn not_read(why: impl Into<String>) -> Error {
    Error::unreadable(messages::unreadable_kind(Kind::Jpeg.display_name()), [format!("dfv_engine: {}", why.into())]).final_()
}

/// Whether a frame is one the main path leaves to this reader: not
/// baseline, extended or progressive Huffman, not 8 bits a sample, or of
/// two components or four (CMYK, YCCK).
pub(crate) fn takes(sof: u8, precision: u8, bands: u8) -> bool {
    !matches!(sof, 0xC0..=0xC2) || precision != 8 || matches!(bands, 2 | 4)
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
fn vips_view(data: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, String> {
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
        return Ok(std::borrow::Cow::Borrowed(data));
    }
    let mut copy = crate::room::copied(data).map_err(|_| "not enough memory".to_string())?;
    for i in dac {
        copy[i] = 0xEF;
    }
    Ok(std::borrow::Cow::Owned(copy))
}

/// libvips' header read: libjpeg's facts, or its words.
fn vips_header(data: &[u8]) -> Result<Facts, String> {
    let mut t = Turbo::new()?;
    let f = match t.header(&vips_view(data)?) {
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
    let byte = |p: usize| data.get(p).copied().unwrap_or_else(|| if (p - data.len()) % 2 == 0 { 0xFF } else { 0xD9 });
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
/// `jpeg`: the header walk, when it got through; if not, libjpeg's own way
/// through the header is taken (`segments_loose`).
pub(crate) fn plan(mut header: Header, data: Arc<Mapped>, jpeg: Option<&JpegHeader>, budget: Budget) -> Result<(Header, Plan), Error> {
    let facts = match no_memory(vips_header(&data))? {
        Ok(f) => f,
        Err(words) => {
            next_reader();
            // `_plan_vips` failed: `_plan_array`, at open. libvips' words
            // come from its strict open and from the lax one Python tries
            // last (imaging.py:770-797): when the source ran out in the
            // headers, the strict one stops there, with words of its own.
            let mut said = Vec::new();
            let words = if vips_view(&data).is_ok_and(|data| crate::jpeg::turbo::header_ran_out(&data)) {
                said.push(format!("libvips: {VIPS_RAN_OUT}"));
                vips_lax_words(&data, words)
            } else {
                words
            };
            if !said.contains(&format!("libvips: {words}")) {
                said.push(format!("libvips: {words}"));
            }
            match array_read(&data, &header.file, budget, None)? {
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
    let loose = if jpeg.is_none() { read_header_loose(&data).ok() } else { None };
    let Some(jpeg) = jpeg.or(loose.as_ref()) else {
        return Err(not_read("a JPEG whose header libjpeg reads and the engine's walk does not"));
    };
    let Some(frame) = jpeg.frame.as_ref() else {
        return Err(not_read("a JPEG with no frame header before its scan"));
    };
    if (frame.width, frame.height) != (facts.width, facts.height) {
        return Err(not_read("a JPEG whose frame header libjpeg and the engine's walk read differently"));
    }
    let layout = layout_of(facts.colorspace, frame.bands);
    let road = if arithmetic(frame.sof) {
        Road::Again(ARITH_NOT_BUILT.to_string())
    } else if facts.precision != 8 {
        Road::Again(format!("Unsupported JPEG data precision {}", facts.precision))
    } else {
        Road::Vips
    };
    let first = match layout {
        Some(_) => None,
        // A colour space libjpeg has no name for: libvips gives the
        // components as they are, and Python shows the first (`_to_srgb8`).
        // Read here for two components, when libvips decodes the file and
        // the first is at full size (no upsampling to follow).
        None if frame.bands == 2 && road == Road::Vips && frame.sof != 0xC3 => {
            let full = frame.sampling.first().copied();
            let most = frame.sampling.iter().fold((1, 1), |m, s| (m.0.max(s.0), m.1.max(s.1)));
            match (full, quant(&data, 0)) {
                (Some(s), Some(q)) if s == most => Some(q),
                _ => return Err(not_read("a JPEG of two components whose first is subsampled, or without its quantisation table")),
            }
        }
        None if road != Road::Vips && frame.bands == 2 => None,
        None => return Err(not_read(format!("a JPEG of {} components in a colour space libjpeg has no name for", frame.bands))),
    };
    let facts_walk = &jpeg.facts;
    // CMYK and YCCK as libvips reads them: by the file's own profile, or
    // libvips' (`_to_srgb8`).
    let inks = match layout {
        Some(Layout::Cmyk) if road == Road::Vips => Some(Inks::new(facts_walk.icc.as_deref())?),
        _ => None,
    };
    let (uw, uh) = upright_size(facts_walk.turn, frame.width, frame.height);
    header.width = uw;
    header.height = uh;
    header.turn = facts_walk.turn;
    header.icc = facts_walk.icc.as_deref().map(crate::room::profile);
    header.ppi = facts_walk.ppi;
    // The bits the reader that gets the picture says: libvips' 8, else the
    // array reader's (Pillow 8, imagecodecs the frame's depth).
    header.bits = facts.precision;
    header.grey = frame.bands == 1;
    header.how = VIPS.to_string();
    header.band_h = BAND;
    header.streamable = true;
    // The stored picture the store turns upright, what the decoder holds,
    // and four components' samples, before they are brought to RGB.
    let size = frame.width as u128 * frame.height as u128;
    let stored = if header.turn != 1 { size * 3 } else { 0 };
    let samples = if layout == Some(Layout::Cmyk) { size * 4 } else { 0 };
    let held = samples + working(&data, frame, facts.precision, first.is_some());
    let room = budget.ram as f64 * RAM_SHARE;
    if holding() && held as f64 > room {
        // (Its frame can lie in a scratch file, but not this.)
        let (w, h) = (header.width.into(), header.height.into());
        return Err(Error::too_big(messages::check_need("JPEG", w, h, held as f64, room)).final_());
    }
    let scratch = stored + held;
    let rare = RareJpeg {
        data,
        file: header.file.clone(),
        road,
        layout,
        first,
        inks,
        width: frame.width,
        height: frame.height,
        turn: header.turn,
        budget,
        how: Mutex::new(None),
    };
    Ok((header, Plan::Whole { decode: Box::new(rare), scratch }))
}

/// The whole-picture buffers a decode here holds besides the frame's rows:
/// libjpeg's own (the coefficients of a file of several scans, or of one
/// whose component is taken from its coefficients; the samples of a
/// lossless one of several), and the deep samples `codec_read` brings to 8
/// bits. Its row buffers are not counted.
fn working(data: &[u8], frame: &FrameInfo, precision: u8, coefficients: bool) -> u128 {
    let (w, h) = (frame.width as u128, frame.height as u128);
    let deep = if precision > 8 { 2 } else { 1 };
    let samples = if deep == 2 { w * h * 2 * frame.bands as u128 } else { 0 };
    if one_scan(data) && !coefficients {
        return samples;
    }
    let lossless = matches!(frame.sof, 0xC3 | 0xC7 | 0xCB | 0xCF);
    let (mh, mv) = frame.sampling.iter().fold((1, 1), |m, s| (m.0.max(s.0 as u128), m.1.max(s.1 as u128)));
    let held: u128 = frame
        .sampling
        .iter()
        .map(|&(sh, sv)| {
            let (cw, ch) = ((w * sh as u128).div_ceil(mh), (h * sv as u128).div_ceil(mv));
            if lossless {
                cw * ch * deep
            } else {
                cw.div_ceil(8) * ch.div_ceil(8) * 128
            }
        })
        .sum();
    samples + held
}

/// How the load goes (step 2 of the module's notes).
#[derive(Clone, Debug, PartialEq)]
enum Road {
    /// libvips decodes it (8 bits a sample, Huffman-coded).
    Vips,
    /// libvips fails with these words: `_load_again`.
    Again(String),
}

/// A picture an array reader gave.
struct Pic {
    width: u32,
    height: u32,
    /// 8-bit RGB, as the reader gives it; empty when it went into the frame
    /// (`Stored`), or when it is not the frame's size.
    rgb: Vec<u8>,
    how: &'static str,
    bits: u8,
    grey: bool,
    warning: Option<String>,
}

/// The frame's rows as the file stores them, for an array reader's picture:
/// the store turns them upright by `turn` afterwards, so each pixel goes
/// where that turn takes it from.
struct Stored<'a> {
    out: &'a mut [u8],
    turn: u8,
    w: u32,
    h: u32,
}

impl Stored<'_> {
    /// The upright size.
    fn size(&self) -> (u32, u32) {
        upright_size(self.turn, self.w, self.h)
    }

    /// Put each upright pixel, `px(its index)`, in its place.
    fn put(&mut self, px: impl Fn(usize) -> [u8; 3]) {
        let uw = self.size().0 as usize;
        for y in 0..self.h {
            for x in 0..self.w {
                let (uy, ux) = upright_at(self.turn, y, x, self.w, self.h);
                let d = (y as usize * self.w as usize + x as usize) * 3;
                self.out[d..d + 3].copy_from_slice(&px(uy as usize * uw + ux as usize));
            }
        }
    }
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
    /// Four components, read as libvips reads them.
    inks: Option<Inks>,
    /// As stored.
    width: u32,
    height: u32,
    turn: u8,
    budget: Budget,
    /// The reader that gave the pixels, when not libvips.
    how: Mutex<Option<String>>,
}

/// The load a decode belongs to: whether it was cancelled (looked at while
/// inks are brought to RGB, which can take as long as the decode), and its
/// workers.
#[derive(Clone, Copy)]
struct Run<'a> {
    cancel: &'a AtomicI32,
    workers: usize,
}

impl Whole for RareJpeg {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        let run = Run { cancel, workers };
        let why = match &self.road {
            Road::Vips => match self.strict(out, run)? {
                Ok(warning) => return Ok(warning),
                Err(words) => words,
            },
            Road::Again(why) => why.clone(),
        };
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        if self.road == Road::Vips {
            next_reader();
        }
        let done = self.again(out, &why, run);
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
    /// `_load_vips()`: the picture and the warning Python shows with it, or
    /// libvips' words where it stops (`fail_on="error"`).
    fn strict(&self, out: &mut [u8], run: Run) -> Result<Result<Option<String>, String>, Error> {
        let done = self.strict_decode(out, run)?;
        // libvips' word on a CMYK picture's profile is heard first, as the
        // picture is brought to sRGB, and `_load_vips` shows the first line.
        Ok(match self.profile_said() {
            Some(said) => done.map(|_| Some(messages::damaged_read(said))),
            None => done,
        })
    }

    /// What libvips says of a CMYK picture's profile, if anything.
    fn profile_said(&self) -> Option<&str> {
        self.inks.as_ref().and_then(Inks::said)
    }

    /// `strict`, with the warning for what libjpeg said.
    fn strict_decode(&self, out: &mut [u8], run: Run) -> Result<Result<Option<String>, String>, Error> {
        let mut said = self.vips_decode(&self.data, out, run)?;
        if said == Ok(None) {
            return Ok(Ok(None));
        }
        let Some(t) = tail(&self.data) else {
            return Ok(said.map(|w| w.and_then(|w| vips_warning(&w))));
        };
        if t.ran_out {
            return Ok(Err(VIPS_RAN_OUT.into()));
        }
        if let Some(words) = t.hundredth {
            return Ok(Err(words));
        }
        let cut = t.cut(&self.data)?;
        if let Some(copy) = &cut {
            said = self.vips_decode(copy, out, run)?;
        }
        Ok(said.map(|w| w.and_then(|w| self.warning(&w, &t, cut.is_some()))))
    }

    /// Python's warning for libjpeg's first one, `warned`.
    fn warning(&self, warned: &str, t: &Tail, cut: bool) -> Option<String> {
        if t.single && warned.contains("extraneous bytes before marker 0xd9") {
            // Bytes before the end marker: TurboJPEG looking for it after
            // the last row, which libvips does not; or, after a lost restart
            // marker, before the marker the end marker of `cut` stands for.
            return (t.resynced && cut).then(|| messages::DAMAGED_PART.to_string());
        }
        if self.layout != Some(Layout::Rgb) {
            // Python brings any other picture to RGB with libvips, which
            // clears the words of the warning before libvips logs them: the
            // line it logs is empty, and `_load_vips` takes that for lost
            // data, whatever it was about.
            return Some(messages::DAMAGED_PART.to_string());
        }
        vips_warning(warned)
    }

    /// libvips' 8-bit decode of `data`, as stored, into the frame: RGB or
    /// grey, a two-component file's first component, or four inks brought to
    /// RGB. All but the inks are written straight into `out` (PHASE5_DESIGN
    /// 3.4, memory); what a failed decode left there is written over by the
    /// next. libjpeg's warning or its words; too little memory is the
    /// engine's error.
    fn vips_decode(&self, data: &[u8], out: &mut [u8], run: Run) -> Result<Heard, Error> {
        if let Some(inks) = &self.inks {
            let to_rgb = |px: &[u8], rgb: &mut [u8]| inks.frame8(px, true, rgb, run.workers, run.cancel);
            return inks_into(data, self.width, self.height, out, to_rgb);
        }
        let done = match (self.layout, self.first) {
            (Some(layout), _) if layout.channels() <= 3 => rgb_into(data, layout, self.width, self.height, out),
            (None, Some(q)) => first_component(data, &q, self.width, self.height, out),
            _ => Err("no decoder for this file".into()),
        };
        no_memory(done)
    }

    /// `_load_again(why)` for a JPEG: the array readers' picture put in
    /// place as they give it, else what libvips can still read of it.
    fn again(&self, out: &mut [u8], why: &str, run: Run) -> Result<Option<String>, Error> {
        // Python asks for the free memory afresh here.
        let budget = Budget { ram: self.budget.ram.min(available_ram()), ..self.budget };
        let to = Stored { out: &mut *out, turn: self.turn, w: self.width, h: self.height };
        let size = to.size();
        let pic = match array_read(&self.data, &self.file, budget, Some(to)) {
            Ok(Ok(pic)) if (pic.width, pic.height) == size => pic,
            // No reader got through, or the picture is not the store's size.
            _ if self.road == Road::Vips => return self.lax(out, why, run),
            // libvips again without fail_on fails as before.
            _ => return Err(vips_damaged(why)),
        };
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

    /// `_load_vips(strict=False)`: the file as far as libvips reads it, with
    /// `DAMAGED_PART`; the damaged-file error with the strict read's words
    /// when that fails too, or gives a picture with nothing in it.
    fn lax(&self, out: &mut [u8], why: &str, run: Run) -> Result<Option<String>, Error> {
        let t = tail(&self.data);
        if t.as_ref().is_some_and(|t| t.hundredth.is_some()) {
            return Err(vips_damaged(why));
        }
        let cut = match &t {
            Some(t) => t.cut(&self.data)?,
            None => None,
        };
        let Ok(warned) = self.vips_decode(cut.as_deref().unwrap_or(&self.data), out, run)? else {
            return Err(vips_damaged(why));
        };
        let heard = warned.is_some() || t.is_some_and(|t| t.ran_out) || self.profile_said().is_some();
        if heard && small::vips::uniform(out, self.width as usize, self.height as usize)? {
            return Err(vips_damaged(why));
        }
        Ok(Some(messages::DAMAGED_PART.to_string()))
    }
}

/// libjpeg's first warning, or the words it stopped with.
type Heard = Result<Warned, String>;

/// libjpeg's own refusal for want of memory, told as the engine tells it.
fn no_memory<T>(done: Result<T, String>) -> Result<Result<T, String>, Error> {
    match done {
        Err(words) if turbo::no_memory(&words) => Err(Error::memory(messages::NO_MEMORY_TO_READ)),
        done => Ok(done),
    }
}

/// `n` zeroes, or the engine's error for too little memory.
fn zeroed<T: Clone + Default>(n: usize) -> Result<Vec<T>, Error> {
    crate::rare::zeroed(n).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))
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

/// libjpeg's 8-bit decode to RGB, as stored, into `out` (`w` x `h` x 3).
/// Grey is spread over the three samples in place.
fn rgb_into(data: &[u8], layout: Layout, w: u32, h: u32, out: &mut [u8]) -> Heard {
    let (n, ch) = (w as usize * h as usize, layout.channels());
    if n * 3 != out.len() || ch > 3 {
        return Err("the JPEG and the frame differ in size".into());
    }
    let warned = Turbo::new()?.decode8(data, &mut out[..n * ch], w as usize * ch, layout)?;
    if ch == 1 {
        // Back to front: pixel i's three samples start at 3i >= i.
        for i in (0..n).rev() {
            let v = out[i];
            out[3 * i..3 * i + 3].fill(v);
        }
    }
    Ok(warned)
}

/// libjpeg's 8-bit decode of a CMYK or YCCK file to its four samples as
/// stored (how much paper shows), brought to RGB in `out` (`w` x `h` x 3) by
/// `to_rgb`.
fn inks_into(
    data: &[u8],
    w: u32,
    h: u32,
    out: &mut [u8],
    to_rgb: impl Fn(&[u8], &mut [u8]) -> Result<(), Error>,
) -> Result<Heard, Error> {
    let n = w as usize * h as usize;
    if n * 3 != out.len() {
        return Ok(Err("the JPEG and the frame differ in size".into()));
    }
    let mut px: Vec<u8> = zeroed(n * 4)?;
    let done = no_memory(Turbo::new().and_then(|mut t| t.decode8(data, &mut px, w as usize * 4, Layout::Cmyk)))?;
    if done.is_ok() {
        to_rgb(&px, out)?;
    }
    Ok(done)
}

/// Pillow's CMYK JPEG: "CMYK;I" (whatever the Adobe marker says, the samples
/// say how much paper shows), then `convert("RGB")`.
fn pillow_inks(px: &[u8], rgb: &mut [u8]) -> Result<(), Error> {
    for (p, out) in px.chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
        out.copy_from_slice(&cmyk::pillow([255 - p[0], 255 - p[1], 255 - p[2], 255 - p[3]]));
    }
    Ok(())
}

/// libjpeg's zigzag order: the natural index of the k-th coefficient.
const NATURAL: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54,
    47, 55, 62, 63,
];

/// What `RareJpeg` would make of a four-component file libvips decodes: its inks'
/// way to RGB, and whether they are stored as YCCK. None: it is no such file.
pub(crate) fn inks_of(data: &[u8], jpeg: &JpegHeader) -> Option<(Inks, bool)> {
    let frame = jpeg.frame.as_ref()?;
    let facts = vips_header(data).ok()?;
    let fits = (frame.width, frame.height) == (facts.width, facts.height) && facts.precision == 8 && !arithmetic(frame.sof);
    if !fits || layout_of(facts.colorspace, frame.bands) != Some(Layout::Cmyk) {
        return None;
    }
    Some((Inks::new(jpeg.facts.icc.as_deref()).ok()?, facts.colorspace == turbojpeg_sys::TJCS_TJCS_YCCK as i32))
}

/// The quantisation table of the frame's component `which`, natural order,
/// as last defined before the first scan (libjpeg latches it there).
pub(crate) fn quant(data: &[u8], which: usize) -> Option<[u16; 64]> {
    let sof = find_sof(data)?;
    let tq = *data.get(sof + 4 + 6 + which * 3 + 2)?;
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
/// over red, green and blue in `out`, a row of blocks at a time.
fn first_component(data: &[u8], q: &[u16; 64], w: u32, h: u32, out: &mut [u8]) -> Heard {
    let (w, h) = (w as usize, h as usize);
    if w * h * 3 != out.len() || w == 0 {
        return Err("the JPEG and the frame differ in size".into());
    }
    let wb = w.div_ceil(8);
    let stride = wb * 8;
    let mut lines = vec![0i16; stride * 8];
    let idct = zune_jpeg::dfv::idct();
    let mut each = |row: usize, blocks: &[i16]| {
        if row * 8 >= h {
            return;
        }
        for (bx, block) in blocks.chunks_exact(64).take(wb).enumerate() {
            let mut c = [0i32; 64];
            for k in 0..64 {
                c[k] = block[k] as i32 * q[k] as i32;
            }
            idct(&mut c, &mut lines[bx * 8..], stride);
        }
        for (line, y) in lines.chunks_exact(stride).zip(row * 8..h) {
            for (px, &v) in out[y * w * 3..(y + 1) * w * 3].chunks_exact_mut(3).zip(line) {
                px.fill(v.clamp(0, 255) as u8);
            }
        }
    };
    crate::jpeg::turbo::component_blocks(data, 0, &mut each)
}

/// `formats.decode` for a JPEG: Pillow, then imagecodecs. The picture, or
/// each reader's words; Python's own errors (TooBig) as errors. `to`: the
/// frame it goes in, if its size is right.
fn array_read(data: &[u8], file: &Path, budget: Budget, mut to: Option<Stored<'_>>) -> Result<Result<Pic, Vec<String>>, Error> {
    let mut said = Vec::new();
    match pillow_read(data, file, budget, to.as_mut())? {
        Ok(pic) => return Ok(Ok(pic)),
        Err(words) => said.push(format!("Pillow: {words}")),
    }
    let limit = (budget.ram as f64 * RAM_SHARE).max(SLURP_FLOOR);
    if data.len() as f64 > limit {
        return Err(Error::too_big(messages::slurp_too_big("JPEG", data.len() as u64)).final_());
    }
    match codec_read(data, budget, to)? {
        Some(Ok(pic)) => return Ok(Ok(pic)),
        Some(Err(words)) => said.push(format!("imagecodecs: {words}")),
        None => {}
    }
    Ok(Err(said))
}

/// Pillow's JPEG reader: its header parse (`pillow_open`: 8-bit frames of
/// 1, 3 or 4 components), `_read_pillow`'s room check, then libjpeg fed 64
/// KiB at a time.
fn pillow_read(data: &[u8], file: &Path, budget: Budget, to: Option<&mut Stored<'_>>) -> Result<Result<Pic, String>, Error> {
    let (layers, scan, size) = match pillow_open(data) {
        PilOpen::Unidentified => return Ok(Err(pil::cannot_identify(file))),
        PilOpen::Failed(words) => return Ok(Err(words.into())),
        PilOpen::Opened { layers, scan, size } => (layers, scan, size),
    };
    let turn = pillow_turn(data);
    pillow_room(layers, turn, size, budget)?;
    if !scan {
        return Ok(Err(PILLOW_NO_TILE.into()));
    }
    // libjpeg decodes the frame it reads (the first; Pillow's size is that
    // of the last frame header it passed, the same in any file libjpeg reads).
    let frame = read_header_loose(data).ok().and_then(|j| j.frame);
    let Some(frame) = frame.filter(|f| f.precision == 8 && matches!(f.bands, 1 | 3 | 4)) else {
        return Err(not_read("a JPEG Pillow opens whose frame the engine's header walk reads otherwise"));
    };
    if arithmetic(frame.sof) && pillow_starves(data) {
        return Ok(Err(PILLOW_BROKEN.into()));
    }
    // libjpeg's word on the headers comes before any memory for the pixels.
    match Turbo::new().and_then(|mut t| t.header(data)) {
        Ok(f) if (f.width, f.height) == (frame.width, frame.height) => {}
        _ => return Ok(Err(PILLOW_BROKEN.into())),
    }
    if !finishes(data) {
        return Ok(Err(PILLOW_CUT.into()));
    }
    let (sw, sh) = (frame.width, frame.height);
    let read = |out: &mut [u8]| match frame.bands {
        4 => inks_into(data, sw, sh, out, pillow_inks),
        1 => no_memory(rgb_into(data, Layout::Grey, sw, sh, out)),
        _ => no_memory(rgb_into(data, Layout::Rgb, sw, sh, out)),
    };
    let (width, height) = upright_size(turn, sw, sh);
    let mut pic = Pic { width, height, rgb: Vec::new(), how: PILLOW, bits: 8, grey: frame.bands == 1, warning: None };
    let bytes = sw as usize * sh as usize * 3;
    let done = match to {
        Some(to) if to.size() != (width, height) => return Ok(Ok(pic)),
        // Turned the same way by the store: decoded where it stays.
        Some(to) if (to.turn, to.w, to.h) == (turn, sw, sh) => read(to.out)?,
        Some(to) => {
            let mut rgb = zeroed(bytes)?;
            let done = read(&mut rgb)?;
            if done.is_ok() {
                // Pillow's upright picture, pixel by pixel from the stored one.
                let back = stored_at(turn, sw, sh);
                to.put(|i| {
                    let (y, x) = back(i as u32 / width, i as u32 % width);
                    let s = (y as usize * sw as usize + x as usize) * 3;
                    [rgb[s], rgb[s + 1], rgb[s + 2]]
                });
            }
            done
        }
        None => {
            let mut rgb = zeroed(bytes)?;
            let done = read(&mut rgb)?;
            pic.rgb = if turn == 1 || done.is_err() { rgb } else { upright_rgb(&rgb, turn, sw, sh)? };
            done
        }
    };
    Ok(match done {
        Ok(_) => Ok(pic),
        Err(_) => Err(PILLOW_BROKEN.into()),
    })
}

/// `_read_pillow`'s `_check_need` (formats.py:1170-1179): Pillow's picture
/// (grey 1 byte a pixel, RGB and CMYK 4), the array it is copied into, and
/// the turned or grey one's RGB.
fn pillow_room(layers: u8, turn: u8, size: (usize, usize), budget: Budget) -> Result<(), Error> {
    let more = if turn == 1 { 0 } else { 3 };
    let per_pixel = match layers {
        1 => 1 + 1 + 3,
        3 => 4 + 4 + more,
        _ => 4 + 3 + more,
    };
    small::check_need(size.0, size.1, per_pixel, PILLOW_ROW, budget, "JPEG").map_err(refused)
}

/// A room check's refusal as the error it holds.
fn refused(r: Refused) -> Error {
    match r {
        Refused::Error(e) => e,
        _ => Error::internal("the room check said something else"),
    }
}

/// Where a `w` x `h` picture stored turned `turn` keeps the pixel at row
/// `y`, column `x` of the upright one: `upright_at` the other way round.
fn stored_at(turn: u8, w: u32, h: u32) -> impl Fn(u32, u32) -> (u32, u32) {
    // Turning back is the same turn, but for the two quarter turns.
    let back = match turn {
        6 => 8,
        8 => 6,
        t => t,
    };
    let (uw, uh) = upright_size(turn, w, h);
    move |y, x| upright_at(back, y, x, uw, uh)
}

/// What Pillow 13.0.0 makes of a JPEG's markers: `JpegImageFile._open`,
/// then `ImageFile.__init__`'s check (a mode and a size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PilOpen {
    /// Opened: its frame's layers (1, 3 or 4, 8 bits), and whether the loop
    /// got to a scan's marker (a tile to load); the size (width, height) is
    /// the last frame header's.
    Opened { layers: u8, scan: bool, size: (usize, usize) },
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
        Some(layers) if size.0 > 0 && size.1 > 0 => Opened { layers, scan, size },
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
fn upright_rgb(rgb: &[u8], turn: u8, w: u32, h: u32) -> Result<Vec<u8>, Error> {
    let uw = upright_size(turn, w, h).0 as usize;
    let mut up = zeroed(rgb.len())?;
    for y in 0..h {
        for x in 0..w {
            let (uy, ux) = upright_at(turn, y, x, w, h);
            let (s, d) = ((y as usize * w as usize + x as usize) * 3, (uy as usize * uw + ux as usize) * 3);
            up[d..d + 3].copy_from_slice(&rgb[s..s + 3]);
        }
    }
    Ok(up)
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
/// It does not turn the picture.
fn codec_read(data: &[u8], budget: Budget, to: Option<Stored<'_>>) -> Result<Option<Result<Pic, String>>, Error> {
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
    small::check_room(f.width as usize, f.height as usize, channels * item, budget, "JPEG").map_err(refused)?;
    let (depth, at) = codec_depth(data);
    let Some(depth) = depth.filter(|&d| d > 8) else { return Ok(None) };
    if channels != 1 && channels != 3 {
        return Ok(Some(Err(CODEC_CHANNELS.into())));
    }
    let layout = if channels == 1 { Layout::Grey } else { Layout::Rgb };
    let whole = data.get(at..).is_some_and(|rest| rest.windows(2).any(|p| p == [0xFF, 0xD9]));
    let mut pic = Pic {
        width: f.width,
        height: f.height,
        rgb: Vec::new(),
        how: CODECS,
        bits: depth,
        grey: channels == 1,
        warning: if whole { None } else { Some(messages::INCOMPLETE.to_string()) },
    };
    if to.as_ref().is_some_and(|to| to.size() != (f.width, f.height)) {
        return Ok(Some(Ok(pic)));
    }
    let (w, h) = (f.width as usize, f.height as usize);
    let mut samples: Vec<u16> = zeroed(w * h * channels)?;
    let done = if f.precision <= 12 {
        // SAFETY: the same memory as i16: same size, alignment and values.
        let signed = unsafe { std::slice::from_raw_parts_mut(samples.as_mut_ptr() as *mut i16, samples.len()) };
        t.decode12(data, signed, w * channels, layout)
    } else {
        t.decode16(data, &mut samples, w * channels, layout)
    };
    if let Err(words) = no_memory(done)? {
        return Ok(Some(Err(words)));
    }
    // to_rgb8 with the depth: 16 bits `a >> 8`, else `min(a >> (depth - 8), 255)`.
    let shift = depth.min(16) - 8;
    let deep = f.precision > 12;
    let to8 = |v: u16| {
        let v = if deep { v } else { (v as i16).max(0) as u16 };
        (v >> shift).min(255) as u8
    };
    let px = |i: usize| match channels {
        1 => [to8(samples[i]); 3],
        _ => [to8(samples[3 * i]), to8(samples[3 * i + 1]), to8(samples[3 * i + 2])],
    };
    match to {
        Some(mut to) => to.put(px),
        None => {
            pic.rgb = zeroed(w * h * 3)?;
            for (i, d) in pic.rgb.chunks_exact_mut(3).enumerate() {
                d.copy_from_slice(&px(i));
            }
        }
    }
    Ok(Some(Ok(pic)))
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
        assert_eq!(pillow_open(&file(&[&sof(8, 3), &sos])), Opened { layers: 3, scan: true, size: (4, 4) });
        // Markers that end before a scan: opened, nothing to load.
        assert_eq!(pillow_open(&file(&[&sof(8, 1)])), Opened { layers: 1, scan: false, size: (4, 4) });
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
        assert_eq!(pillow_open(&file(&[&[0xFF, 0xFF], &[0xFF, 0x00], &sof(8, 3), &sos])), Opened { layers: 3, scan: true, size: (4, 4) });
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
        assert_eq!(vips_view(&dac).unwrap()[3], 0xEF);
    }
}
