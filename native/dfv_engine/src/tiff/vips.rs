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
//!   YCbCr page (libvips sets `JPEGCOLORMODE_RGB`), grey as it is;
//! - more than one sample a pixel at fewer than 8 bits: libvips refuses it
//!   at the header ("samples_per_pixel not a whole number of bytes"), and
//!   the whole-TIFF read has it.
//!
//! Then `_to_srgb8`: alpha laid on PAGE (white) in the image's own numbers,
//! `(c * a + max * (max - a)) / max` in whole numbers; 16-bit samples
//! `>> 8`; one band made three. The header: `bits` 8 or 16 (libvips' uchar
//! or ushort), `grey` when one band is left besides alpha, the ppi as
//! libvips takes it from libtiff (single precision, per millimetre, then
//! `round(xres * 25.4, 4)` when over 26), the orientation 2 to 8, how
//! "TIFF via libvips", streamable.
//!
//! The pieces are decoded as libtiff decodes them: what is short or
//! missing is an error at the load, not black (tifffile's way), with
//! libtiff's words; then `_load_again` reads the file whole (tifffile, here
//! `whole::plan_whole`) and shows that, or gives the damaged-file text with
//! libtiff's words (`_damaged`). Warnings: libtiff's tag-order warning (the
//! only directory warning ported) and libjpeg's first warning on a JPEG
//! piece are what libvips logs, taken as `_load_vips` takes them.
//!
//! Not followed here (left for later, `needs_fallback`): CMYK (waiting on
//! the colour table road, 4.8), CIELab and the other colour models, fax
//! (CCITT) and WebP compression, JPEG pieces on an RGB page or with alpha
//! or planes apart, grey below 8 bits with alpha, MinIsWhite with alpha, 16-bit
//! YCbCr, palettes with extra samples.

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::AtomicI32;
use std::sync::{Arc, Mutex};

use super::ifd::{FileSource, Ifd, Numbers};
use super::jpeg::{self as tiff_jpeg, Colour, Fit};
use super::samples::{Dtype, Num};
use super::strips::Codec;
use super::{facts, later, spec_for, whole, Page, PieceData, Pieces, Spec};
use crate::budget::Budget;
use crate::error::Error;
use crate::first_look::open_failed;
use crate::jpeg::rare;
use crate::mapped::Mapped;
use crate::messages;
use crate::sink::{upright_at, upright_size};
use crate::store::{Header, Plan, Whole};
use crate::text::round4;
use crate::{sane_ppi, BAND};

/// What `_to_srgb8`'s callers name the reader.
pub const HOW: &str = "TIFF via libvips";

/// Why the page is not read here.
pub(super) enum Refused {
    /// libvips refuses it at the header: Python's next reader (the
    /// whole-TIFF read) is asked.
    Header(String),
    /// A page libvips reads that is not followed here.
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
}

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
    if !jpeg && Codec::from_tiff(p.compression).is_none() {
        return Err(Refused::Later(format!("compression {} is not followed here", p.compression)));
    }
    if spp > 1 && bits < 8 {
        // rtiff_parse_copy's check (found with libvips 8.18).
        return Err(Refused::Header("tiff2vips: samples_per_pixel not a whole number of bytes".into()));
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
        5 => return Err(Refused::Later("CMYK waits for the colour table road (PHASE5_DESIGN 4.8)".into())),
        other => return Err(Refused::Later(format!("photometric interpretation {other}"))),
    };
    let road = if jpeg {
        let ok = matches!((p.photometric, spp), (1, 1) | (6, 3)) && (spp == 1 || p.planar == 1);
        if !ok {
            return Err(Refused::Later("JPEG pieces on a page other than grey or YCbCr".into()));
        }
        let tables = match ifd.value(src, 347) {
            Ok(super::ifd::Value::Bytes(b)) => Some(b),
            _ => None,
        };
        let colour = if p.photometric == 6 { Colour::Ycc } else { Colour::Rgb };
        Some(JpegRoad { tables, colour, bands: spp as u8 })
    } else {
        None
    };
    let model = Model { colours, wide, spp, alpha };
    let planes = if p.planar == 2 && spp > 1 { spp } else { 1 };
    let spec = if jpeg {
        Spec {
            codec: Codec::Jpeg,
            dtype: Dtype::U8,
            bits: 8,
            spp,
            little: p.little,
            predictor: 1,
            reverse: false,
            jpeg: None,
            libtiff: true,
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
    header.bits = if model.wide { 16 } else { 8 };
    header.grey = model.bands() == 1;
    header.icc = p.icc.clone();
    header.ppi = libvips_ppi(src, ifd);
    header.band_h = BAND;
    header.streamable = true;
    header.how = HOW.to_string();
    // A task's own: a row of pieces decoded, as libvips holds a strip.
    let chunk = seg_h as u128 * p.width as u128 * spp as u128 * spec.dtype.size as u128;
    let scratch = chunk * 2;
    let decode = VipsTiff {
        file: header.file.clone(),
        ram: budget.ram,
        offsets: p.offsets.clone(),
        counts: p.counts.clone(),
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
    Ok((header, Plan::Whole { decode: Box::new(decode), scratch }))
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
    offsets: Vec<u64>,
    counts: Vec<u64>,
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

/// Why a row of pieces did not decode: libtiff's words.
struct Failed {
    piece: usize,
    words: String,
}

impl Whole for VipsTiff {
    fn decode(&self, out: &mut [u8], _cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        match self.read(out, workers)? {
            Ok(warned) => Ok(self.warning(warned)),
            Err(why) => self.load_again(out, &why),
        }
    }

    fn how(&self) -> Option<String> {
        self.how.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl VipsTiff {
    /// Every row of pieces decoded and brought to 8-bit RGB into `out`
    /// (stored rows), a row of pieces a task. Inner Err: libtiff's words for
    /// the first piece (top to bottom, as libvips reads) that failed. Ok:
    /// libjpeg's first warning on the topmost piece that warned.
    fn read(&self, out: &mut [u8], workers: usize) -> Result<Result<Option<String>, String>, Error> {
        let data = Arc::new(Mapped::open(&self.file, self.ram, "TIFF")?);
        let pieces = Pieces {
            data: PieceData::Mapped(data),
            offsets: self.offsets.clone(),
            counts: self.counts.clone(),
            width: self.width,
            height: self.height,
            seg_h: self.seg_h,
            piece_w: self.piece_w,
            across: self.across,
            tiled: self.tiled,
            spec: self.spec,
        };
        let (w, h) = (self.width as usize, self.height as usize);
        let rows_of = |r: usize| (self.seg_h as usize).min(h - r * self.seg_h as usize);
        let chunks = h.div_ceil(self.seg_h as usize);
        let per_plane = chunks * self.across as usize;
        let row_out = w * 3;
        let band = self.seg_h as usize * row_out;
        let work = Mutex::new(out.chunks_mut(band).enumerate());
        let failed: Mutex<Option<Failed>> = Mutex::new(None);
        let warned: Mutex<Option<(usize, String)>> = Mutex::new(None);
        let memory: Mutex<Option<Error>> = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..workers.max(1).min(chunks) {
                scope.spawn(|| {
                    let (mut raw, mut buf, mut scratch) = (Vec::new(), Vec::new(), Vec::new());
                    loop {
                        let next = work.lock().unwrap_or_else(|p| p.into_inner()).next();
                        let Some((r, dst)) = next else { return };
                        // Rows past a failure are not needed (libvips stops there).
                        if failed.lock().unwrap_or_else(|p| p.into_inner()).as_ref().is_some_and(|f| f.piece < r * self.across as usize) {
                            continue;
                        }
                        let rows = rows_of(r);
                        let need = rows * w * self.model.spp * self.spec.dtype.size;
                        if raw.len() < need {
                            if raw.try_reserve_exact(need - raw.len()).is_err() {
                                *memory.lock().unwrap_or_else(|p| p.into_inner()) = Some(Error::memory(messages::NO_MEMORY_TO_READ));
                                return;
                            }
                            raw.resize(need, 0);
                        }
                        match self.chunk(&pieces, r, per_plane, &mut raw[..need], &mut buf, &mut scratch) {
                            Ok(said) => {
                                if let Some(said) = said {
                                    let mut wr = warned.lock().unwrap_or_else(|p| p.into_inner());
                                    if wr.as_ref().is_none_or(|(at, _)| r < *at) {
                                        *wr = Some((r, said));
                                    }
                                }
                                for (y, d) in dst.chunks_exact_mut(row_out).enumerate().take(rows) {
                                    let px = self.model.spp * self.spec.dtype.size;
                                    self.row(&raw[y * w * px..(y + 1) * w * px], d);
                                }
                            }
                            Err(f) => {
                                let mut slot = failed.lock().unwrap_or_else(|p| p.into_inner());
                                if slot.as_ref().is_none_or(|g| f.piece < g.piece) {
                                    *slot = Some(f);
                                }
                            }
                        }
                    }
                });
            }
        });
        if let Some(e) = memory.into_inner().unwrap_or_else(|p| p.into_inner()) {
            return Err(e);
        }
        if let Some(f) = failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
            return Ok(Err(f.words));
        }
        Ok(Ok(warned.into_inner().unwrap_or_else(|p| p.into_inner()).map(|(_, s)| s)))
    }

    /// Row of pieces `r` (every plane, every tile across) into `raw`, the
    /// picture's rows there as samples. Ok: libjpeg's first warning.
    fn chunk(&self, pieces: &Pieces, r: usize, per_plane: usize, raw: &mut [u8], buf: &mut Vec<u8>, scratch: &mut Vec<u8>) -> Result<Option<String>, Failed> {
        let (w, h) = (self.width as usize, self.height as usize);
        let size = self.spec.dtype.size;
        let spp = self.model.spp;
        let pspp = self.spec.spp;
        let listed = self.offsets.len().min(self.counts.len());
        let mut said = None;
        let mut read = Vec::new();
        for plane in 0..self.planes {
            for tx in 0..self.across as usize {
                let j = r * self.across as usize + tx;
                let i = plane * per_plane + j;
                let (y, x, rows, cols) = pieces.shape(j);
                let what = if self.tiled { "tile" } else { "strip" };
                if i >= listed || self.counts[i] == 0 {
                    // libtiff pads the lists with zeros and refuses a zero count.
                    return Err(Failed { piece: i, words: format!("Invalid {what} byte count 0, {what} {i}") });
                }
                let n = rows * cols * pspp * size;
                if buf.len() < n {
                    if buf.try_reserve_exact(n - buf.len()).is_err() {
                        return Err(Failed { piece: i, words: messages::NO_MEMORY_TO_READ.to_string() });
                    }
                    buf.resize(n, 0);
                }
                let first_row = y as usize;
                let clip_rows = rows.min(h - first_row);
                if let Some(road) = &self.jpeg {
                    let data = pieces.bytes(i, &mut read).map_err(|e| Failed { piece: i, words: e.reason })?;
                    let last = !self.tiled && first_row + rows >= h;
                    // libtiff's segment: the strip's rows within the picture.
                    let seg_rows = if self.tiled { rows } else { clip_rows };
                    let got = tiff_jpeg::turbo_piece(
                        data,
                        road.tables.as_deref(),
                        road.bands,
                        road.colour,
                        Fit::Libtiff { last },
                        seg_rows,
                        cols,
                        scratch,
                        &mut buf[..seg_rows * cols * pspp],
                    )
                    .map_err(|words| Failed { piece: i, words })?;
                    if said.is_none() {
                        said = got;
                    }
                } else {
                    let data = if self.spec.codec == Codec::None {
                        // libtiff reads an uncompressed strip's whole size from
                        // its offset, whatever its byte count says.
                        let want = self.spec.coded_len(rows, cols);
                        let total = pieces.data.size();
                        let start = self.offsets[i].min(total);
                        let end = self.offsets[i].saturating_add(want as u64).min(total);
                        if ((end - start) as usize) < want {
                            return Err(Failed {
                                piece: i,
                                words: format!("Read error on {what} {i}; got {} bytes, expected {want}", end - start),
                            });
                        }
                        match &pieces.data {
                            PieceData::Mapped(m) | PieceData::Released(m) => &m[start as usize..end as usize],
                            PieceData::Reads(_) => return Err(Failed { piece: i, words: "the file is not mapped".into() }),
                        }
                    } else {
                        pieces.bytes(i, &mut read).map_err(|e| Failed { piece: i, words: e.reason })?
                    };
                    let mut warn = None;
                    let (got, want) = self.spec.decode_warned(data, rows, cols, scratch, &mut buf[..n], &mut warn).map_err(|e| Failed {
                        piece: i,
                        words: libtiff_words(self.spec.codec, &e, first_row),
                    })?;
                    if got < want {
                        return Err(Failed { piece: i, words: short_words(self.spec.codec, first_row, want - got) });
                    }
                    if said.is_none() {
                        said = warn;
                    }
                }
                // Into the chunk's rows (as `whole::piece_into`).
                let cc = cols.min(w.saturating_sub(x as usize));
                for row in 0..clip_rows {
                    let src = &buf[row * cols * pspp * size..];
                    let dst = &mut raw[row * w * spp * size..(row + 1) * w * spp * size];
                    if pspp == spp {
                        let at = x as usize * spp * size;
                        dst[at..at + cc * spp * size].copy_from_slice(&src[..cc * spp * size]);
                    } else {
                        for c in 0..cc {
                            let at = ((x as usize + c) * spp + plane) * size;
                            dst[at..at + size].copy_from_slice(&src[c * size..(c + 1) * size]);
                        }
                    }
                }
            }
        }
        Ok(said)
    }

    /// One row of decoded samples to 8-bit RGB.
    fn row(&self, src: &[u8], dst: &mut [u8]) {
        to_rgb(&self.model, self.spec.dtype.size, src, dst);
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
                    // vips_unpremultiply as tiffload does it, cast back.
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
    /// `_load_vips`' warning: libtiff's tag-order warning (heard when the
    /// load opens the file), then libjpeg's first warning on a piece.
    fn warning(&self, warned: Option<String>) -> Option<String> {
        let mut said: Vec<String> = Vec::new();
        if self.unsorted {
            said.push(TAGS_UNSORTED.to_string());
        }
        said.extend(self.palette_said.map(str::to_string));
        said.extend(warned);
        let said: Vec<String> = said.into_iter().filter(|l| !rare::harmless(l)).collect();
        if said.is_empty() {
            return None;
        }
        if said.iter().any(|l| rare::lost(l)) {
            return Some(messages::DAMAGED_PART.to_string());
        }
        let first = said.iter().find(|l| !l.contains("warnings")).unwrap_or(&said[0]);
        let line = rare::vips_words(first);
        Some(if line.is_empty() { messages::DAMAGED_PART.to_string() } else { messages::damaged_read(&line) })
    }

    /// `_load_again(why)` for a TIFF: the whole-TIFF read's picture in place
    /// of libvips', or `_damaged(why)`.
    fn load_again(&self, out: &mut [u8], why: &str) -> Result<Option<String>, Error> {
        let a = &self.again;
        let file = File::open(&self.file).map_err(|e| open_failed(&e, &self.file))?;
        let size = file.metadata().map_err(|e| open_failed(&e, &self.file))?.len();
        let src = FileSource { file, size };
        let (other, plan) = match whole::plan_whole(&src, &a.ifd, &a.page, &a.header, a.budget) {
            Ok(planned) => planned,
            Err(whole::Refused::Later(w)) => {
                // tifffile might read it: not followed here.
                return Err(later(a.header.kind, &format!("libvips fails on it ({why}), and {w}")));
            }
            // `_plan_whole_tiff` raises: libvips' words.
            Err(whole::Refused::Error(_) | whole::Refused::Fails(_)) => return Err(rare::vips_damaged(why)),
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
            let mut pic = vec![0u8; uw as usize * uh as usize * 3];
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
        if rare::not_damage(&said) {
            return Ok(None);
        }
        Ok(Some(if !said.is_empty() && !rare::lost(&said) { messages::damaged_read(&said) } else { messages::DAMAGED_PART.to_string() }))
    }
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
