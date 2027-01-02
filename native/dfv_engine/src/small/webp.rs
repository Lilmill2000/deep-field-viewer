//! WebP (PHASE5_DESIGN 4.5, P5-5): what Python reads through libvips'
//! webpload (libwebp; `_plan_vips`, imaging.py:1226-1270), read here.
//!
//! - **At open**: libwebp's demuxer, ported ([`demux`]): the checks
//!   `WebPDemux` makes on the file's chunks (src/demux/demux.c) and the
//!   bitstream headers it reads (`VP8GetInfo`, `VP8LGetInfo`). A file it
//!   refuses is one libvips can't open: Python's words for it (`webp_cut`).
//!   The size is the canvas's; the EXIF chunk gives the way up (`turn`,
//!   IFD0's Orientation, 2 to 8, else 1), never the resolution (libvips
//!   takes none from a WebP: P5-5's probes, 300 dpi in inches, cm or no
//!   unit all give no ppi); ICCP and EXIF count only when the VP8X flags
//!   say they are there, as the demuxer keeps them.
//! - **At load**, into the frame ([`WholeWebp`]):
//!   - a lossy picture by the two stages ([`decode_vp8`]): stage one, the
//!     vendored image-webp's `dfv::Parser` (libwebp's bool decoder and
//!     parse), on the loading thread, a macroblock row at a time into a
//!     ring of rows; stage two on the pool, as a wavefront (row y two
//!     macroblocks behind row y - 1): reconstruction, the loop filter and
//!     the fancy upsampling to RGB, a row of macroblocks at a time straight
//!     into the frame, told to the load as it lands. Its alpha (`ALPH`) is
//!     decoded first and laid on PAGE with the rows;
//!   - a lossless one (`VP8L`) by image-webp's own decoder, a few rows of RGBA at
//!     a time ([`lossless`]), laid on PAGE if it has alpha;
//!   - an animation's first frame on a transparent canvas the size of the
//!     animation (libvips' page 0: the frame's RGBA as decoded, at its
//!     offset, for either blend mode; P5-5's probes), laid on PAGE.
//!
//!   A frame libwebp can't decode (a token partition that runs out) fails
//!   the load in Python's words (Damaged, "unable to read pixels").
//!
//! Alpha as libvips takes it (P5-5's probes and its review's): a still has
//! alpha exactly when the demuxer's format flags (`WEBP_FF_FORMAT_FLAGS`)
//! have `ALPHA_FLAG`: in a VP8X file its alpha flag,
//! whatever the bitstream says (an `ALPH` without the flag is dropped, a
//! `VP8L` alpha bit without it ignored, a cleared bit with it decoded as
//! RGBA all the same); in a simple file the `VP8L` header's alpha bit, from
//! which the demuxer sets the flag. Otherwise the colours are taken as they
//! are.
//!
//! A file the demuxer refuses gets Python's words: libvips' line, then
//! Pillow's, which depends on the first chunk (Pillow's `_accept`): `VP8 `,
//! `VP8L` or `VP8X` reach its decoder, which can't be made; anything else
//! is a file Pillow can't identify, named in Python's `repr` ([`cant_open`]).
//!
//! The frames of an animation are read by [`frames`], at the end of this file.

pub(crate) mod rows;
pub(crate) mod samples;

use std::ops::Range;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread::Thread;
use std::time::Duration;

use image_webp::dfv::{self, Above, Filter, MbInfo, Opacity, Parser, Parts, Pixels, Recon, MB_COEFFS};

use crate::anim::{self, After, Alpha, Canvas, Info, Rect, Shown};
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::how;
use crate::jpeg::scaled::Smaller;
use crate::mapped::Mapped;
use crate::messages;
use crate::paths;
use crate::room;
use crate::rich::read::{blank, upright};
use crate::rich::{Got, More, Picture, Samples};
use crate::sniff::Kind;
use crate::store::{whole_fits, Header, Opaque, Plan, RowsDone, Whole};
use crate::text;
use crate::work::{panic_error, spread, workers_for_in};
use crate::{BAND, PAGE};

// -----------------------------------------------------------------------------
// The demuxer (libwebp src/demux/demux.c, WebPDemux on a whole file).

const ALPHA_FLAG: u32 = 0x10;
const ANIMATION_FLAG: u32 = 0x02;
const ICCP_FLAG: u32 = 0x20;
const EXIF_FLAG: u32 = 0x08;
const XMP_FLAG: u32 = 0x04;
const ALL_VALID_FLAGS: u32 = ALPHA_FLAG | ANIMATION_FLAG | ICCP_FLAG | EXIF_FLAG | XMP_FLAG;
const MAX_CHUNK_PAYLOAD: u64 = u32::MAX as u64 - 8 - 1;
const MAX_IMAGE_AREA: u64 = 1 << 32;

/// A frame's bitstream, as the demuxer found it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Image {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// The `VP8 ` or `VP8L` chunk's payload.
    pub data: Range<usize>,
    pub lossless: bool,
    /// The `ALPH` chunk's payload, when it counts.
    pub alpha: Option<Range<usize>>,
    /// The frame's own alpha, as the demuxer's iterator tells it (an `ALPH`
    /// that counts, or a `VP8L` header's alpha bit). A still's alpha is
    /// decided by [`Demuxed::alpha_flag`], not by this.
    pub has_alpha: bool,
}

/// What libwebp's demuxer gives of a WebP file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Demuxed {
    pub width: u32,
    pub height: u32,
    pub animated: bool,
    pub frames: usize,
    /// `WEBP_FF_FORMAT_FLAGS & ALPHA_FLAG`, which libvips decides a still's
    /// alpha by (RGBA or RGB): a VP8X file's alpha flag; in a simple file
    /// the demuxer sets it from the frame (a `VP8L` header's alpha bit).
    pub alpha_flag: bool,
    pub first: Image,
    pub icc: Option<Range<usize>>,
    pub exif: Option<Range<usize>>,
}

#[derive(Clone, Debug, Default)]
struct FrameRec {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    /// (chunk start, chunk size with its header) of the image and the alpha.
    image: Option<(usize, usize)>,
    alpha: Option<(usize, usize)>,
    has_alpha: bool,
    lossless: bool,
    frame_num: u32,
    complete: bool,
}

impl FrameRec {
    /// The frame in `data`, the file it was found in.
    fn image(&self, data: &[u8]) -> Option<Image> {
        let (start, size) = self.image?;
        let image = Image {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
            data: start + 8..start + 8 + u32::from_le_bytes(data[start + 4..start + 8].try_into().ok()?) as usize,
            lossless: self.lossless,
            alpha: self.alpha.map(|(s, n)| s + 8..s + 8 + (u32::from_le_bytes(data[s + 4..s + 8].try_into().unwrap()) as usize).min(n - 8)),
            has_alpha: self.has_alpha,
        };
        debug_assert!(image.data.end <= start + size);
        Some(image)
    }
}

/// libwebp's `MemBuffer` for a whole file: `buf` ends at the RIFF's end.
struct Mem<'a> {
    buf: &'a [u8],
    start: usize,
}

type Parse<T = ()> = Result<T, ()>;

impl Mem<'_> {
    fn left(&self) -> usize {
        self.buf.len() - self.start
    }

    /// `SizeIsInvalid` (and, the file being whole, "need more data").
    fn size_invalid(&self, size: u64) -> bool {
        size > self.left() as u64
    }

    fn byte(&mut self) -> u8 {
        let b = self.buf[self.start];
        self.start += 1;
        b
    }

    fn le24(&mut self) -> u32 {
        let b = &self.buf[self.start..self.start + 3];
        self.start += 3;
        u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16
    }

    fn le32(&mut self) -> u32 {
        let b = &self.buf[self.start..self.start + 4];
        self.start += 4;
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }
}

struct Demux<'a> {
    mem: Mem<'a>,
    is_ext: bool,
    flags: u32,
    canvas: Option<(u32, u32)>,
    frames: Vec<FrameRec>,
    icc: Option<Range<usize>>,
    exif: Option<Range<usize>>,
}

/// The features `WebPGetFeatures` reads from a `VP8 `/`VP8L` chunk (header
/// included): (width, height, has_alpha), or None where it fails.
fn chunk_features(chunk: &[u8]) -> Option<(u32, u32, bool)> {
    let lossless = &chunk[..4] == b"VP8L";
    let declared = u32::from_le_bytes(chunk[4..8].try_into().ok()?);
    if u64::from(declared) > MAX_CHUNK_PAYLOAD {
        return None;
    }
    let data = &chunk[8..];
    if !lossless {
        // VP8GetInfo.
        if data.len() < 10 || data[3..6] != [0x9d, 0x01, 0x2a] {
            return None;
        }
        let bits = u32::from(data[0]) | u32::from(data[1]) << 8 | u32::from(data[2]) << 16;
        let w = (u32::from(data[7]) << 8 | u32::from(data[6])) & 0x3fff;
        let h = (u32::from(data[9]) << 8 | u32::from(data[8])) & 0x3fff;
        if bits & 1 != 0 || (bits >> 1) & 7 > 3 || (bits >> 4) & 1 == 0 || bits >> 5 >= declared {
            return None;
        }
        if w == 0 || h == 0 {
            return None;
        }
        Some((w, h, false))
    } else {
        // VP8LGetInfo.
        if data.len() < 5 || data[0] != 0x2f || data[4] >> 5 != 0 {
            return None;
        }
        let v = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        Some(((v & 0x3fff) + 1, ((v >> 14) & 0x3fff) + 1, (v >> 28) & 1 == 1))
    }
}

impl<'a> Demux<'a> {
    /// `StoreFrame`.
    fn store_frame(&mut self, frame_num: u32, min_size: u64, f: &mut FrameRec) -> Parse {
        let mem = &mut self.mem;
        if mem.left() < 8 || (mem.left() as u64) < min_size {
            return Err(());
        }
        let (mut alpha_chunks, mut image_chunks) = (0, 0);
        loop {
            let chunk_start = mem.start;
            let fourcc = mem.le32().to_le_bytes();
            let size = u64::from(mem.le32());
            if size > MAX_CHUNK_PAYLOAD {
                return Err(());
            }
            let padded = size + (size & 1);
            if mem.size_invalid(padded) {
                return Err(());
            }
            let chunk_size = 8 + padded as usize;
            let mut done = false;
            match &fourcc {
                b"ALPH" if alpha_chunks == 0 => {
                    alpha_chunks += 1;
                    f.alpha = Some((chunk_start, chunk_size));
                    f.has_alpha = true;
                    f.frame_num = frame_num;
                    mem.start += padded as usize;
                }
                b"VP8L" if alpha_chunks > 0 => return Err(()),
                b"VP8 " | b"VP8L" if image_chunks == 0 => {
                    let (w, h, a) = chunk_features(&mem.buf[chunk_start..chunk_start + chunk_size]).ok_or(())?;
                    image_chunks += 1;
                    f.image = Some((chunk_start, chunk_size));
                    f.width = w;
                    f.height = h;
                    f.has_alpha |= a;
                    f.lossless = &fourcc == b"VP8L";
                    f.frame_num = frame_num;
                    f.complete = true;
                    mem.start += padded as usize;
                }
                _ => {
                    mem.start -= 8;
                    done = true;
                }
            }
            if mem.start == mem.buf.len() {
                return Ok(());
            } else if mem.left() < 8 {
                return Err(());
            }
            if done {
                return Ok(());
            }
        }
    }

    /// `AddFrame`.
    fn add_frame(&mut self, f: FrameRec) -> Parse {
        if self.frames.last().is_some_and(|l| !l.complete) {
            return Err(());
        }
        self.frames.push(f);
        Ok(())
    }

    /// `ParseSingleImage`.
    fn single_image(&mut self) -> Parse {
        if !self.frames.is_empty() || self.mem.size_invalid(8) {
            return Err(());
        }
        let mut f = FrameRec::default();
        self.store_frame(1, 0, &mut f)?;
        if self.flags & ALPHA_FLAG == 0 && f.alpha.is_some() {
            f.alpha = None;
            f.has_alpha = false;
        }
        if !self.is_ext && f.width > 0 && f.height > 0 {
            self.canvas = Some((f.width, f.height));
            if f.has_alpha {
                self.flags |= ALPHA_FLAG;
            }
        }
        self.add_frame(f)
    }

    /// `ParseVP8X` and `ParseVP8XChunks`.
    fn vp8x(&mut self) -> Parse {
        self.is_ext = true;
        let mem = &mut self.mem;
        mem.start += 4;
        let size = u64::from(mem.le32());
        if size > MAX_CHUNK_PAYLOAD || size < 10 {
            return Err(());
        }
        let size = size + (size & 1);
        if mem.size_invalid(size) {
            return Err(());
        }
        self.flags = u32::from(mem.byte());
        mem.start += 3;
        let (w, h) = (1 + mem.le24(), 1 + mem.le24());
        if u64::from(w) * u64::from(h) >= MAX_IMAGE_AREA {
            return Err(());
        }
        self.canvas = Some((w, h));
        mem.start += size as usize - 10;
        if mem.size_invalid(8) {
            return Err(());
        }
        let is_animation = self.flags & ANIMATION_FLAG != 0;
        let mut anim_chunks = 0;
        loop {
            let chunk_start = self.mem.start;
            let fourcc = self.mem.le32().to_le_bytes();
            let size = u64::from(self.mem.le32());
            if size > MAX_CHUNK_PAYLOAD {
                return Err(());
            }
            let padded = size + (size & 1);
            if self.mem.size_invalid(padded) {
                return Err(());
            }
            let payload = chunk_start + 8..chunk_start + 8 + size as usize;
            match &fourcc {
                b"VP8X" => return Err(()),
                b"ALPH" | b"VP8 " | b"VP8L" => {
                    if anim_chunks > 0 || is_animation {
                        return Err(());
                    }
                    self.mem.start -= 8;
                    self.single_image()?;
                }
                b"ANIM" => {
                    if padded < 6 {
                        return Err(());
                    }
                    // (The background colour and loop count: libvips' page 0 uses neither.)
                    anim_chunks += 1;
                    self.mem.start += padded as usize;
                }
                b"ANMF" => {
                    if anim_chunks == 0 {
                        return Err(());
                    }
                    self.animation_frame(padded)?;
                }
                _ => {
                    let keep = match &fourcc {
                        b"ICCP" => self.flags & ICCP_FLAG != 0,
                        b"EXIF" => self.flags & EXIF_FLAG != 0,
                        _ => false,
                    };
                    if keep {
                        let first = if &fourcc == b"ICCP" { &mut self.icc } else { &mut self.exif };
                        first.get_or_insert(payload);
                    }
                    self.mem.start += padded as usize;
                }
            }
            if self.mem.start == self.mem.buf.len() {
                return Ok(());
            } else if self.mem.left() < 8 {
                return Err(());
            }
        }
    }

    /// `ParseAnimationFrame`.
    fn animation_frame(&mut self, chunk_size: u64) -> Parse {
        let is_animation = self.flags & ANIMATION_FLAG != 0;
        if self.mem.size_invalid(16) || chunk_size < 16 {
            return Err(());
        }
        let anmf_payload = chunk_size - 16;
        let mem = &mut self.mem;
        let mut f = FrameRec { x: 2 * mem.le24(), y: 2 * mem.le24(), width: 1 + mem.le24(), height: 1 + mem.le24(), ..Default::default() };
        let _duration = mem.le24();
        let _flags = mem.byte();
        if u64::from(f.width) * u64::from(f.height) >= MAX_IMAGE_AREA {
            return Err(());
        }
        let start = mem.start;
        let num = self.frames.len() as u32 + 1;
        self.store_frame(num, anmf_payload, &mut f)?;
        if (self.mem.start - start) as u64 > anmf_payload {
            return Err(());
        }
        if is_animation && f.frame_num > 0 {
            self.add_frame(f)?;
        }
        Ok(())
    }

    /// `IsValidSimpleFormat` / `IsValidExtendedFormat` for a whole file.
    fn valid(&self) -> bool {
        let Some((cw, ch)) = self.canvas else { return false };
        if cw == 0 || ch == 0 || self.frames.is_empty() {
            return false;
        }
        if !self.is_ext {
            return self.frames[0].width > 0 && self.frames[0].height > 0;
        }
        if self.flags & !ALL_VALID_FLAGS != 0 {
            return false;
        }
        let is_animation = self.flags & ANIMATION_FLAG != 0;
        self.frames.iter().all(|f| {
            if !is_animation && f.frame_num > 1 {
                return false;
            }
            // (A whole file: every frame must be complete.)
            if !f.complete || (f.alpha.is_none() && f.image.is_none()) {
                return false;
            }
            if let (Some(a), Some(i)) = (f.alpha, f.image) {
                if a.0 > i.0 {
                    return false;
                }
            }
            if f.width == 0 || f.height == 0 {
                return false;
            }
            if !is_animation {
                f.x == 0 && f.y == 0 && (f.width, f.height) == (cw, ch)
            } else {
                u64::from(f.width) + u64::from(f.x) <= u64::from(cw) && u64::from(f.height) + u64::from(f.y) <= u64::from(ch)
            }
        })
    }
}

/// libwebp's `WebPDemux` on the whole of `data` (not partial): None where
/// it refuses the file, which libvips then can't open.
pub fn demux(data: &[u8]) -> Option<Demuxed> {
    // ReadHeader.
    if data.len() < 20 || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return None;
    }
    let riff_size = u64::from(u32::from_le_bytes(data[4..8].try_into().ok()?));
    if !(8..=MAX_CHUNK_PAYLOAD).contains(&riff_size) {
        return None;
    }
    let riff_end = riff_size as usize + 8;
    if data.len() < riff_end {
        return None; // partial
    }
    let mut d = Demux {
        mem: Mem { buf: &data[..riff_end], start: 12 },
        is_ext: false,
        flags: 0,
        canvas: None,
        frames: Vec::new(),
        icc: None,
        exif: None,
    };
    if d.mem.left() < 4 {
        return None;
    }
    let tag: [u8; 4] = d.mem.buf[12..16].try_into().ok()?;
    let parsed = match &tag {
        b"VP8 " | b"VP8L" => d.single_image(),
        b"VP8X" => {
            if d.mem.left() < 8 {
                Err(())
            } else {
                d.vp8x()
            }
        }
        _ => Err(()),
    };
    if parsed.is_err() || !d.valid() {
        return None;
    }
    let (width, height) = d.canvas?;
    let first = d.frames[0].image(data)?;
    Some(Demuxed {
        width,
        height,
        animated: d.flags & ANIMATION_FLAG != 0,
        frames: d.frames.len(),
        alpha_flag: d.flags & ALPHA_FLAG != 0,
        first,
        icc: d.icc,
        exif: d.exif,
    })
}

/// The way up libvips reads from a WebP's EXIF chunk, with `Exif\0\0` in
/// front or without it: IFD0's Orientation when 2 to 8, else 1.
pub fn exif_turn(exif: &[u8]) -> u8 {
    let tiff = match exif.strip_prefix(b"Exif") {
        Some(rest) => match rest.strip_prefix(b"\0\0") {
            Some(tiff) => tiff,
            None => return 1,
        },
        None => exif,
    };
    match crate::jpeg::segments::exif_tags(tiff).orientation {
        Some(t @ 2..=8) => t as u8,
        _ => 1,
    }
}

// -----------------------------------------------------------------------------
// The plan.

/// Python's words when libvips can't open the file `path`, whose bytes are
/// `data`, and Pillow can't either. Pillow's WebP reader takes a file only
/// when its first chunk is `VP8 `, `VP8L` or `VP8X` (its `_accept`, on the
/// first 16 bytes), and then can't make its decoder. Any other file no
/// reader of Pillow's takes, and `Image.open` says it can't identify the
/// file by the name it was given: Python's `repr` of `store.file`
/// (`long_path`; `formats.decode` takes `long_path` of it again, which
/// changes nothing). `formats.plain` leaves that name in (the `repr` doubles
/// its backslashes, so the plain name is not found in it) and cuts the line
/// at 300 characters.
fn cant_open(path: &Path, data: &[u8]) -> Error {
    let pillow = match data.get(12..16) {
        Some(b"VP8 " | b"VP8L" | b"VP8X") => "could not create decoder object".to_string(),
        _ => {
            let file = paths::long_path(&paths::short_path(&paths::abspath(path)));
            let said = format!("cannot identify image file {}", text::py_repr(&paths::py_code_points(&file)));
            text::py_plain_cut(&said)
        }
    };
    Error::unreadable(
        messages::unreadable_kind(Kind::Webp.display_name()),
        ["libvips: unable to parse image".to_string(), format!("Pillow: {pillow}")],
    )
    .final_()
}

/// Python's words when libvips opened the file and its pixels could not be read.
fn cant_read() -> Error {
    Error::damaged(messages::damaged_said("unable to read pixels"))
}

/// `cant_read`, but for a lack of memory.
fn undecoded(e: image_webp::DecodingError) -> Error {
    match e {
        image_webp::DecodingError::MemoryLimitExceeded => Error::memory(messages::NO_MEMORY_TO_READ),
        _ => cant_read(),
    }
}

/// What the decode of the first frame takes besides the picture. (libvips' takes 8
/// bytes a pixel, and so did this one: P6-F20b.)
fn scratch(d: &Demuxed) -> u128 {
    let f = &d.first;
    let (w, px) = (f.width as usize, f.width as u128 * f.height as u128);
    // Lossless pixels: those a copy can reach (`dfv::Parts`), and the tables of the blocks.
    let packed = (px * 4).min(9 << 20) + px / 8;
    let alpha = f.alpha.as_ref().map_or(0, |_| px + packed);
    // (A frame beside whose sides the canvas goes on is put there when it is whole.)
    let apart = if f.width == d.width { 0 } else { px * 3 };
    if f.lossless { packed } else { on_the_way(w) as u128 + alpha + apart }
}

/// The header `_plan_vips` gives for a WebP (`w` x `h` stored).
fn header_for(path: &Path, w: u32, h: u32, turn: u8, icc: Option<Vec<u8>>) -> Header {
    let mut header = Header::new(path, Kind::Webp);
    let (uw, uh) = crate::sink::upright_size(turn, w, h);
    header.width = uw;
    header.height = uh;
    header.turn = turn;
    header.bits = 8;
    header.grey = false;
    header.icc = icc;
    header.ppi = None;
    header.band_h = BAND;
    header.streamable = true;
    header.how = HOW.into();
    header
}

/// `Header::how`.
pub(crate) const HOW: &str = "WebP";

/// The way up a file asks for, its profile, and whether some of its first frame may be
/// seen through. (Of an animation the frame itself says it, or leaves a part of the
/// canvas bare.)
fn first_look(data: &[u8], d: &Demuxed) -> (u8, Option<Vec<u8>>, bool) {
    let f = &d.first;
    let alpha = d.alpha_flag || d.animated && (f.has_alpha || (f.width, f.height) != (d.width, d.height));
    (d.exif.clone().map_or(1, |r| exif_turn(&data[r])), d.icc.clone().map(|r| crate::room::profile(&data[r])), alpha)
}

/// `_plan_vips` for a WebP: the header from the demuxer, the pixels at load.
pub(crate) fn plan_webp(path: &Path, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    let data = Mapped::open_later(path, budget.ram, "WebP").map_err(|e| match e.kind {
        ErrorKind::TooBig | ErrorKind::Memory => e.final_(),
        _ => e,
    })?;
    let d = demux(&data).ok_or_else(|| cant_open(path, &data))?;
    let (turn, icc, alpha) = first_look(&data, &d);
    let more = alpha.then_some(More { alpha, bits: 8, brightened: false, measured: Some(false) });
    let mut header = Header { alpha, more, moves: d.animated && d.frames > 1, ..header_for(path, d.width, d.height, turn, icc) };
    let small = if d.animated || d.first.lossless || alpha { 1 } else { make_smaller(&mut header, budget) };
    let scratch = scratch(&d);
    whole_fits(&header, scratch, budget)?;
    let opaque = header.opaque.clone();
    Ok(Some((header, Plan::Whole { decode: Box::new(WholeWebp { data, d, turn, alpha, opaque, small }), scratch })))
}

/// How many of its pixels each way, 8, 4 or 2, a lossy picture is read as one of, where a
/// smaller one will do (`How::enough`, by `jpeg::scaled`'s rule): `header` is that one's then.
/// 1: it is read whole. (Its data are gone through in the same way, so what is wrong with
/// them is found as ever.)
fn make_smaller(header: &mut Header, budget: Budget) -> usize {
    let own = (header.width, header.height);
    let Some(eighths) = Smaller::of(&how::asked(), None, budget).and_then(|s| s.eighths(own, &[1, 2, 4])) else { return 1 };
    header.read_at(eighths);
    header.how = format!("{HOW}, 1/{} of its size", 8 / eighths);
    8 / eighths as usize
}

/// A WebP's first frame, decoded at load into the frame (stored way up).
pub(crate) struct WholeWebp {
    data: Mapped,
    d: Demuxed,
    turn: u8,
    /// Some of it may be seen through.
    alpha: bool,
    opaque: Opaque,
    /// `make_smaller`
    small: usize,
}

/// `RowsDone` that is told nothing.
struct NoMarks;

impl RowsDone for NoMarks {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

/// libvips' `flatten` of one pixel onto PAGE.
#[inline(always)]
fn flat(c: u8, a: u8, page: u8) -> u8 {
    ((u32::from(c) * u32::from(a) + u32::from(page) * (255 - u32::from(a))) / 255) as u8
}

impl WholeWebp {
    fn decode_into(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<(), Error> {
        let d = &self.d;
        let (cw, ch) = (d.width as usize, d.height as usize);
        if out.len() != cw.div_ceil(self.small) * ch.div_ceil(self.small) * 3 {
            return Err(Error::internal("the WebP and the frame differ in size"));
        }
        let f = &d.first;
        let (fw, fh) = (f.width as usize, f.height as usize);
        let data = &self.data[f.data.clone()];
        if !d.animated {
            // A still: the frame is the canvas (the demuxer checked). libvips
            // decodes it to RGBA, and Python lays that on PAGE, exactly when
            // the format flags have alpha (P5-5 review: a VP8X still whose
            // flag and VP8L alpha bit disagree goes by the flag).
            if f.lossless {
                let mut least = 255;
                lossless(data, f.width, f.height, cancel, &mut |y, rgba| {
                    let out = &mut out[y * cw * 3..][..rgba.len() / 4 * 3];
                    least &= if d.alpha_flag { on_page(rgba, out) } else { colours(rgba, out) };
                    rows.rows_done((y + rgba.len() / 4 / cw) as u32);
                })?;
                if least == 255 {
                    self.opaque.tell();
                }
                return Ok(());
            }
            // (Lossy: the demuxer kept the ALPH only with the flag; with the
            // flag and no ALPH, libvips' alpha is 255 everywhere.)
            let alpha = match &f.alpha {
                Some(r) if d.alpha_flag => Some(alpha_plane(&self.data[r.clone()], fw, fh, cancel)?),
                _ => None,
            };
            let alpha = alpha.filter(|a| !is_opaque(a));
            if alpha.is_none() {
                self.opaque.tell();
            }
            let lay = if self.small > 1 { Lay::Small(self.small) } else { Lay::Page(alpha.as_deref()) };
            return decode_vp8_into(data, out, lay, cancel, workers, &|upto| rows.rows_done(upto as u32));
        }
        // An animation's page 0: the first frame's RGBA at its offset on a
        // transparent canvas, laid on PAGE (outside the frame: PAGE).
        for p in out.chunks_exact_mut(3) {
            p.copy_from_slice(&PAGE);
        }
        let mut opaque = (fw, fh) == (cw, ch);
        // The rows of the canvas that it covers.
        let part = &mut out[f.y as usize * cw * 3..][..fh * cw * 3];
        if f.lossless {
            lossless(data, f.width, f.height, cancel, &mut |y, rgba| {
                for (line, row) in part[y * cw * 3..].chunks_exact_mut(cw * 3).zip(rgba.chunks_exact(fw * 4)) {
                    opaque &= on_page(row, &mut line[f.x as usize * 3..][..fw * 3]) == 255;
                }
            })?;
        } else {
            let alpha = match &f.alpha {
                Some(r) => Some(alpha_plane(&self.data[r.clone()], fw, fh, cancel)?),
                None => None,
            };
            opaque &= alpha.as_deref().is_none_or(is_opaque);
            if fw == cw {
                decode_vp8(data, part, alpha.as_deref(), cancel, workers, &|_| {})?;
            } else {
                let mut rgb = anim::zeroed(fw * fh * 3)?;
                decode_vp8(data, &mut rgb, alpha.as_deref(), cancel, workers, &|_| {})?;
                for (line, src) in part.chunks_exact_mut(cw * 3).zip(rgb.chunks_exact(fw * 3)) {
                    line[f.x as usize * 3..][..fw * 3].copy_from_slice(src);
                }
            }
        }
        if opaque {
            self.opaque.tell();
        }
        rows.rows_done(ch as u32);
        Ok(())
    }
}

impl WholeWebp {
    /// The first frame with its transparency, what lies beside it wholly
    /// see-through, upright.
    fn rgba(&self, budget: Budget, cancel: &AtomicI32) -> Result<Picture, Error> {
        let (d, f) = (&self.d, &self.d.first);
        let (cw, fw, fh) = (d.width as usize, f.width as usize, f.height as usize);
        // Beside the picture: its opacity, and the picture once more where it is turned.
        let beside = u64::from(f.alpha.is_some());
        let turned = if self.turn > 1 { cw as u64 * u64::from(d.height) * 4 } else { 0 };
        let work = (beside * fw as u64 * fh as u64).max(turned);
        let mut picture = blank(Kind::Webp, 1, (d.width, d.height), true, 8, work, budget)?;
        let Samples::U8(out) = &mut picture.samples else { return Err(Error::internal("a WebP of other samples")) };
        lay_first(&self.data, d, out, cancel, budget.workers)?;
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        upright(picture, self.turn, budget.workers, cancel)
    }
}

/// The first frame of the file `data` onto its canvas `out`, RGBA.
fn lay_first(data: &[u8], d: &Demuxed, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<(), Error> {
    let f = &d.first;
    let (cw, fw, fh) = (d.width as usize, f.width as usize, f.height as usize);
    let rows = &mut out[f.y as usize * cw * 4..][..fh * cw * 4];
    if !f.lossless {
        let alpha = f.alpha.as_ref().map(|r| alpha_plane(&data[r.clone()], fw, fh, cancel)).transpose()?;
        let at = Rect { x: f.x, y: f.y, w: f.width, h: f.height };
        let laid = Laid { at, cw, alpha: alpha.as_deref(), over: false, cleared: Rect::default() };
        return decode_vp8_into(&data[f.data.clone()], rows, Lay::Canvas(&laid), cancel, workers, &|_| {});
    }
    lossless(&data[f.data.clone()], f.width, f.height, cancel, &mut |y, rgba| {
        for (line, row) in rows[y * cw * 4..].chunks_exact_mut(cw * 4).zip(rgba.chunks_exact(fw * 4)) {
            line[f.x as usize * 4..][..fw * 4].copy_from_slice(row);
        }
    })
}

/// The first frame of a file inside another one (`d`: its demuxer's word), on this thread,
/// onto the canvas `out`, RGBA and clear.
pub(crate) fn first_frame(data: &[u8], d: &Demuxed, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
    lay_first(data, d, out, cancel, 1)?;
    if !first_look(data, d).2 {
        out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    Ok(())
}

/// Nothing can be seen through a plane of opacity.
fn is_opaque(plane: &[u8]) -> bool {
    plane.chunks(4096).all(|c| c.iter().fold(255, |all, a| all & a) == 255)
}

/// The rows of a lossless picture as they come, RGBA: `put(y, rows)`.
fn lossless(data: &[u8], w: u32, h: u32, cancel: &AtomicI32, put: &mut dyn FnMut(usize, &[u8])) -> Result<(), Error> {
    let parts = Parts::new(data, w, h, false).map_err(undecoded)?;
    let went_on = parts.rows(data, &mut parts.start(), h as usize, &mut |y, rows| {
        put(y, rows);
        cancel.load(Ordering::Relaxed) == 0
    });
    if went_on.map_err(undecoded)? { Ok(()) } else { Err(Error::cancelled()) }
}

/// RGBA laid on PAGE; and with every bit gone that isn't set in all of its opacity.
fn on_page(rgba: &[u8], out: &mut [u8]) -> u8 {
    let mut least = 255;
    for (o, p) in out.chunks_exact_mut(3).zip(rgba.chunks_exact(4)) {
        least &= p[3];
        for k in 0..3 {
            o[k] = flat(p[k], p[3], PAGE[k]);
        }
    }
    least
}

/// RGBA's colours as they are, whatever its opacity: `on_page`'s answer for one of 255.
fn colours(rgba: &[u8], out: &mut [u8]) -> u8 {
    dfv::drop_fourth(rgba, out);
    255
}

/// The `ALPH` payload's plane (`w * h`), or the load's failure.
fn alpha_plane(data: &[u8], w: usize, h: usize, cancel: &AtomicI32) -> Result<Vec<u8>, Error> {
    let mut a = anim::zeroed(w * h)?;
    opacity(data, w, h, &mut a, cancel)?;
    Ok(a)
}

/// The `ALPH` payload's plane into `out`.
fn opacity(data: &[u8], w: usize, h: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
    let plane = Opacity::new(data, w as u32, h as u32).map_err(undecoded)?;
    let all = plane.rows(data, &mut plane.start(), h, out, &|| cancel.load(Ordering::Relaxed) == 0);
    if all.map_err(undecoded)? { Ok(()) } else { Err(Error::cancelled()) }
}

impl Whole for WholeWebp {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_into(out, cancel, workers, &NoMarks).map(|()| None)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        self.decode_into(out, cancel, workers, rows).map(|()| None)
    }

    fn rich(&self, _floats: bool, budget: Budget, cancel: &AtomicI32) -> Option<Result<Got, Error>> {
        self.alpha.then(|| self.rgba(budget, cancel).map(Got::shown))
    }
}

// -----------------------------------------------------------------------------
// The two stages of a VP8 frame.

/// Slots in the ring of macroblock rows between the stages: about 390 KB
/// each for photo.webp (its coefficients 250 KB, YUV 125 KB). Rows in use at
/// once: those stage two works on (a wavefront, each two macroblocks behind
/// the one above), the two kept for the colour of the rows below, and the
/// ones stage one has read ahead. (A small frame has fewer: `SMALL`.)
pub const SLOTS: usize = 16;

/// Stage-two helpers on the pool beside the loading thread, at most. Stage
/// one (one thread) is the slower stage on a PC with spare cores: more
/// helpers than keep up with it only wait.
pub const HELPERS: usize = 4;

/// A frame of fewer macroblocks (1600 x 1200 has 7,500) is read in a millisecond or two. There
/// a thread that wakes, a new page and a lock cost as much as what they save: it has fewer
/// slots and helpers, and nobody reads its modes ahead (measured: PHASE6_DESIGN 3, P6-N3b).
const SMALL: usize = 6000;
const SLOTS_SMALL: usize = 8;
const HELPERS_SMALL: usize = 2;

/// Geometry of a frame.
#[derive(Clone, Copy, Debug)]
struct Geo {
    w: usize,
    h: usize,
    mb_w: usize,
    mb_h: usize,
    /// Luma and chroma plane widths (whole macroblocks).
    yw: usize,
    cw: usize,
}

impl Geo {
    fn new(w: usize, h: usize) -> Geo {
        let (mb_w, mb_h) = (w.div_ceil(16), h.div_ceil(16));
        Geo { w, h, mb_w, mb_h, yw: 16 * mb_w, cw: 8 * mb_w }
    }

    fn small(&self) -> bool {
        self.mb_w * self.mb_h < SMALL
    }

    /// The most helpers and slots that pay.
    fn threads(&self) -> (usize, usize) {
        let (helpers, slots) = if self.small() { (HELPERS_SMALL, SLOTS_SMALL) } else { (HELPERS, SLOTS) };
        (helpers.min(self.mb_h.saturating_sub(1)), slots.min(self.mb_h))
    }
}

/// One macroblock row's slot: stage one's modes and coefficients, stage
/// two's reconstructed and filtered YUV, and the row's unfiltered bottom
/// samples (the next row's prediction reads them).
///
/// The buffers are shared between the threads through raw pointers; who
/// touches what when (the wavefront and the ring keep the parts apart):
/// - `mbs`, `coeffs`: stage one while it parses the slot's row (the slot is
///   free: nothing else touches it; whoever holds `Shared::modes` writes the
///   modes, before the loading thread comes to the coefficients), then the
///   row's stage-two worker alone.
/// - `y`, `u`, `v`: the row's worker (its macroblock and the 4 columns left
///   of it); the next row's worker (its top edge: rows 12..16 of luma, 4..8
///   of chroma, of the macroblock above the one it filters, which the row's
///   worker has passed by two macroblocks); the colour of this row and of
///   the row above (read only, once the rows they need are filtered: the
///   row above reads chroma row 0 alone, which the next row never writes).
/// - `ty`, `tu`, `tv`: the row's worker writes a macroblock's part, then
///   tells its progress; the next row's worker reads parts the progress
///   covers.
struct Slot {
    mbs: *mut MbInfo,
    coeffs: *mut i16,
    y: *mut u8,
    u: *mut u8,
    v: *mut u8,
    ty: *mut u8,
    tu: *mut u8,
    tv: *mut u8,
    /// 0: not touched yet; 1: being faulted in; 2: ready.
    state: AtomicU8,
    /// What the planes' pointers point into (dropped with the slot); in a `Ring` nothing.
    _own: Vec<u8>,
}

// SAFETY: the buffers are only reached through the pointers, under the rules
// above (each byte has one writer at a time, and readers come after it).
unsafe impl Send for Slot {}
unsafe impl Sync for Slot {}

impl Slot {
    /// The planes and the unfiltered bottom samples.
    fn bytes(g: &Geo) -> usize {
        16 * g.yw + 2 * 8 * g.cw + g.yw + 4 + 2 * g.cw
    }

    /// One of planes only: nothing may be parsed into it.
    fn planes(g: &Geo) -> Result<Slot, Error> {
        Ok(Slot::own(g, anim::zeroed(Slot::bytes(g))?))
    }

    /// Another one of the same planes.
    fn copy(&self, g: &Geo) -> Result<Slot, Error> {
        let mut bytes = anim::room(Slot::bytes(g))?;
        bytes.extend_from_slice(&self._own);
        Ok(Slot::own(g, bytes))
    }

    fn own(g: &Geo, mut bytes: Vec<u8>) -> Slot {
        // SAFETY: `bytes` long, and the slot's own.
        let slot = unsafe { Slot::at(g, std::ptr::dangling_mut(), std::ptr::dangling_mut(), bytes.as_mut_ptr()) };
        Slot { _own: bytes, ..slot }
    }

    /// # Safety
    /// At `b` are `Slot::bytes`, for as long as the slot is used.
    unsafe fn at(g: &Geo, mbs: *mut MbInfo, coeffs: *mut i16, b: *mut u8) -> Slot {
        let (ny, nc, nty) = (16 * g.yw, 8 * g.cw, g.yw + 4);
        // SAFETY: offsets inside of those.
        let (y, u, v, ty, tu, tv) = unsafe {
            (b, b.add(ny), b.add(ny + nc), b.add(ny + 2 * nc), b.add(ny + 2 * nc + nty), b.add(ny + 2 * nc + nty + g.cw))
        };
        Slot {
            mbs,
            coeffs,
            y,
            u,
            v,
            ty,
            tu,
            tv,
            state: AtomicU8::new(0),
            _own: Vec::new(),
        }
    }

    /// Touch every page of the slot's coefficients and planes, so that the
    /// first parse into it does not take the page faults (a pool task).
    ///
    /// # Safety
    /// Only while no one else touches the slot (state 1, set by the caller).
    unsafe fn fault_in(&self, g: &Geo) {
        let touch = |p: *mut u8, n: usize| {
            for k in (0..n).step_by(4096) {
                std::ptr::write_volatile(p.add(k), 0);
            }
        };
        touch(self.coeffs.cast(), g.mb_w * MB_COEFFS * 2);
        touch(self.y, Slot::bytes(g));
    }

    /// Bring the slot in for the parser: fault it in unless a helper has.
    fn ready(&self, g: &Geo) {
        loop {
            match self.state.compare_exchange(0, 1, Ordering::Acquire, Ordering::Acquire) {
                Ok(_) => {
                    // SAFETY: state 1 is ours.
                    unsafe { self.fault_in(g) };
                    self.state.store(2, Ordering::Release);
                    return;
                }
                Err(2) => return,
                Err(_) => std::hint::spin_loop(),
            }
        }
    }

    /// # Safety
    /// The caller has the slot's modes and coefficients to itself.
    #[allow(clippy::mut_from_ref)]
    unsafe fn parsed(&self, g: &Geo) -> (&mut [MbInfo], &mut [i16]) {
        (std::slice::from_raw_parts_mut(self.mbs, g.mb_w), std::slice::from_raw_parts_mut(self.coeffs, g.mb_w * MB_COEFFS))
    }

    /// Plane row `r` of luma (`p` 0), U (1) or V (2), from column `c`.
    ///
    /// # Safety
    /// No one writes those bytes while the slice lives.
    unsafe fn row(&self, g: &Geo, p: usize, r: usize, c: usize, n: usize) -> &[u8] {
        let (base, stride) = match p {
            0 => (self.y, g.yw),
            1 => (self.u, g.cw),
            _ => (self.v, g.cw),
        };
        std::slice::from_raw_parts(base.add(r * stride + c), n)
    }

    /// Copy `src` into the unfiltered bottom samples (`p` as in `row`).
    ///
    /// # Safety
    /// No one else reads or writes those bytes meanwhile.
    unsafe fn put_top(&self, p: usize, c: usize, src: &[u8]) {
        let base = match p {
            0 => self.ty,
            1 => self.tu,
            _ => self.tv,
        };
        std::ptr::copy_nonoverlapping(src.as_ptr(), base.add(c), src.len());
    }

    /// # Safety
    /// As `row`.
    unsafe fn top(&self, p: usize, c: usize, n: usize) -> &[u8] {
        let base = match p {
            0 => self.ty,
            1 => self.tu,
            _ => self.tv,
        };
        std::slice::from_raw_parts(base.add(c), n)
    }
}

/// Slots of rows that are parsed. What they point into is asked for in one piece each, not
/// slot by slot: of a wide picture a slot has 400 KB of coefficients and 200 of planes, too
/// little to be told "no" and, sixteen times, more than is held back (P6-W5c).
struct Ring {
    slots: Vec<Slot>,
    /// What the slots point into.
    _own: (Vec<MbInfo>, Vec<i16>, Vec<u8>),
}

impl Ring {
    fn new(g: &Geo, n: usize) -> Result<Ring, Error> {
        let (coeffs, planes) = (g.mb_w * MB_COEFFS, Slot::bytes(g));
        let mut own = (Vec::new(), room::filled::<i16>(n * coeffs)?, room::filled::<u8>(n * planes)?);
        room::more(&mut own.0, n * g.mb_w)?;
        own.0.resize(n * g.mb_w, MbInfo::default());
        let (m, c, p) = (own.0.as_mut_ptr(), own.1.as_mut_ptr(), own.2.as_mut_ptr());
        // SAFETY: slot k's part of each; the ring keeps them.
        let slot = |k| unsafe { Slot::at(g, m.add(k * g.mb_w), c.add(k * coeffs), p.add(k * planes)) };
        Ok(Ring { slots: (0..n).map(slot).collect(), _own: own })
    }
}

/// A worker's buffers for stage two.
struct Work {
    recon: Recon,
}

impl Work {
    fn new(g: &Geo) -> Work {
        Work { recon: Recon::new(g.mb_w) }
    }
}

/// Stage two of macroblock (x, y): reconstruct it, keep its unfiltered
/// bottom samples, filter it, and put it in its slot.
///
/// # Safety
/// Row y - 1 has been through stage two up to macroblock x + 1 (all of it
/// on the right edge); the caller is row y's worker (`Slot`'s rules).
#[allow(clippy::too_many_arguments)]
unsafe fn mb_two(g: &Geo, filter: Filter, cur: &Slot, prev: Option<&Slot>, info: &MbInfo, coeffs: &mut [i16], w: &mut Work, x: usize, y: usize) {
    let above = prev.map(|p| Above { y: p.top(0, 16 * x, 20), u: p.top(1, 8 * x, 8), v: p.top(2, 8 * x, 8) });
    if x == 0 {
        w.recon.begin_row(y);
    }
    w.recon.mb(x, y, info, coeffs, above);
    let r = &w.recon;
    cur.put_top(0, 16 * x, r.y_row(15));
    let (u7, v7) = r.uv_rows(7);
    cur.put_top(1, 8 * x, u7);
    cur.put_top(2, 8 * x, v7);
    let at = |s: &Slot| {
        // SAFETY: the macroblock's place in the slot's planes.
        let (y, u, v) = unsafe { (s.y.add(16 * x), s.u.add(8 * x), s.v.add(8 * x)) };
        Pixels { y, u, v, y_stride: g.yw, uv_stride: g.cw }
    };
    // SAFETY: by the caller's word (and `Slot`'s rules) they are this worker's.
    unsafe { r.finish(info, filter, x, y, at(cur), at(prev.unwrap_or(cur))) };
}

/// Where a frame's pixels go.
#[derive(Clone, Copy)]
enum Lay<'a> {
    /// RGB, rows packed, laid on PAGE with the frame's alpha plane when given.
    Page(Option<&'a [u8]>),
    /// Into the canvas of an animation: its rows that the frame covers.
    Canvas(&'a Laid<'a>),
    /// RGB, rows packed, a pixel for so many each way (8, 4 or 2).
    Small(usize),
}

impl Lay<'_> {
    /// Bytes from row to row of `out`, for a frame `w` wide.
    fn stride(&self, w: usize) -> usize {
        match self {
            Lay::Page(_) => w * 3,
            Lay::Canvas(laid) => laid.cw * 4,
            Lay::Small(n) => w.div_ceil(*n) * 3,
        }
    }

    /// Rows of `out` for `rows` of the frame.
    fn rows(&self, rows: usize) -> usize {
        match self {
            Lay::Small(n) => rows.div_ceil(*n),
            _ => rows,
        }
    }
}

/// The colours of macroblock row `r` (luma rows `16r..` of the frame) into
/// `out` (those rows), as `lay` says. `slot(k)`: the slot of macroblock row k.
///
/// # Safety
/// Rows r - 1 (if any), r and r + 1 (if any) are through stage two, and
/// nothing writes the bytes read (`Slot`'s rules).
unsafe fn rgb_rows<'s>(g: &Geo, r: usize, slot: impl Fn(usize) -> &'s Slot, out: &mut [u8], lay: Lay) {
    if let Lay::Small(n) = lay {
        return small_rows(g, r, slot(r), out, n);
    }
    let (w, h) = (g.w, g.h);
    let cwr = w.div_ceil(2);
    let chroma = |c: usize| {
        let s = slot(c / 8);
        (s.row(g, 1, c % 8, 0, cwr), s.row(g, 2, c % 8, 0, cwr))
    };
    let s = slot(r);
    // A frame's row before it is laid over the canvas's.
    let mut row = vec![0; if matches!(lay, Lay::Canvas(l) if l.over) { 4 * w } else { 0 }];
    for (j, line) in out.chunks_exact_mut(lay.stride(w)).enumerate() {
        let yy = 16 * r + j;
        let (c1, c2) = dfv::chroma_rows(yy, h);
        let (u1, v1) = chroma(c1);
        let (u2, v2) = match c2 {
            Some(c) => {
                let (u, v) = chroma(c);
                (Some(u), Some(v))
            }
            None => (None, None),
        };
        let luma = s.row(g, 0, j, 0, w);
        let alpha = match lay {
            Lay::Page(alpha) => alpha,
            Lay::Canvas(laid) => {
                let px = if laid.over { &mut row[..] } else { laid.part(line) };
                dfv::rgba_row(luma, u1, v1, u2, v2, px);
                match laid.alpha {
                    Some(a) => px.chunks_exact_mut(4).zip(&a[yy * w..]).for_each(|(p, &a)| p[3] = a),
                    None => px.chunks_exact_mut(4).for_each(|p| p[3] = 255),
                }
                if laid.over {
                    laid.put(yy, &row, line);
                }
                continue;
            }
            Lay::Small(_) => return,
        };
        dfv::rgb_row(luma, u1, v1, u2, v2, line);
        if let Some(a) = alpha {
            lay_on_page(line, &a[yy * w..(yy + 1) * w]);
        }
    }
}

/// `rgb_rows` of a smaller picture: a pixel for `n` each way, of their means. (Colours that are
/// halved in the file need no doubling then.)
///
/// # Safety
/// As `rgb_rows`.
unsafe fn small_rows(g: &Geo, r: usize, s: &Slot, out: &mut [u8], n: usize) {
    let w = g.w.div_ceil(n);
    let (mut sums, mut planes) = (vec![0u16; g.w], vec![0u8; 3 * w]);
    for (j, line) in out.chunks_exact_mut(3 * w).enumerate() {
        for (p, out) in planes.chunks_exact_mut(w).enumerate() {
            // (Only what is inside of the picture.)
            let (n, wide, high) = if p == 0 { (n, g.w, g.h) } else { (n / 2, g.w.div_ceil(2), g.h.div_ceil(2)) };
            let (from, there) = (j * n, high - r * if p == 0 { 16 } else { 8 });
            means(n, (from..there.min(from + n)).map(|k| s.row(g, p, k, 0, wide)), &mut sums[..wide], out);
        }
        let (y, uv) = planes.split_at(w);
        let (u, v) = uv.split_at(w);
        dfv::rgb_each(y, u, v, line);
    }
}

/// The means of `rows`, `n` samples across each.
fn means<'r>(n: usize, mut rows: impl ExactSizeIterator<Item = &'r [u8]>, sums: &mut [u16], out: &mut [u8]) {
    let high = rows.len();
    if n == 1 {
        return rows.by_ref().for_each(|row| out.copy_from_slice(row));
    }
    sums.fill(0);
    for row in rows {
        for (sum, &v) in sums.iter_mut().zip(row) {
            *sum += u16::from(v);
        }
    }
    match n {
        2 => across::<2>(sums, high, out),
        4 => across::<4>(sums, high, out),
        _ => across::<8>(sums, high, out),
    }
}

/// The means of `N` sums each (the last one's of what is left), each sum one of `high` samples.
#[inline(always)]
fn across<const N: usize>(sums: &[u16], high: usize, out: &mut [u8]) {
    let (whole, rest) = sums.as_chunks::<N>();
    let mean = |sums: &[u16]| {
        let n = (sums.len() * high) as u32;
        ((sums.iter().map(|&s| u32::from(s)).sum::<u32>() + n / 2) / n) as u8
    };
    if (N * high).is_power_of_two() {
        let (half, shift) = ((N * high / 2) as u16, (N * high).trailing_zeros());
        for (out, sums) in out.iter_mut().zip(whole) {
            *out = ((sums.iter().sum::<u16>() + half) >> shift) as u8;
        }
    } else {
        out.iter_mut().zip(whole).for_each(|(out, sums)| *out = mean(sums));
    }
    if let (false, Some(last)) = (rest.is_empty(), out.last_mut()) {
        *last = mean(rest);
    }
}

/// RGB laid on PAGE by its opacity.
fn lay_on_page(rgb: &mut [u8], alpha: &[u8]) {
    for (p, &a) in rgb.chunks_exact_mut(3).zip(alpha) {
        if a != 255 {
            for k in 0..3 {
                p[k] = flat(p[k], a, PAGE[k]);
            }
        }
    }
}

/// How a decode of the two stages stopped early.
fn stopped(e: Option<Error>, cancel: &AtomicI32) -> Error {
    if cancel.load(Ordering::Acquire) != 0 {
        return Error::cancelled();
    }
    e.unwrap_or_else(cant_read)
}

/// What the threads of a decode tell each other (under `Shared::m`).
struct State {
    /// Rows parsed (stage one), and rows handed to stage two.
    parsed: usize,
    claimed: usize,
    /// Per row, whether its colour is in `out`; how many from the top are.
    rgb: Vec<bool>,
    rgb_upto: usize,
    failed: Option<Error>,
}

struct Shared<'a> {
    /// The first partition and the rows of it that are read, into their slots: by a helper
    /// that has nothing to do, else by the loading thread when it comes there.
    modes: Mutex<(dfv::Modes<'a>, usize)>,
    g: Geo,
    filter: Filter,
    ring: Ring,
    m: Mutex<State>,
    /// Where helpers wait for a parsed row, and the loading thread for a free slot.
    parsed: Condvar,
    freed: Condvar,
    /// A helper has come: until then the loading thread does both stages.
    helped: AtomicBool,
    /// Per row, its macroblocks through stage two.
    progress: Vec<AtomicUsize>,
    /// Per row, the progress the next row's worker waits for (0: none) and
    /// that worker's thread.
    wants: Vec<AtomicUsize>,
    waiter: Vec<Mutex<Option<Thread>>>,
    stop: AtomicBool,
    cancel: &'a AtomicI32,
    chunks: Vec<Mutex<Option<&'a mut [u8]>>>,
    lay: Lay<'a>,
    rows_done: &'a (dyn Fn(usize) + Sync),
}

impl Shared<'_> {
    fn slot(&self, row: usize) -> &Slot {
        &self.ring.slots[row % self.ring.slots.len()]
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.m.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn fail(&self, e: Error) {
        let mut s = self.lock();
        s.failed.get_or_insert(e);
        self.stop.store(true, Ordering::SeqCst);
        drop(s);
        self.parsed.notify_all();
        self.freed.notify_all();
        for w in &self.waiter {
            if let Some(t) = w.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                t.unpark();
            }
        }
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.cancel.load(Ordering::Relaxed) != 0
    }

    /// Wait until row `row` is through stage two up to `need` macroblocks;
    /// false when the decode stops.
    fn wait_progress(&self, row: usize, need: usize) -> bool {
        let p = &self.progress[row];
        for _ in 0..200 {
            if p.load(Ordering::Acquire) >= need {
                return true;
            }
            std::hint::spin_loop();
        }
        loop {
            self.wants[row].store(need, Ordering::SeqCst);
            if p.load(Ordering::SeqCst) >= need {
                self.wants[row].store(0, Ordering::Relaxed);
                return true;
            }
            if self.stopping() {
                return false;
            }
            std::thread::park_timeout(Duration::from_millis(2));
        }
    }

    /// Tell row `row`'s progress (`done` macroblocks), waking its waiter.
    fn tell_progress(&self, row: usize, done: usize) {
        self.progress[row].store(done, Ordering::SeqCst);
        let want = self.wants[row].load(Ordering::SeqCst);
        if want != 0 && done >= want {
            if let Some(t) = self.waiter[row].lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                t.unpark();
            }
        }
    }

    /// Stage two of row `y`, then the colour of the row above (and of row
    /// y itself when it is the last).
    fn row_two(&self, y: usize, w: &mut Work) {
        let g = &self.g;
        if y > 0 {
            *self.waiter[y - 1].lock().unwrap_or_else(|p| p.into_inner()) = Some(std::thread::current());
        }
        let cur = self.slot(y);
        let prev = (y > 0).then(|| self.slot(y - 1));
        // SAFETY: row y's modes and coefficients are this worker's (Slot).
        let (mbs, coeffs) = unsafe { cur.parsed(g) };
        for x in 0..g.mb_w {
            if y > 0 && !self.wait_progress(y - 1, (x + 2).min(g.mb_w)) {
                return;
            }
            // SAFETY: row y - 1 is far enough on (waited above).
            unsafe {
                mb_two(g, self.filter, cur, prev, &mbs[x], &mut coeffs[x * MB_COEFFS..(x + 1) * MB_COEFFS], w, x, y);
            }
            self.tell_progress(y, x + 1);
        }
        if y > 0 {
            self.rgb(y - 1);
        }
        if y + 1 == g.mb_h {
            self.rgb(y);
        }
    }

    /// The colour of macroblock row `r`, then the rows told done.
    fn rgb(&self, r: usize) {
        let Some(out) = self.chunks[r].lock().unwrap_or_else(|p| p.into_inner()).take() else {
            self.fail(Error::internal("a row of the WebP was coloured twice"));
            return;
        };
        // SAFETY: rows r - 1 to r + 1 are through stage two (the caller
        // finished row r + 1, or r is the last row), and none of the bytes
        // read is written by anyone now (Slot).
        unsafe { rgb_rows(&self.g, r, |k| self.slot(k), out, self.lay) };
        let mut s = self.lock();
        s.rgb[r] = true;
        let before = s.rgb_upto;
        while s.rgb_upto < self.g.mb_h && s.rgb[s.rgb_upto] {
            s.rgb_upto += 1;
        }
        if s.rgb_upto != before {
            if s.failed.is_none() {
                // (Under the lock, so the calls come in order.)
                (self.rows_done)(self.lay.rows((16 * s.rgb_upto).min(self.g.h)));
            }
            drop(s);
            self.freed.notify_one();
        }
    }

    /// Whether slot of row `r` is free for stage one.
    fn free_for(&self, s: &State, r: usize) -> bool {
        let n = self.ring.slots.len();
        r < n || s.rgb_upto >= r + 2 - n
    }

    /// Read the modes of the rows up to `row`; false if they end before.
    fn modes_to(&self, row: usize) -> bool {
        let mut m = self.modes.lock().unwrap_or_else(|p| p.into_inner());
        while m.1 <= row {
            let slot = self.slot(m.1);
            // SAFETY: the slot is free, and the lock is ours (Slot's rules).
            let mbs = unsafe { std::slice::from_raw_parts_mut(slot.mbs, self.g.mb_w) };
            if m.0.row(mbs).is_err() {
                return false;
            }
            m.1 += 1;
        }
        true
    }

    /// Read modes ahead, as far as there are slots.
    fn modes_ahead(&self) {
        // (Where they end too soon the loading thread finds out, when it comes there.)
        while !self.stopping() {
            let next = self.modes.lock().unwrap_or_else(|p| p.into_inner()).1;
            // (By itself: nobody waits for the state while modes are read.)
            let free = next < self.g.mb_h && self.free_for(&self.lock(), next);
            if !free || !self.modes_to(next) {
                return;
            }
        }
    }

    /// Take the next row for stage two, if it is parsed (`parsed_only`) or
    /// any; None when every row is taken (or the decode stops).
    fn claim(&self, parsed_only: bool) -> Option<usize> {
        let mut s = self.lock();
        loop {
            if s.failed.is_some() || self.stopping() || s.claimed == self.g.mb_h {
                return None;
            }
            if s.claimed < s.parsed {
                s.claimed += 1;
                return Some(s.claimed - 1);
            }
            if parsed_only {
                return None;
            }
            s = self.parsed.wait(s).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Wakes whoever waits, to look at the stop flag: that is set from elsewhere, without
    /// a word here. (Behind the lock: one that has just looked waits by now.)
    fn wake(&self) {
        drop(self.lock());
        self.parsed.notify_all();
        self.freed.notify_all();
    }

    /// A pool helper: rows until none is left, or the decode stops. (Then the row that the
    /// loading thread waits for may never come: it waited for ever, P6-W5c.)
    fn helper(&self) {
        self.rows();
        self.wake();
    }

    fn rows(&self) {
        self.helped.store(true, Ordering::Relaxed);
        let mut w = None;
        while let Some(y) = self.claim(false) {
            let w = w.get_or_insert_with(|| Work::new(&self.g));
            let row = || {
                self.row_two(y, w);
                if !self.g.small() {
                    self.modes_ahead();
                }
            };
            if let Err(p) = catch_unwind(AssertUnwindSafe(row)) {
                self.fail(panic_error(p));
                return;
            }
        }
    }

    /// The loading thread: stage one, and stage two when stage one waits
    /// for a slot, and after it.
    fn lead(&self, tokens: &mut dfv::Tokens, w: &mut Work) -> Result<(), Error> {
        let g = &self.g;
        let mut next = 0;
        loop {
            if self.stopping() {
                return Ok(());
            }
            if next < g.mb_h {
                let free = self.free_for(&self.lock(), next);
                if free {
                    let slot = self.slot(next);
                    slot.ready(g);
                    if !self.modes_to(next) {
                        return Err(cant_read());
                    }
                    // SAFETY: the slot is free, and its modes are read (Slot's rules).
                    let (mbs, coeffs) = unsafe { slot.parsed(g) };
                    for (x, (mb, coeffs)) in mbs.iter_mut().zip(coeffs.as_chunks_mut().0).enumerate() {
                        tokens.mb(x, mb, coeffs).map_err(|_| cant_read())?;
                    }
                    next += 1;
                    self.lock().parsed = next;
                    self.parsed.notify_one();
                    while !self.helped.load(Ordering::Relaxed) {
                        let Some(y) = self.claim(true) else { break };
                        self.row_two(y, w);
                    }
                    continue;
                }
            }
            if let Some(y) = self.claim(true) {
                self.row_two(y, w);
                continue;
            }
            let mut s = self.lock();
            if s.claimed == g.mb_h || s.failed.is_some() {
                return Ok(());
            }
            // Nothing to do here until a row's colour frees a slot.
            if next < g.mb_h && !self.free_for(&s, next) && s.claimed == s.parsed && !self.stopping() {
                s = self.freed.wait(s).unwrap_or_else(|p| p.into_inner());
            }
            drop(s);
        }
    }
}

/// Macroblocks that go through both stages together where one thread does both: few enough
/// that their coefficients stay in the nearest cache, and not one by one, which is a
/// little slower (each stage has the processor's guesses to itself for a while).
const TOGETHER: usize = 32;

/// Both stages by one thread. Only planes are kept, of three rows (or all, if there are fewer).
struct Alone {
    ring: Vec<Slot>,
    mbs: Vec<MbInfo>,
    work: Work,
}

impl Alone {
    /// `ring`: the one it goes on with, or none.
    fn new(g: &Geo, ring: Vec<Slot>) -> Result<Alone, Error> {
        let mut alone = Alone { ring, mbs: Vec::new(), work: Work::new(g) };
        while alone.ring.len() < g.mb_h.min(3) {
            alone.ring.push(Slot::planes(g)?);
        }
        room::more(&mut alone.mbs, g.mb_w)?;
        alone.mbs.resize(g.mb_w, MbInfo::default());
        Ok(alone)
    }

    /// The next row, `y`, through both.
    fn row(&mut self, parser: &mut Parser, g: &Geo, y: usize) -> Result<(), Error> {
        let (cur, prev) = (&self.ring[y % 3], (y > 0).then(|| &self.ring[(y - 1) % 3]));
        parser.modes.row(&mut self.mbs).map_err(|_| cant_read())?;
        let mut coeffs = [[0; MB_COEFFS]; TOGETHER];
        for (k, mbs) in self.mbs.chunks_mut(TOGETHER).enumerate() {
            let k = k * TOGETHER;
            for (x, (mb, coeffs)) in mbs.iter_mut().zip(&mut coeffs).enumerate() {
                parser.tokens.mb(k + x, mb, coeffs).map_err(|_| cant_read())?;
            }
            for (x, (mb, coeffs)) in mbs.iter().zip(&mut coeffs).enumerate() {
                // SAFETY: one thread, rows in order.
                unsafe { mb_two(g, parser.filter, cur, prev, mb, coeffs, &mut self.work, k + x, y) };
            }
        }
        Ok(())
    }

    /// The colours of row `r`, when the one after it is through.
    fn rgb(&self, g: &Geo, r: usize, out: &mut [u8], lay: Lay) {
        // SAFETY: one thread; rows r - 1 to r + 1 are the ring's.
        unsafe { rgb_rows(g, r, |k| &self.ring[k % 3], out, lay) };
    }

    fn whole(g: &Geo, parser: &mut Parser, out: &mut [u8], lay: Lay, cancel: &AtomicI32, rows_done: &dyn Fn(usize)) -> Result<(), Error> {
        let mut alone = Alone::new(g, Vec::new())?;
        let mut out = out.chunks_mut(lay.rows(16) * lay.stride(g.w)).enumerate();
        for y in 0..=g.mb_h {
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            if y < g.mb_h {
                alone.row(parser, g, y)?;
            }
            if y > 0 {
                let Some((r, out)) = out.next() else { break };
                alone.rgb(g, r, out, lay);
                rows_done(lay.rows((16 * y).min(g.h)));
            }
        }
        if cancel.load(Ordering::Acquire) != 0 { Err(Error::cancelled()) } else { Ok(()) }
    }
}

/// Decode the `VP8 ` payload `data` into `out` (its RGB, rows packed),
/// laid on PAGE with `alpha` (one byte a pixel) when given, by the two
/// stages, on at most `workers` threads (the calling one included).
/// `rows_done(upto)` is called in order of `upto` as rows `0..upto` land.
pub fn decode_vp8(
    data: &[u8],
    out: &mut [u8],
    alpha: Option<&[u8]>,
    cancel: &AtomicI32,
    workers: usize,
    rows_done: &(dyn Fn(usize) + Sync),
) -> Result<(), Error> {
    decode_vp8_into(data, out, Lay::Page(alpha), cancel, workers, rows_done)
}

/// `decode_vp8`, its pixels laid into `out` as `lay` says.
fn decode_vp8_into(
    data: &[u8],
    out: &mut [u8],
    lay: Lay,
    cancel: &AtomicI32,
    workers: usize,
    rows_done: &(dyn Fn(usize) + Sync),
) -> Result<(), Error> {
    let mut parser = Parser::new(data).map_err(|_| cant_read())?;
    let g = Geo::new(usize::from(parser.width), usize::from(parser.height));
    let (stride, alpha) = match lay {
        Lay::Page(alpha) => (lay.stride(g.w), alpha),
        Lay::Canvas(laid) if (laid.at.w as usize, laid.at.h as usize) == (g.w, g.h) => (lay.stride(g.w), laid.alpha),
        Lay::Canvas(_) => return Err(cant_read()),
        Lay::Small(_) => (lay.stride(g.w), None),
    };
    if g.w == 0 || g.h == 0 || out.len() != lay.rows(g.h) * stride || alpha.is_some_and(|a| a.len() < g.w * g.h) {
        return Err(cant_read());
    }
    let (most, slots) = g.threads();
    let helpers = workers.saturating_sub(1).min(most);
    // (Without the memory for them this thread does alone, with a tenth of it.)
    let ring = (helpers > 0).then(|| Ring::new(&g, slots).ok()).flatten();
    let Some(ring) = ring else {
        let whole = || Alone::whole(&g, &mut parser, out, lay, cancel, rows_done);
        return catch_unwind(AssertUnwindSafe(whole)).unwrap_or_else(|p| Err(panic_error(p)));
    };
    let Parser { modes, mut tokens, filter, .. } = parser;
    let shared = Shared {
        modes: Mutex::new((modes, 0)),
        g,
        filter,
        ring,
        m: Mutex::new(State { parsed: 0, claimed: 0, rgb: vec![false; g.mb_h], rgb_upto: 0, failed: None }),
        parsed: Condvar::new(),
        freed: Condvar::new(),
        helped: AtomicBool::new(false),
        progress: (0..g.mb_h).map(|_| AtomicUsize::new(0)).collect(),
        wants: (0..g.mb_h).map(|_| AtomicUsize::new(0)).collect(),
        waiter: (0..g.mb_h).map(|_| Mutex::new(None)).collect(),
        stop: AtomicBool::new(false),
        cancel,
        chunks: out.chunks_mut(lay.rows(16) * stride).map(|c| Mutex::new(Some(c))).collect(),
        lay,
        rows_done,
    };
    let sh = &shared;
    let mut lead = |w: &mut Work| match catch_unwind(AssertUnwindSafe(|| sh.lead(&mut tokens, w))) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => sh.fail(e),
        Err(p) => sh.fail(panic_error(p)),
    };
    let pool = dfv_core::api::pool_for(helpers);
    let n = pool.free().max(1).min(helpers);
    pool.in_place_scope(|s| {
        // The partitions' pages, read ahead of stage one (a mapped file's
        // pages fault in on first touch).
        s.spawn(|_| {
            let mut sum = 0u8;
            for page in data.chunks(4096) {
                // SAFETY: a valid byte of the slice.
                sum = sum.wrapping_add(unsafe { std::ptr::read_volatile(&page[0]) });
            }
            std::hint::black_box(sum);
        });
        // The slots stage one has not reached yet, faulted in (by one: each task wakes a thread).
        s.spawn(move |_| {
            for slot in sh.ring.slots.iter().skip(1) {
                if slot.state.compare_exchange(0, 1, Ordering::Acquire, Ordering::Acquire).is_ok() {
                    // SAFETY: state 1 is ours.
                    unsafe { slot.fault_in(&sh.g) };
                    slot.state.store(2, Ordering::Release);
                }
            }
        });
        for _ in 0..n {
            s.spawn(move |_| sh.helper());
        }
        lead(&mut Work::new(&g));
        // Stage one is done (or stopped): wake the helpers waiting on it.
        sh.wake();
    });
    let s = shared.m.into_inner().unwrap_or_else(|p| p.into_inner());
    if s.failed.is_some() || cancel.load(Ordering::Acquire) != 0 || s.rgb_upto != g.mb_h {
        return Err(stopped(s.failed, cancel));
    }
    Ok(())
}

/// Step 1 of P5-5 (PHASE5_DESIGN 4.5): stage one alone on `data`, the
/// coefficients of each row cleared after it as stage two would (the
/// parsed rows are dropped). Gives the macroblock rows parsed.
pub fn stage_one_alone(data: &[u8]) -> Result<usize, Error> {
    let mut parser = Parser::new(data).map_err(|_| cant_read())?;
    let g = Geo::new(usize::from(parser.width), usize::from(parser.height));
    let mut mbs = vec![MbInfo::default(); g.mb_w];
    let mut coeffs = vec![0i16; g.mb_w * MB_COEFFS];
    for _ in 0..g.mb_h {
        parser.parse_row(&mut mbs, &mut coeffs).map_err(|_| cant_read())?;
        for (mb, c) in mbs.iter().zip(coeffs.chunks_exact_mut(MB_COEFFS)) {
            if mb.nz_y | mb.nz_uv != 0 {
                c.fill(0);
            }
        }
    }
    Ok(g.mb_h)
}

/// Every row of `data` parsed and held (step 1's input for stage two).
pub struct Parsed {
    g: Geo,
    filter: Filter,
    mbs: Vec<MbInfo>,
    coeffs: Vec<i16>,
}

/// Stage one into memory, all rows kept (for [`stage_two_alone`]).
pub fn parse_all(data: &[u8]) -> Result<Parsed, Error> {
    let mut parser = Parser::new(data).map_err(|_| cant_read())?;
    let g = Geo::new(usize::from(parser.width), usize::from(parser.height));
    let mut mbs = vec![MbInfo::default(); g.mb_w * g.mb_h];
    let mut coeffs = vec![0i16; g.mb_w * g.mb_h * MB_COEFFS];
    for (m, c) in mbs.chunks_exact_mut(g.mb_w).zip(coeffs.chunks_exact_mut(g.mb_w * MB_COEFFS)) {
        parser.parse_row(m, c).map_err(|_| cant_read())?;
    }
    Ok(Parsed { g, filter: parser.filter, mbs, coeffs })
}

impl Parsed {
    pub fn size(&self) -> (usize, usize) {
        (self.g.w, self.g.h)
    }
}

/// Step 1 of P5-5: stage two alone on the calling thread, from rows parsed
/// before (`parse_all`; its coefficients are used up), into `out` (RGB).
pub fn stage_two_alone(p: &mut Parsed, out: &mut [u8]) {
    let g = p.g;
    let Ok(own) = Ring::new(&g, 3) else { return };
    let ring = &own.slots;
    let mut w = Work::new(&g);
    let mut chunks: Vec<Option<&mut [u8]>> = out.chunks_mut(16 * g.w * 3).map(Some).collect();
    for y in 0..g.mb_h {
        let (cur, prev) = (&ring[y % 3], (y > 0).then(|| &ring[(y - 1) % 3]));
        let mbs = &p.mbs[y * g.mb_w..(y + 1) * g.mb_w];
        let coeffs = &mut p.coeffs[y * g.mb_w * MB_COEFFS..(y + 1) * g.mb_w * MB_COEFFS];
        for x in 0..g.mb_w {
            // SAFETY: one thread, rows in order.
            unsafe { mb_two(&g, p.filter, cur, prev, &mbs[x], &mut coeffs[x * MB_COEFFS..(x + 1) * MB_COEFFS], &mut w, x, y) };
        }
        let mut colour = |r: usize| {
            let out = chunks[r].take().expect("each row once");
            // SAFETY: one thread; rows r - 1 to r + 1 are done.
            unsafe { rgb_rows(&g, r, |k| &ring[k % 3], out, Lay::Page(None)) };
        };
        if y > 0 {
            colour(y - 1);
        }
        if y + 1 == g.mb_h {
            colour(y);
        }
    }
}

// -----------------------------------------------------------------------------
// The frames of an animation (P6-F8; the contract is `anim`'s).
//
// libwebp's `WebPAnimDecoder` (src/demux/anim_decode.c), which Pillow reads
// animations with and whose picture browsers show: a frame's pixels are laid
// over the canvas or take its place, its part may be cleared afterwards, and
// the file's background colour is never looked at. libwebp keeps two canvases
// and copies them whole for every frame; here is one, changed where the frame
// lies. Unlike Pillow, which goes by the file's alpha flag, a canvas that is
// see-through in places is said to be so whatever the flag says, as in Chrome.

/// A frame as the file tells it.
struct AnmFrame {
    image: Image,
    ms: u32,
    /// Laid over the canvas; else it takes the canvas's place, see-through or not.
    over: bool,
    /// Its part is cleared before the next.
    clears: bool,
    /// The place after its chunk.
    end: usize,
}

impl AnmFrame {
    fn at(&self) -> Rect {
        Rect { x: self.image.x, y: self.image.y, w: self.image.width, h: self.image.height }
    }
}

/// The chunks of an animation from `at` on; None when nothing whole is left.
/// `buf` ends with the RIFF, or with the file when that is cut short.
fn next_chunk(buf: &[u8], at: usize) -> Option<(&[u8], Range<usize>, usize)> {
    let tag = buf.get(at..at + 4)?;
    let size = u32::from_le_bytes(buf.get(at + 4..at + 8)?.try_into().ok()?) as usize;
    let end = at.checked_add(8)?.checked_add(size)?.checked_add(size & 1)?;
    (end <= buf.len()).then(|| (tag, at + 8..at + 8 + size, end))
}

/// The frame in the ANMF chunk whose payload is `body` (with its padding, to
/// `end`), by the demuxer's rules.
fn anm_frame(buf: &[u8], body: Range<usize>, end: usize, flags: u32, canvas: (u32, u32)) -> Option<AnmFrame> {
    let mut d = Demux {
        mem: Mem { buf: &buf[..end], start: body.start },
        is_ext: true,
        flags,
        canvas: Some(canvas),
        frames: Vec::new(),
        icc: None,
        exif: None,
    };
    d.animation_frame((end - body.start) as u64).ok()?;
    if !d.valid() {
        return None;
    }
    let head = &buf[body.start..body.start + 16];
    Some(AnmFrame {
        image: d.frames[0].image(buf)?,
        ms: u32::from_le_bytes([head[12], head[13], head[14], 0]),
        over: head[15] & 2 == 0,
        clears: head[15] & 1 != 0,
        end,
    })
}

/// How a frame's rows go into the canvas.
struct Laid<'a> {
    /// The frame's place, and the canvas's width.
    at: Rect,
    cw: usize,
    alpha: Option<&'a [u8]>,
    /// Laid over what is there; but not in the part just cleared, whose pixels
    /// libwebp takes as they are (its blending with nothing isn't exact).
    over: bool,
    cleared: Rect,
}

impl Laid<'_> {
    /// The frame's part of its row in `line`, the canvas's.
    fn part<'l>(&self, line: &'l mut [u8]) -> &'l mut [u8] {
        &mut line[self.at.x as usize * 4..][..self.at.w as usize * 4]
    }

    /// Row `y` of the frame, RGBA, into the canvas's row.
    fn put(&self, y: usize, row: &[u8], line: &mut [u8]) {
        let line = self.part(line);
        if !self.over {
            line.copy_from_slice(row);
            return;
        }
        let c = self.cleared;
        let bare = if (c.y..c.y + c.h).contains(&(self.at.y + y as u32)) {
            let to = (c.x + c.w).saturating_sub(self.at.x).min(self.at.w) as usize;
            (c.x.saturating_sub(self.at.x) as usize).min(to)..to
        } else {
            0..0
        };
        blend(&row[..bare.start * 4], &mut line[..bare.start * 4]);
        line[bare.start * 4..bare.end * 4].copy_from_slice(&row[bare.start * 4..bare.end * 4]);
        blend(&row[bare.end * 4..], &mut line[bare.end * 4..]);
    }
}

/// `BlendPixelRowNonPremult`: RGBA `row` over `line`, neither premultiplied.
fn blend(row: &[u8], line: &mut [u8]) {
    for (s, d) in row.chunks_exact(4).zip(line.chunks_exact_mut(4)) {
        let a = u32::from(s[3]);
        if a == 255 {
            d.copy_from_slice(s);
        } else if a != 0 {
            let below = (u32::from(d[3]) * (256 - a)) >> 8;
            let all = a + below;
            let scale = (1 << 24) / all;
            for k in 0..3 {
                d[k] = (((u32::from(s[k]) * a + u32::from(d[k]) * below) * scale) >> 24) as u8;
            }
            d[3] = all as u8;
        }
    }
}

/// A frame of this many pixels is laid into the canvas by one more thread.
const LAY_PX: usize = 4 << 20;

/// Lossless frames of up to this many pixels are decoded in one go (`WebpFrames::at_once`):
/// that takes a fifth of a second at most, and sees no cancel.
const AT_ONCE_PX: usize = 1 << 24;

/// What the decoders take without asking, beside the canvas and the store: the
/// rows between a lossy frame's two stages (`Slot`: under 1,280 bytes for 16
/// pixels' width), tables, tasks. So before each frame it is seen whether it can be had.
fn on_the_way(w: usize) -> usize {
    (4 << 20) + w.div_ceil(16) * 1280 * SLOTS
}

/// The frame before, for the one to be drawn.
#[derive(Clone, Copy)]
struct Before {
    at: Rect,
    clears: bool,
    /// The canvas holds nothing beside it.
    alone: bool,
}

/// The frames of an animated WebP (`anim`).
pub(crate) struct WebpFrames {
    data: Mapped,
    info: Info,
    flags: u32,
    /// The RIFF's end, or the file's.
    len: usize,
    /// The first chunk after the header, and the one to go on with.
    first: usize,
    at: usize,
    canvas: Canvas,
    /// One frame's opacity, or its RGBA (`at_once`).
    store: Vec<u8>,
    /// Lossless frames are decoded in one go, into the canvas or the store. Else, for want
    /// of memory, their rows go to the canvas a few at a time, which takes longer.
    at_once: bool,
    before: Option<Before>,
    workers: usize,
}

impl WebpFrames {
    /// The frames of this WebP; None when it has fewer than two whole ones.
    pub(crate) fn read(file: Mapped, budget: Budget) -> Result<Option<WebpFrames>, Error> {
        let data = file.bytes();
        if data.len() < 30 || &data[..4] != b"RIFF" || &data[8..16] != b"WEBPVP8X" {
            return Ok(None);
        }
        let riff = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        let len = riff.saturating_add(8).min(data.len());
        let buf = &data[..len];
        let Some((_, head, first)) = next_chunk(buf, 12).filter(|c| c.1.len() >= 10) else { return Ok(None) };
        let head = &buf[head];
        let flags = u32::from(head[0]);
        if flags & ANIMATION_FLAG == 0 {
            return Ok(None);
        }
        let side = |k: usize| 1 + u32::from_le_bytes([head[k], head[k + 1], head[k + 2], 0]);
        let (w, h) = (side(4), side(7));
        let mut alpha = Alpha::new(w, h);
        let (mut at, mut frames, mut store, mut lossless) = (first, 0, 0, 0);
        let (mut loops, mut icc, mut exif) = (None, None, None);
        while let Some((tag, body, end)) = next_chunk(buf, at) {
            match tag {
                b"ANIM" if body.len() >= 6 => _ = loops.get_or_insert(u16::from_le_bytes([buf[body.start + 4], buf[body.start + 5]])),
                b"ICCP" if flags & ICCP_FLAG != 0 => _ = icc.get_or_insert(body),
                b"EXIF" if flags & EXIF_FLAG != 0 => _ = exif.get_or_insert(body),
                b"ANMF" => {
                    // (The still picture's road refuses a file whose frames come before its ANIM.)
                    if loops.is_none() {
                        return Ok(None);
                    }
                    let Some(f) = anm_frame(buf, body, end, flags, (w, h)) else { break };
                    alpha.frame(f.at(), f.image.has_alpha, !f.over, if f.clears { After::Clear } else { After::Stays });
                    // (`draw`'s store, and the tables of a lossless frame's blocks of 4 x 4.)
                    let px = u64::from(f.image.width) * u64::from(f.image.height);
                    let packed = u64::from(f.image.lossless || f.image.alpha.is_some());
                    store = store.max(packed * (px + (4 * px).min(9 << 20)));
                    lossless = lossless.max(u64::from(f.image.lossless && px <= AT_ONCE_PX as u64) * 5 * px);
                    frames += 1;
                }
                _ => {}
            }
            at = end;
        }
        if frames < 2 {
            return Ok(None);
        }
        anim::fits("WebP", w, h, store, budget)?;
        let at_once = anim::fits("WebP", w, h, store.max(lossless), budget).is_ok();
        let info = Info {
            width: w,
            height: h,
            frames: Some(frames),
            loops: loops.map_or(0, u32::from),
            alpha: alpha.alpha,
            turn: exif.map_or(1, |r| exif_turn(&buf[r])),
            icc: icc.map(|r| crate::room::profile(&buf[r])),
        };
        let canvas = Canvas::new(&info);
        Ok(Some(WebpFrames { data: file, info, flags, len, first, at: first, canvas, store: Vec::new(), at_once, before: None, workers: budget.workers }))
    }

    /// The next frame; None after the last.
    fn find(&self) -> Result<Option<AnmFrame>, Error> {
        let buf = &self.data[..self.len];
        let mut at = self.at;
        while let Some((tag, body, end)) = next_chunk(buf, at) {
            if tag == b"ANMF" {
                let f = anm_frame(buf, body, end, self.flags, (self.info.width, self.info.height));
                return f.map(Some).ok_or_else(cant_read);
            }
            at = end;
        }
        let whole = at == buf.len() && u64::from(u32::from_le_bytes(self.data[4..8].try_into().unwrap())) + 8 <= self.data.len() as u64;
        if whole {
            Ok(None)
        } else {
            Err(cant_read())
        }
    }

    /// Decode `f` and lay it into the canvas.
    fn draw(&mut self, f: &AnmFrame, over: bool, cleared: Rect, cancel: &AtomicI32) -> Result<(), Error> {
        let (at, image) = (f.at(), &f.image);
        let (w, h) = (at.w as usize, at.h as usize);
        let bits = &self.data[image.data.clone()];
        // (A frame that is the canvas needs no store.)
        let at_once = image.lossless && self.at_once && w * h <= AT_ONCE_PX;
        let straight = at == self.canvas.whole() && !over;
        // (All that this frame needs of it, so that what is asked for next comes on top.)
        let need = match &image.alpha {
            _ if at_once && !straight => w * h * 4,
            Some(_) if !image.lossless => w * h,
            _ => 0,
        };
        if self.store.len() < need {
            self.store = Vec::new();
            self.store = anim::zeroed(need)?;
        }
        drop(anim::room(on_the_way(w))?);
        let cw = self.canvas.w as usize;
        let rows = &mut self.canvas.px[at.y as usize * cw * 4..][..h * cw * 4];
        if !image.lossless {
            if let Some(r) = &image.alpha {
                opacity(&self.data[r.clone()], w, h, &mut self.store[..w * h], cancel)?;
            }
            let alpha = image.alpha.is_some().then(|| &self.store[..w * h]);
            let laid = Laid { at, cw, alpha, over, cleared };
            return decode_vp8_into(bits, rows, Lay::Canvas(&laid), cancel, self.workers, &|_| {});
        }
        let laid = Laid { at, cw, alpha: None, over, cleared };
        if at_once {
            let px = if straight { &mut *rows } else { &mut self.store[..w * h * 4] };
            dfv::decode_lossless(bits, at.w, at.h, px).map_err(undecoded)?;
            if !image.has_alpha {
                // (The header's word counts, whatever the pixels say.)
                px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            }
            if !straight {
                let step = h.div_ceil(workers_for_in(w * h, LAY_PX, self.workers));
                let parts: Vec<_> = rows.chunks_mut(step * cw * 4).map(Mutex::new).collect();
                let store = &self.store;
                spread(parts.len(), parts.len(), |k| {
                    let mut part = parts[k].lock().unwrap_or_else(|p| p.into_inner());
                    for (y, line) in (k * step..).zip(part.chunks_exact_mut(cw * 4)) {
                        laid.put(y, &store[y * w * 4..][..w * 4], line);
                    }
                });
            }
            return Ok(());
        }
        lossless(bits, at.w, at.h, cancel, &mut |y, rgba| {
            for (k, (line, row)) in rows[y * cw * 4..].chunks_exact_mut(cw * 4).zip(rgba.chunks_exact(w * 4)).enumerate() {
                laid.put(y + k, row, line);
                if !image.has_alpha {
                    // (As above.)
                    laid.part(line).chunks_exact_mut(4).for_each(|p| p[3] = 255);
                }
            }
        })
    }
}

impl anim::Source for WebpFrames {
    fn info(&self) -> &Info {
        &self.info
    }

    fn step(&mut self, cancel: &AtomicI32) -> Result<Option<Shown>, Error> {
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        let Some(f) = self.find()? else { return Ok(None) };
        let (at, whole) = (f.at(), self.canvas.whole());
        let over = f.over && f.image.has_alpha;
        let before = self.before.take();
        let cleared = before.filter(|b| b.clears).map_or(Rect::default(), |b| b.at);
        // `IsKeyFrame`: the canvas holds nothing when the frame comes, or nothing that is seen after it.
        let alone = (at == whole && !over) || before.is_none_or(|b| b.clears && (b.alone || b.at == whole));
        if before.is_none() {
            self.canvas.begin()?;
        } else if at != whole || over {
            self.canvas.clear(cleared);
        }
        self.draw(&f, over && !alone, cleared, cancel)?;
        self.at = f.end;
        self.before = Some(Before { at, clears: f.clears, alone });
        Ok(Some(Shown { ms: f.ms, changed: if before.is_none() { whole } else { cleared.with(at) } }))
    }

    fn canvas(&self) -> &[u8] {
        &self.canvas.px
    }

    fn rewind(&mut self) {
        self.at = self.first;
        self.before = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clib::webp as clib;

    fn fixture(name: &str) -> Vec<u8> {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures").join(name);
        std::fs::read(p).unwrap()
    }

    fn chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = tag.to_vec();
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(data);
        if data.len() & 1 == 1 {
            v.push(0);
        }
        v
    }

    fn riff(body: &[u8]) -> Vec<u8> {
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&(4 + body.len() as u32).to_le_bytes());
        v.extend_from_slice(b"WEBP");
        v.extend_from_slice(body);
        v
    }

    fn vp8x(flags: u8, w: u32, h: u32) -> Vec<u8> {
        let mut p = vec![flags, 0, 0, 0];
        p.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        p.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        chunk(b"VP8X", &p)
    }

    /// The `VP8 ` payload of a simple lossy file.
    fn vp8_payload(file: &[u8]) -> Vec<u8> {
        let d = demux(file).unwrap();
        file[d.first.data].to_vec()
    }

    fn lossy() -> Vec<u8> {
        fixture("webp_lossy.webp")
    }

    fn two_stage(data: &[u8], workers: usize) -> (Vec<u8>, Vec<usize>) {
        let p = Parser::new(data).unwrap();
        let (w, h) = (usize::from(p.width), usize::from(p.height));
        let mut out = vec![0u8; w * h * 3];
        let marks = Mutex::new(Vec::new());
        decode_vp8(data, &mut out, None, &AtomicI32::new(0), workers, &|u| marks.lock().unwrap().push(u)).unwrap();
        (out, marks.into_inner().unwrap())
    }

    /// A picture of noise that falls off downwards, as libwebp writes it with one partition.
    fn written(w: usize, h: usize) -> Vec<u8> {
        unsafe extern "C" fn keep(data: *const u8, n: usize, p: *const clib::Picture) -> i32 {
            // SAFETY: libwebp's `n` bytes; `custom_ptr` is the vector given below.
            unsafe { (*clib::dfv_webp_user(p).cast::<Vec<u8>>()).extend_from_slice(std::slice::from_raw_parts(data, n)) };
            1
        }
        let (mut rgb, mut seed) = (vec![0u8; w * h * 3], 1u32);
        for (k, v) in rgb.iter_mut().enumerate() {
            let (x, y) = (k / 3 % w, k / 3 / w);
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (seed >> 24) as usize * (h - y) / h / 2;
            *v = ((x / 9 + y / 5 + k % 3 * 40) % 128 + noise) as u8;
        }
        let mut file = Vec::<u8>::new();
        // SAFETY: `rgb` holds h rows of 3 * w bytes; `keep` gets the vector back.
        let e = unsafe {
            clib::dfv_webp_reference(rgb.as_ptr(), 3 * w, w as i32, h as i32, 0, 75.0, 0, keep, (&raw mut file).cast())
        };
        assert!(e == 0 && !file.is_empty());
        file
    }

    /// Small frames and large ones go different ways (`SMALL`): the fixtures are small, these
    /// are the last of the one and the first of the other.
    #[test]
    fn frames_on_both_sides_of_small_are_whole() {
        for (w, h, small) in [(1600, 944, true), (1600, 945, false), (590, 2700, false)] {
            let data = vp8_payload(&written(w, h));
            let g = Geo::new(w, h);
            assert_eq!((g.small(), g.threads()), (small, if small { (HELPERS_SMALL, SLOTS_SMALL) } else { (HELPERS, SLOTS) }), "{w} x {h}");
            let (_, _, want) = dfv::reference_rgb(&data).unwrap();
            for workers in [1, 2, 3, 5, 8, 8, 8] {
                let (got, marks) = two_stage(&data, workers);
                assert!(got == want, "{w} x {h}: {workers} workers");
                assert!(marks.windows(2).all(|m| m[0] < m[1]) && marks.last() == Some(&h), "{w} x {h}: {marks:?}");
            }
            // One that ends too soon is refused, whoever finds it out, and nobody waits for ever.
            for part in [20, 200, data.len() / 3] {
                for workers in [1, 2, 5] {
                    let mut out = vec![0u8; w * h * 3];
                    assert!(decode_vp8(&data[..part], &mut out, None, &AtomicI32::new(0), workers, &|_| {}).is_err());
                }
            }
        }
    }

    #[test]
    fn stages_equal_the_crate_whole_decode() {
        for name in ["webp_lossy.webp", "webp_lossy_odd.webp", "webp_icc.webp", "webp_exif.webp", "webp_lossy_alpha.webp"] {
            let file = fixture(name);
            let data = vp8_payload(&file);
            let (w, h, want) = dfv::reference_rgb(&data).unwrap();
            for workers in [1, 2, 3, 8] {
                let (got, marks) = two_stage(&data, workers);
                assert!(got == want, "{name}: {workers} workers");
                assert_eq!(marks.last(), Some(&usize::from(h)), "{name}");
                assert!(marks.windows(2).all(|m| m[0] < m[1]), "{name}: {marks:?}");
            }
            let mut p = parse_all(&data).unwrap();
            let mut alone = vec![0u8; usize::from(w) * usize::from(h) * 3];
            stage_two_alone(&mut p, &mut alone);
            assert!(alone == want, "{name}: stage two alone");
            assert_eq!(stage_one_alone(&data).unwrap(), usize::from(h).div_ceil(16));
        }
    }

    /// Python's pixels for a make.py fixture (`<name>.rgb`).
    fn python_rgb(name: &str) -> Vec<u8> {
        fixture(&format!("{name}.rgb"))
    }

    /// The two stages on frames of many macroblock rows (more than the ring
    /// holds, so its slots are reused), against Python's (libwebp's) pixels:
    /// the normal and the simple filter, sharpness, deltas, 8 partitions,
    /// pictures one macroblock wide and one tall (P5-5 review).
    #[test]
    fn stages_equal_python_on_many_rows() {
        for name in [
            "webp_vp8_tall.webp", "webp_vp8_simple.webp", "webp_vp8_sharp7.webp", "webp_vp8_deltas_neg.webp",
            "webp_vp8_parts8.webp", "webp_lossy_16x300.webp", "webp_lossy_300x16.webp",
        ] {
            let data = vp8_payload(&fixture(name));
            let want = python_rgb(name);
            let rows = Parser::new(&data).unwrap().height.div_ceil(16);
            assert!(usize::from(rows) > SLOTS || name.ends_with("300x16.webp"), "{name}: {rows} rows");
            for workers in [1, 2, 3, 5, 8] {
                let (got, marks) = two_stage(&data, workers);
                assert!(got == want, "{name}: {workers} workers");
                assert!(marks.windows(2).all(|m| m[0] < m[1]), "{name}: {marks:?}");
            }
            let mut p = parse_all(&data).unwrap();
            let mut alone = vec![0u8; want.len()];
            stage_two_alone(&mut p, &mut alone);
            assert!(alone == want, "{name}: stage two alone");
        }
        // With alpha laid on PAGE row by row, through the ring.
        let name = "webp_lossy_alpha_16x300.webp";
        let file = fixture(name);
        let d = demux(&file).unwrap();
        assert!(d.alpha_flag && d.first.alpha.is_some());
        let whole = WholeWebp { data: Mapped::from_vec(file), d, turn: 1, alpha: false, opaque: Opaque::default(), small: 1 };
        for workers in [1, 2, 8] {
            let mut out = vec![0u8; 16 * 300 * 3];
            whole.decode(&mut out, &AtomicI32::new(0), workers).unwrap();
            assert!(out == python_rgb(name), "{name}: {workers} workers");
        }
    }

    /// Each mean is that of what there is for it, rounded: also of a part of a square.
    #[test]
    fn means_of_every_square() {
        let mixed: Vec<u8> = (0..40 * 8).map(|i: usize| if i % 7 == 0 { 255 } else { (i * 7919 % 256) as u8 }).collect();
        let white = vec![255u8; 40 * 8];
        for (n, high, px) in [1usize, 2, 4, 8].iter().flat_map(|&n| (1..=n).flat_map(move |high| [(n, high, false), (n, high, true)])) {
            let px = if px { &white } else { &mixed };
            for wide in 1..=40usize {
                let mut out = vec![0; wide.div_ceil(n)];
                means(n, px.chunks(40).take(high).map(|row| &row[..wide]), &mut vec![7; wide], &mut out);
                for (i, &got) in out.iter().enumerate() {
                    let all: Vec<u32> = (0..high).flat_map(|y| (i * n..wide.min(i * n + n)).map(move |x| (x, y))).map(|(x, y)| px[y * 40 + x].into()).collect();
                    let n = all.len() as u32;
                    assert_eq!(u32::from(got), (all.iter().sum::<u32>() + n / 2) / n, "{i} of {wide} x {high}");
                }
            }
        }
    }

    /// A still's alpha follows the format flags (libvips' RGBA or RGB), not
    /// the VP8L header's alpha bit (P5-5 review).
    #[test]
    fn still_alpha_follows_the_format_flags() {
        let file = fixture("webp_lossless_alpha.webp");
        let simple = demux(&file).unwrap();
        assert!(simple.alpha_flag && simple.first.lossless);
        let vp8l = file[simple.first.data.clone()].to_vec();
        let (w, h) = (simple.width, simple.height);
        let bit = |on: bool| {
            let mut v = vp8l.clone();
            let mut x = u32::from_le_bytes(v[1..5].try_into().unwrap());
            x = if on { x | 1 << 28 } else { x & !(1 << 28) };
            v[1..5].copy_from_slice(&x.to_le_bytes());
            chunk(b"VP8L", &v)
        };
        let mut rgba = Vec::new();
        lossless(&vp8l, w, h, &AtomicI32::new(0), &mut |_, rows| rgba.extend_from_slice(rows)).unwrap();
        assert!(rgba.chunks_exact(4).any(|p| p[3] != 255));
        let plain: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let laid: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [0, 1, 2].map(|k| flat(p[k], p[3], PAGE[k]))).collect();
        for (f, flag, want) in [
            (riff(&bit(true)), true, &laid),
            (riff(&bit(false)), false, &plain),
            (riff(&[vp8x(0, w, h), bit(true)].concat()), false, &plain),
            (riff(&[vp8x(0x10, w, h), bit(false)].concat()), true, &laid),
            (riff(&[vp8x(0x10, w, h), bit(true)].concat()), true, &laid),
        ] {
            let d = demux(&f).unwrap();
            assert_eq!(d.alpha_flag, flag);
            let whole = WholeWebp { data: Mapped::from_vec(f), d, turn: 1, alpha: false, opaque: Opaque::default(), small: 1 };
            let mut out = vec![0u8; (w * h * 3) as usize];
            whole.decode(&mut out, &AtomicI32::new(0), 2).unwrap();
            assert!(&out == want, "alpha flag {flag}");
        }
    }

    /// Python's words for a file the demuxer refuses: Pillow's line goes by
    /// the first chunk (P5-5 review).
    #[test]
    fn refused_files_get_pillows_words() {
        let dir = std::env::temp_dir().join(format!("dfv_p55_words_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = lossy();
        let vp8 = chunk(b"VP8 ", &vp8_payload(&file));
        let open = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            let e = plan_webp(&p, Budget { ram: 1 << 30, workers: 2 }).err().expect("refused");
            assert!(e.final_ && e.kind == ErrorKind::Unreadable, "{name}: {e:?}");
            assert_eq!(e.reason, messages::unreadable_kind(Some("WebP")));
            assert_eq!(e.said[0], "libvips: unable to parse image");
            (p, e.said[1].clone())
        };
        let identify = |p: &Path| {
            let file = paths::long_path(p);
            let said = format!("cannot identify image file {}", text::py_repr(&paths::py_code_points(&file)));
            format!("Pillow: {}", text::py_plain_cut(&said))
        };
        // First chunks Pillow's WebP reader takes: its decoder fails.
        for (name, bytes) in [
            ("vp8x_flag.webp", riff(&[vp8x(0x01, 61, 45), vp8.clone()].concat())),
            ("vp8_cut.webp", riff(&vp8)[..200].to_vec()),
            ("vp8l_bad.webp", riff(&chunk(b"VP8L", &[0x2f, 0, 0, 0, 0xe0]))),
        ] {
            assert_eq!(open(name, &bytes).1, "Pillow: could not create decoder object", "{name}");
        }
        // Any other: Pillow can't identify the file, and names it.
        for (name, bytes) in [
            ("junk first.webp", riff(&[chunk(b"JUNK", b"abcd"), vp8.clone()].concat())),
            ("it's alph.webp", riff(&[chunk(b"ALPH", &[0; 4]), vp8.clone()].concat())),
            ("short.webp", b"RIFF\x04\0\0\0WEBP".to_vec()),
        ] {
            let (p, said) = open(name, &bytes);
            assert_eq!(said, identify(&p), "{name}");
            assert!(said.contains(if cfg!(windows) { r"\\dfv_p55_words_" } else { "/dfv_p55_words_" }), "{said}");
            // (A name with a ' in it is quoted with ".)
            let quote = if name.contains('\'') { '"' } else { '\'' };
            assert!(said.starts_with(&format!("Pillow: cannot identify image file {quote}")), "{said}");
        }
        // Long names: the \\?\ prefix (Windows' only), and the line cut at its last space
        // within 300 characters (with no space in the name, before it).
        let (p, said) = open(&format!("{}.webp", "n".repeat(250)), &riff(&chunk(b"JUNK", b"abcd")));
        assert_eq!(said, identify(&p));
        assert_eq!(said, "Pillow: cannot identify image file ...");
        let (p, said) = open(&format!("a b{}.webp", "n".repeat(247)), &riff(&chunk(b"JUNK", b"abcd")));
        assert_eq!(said, identify(&p));
        let (first, last) = if cfg!(windows) { (r"'\\\\?\\", r"\\a ...") } else { ("'/", "/a ...") };
        assert!(said.starts_with(&format!("Pillow: cannot identify image file {first}")) && said.ends_with(last), "{said}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn vendored_checks_pass() {
        // With what every processor of the kind has, then with the best of this one.
        for level in [1, 2, 3] {
            dfv::hold_simd(level);
            dfv::checks::filters(10_000).unwrap();
            dfv::checks::blocks(30_000).unwrap();
            dfv::checks::coefficients(400).unwrap();
            dfv::checks::transforms(10_000).unwrap();
            dfv::checks::colours(200).unwrap();
        }
        dfv::checks::bool_reader(5000).unwrap();
        assert_eq!(dfv::chroma_rows(0, 5), (0, None));
        assert_eq!(dfv::chroma_rows(1, 5), (0, Some(1)));
        assert_eq!(dfv::chroma_rows(2, 5), (1, Some(0)));
        assert_eq!(dfv::chroma_rows(4, 5), (2, Some(1)));
        assert_eq!(dfv::chroma_rows(3, 4), (1, None));
        assert_eq!(dfv::chroma_rows(0, 1), (0, None));
        assert_eq!(dfv::chroma_rows(1, 2), (0, None));
    }

    #[test]
    fn a_cut_token_partition_fails_the_decode() {
        // (A byte or two off the end may not be needed: the bool decoder
        // only fails when it reads past the end, as libwebp's.)
        let data = vp8_payload(&lossy());
        for keep in [data.len() * 3 / 4, data.len() / 2] {
            let cut = &data[..keep];
            let Ok(p) = Parser::new(cut) else { continue };
            let mut out = vec![0u8; usize::from(p.width) * usize::from(p.height) * 3];
            for workers in [1, 4] {
                let e = decode_vp8(cut, &mut out, None, &AtomicI32::new(0), workers, &|_| {}).unwrap_err();
                assert_eq!(e.kind, ErrorKind::Damaged, "{keep}");
                assert_eq!(e.reason, messages::damaged_said("unable to read pixels"));
            }
        }
    }

    #[test]
    fn cancelled_decode_says_so() {
        let data = vp8_payload(&lossy());
        let p = Parser::new(&data).unwrap();
        let mut out = vec![0u8; usize::from(p.width) * usize::from(p.height) * 3];
        let e = decode_vp8(&data, &mut out, None, &AtomicI32::new(1), 4, &|_| {}).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
    }

    /// Stopped at any moment (by a cancel, or as memory ran out), a decode ends: with more
    /// rows than there are slots, and with fewer.
    #[test]
    fn a_decode_stopped_at_any_moment_ends() {
        let (tell, told) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        let runs = std::thread::spawn(move || {
            for name in ["webp_lossy.webp", "webp_vp8_level0.webp"] {
                let data = vp8_payload(&fixture(name));
                let p = Parser::new(&data).unwrap();
                let mut out = vec![0u8; usize::from(p.width) * usize::from(p.height) * 3];
                let mut whole = Duration::MAX;
                for _ in 0..20 {
                    let t = std::time::Instant::now();
                    decode_vp8(&data, &mut out, None, &AtomicI32::new(0), 5, &|_| {}).unwrap();
                    whole = whole.min(t.elapsed());
                }
                let mut stopped = 0;
                // (3,000 times, and on until 300 were stopped: with fewer processors than threads here
                // the word may come when all is done. 268 of 3,000 on GitHub's Intel Mac.)
                for i in 0..30_000u32 {
                    if i >= 3000 && stopped > 300 {
                        break;
                    }
                    let (cancel, go, ready) = (AtomicI32::new(0), AtomicBool::new(false), AtomicBool::new(false));
                    std::thread::scope(|s| {
                        s.spawn(|| {
                            ready.store(true, Ordering::Release);
                            while !go.load(Ordering::Acquire) {}
                            let t = std::time::Instant::now();
                            while t.elapsed() < whole * (i % 100) / 80 {}
                            cancel.store(2, Ordering::Relaxed);
                        });
                        while !ready.load(Ordering::Acquire) {}
                        go.store(true, Ordering::Release);
                        stopped += decode_vp8(&data, &mut out, None, &cancel, 5, &|_| {}).is_err() as usize;
                    });
                    tell.send((name, i)).unwrap();
                }
                assert!(stopped > 300, "{name}: only {stopped} were stopped");
            }
        });
        let mut last = None;
        loop {
            match told.recv_timeout(Duration::from_secs(30)) {
                Ok(at) => last = Some(at),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("it waits for ever after {last:?}, {:?}", started.elapsed()),
                Err(_) => break,
            }
        }
        runs.join().unwrap();
    }

    /// Lossless frames decoded in one go and row by row are the same.
    #[test]
    fn frames_in_one_go_and_by_rows() {
        let folder = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
        let mut lossless = 0;
        for name in ["moving_lossless.webp", "moving_mixed.webp", "moving_opaque.webp", "moving_big.webp", "moving_200.webp", "moving_no_flag.webp"] {
            let read = || WebpFrames::read(Mapped::open(&folder.join(name), 1 << 30, "WebP").unwrap(), Budget { ram: 1 << 30, workers: 4 }).unwrap().unwrap();
            let (mut a, mut b) = (read(), WebpFrames { at_once: false, ..read() });
            assert!(a.at_once, "{name}");
            loop {
                lossless += a.find().unwrap().is_some_and(|f| f.image.lossless) as usize;
                let cancel = AtomicI32::new(0);
                let more = [anim::Source::step(&mut a, &cancel).unwrap().is_some(), anim::Source::step(&mut b, &cancel).unwrap().is_some()];
                assert_eq!(more[0], more[1], "{name}");
                assert!(a.canvas.px == b.canvas.px, "{name}");
                if !more[0] {
                    break;
                }
            }
        }
        assert!(lossless > 4, "{lossless}");
    }

    #[test]
    fn demux_reads_the_fixtures_as_libwebp() {
        let d = demux(&fixture("webp_exif.webp")).unwrap();
        assert_eq!((d.width, d.height, d.animated), (61, 45, false));
        assert!(d.exif.is_some() && d.icc.is_none());
        assert_eq!(exif_turn(&fixture("webp_exif.webp")[d.exif.unwrap()]), 6);
        let d = demux(&fixture("webp_lossy_alpha.webp")).unwrap();
        assert!(d.first.has_alpha && d.first.alpha.is_some() && !d.first.lossless);
        let d = demux(&fixture("webp_lossless_alpha.webp")).unwrap();
        assert!(d.first.has_alpha && d.first.lossless && d.first.alpha.is_none());
        assert!(demux(&fixture("webp_cut.webp")).is_none());
        let d = demux(&fixture("webp_icc.webp")).unwrap();
        assert!(d.icc.is_some());
    }

    #[test]
    fn demux_refuses_what_libwebp_refuses() {
        let file = lossy();
        let image = vp8_payload(&file);
        let vp8 = chunk(b"VP8 ", &image);
        assert!(demux(&riff(&vp8)).is_some());
        // Trailing bytes after the RIFF: read.
        let mut long = riff(&vp8);
        long.extend_from_slice(b"junkjunk");
        assert!(demux(&long).is_some());
        // The RIFF longer than the file, or shorter than its chunks.
        let mut f = riff(&vp8);
        f[4] = f[4].wrapping_add(2);
        assert!(demux(&f).is_none());
        let mut f = riff(&vp8);
        let n = u32::from_le_bytes(f[4..8].try_into().unwrap()) - 10;
        f[4..8].copy_from_slice(&n.to_le_bytes());
        assert!(demux(&f).is_none());
        // A chunk longer than the RIFF.
        let mut f = riff(&vp8);
        let n = u32::from_le_bytes(f[16..20].try_into().unwrap()) + 2;
        f[16..20].copy_from_slice(&n.to_le_bytes());
        assert!(demux(&f).is_none());
        // Not RIFF / WEBP, or too short.
        assert!(demux(b"RIFF\x0c\0\0\0WEBPVP8 ").is_none());
        // VP8X: an unknown flag, a frame not the canvas, a second image.
        let (w, h) = (61, 45);
        assert!(demux(&riff(&[vp8x(0, w, h), vp8.clone()].concat())).is_some());
        assert!(demux(&riff(&[vp8x(0x01, w, h), vp8.clone()].concat())).is_none());
        assert!(demux(&riff(&[vp8x(0, w + 1, h), vp8.clone()].concat())).is_none());
        assert!(demux(&riff(&[vp8x(0, w, h), vp8.clone(), vp8.clone()].concat())).is_none());
        // An animation flag with a still image in it.
        assert!(demux(&riff(&[vp8x(0x02, w, h), vp8.clone()].concat())).is_none());
        // ICCP and EXIF only with their flags.
        let icc = chunk(b"ICCP", b"profile");
        let d = demux(&riff(&[vp8x(0, w, h), icc.clone(), vp8.clone()].concat())).unwrap();
        assert!(d.icc.is_none());
        let d = demux(&riff(&[vp8x(0x20, w, h), icc, vp8.clone()].concat())).unwrap();
        assert_eq!(d.icc.map(|r| r.len()), Some(7));
        // ALPH without the alpha flag: dropped; with it: kept.
        let alph = chunk(b"ALPH", &[0; 1]);
        let d = demux(&riff(&[vp8x(0, w, h), alph.clone(), vp8.clone()].concat())).unwrap();
        assert!(!d.first.has_alpha && d.first.alpha.is_none());
        let d = demux(&riff(&[vp8x(0x10, w, h), alph.clone(), vp8.clone()].concat())).unwrap();
        assert!(d.first.has_alpha && d.first.alpha.is_some());
        // ALPH after the image: refused with the flag.
        assert!(demux(&riff(&[vp8x(0x10, w, h), vp8.clone(), alph].concat())).is_none());
    }

    fn anmf(x: u32, y: u32, w: u32, h: u32, frame: &[u8]) -> Vec<u8> {
        let mut p = Vec::new();
        for v in [x / 2, y / 2, w - 1, h - 1, 100] {
            p.extend_from_slice(&v.to_le_bytes()[..3]);
        }
        p.push(0);
        p.extend_from_slice(frame);
        chunk(b"ANMF", &p)
    }

    #[test]
    fn demux_takes_an_animation_first_frame() {
        let image = vp8_payload(&lossy());
        let vp8 = chunk(b"VP8 ", &image);
        let anim = chunk(b"ANIM", &[0; 6]);
        let f = riff(&[vp8x(0x02, 80, 60), anim.clone(), anmf(6, 4, 61, 45, &vp8), anmf(0, 0, 61, 45, &vp8)].concat());
        let d = demux(&f).unwrap();
        assert!(d.animated);
        assert_eq!((d.width, d.height, d.first.x, d.first.y, d.first.width, d.first.height), (80, 60, 6, 4, 61, 45));
        // A frame past the canvas, or frames without ANIM: refused.
        assert!(demux(&riff(&[vp8x(0x02, 64, 48), anim, anmf(6, 4, 61, 45, &vp8)].concat())).is_none());
        assert!(demux(&riff(&[vp8x(0x02, 80, 60), anmf(0, 0, 61, 45, &vp8)].concat())).is_none());
    }

    #[test]
    fn exif_turn_as_libvips() {
        let tiff = |o: u16, mm: bool| {
            let mut t = Vec::new();
            if mm {
                t.extend_from_slice(b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01");
                t.extend_from_slice(&o.to_be_bytes());
                t.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            } else {
                t.extend_from_slice(b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
                t.extend_from_slice(&o.to_le_bytes());
                t.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            }
            t
        };
        assert_eq!(exif_turn(&tiff(6, true)), 6);
        assert_eq!(exif_turn(&tiff(3, false)), 3);
        assert_eq!(exif_turn(&[b"Exif\0\0".as_slice(), &tiff(8, false)].concat()), 8);
        assert_eq!(exif_turn(&[b"Exif\0\x01".as_slice(), &tiff(8, false)].concat()), 1);
        assert_eq!(exif_turn(&tiff(9, true)), 1);
        assert_eq!(exif_turn(b"garbage"), 1);
    }

    #[test]
    fn whole_webp_lays_an_animation_frame_on_page() {
        let file = lossy();
        let image = vp8_payload(&file);
        let vp8 = chunk(b"VP8 ", &image);
        let anim = chunk(b"ANIM", &[0; 6]);
        let f = riff(&[vp8x(0x02, 80, 60), anim, anmf(6, 4, 61, 45, &vp8)].concat());
        let d = demux(&f).unwrap();
        let whole = WholeWebp { data: Mapped::from_vec(f), d, turn: 1, alpha: false, opaque: Opaque::default(), small: 1 };
        let mut out = vec![0u8; 80 * 60 * 3];
        whole.decode(&mut out, &AtomicI32::new(0), 4).unwrap();
        let (_, _, want) = dfv::reference_rgb(&image).unwrap();
        for y in 0..60 {
            for x in 0..80 {
                let got = &out[(y * 80 + x) * 3..][..3];
                if (6..67).contains(&x) && (4..49).contains(&y) {
                    assert_eq!(got, &want[((y - 4) * 61 + x - 6) * 3..][..3]);
                } else {
                    assert_eq!(got, PAGE);
                }
            }
        }
    }
}
