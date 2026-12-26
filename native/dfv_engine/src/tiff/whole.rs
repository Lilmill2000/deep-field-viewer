//! `_plan_whole_tiff` (imaging.py:1041-1115; T15): the last word on TIFFs
//! that `_tiff_plan` leaves and libvips can't read (Python's planner runs
//! `_plan_vips` first, so this is only reached when `_vips_ok` is false).
//! The whole page is decoded at open, whatever its layout (planes
//! stored apart, a picture stored turned, one giant strip), and brought to
//! 8-bit RGB as Python does: palette through its colour map, MinIsWhite
//! turned over, CMYK the plain way, YCbCr samples as they are, the rest
//! through `_tiff_pixels`; then turned upright.
//!
//! Python decodes with tifffile's `page.asarray`, which pads a piece that
//! decodes short with black and only says so in its log; Python hears it
//! and warns `DAMAGED_PART`, as here. A piece its codec refuses makes
//! tifffile raise (`Refused::Fails`), as do the colour models it can't
//! show; every layout not ported is refused too, never a picture Python
//! would not show.
//!
//! JPEG pieces (compression 7, and old-style 6 whose pieces are whole JPEG
//! streams) are decoded as tifffile's `decode_jpeg` has imagecodecs decode
//! them: with the page's JPEGTables, the colour spaces of
//! `jpeg_decode_colorspace`, by libjpeg-turbo itself
//! (`tiff::jpeg::turbo_piece`; P5-7). The precisions and colour conversions
//! tifffile then hands to `ljpeg_decode` are not followed.
//!
//! A page too big for the memory is read by rows instead, with the same pixels, unless
//! it takes a look at all its samples to show one (`Lines`; P6-F20b's review).

use std::sync::atomic::AtomicI32;
use std::sync::Mutex;

use super::ifd::{FileSource, Ifd, Numbers};
use super::lab::{self, Lab};
use super::samples::{self, Convert, Dtype, Num};
use super::scale::Scale;
use super::strips::Codec;
use super::jpeg::{self as tiff_jpeg, Colour, Fit};
use super::{compression_name, contiguous, depth_words, facts, rich, sample_step, spec_for, vips, Page, Pieces, Spec, Told};
use crate::budget::{Budget, LevelPlan};
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages;
use crate::sink::{upright_at, upright_size};
use crate::store::{holding, Header, Plan, Whole};
use crate::work::run_tasks;
use crate::{BAND, RAM_SHARE};

/// Why the whole page was not read.
pub(super) enum Refused {
    /// No reader would do better (Damaged, TooBig, memory).
    Error(Error),
    /// This reader doesn't follow it. (It is the last one: the file is refused.)
    Later(String),
    /// Python's whole-TIFF reader raises here (not Damaged): as `Later`.
    Fails(String),
}

impl From<Error> for Refused {
    fn from(e: Error) -> Refused {
        Refused::Error(e)
    }
}

/// How the pieces are decoded.
pub(super) fn spec_of(p: &Page, dt: Dtype, bits: u64, planes: u64, jpeg: Option<&JpegPieces>) -> Result<Spec, Refused> {
    let Some(j) = jpeg else { return spec_for(p, dt, bits, (p.spp / planes) as usize).map_err(Refused::Later) };
    Ok(Spec {
        codec: Codec::Jpeg,
        dtype: Dtype::U8,
        bits: 8,
        spp: j.bands as usize,
        little: p.little,
        predictor: 1,
        reverse: false,
        jpeg: None,
        libtiff: false,
        lzma: super::strips::Dictionaries::ANY,
    })
}

/// The plan: the finished pixels, upright, as Python's `{"kind": "array"}`.
pub(super) fn plan_whole(src: &FileSource, ifd: &Ifd, p: &Page, header: &Header, budget: Budget) -> Result<(Header, Plan), Refused> {
    let mut header = header.clone();
    let f = facts(p);
    let bits = p.bits.unwrap_or(0);
    let (w, h, spp) = (p.width, p.height, p.spp);
    let Some(dt) = f.dtype.filter(|_| spp >= f.colours && matches!(p.photometric, 0..=3 | 5 | 6 | 8..=10)) else {
        return Err(Refused::Fails("this TIFF's colour model is not one tifffile's pixels can be shown from".into()));
    };
    let lab = Lab::of(src, ifd, p, dt).map_err(|e| Refused::Error(Error::value(e.to_string())))?;
    if lab.is_none() && lab::is_lab(p.photometric) {
        return Err(Refused::Fails(format!("its CIELab has {spp} samples of {bits} bits a pixel")));
    }
    if p.imagedepth != 1 {
        return Err(Refused::Later("its page is a stack of pictures (ImageDepth)".into()));
    }
    // Every strip or tile the size calls for must be listed (tifffile's `chunked`).
    let planes = if p.planar == 2 && spp > 1 { spp } else { 1 };
    let (seg_h, piece_w) = if p.tiled() { (p.tilelength, p.tilewidth) } else { (p.rowsperstrip, w) };
    if seg_h == 0 || piece_w == 0 {
        return Err(Refused::Later("its strips or tiles have no rows".into()));
    }
    let across = w.div_ceil(piece_w);
    let per_plane = h.div_ceil(seg_h) as u128 * across as u128;
    let needed = per_plane * planes as u128;
    let listed = p.offsets.len().min(p.counts.len()) as u128;
    if listed < needed {
        return Err(Refused::Error(Error::damaged(messages::tiff_too_few_pieces(w, h, listed as u64, needed as u64))));
    }
    // formats._check_room(width, height, samples * itemsize, ram * RAM_SHARE, "TIFF")
    let native = spp as u128 * dt.size as u128;
    let need = w as u128 * h as u128 * if native == 3 { 3 } else { native + 3 };
    let share = budget.ram as f64 * RAM_SHARE;
    // (Its pixels are copied to the picture's frame at the load.)
    let much = holding() && need.max(w as u128 * h as u128 * 6) as f64 > share;
    if much || LevelPlan::new(header.width, header.height, budget.ram, false).top > 0 {
        if let Some(planned) = vips::rows_of_whole(src, ifd, p, &header, budget)? {
            return Ok(planned);
        }
    }
    if need as f64 > share {
        return Err(Refused::Error(Error::too_big(messages::check_need("TIFF", w, h, need as f64, share))));
    }
    // What it holds: the samples, the RGB made of them (which is turned into
    // another when they are gone), what the stretch looks at, and each worker's
    // piece, twice where its samples are packed: as many as there is room for.
    // (Three samples of a byte give way to their colours one row after the other.)
    let in_place = native == 3 && !matches!(p.photometric, 3 | 5 | 8..=10);
    let picture = w as u128 * h as u128 * if in_place && f.turn == 1 { 3 } else { native + 3 };
    let piece = super::piece_bytes(p).1.saturating_mul(2).max(1);
    let room = (budget.ram as u128).saturating_sub(picture) / piece;
    let workers = room.min(budget.workers as u128).min(h.div_ceil(seg_h) as u128).max(1);
    let step = sample_step(h, w, f.colours) as u64;
    let looked_at = if dt.narrow() { 0 } else { h.div_ceil(step) as u128 * w.div_ceil(step) as u128 * f.colours as u128 * 24 };
    let bytes = picture + piece.saturating_mul(workers).max(looked_at);
    crate::how::decodes(w as usize, h as usize, bytes, 0, true).map_err(Refused::Error)?;
    let jpeg = if matches!(p.compression, 6 | 7) { Some(jpeg_pieces(src, ifd, p, planes, bits, dt)?) } else { None };
    let spec = spec_of(p, dt, bits, planes, jpeg.as_ref())?;
    super::piece_fits(p, src.size, &spec, budget)?;
    // (A no-data value, GDAL_NODATA, is what tifffile fills pieces with that the
    // file leaves out: they are black here.)
    if p.tiled() && (p.tilewidth > u32::MAX as u64 || p.tilelength > u32::MAX as u64) {
        return Err(Refused::Later("its tiles are too big".into()));
    }
    let palette = colour_map(src, ifd, p, dt, bits)?;
    inks_fit(p, dt, bits)?;

    let data = Mapped::open_all(&header.file, budget.ram, "TIFF")?;
    let (mut offsets, mut counts) = (p.offsets.clone(), p.counts.clone());
    if p.compression == 1 && contiguous(p) {
        // tifffile reads the whole page from its first offset in one go,
        // whatever the byte counts say (`FileHandle.read_array`), and raises
        // when the file ends first.
        if p.subsampled() {
            return Err(Refused::Fails("chroma subsampling not supported".into()));
        }
        let nbytes = w as u128 * h as u128 * native;
        let held = src.size.saturating_sub(offsets[0]);
        if (held as u128) < nbytes {
            return Err(Refused::Fails(format!("failed to read {nbytes} bytes, got {held}")));
        }
        let mut at = offsets[0];
        for i in 0..needed as usize {
            let top = (i as u128 % per_plane) as u64 * seg_h;
            let rows = if p.tiled() { seg_h } else { seg_h.min(h - top) };
            let size = rows * piece_w * (spp / planes) * dt.size as u64;
            (offsets[i], counts[i]) = (at, size);
            at += size;
        }
    }
    let mut pieces = Pieces {
        data: super::PieceData::Mapped(std::sync::Arc::new(data)),
        offsets,
        counts,
        width: w as u32,
        height: h as u32,
        seg_h: seg_h.min(u32::MAX as u64) as u32,
        piece_w: piece_w as u32,
        across: across as u32,
        tiled: p.tiled(),
        spec,
        told: Told::default(),
    };
    let workers = if let Codec::Picture(of) = spec.codec {
        workers.min((budget.ram as u128).saturating_sub(picture) / piece.saturating_add(of.memory() as u128)).max(1)
    } else if spec.codec == Codec::Lzma {
        pieces.dictionaries(budget, 3)?;
        workers.min((budget.ram as u128).saturating_sub(picture) / piece.saturating_add(pieces.spec.lzma.each as u128)).max(1)
    } else {
        workers
    };
    let (w, h, spp) = (w as usize, h as usize, spp as usize);
    let mut raw = alloc(w * h * spp * dt.size)?;
    let short = decode_all(&pieces, jpeg.as_ref(), planes as usize, per_plane as usize, &mut raw, spp, (workers as usize, budget.workers))?;

    // Bring the samples to 8-bit RGB (imaging.py:1080-1105).
    let mut dt = dt;
    let mut bits = bits;
    let mut colours = f.colours as usize;
    let mut alpha = f.alpha.map(|a| a as usize);
    if p.photometric == 0 {
        white_is_zero(&mut raw, dt, bits, spp, alpha);
    }
    if p.photometric == 6 {
        colours = spp.min(3);
        alpha = None;
    }
    if dt.num == Num::Bool {
        dt = Dtype::U8; // 0 and 1 in bytes, scaled up with the other low depths
    }
    let wide = !dt.narrow();
    let mut stored = if in_place { Vec::new() } else { alloc(w * h * 3)? };
    let row_in = w * spp * dt.size;
    if let Some(table) = palette {
        for (src, dst) in raw.chunks_exact(row_in).zip(stored.chunks_exact_mut(w * 3)) {
            // (numpy's IndexError)
            mapped(&table, src, dst, spp, dt).map_err(|at| Refused::Fails(format!("a pixel's colour {at} is past the end of its colour map")))?;
        }
        bits = 8;
        dt = Dtype::U8;
    } else if p.photometric == 5 {
        // Inks to light, the plain way: no profile is applied.
        for (src, dst) in raw.chunks_exact(row_in).zip(stored.chunks_exact_mut(w * 3)) {
            inked(src, dst, spp, dt);
        }
        header.icc = None; // a CMYK profile no longer describes these pixels
    } else if let Some(lab) = lab {
        let bands: Vec<Mutex<&mut [u8]>> = stored.chunks_mut(BAND as usize * w * 3).map(Mutex::new).collect();
        run_tasks(bands.len(), budget.workers, &AtomicI32::new(0), |b| {
            let mut out = bands[b].lock().unwrap_or_else(|p| p.into_inner());
            for (s, d) in raw[b * BAND as usize * row_in..].chunks_exact(row_in).zip(out.chunks_exact_mut(w * 3)) {
                lab.flat(s, d);
            }
            Ok(())
        })?;
        drop(bands);
        header.icc = None; // (as above)
    } else {
        let stretch = if wide {
            let scale = Scale { dt, colours, alpha, premultiplied: f.premultiplied };
            let step = sample_step(h as u64, w as u64, colours as u64);
            let mut sample = Vec::new();
            for y in (0..h).step_by(step) {
                scale.room(w.div_ceil(step), &mut sample)?;
                for px in raw[y * row_in..][..row_in].chunks_exact(spp * dt.size).step_by(step) {
                    scale.take(px, &mut sample);
                }
            }
            Some(rich::known(&mut header, scale.stretch(&sample, budget.workers)?, dt))
        } else {
            None
        };
        let convert = Convert::new(dt, bits, spp, colours, alpha, f.premultiplied, stretch);
        if in_place {
            convert_in_place(&convert, &mut raw, w, budget.workers)?;
            stored = std::mem::take(&mut raw);
        } else {
            convert_rows(&convert, &raw, &mut stored, w, row_in, budget.workers)?;
        }
    }
    drop(raw);
    let turn = f.turn as u8;
    let (uw, uh) = upright_size(turn, w as u32, h as u32);
    let pixels = if turn == 1 {
        stored
    } else {
        let mut up = alloc(w * h * 3)?;
        // Each upright row from where it is stored: turned the other way.
        let back = match turn {
            6 => 8,
            8 => 6,
            t => t,
        };
        let row = uw as usize * 3;
        let bands: Vec<Mutex<&mut [u8]>> = up.chunks_mut(BAND as usize * row).map(Mutex::new).collect();
        run_tasks(bands.len(), budget.workers, &AtomicI32::new(0), |b| {
            let mut band = bands[b].lock().unwrap_or_else(|p| p.into_inner());
            for (uy, row) in (b as u32 * BAND..).zip(band.chunks_exact_mut(row)) {
                for (ux, px) in (0..).zip(row.chunks_exact_mut(3)) {
                    let (y, x) = upright_at(back, uy, ux, uw, uh);
                    px.copy_from_slice(&stored[(y as usize * w + x as usize) * 3..][..3]);
                }
            }
            Ok(())
        })?;
        drop(bands);
        up
    };
    header.width = uw;
    header.height = uh;
    header.turn = 1;
    header.bits = bits.min(u8::MAX as u64) as u8;
    header.band_h = BAND;
    header.streamable = false;
    header.how = format!("{}{} TIFF read whole", depth_words(bits, dt), compression_name(p.compression));
    let warning = short.then(|| messages::DAMAGED_PART.to_string());
    Ok((header, Plan::Whole { decode: Box::new(WholeTiff { pixels: Mutex::new(Some(pixels)), warning }), scratch: 0 }))
}

/// The colour map of a page that has one, as bytes: all reds, all greens, all blues.
fn colour_map(src: &FileSource, ifd: &Ifd, p: &Page, dt: Dtype, bits: u64) -> Result<Option<Vec<u8>>, Refused> {
    if p.photometric != 3 {
        return Ok(None);
    }
    if dt.num != Num::U {
        return Err(Refused::Later(format!("a palette indexed by {bits}-bit samples of this type")));
    }
    match ifd.numbers(src, 320) {
        Ok(Numbers::Whole(v)) if !v.is_empty() && v.len() % 3 == 0 => {
            // table >> 8 if table.max() > 255 else table, as bytes
            let shift = if v.iter().any(|&x| x > 255) { 8 } else { 0 };
            Ok(Some(v.iter().map(|&x| (x >> shift) as u8).collect()))
        }
        _ => Err(Refused::Later("its colour map can't be used".into())),
    }
}

/// Whether inks have samples that are read.
fn inks_fit(p: &Page, dt: Dtype, bits: u64) -> Result<(), Refused> {
    if p.photometric == 5 && !(dt.narrow() && bits == dt.size as u64 * 8) {
        return Err(Refused::Fails("CMYK is read at 8 or 16 bits only".into()));
    }
    Ok(())
}

/// Indices to the colours of `table`. Err: one is past its end.
fn mapped(table: &[u8], src: &[u8], dst: &mut [u8], spp: usize, dt: Dtype) -> Result<(), usize> {
    let n = table.len() / 3;
    for (s, d) in src.chunks_exact(spp * dt.size).zip(dst.chunks_exact_mut(3)) {
        let at = samples::value(dt, &s[..dt.size]) as usize;
        if at >= n {
            return Err(at);
        }
        d.copy_from_slice(&[table[at], table[n + at], table[2 * n + at]]);
    }
    Ok(())
}

/// Inks to light, the plain way.
fn inked(src: &[u8], dst: &mut [u8], spp: usize, dt: Dtype) {
    for (s, d) in src.chunks_exact(spp * dt.size).zip(dst.chunks_exact_mut(3)) {
        // (Of 16 bits the top byte, in machine order.)
        let ink = |k: usize| s[(k + 1) * dt.size - 1] as u32;
        let k = 255 - ink(3);
        for c in 0..3 {
            d[c] = (((255 - ink(c)) * k + 127) / 255) as u8;
        }
    }
}

/// What `plan_whole` makes of a page's samples, for a page that is read by rows
/// (`vips::rows_of_whole`).
#[derive(Clone, Debug)]
pub(super) struct Lines {
    dt: Dtype,
    bits: u64,
    spp: usize,
    /// The samples are turned over first, but for the opacity.
    over: Option<Option<usize>>,
    to: To,
}

#[derive(Clone, Debug)]
enum To {
    Map(Vec<u8>),
    Inks,
    Lab(Lab),
    Samples(Convert),
}

impl Lines {
    /// None: what a sample is shown as takes a look at all of them (floats, 32 bits).
    pub(super) fn of(src: &FileSource, ifd: &Ifd, p: &Page, dt: Dtype, bits: u64) -> Result<Option<Lines>, Refused> {
        let (f, spp) = (facts(p), p.spp as usize);
        let flat = if dt.num == Num::Bool { Dtype::U8 } else { dt };
        let to = if let Some(lab) = Lab::of(src, ifd, p, dt).map_err(|e| Refused::Error(Error::value(e.to_string())))? {
            To::Lab(lab)
        } else if !flat.narrow() {
            return Ok(None);
        } else if let Some(table) = colour_map(src, ifd, p, dt, bits)? {
            if table.len() / 3 < 1 << bits {
                return Ok(None); // (A pixel may be past its end.)
            }
            To::Map(table)
        } else if p.photometric == 5 {
            inks_fit(p, dt, bits)?;
            To::Inks
        } else {
            let (colours, alpha) = if p.photometric == 6 { (spp.min(3), None) } else { (f.colours as usize, f.alpha.map(|a| a as usize)) };
            To::Samples(Convert::new(flat, bits, spp, colours, alpha, f.premultiplied, None))
        };
        let over = (p.photometric == 0).then_some(f.alpha.map(|a| a as usize));
        Ok(Some(Lines { dt, bits, spp, over, to }))
    }

    /// Whether the page's profile is of the colours that are made.
    pub(super) fn keep_profile(&self) -> bool {
        !matches!(self.to, To::Inks | To::Lab(_))
    }

    /// A row of samples, which are changed on the way, to RGB.
    pub(super) fn row(&self, src: &mut [u8], dst: &mut [u8]) {
        if let Some(alpha) = self.over {
            white_is_zero(src, self.dt, self.bits, self.spp, alpha);
        }
        match &self.to {
            // (No index is past its end: `of`.)
            To::Map(table) => _ = mapped(table, src, dst, self.spp, self.dt),
            To::Inks => inked(src, dst, self.spp, self.dt),
            To::Lab(lab) => lab.flat(src, dst),
            To::Samples(convert) => convert.row(src, dst, dst.len() / 3),
        }
    }
}

fn alloc(n: usize) -> Result<Vec<u8>, Refused> {
    let mut v = Vec::new();
    if v.try_reserve_exact(n).is_err() {
        return Err(Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ)));
    }
    v.resize(n, 0);
    Ok(v)
}

/// MinIsWhite: 0 is white, so the scale is turned over (imaging.py:1084-1086):
/// `~raw` for bits, `(1 << bits) - 1 - raw` in the type for unsigned numbers,
/// `-raw` otherwise. Of each pixel's `spp` samples not `alpha`, its opacity,
/// which Python turns over as well.
fn white_is_zero(raw: &mut [u8], dt: Dtype, bits: u64, spp: usize, alpha: Option<usize>) {
    let size = dt.size;
    let colours = |(i, s)| (alpha.is_none() || alpha != Some(i % spp)).then_some(s);
    for s in raw.chunks_exact_mut(size).enumerate().filter_map(colours) {
        match (dt.num, size) {
            (Num::Bool, _) => s[0] = (s[0] == 0) as u8,
            (Num::U, _) => {
                let top = if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 };
                let mut b = [0u8; 8];
                b[..size].copy_from_slice(s);
                let v = top.wrapping_sub(u64::from_le_bytes(b));
                s.copy_from_slice(&v.to_le_bytes()[..size]);
            }
            (Num::I, _) => {
                let mut b = [0u8; 8];
                b[..size].copy_from_slice(s);
                let v = (u64::from_le_bytes(b)).wrapping_neg();
                s.copy_from_slice(&v.to_le_bytes()[..size]);
            }
            (Num::F, 2) => s[1] ^= 0x80,
            (Num::F, 4) => s[3] ^= 0x80,
            (Num::F, _) => s[7] ^= 0x80,
            (Num::Other, _) => {}
        }
    }
}

/// How tifffile's `decode_jpeg` has the page's JPEG pieces decoded.
pub(super) struct JpegPieces {
    pub(super) tables: Option<Vec<u8>>,
    pub(super) colour: Colour,
    pub(super) bands: u8,
}

/// tifffile's JPEG decoding for this page: JPEGTables, and the colour
/// spaces of `jpeg_decode_colorspace` (an RGB page whose first piece is not
/// JFIF: RGB components; planes apart: grey; CMYK: to CMYK, which libjpeg
/// brings four components to by its own guess; otherwise that guess).
pub(super) fn jpeg_pieces(src: &FileSource, ifd: &Ifd, p: &Page, planes: u64, bits: u64, dt: Dtype) -> Result<JpegPieces, Refused> {
    let bands = p.spp / planes;
    if bits != 8 || dt != Dtype::U8 || !(matches!(bands, 1 | 3) || (bands == 4 && p.photometric == 5)) {
        return Err(Refused::Later(format!("JPEG pieces of {bands} {bits}-bit samples (photometric {})", p.photometric)));
    }
    let tables = match ifd.value(src, 347) {
        Ok(super::ifd::Value::Bytes(b)) => Some(b),
        _ => None,
    };
    let jfif = {
        let f = |o: u64, n: usize| -> Option<Vec<u8>> {
            let mut b = vec![0u8; n];
            (super::ifd::Source::read_at(src, o, &mut b).ok()? == n).then_some(b)
        };
        match (p.offsets.first(), p.counts.first()) {
            (Some(&o), Some(&c)) if o != 0 && c >= 11 => f(o.saturating_add(6), 4).is_some_and(|b| b == b"JFIF"),
            _ => false,
        }
    };
    let colour = if p.extrasamples.is_empty() && p.photometric == 2 && !jfif && planes == 1 { Colour::Rgb } else { Colour::Guess };
    Ok(JpegPieces { tables, colour, bands: bands as u8 })
}

/// imagecodecs' errors tifffile hands to `ljpeg_decode` instead of raising.
fn ljpeg_words(words: &str) -> bool {
    ["Unsupported JPEG data precision", "Unsupported color conversion", "Bogus Huffman table definition", "SOF type"]
        .iter()
        .any(|w| words.contains(w))
}

/// Decode every piece into `raw` (rows x columns x samples, machine order),
/// a band of pieces' rows a task. A piece listed as empty (no bytes, or at
/// offset 0) stays zero, tifffile's `nodata`. A piece its codec refuses:
/// `Fails` (tifffile raises). Ok: whether a piece decoded short (tifffile
/// pads it with zeros and logs "truncated strip ... padded").
fn decode_all(
    pieces: &Pieces,
    jpeg: Option<&JpegPieces>,
    planes: usize,
    per_plane: usize,
    raw: &mut [u8],
    spp: usize,
    (workers, all): (usize, usize),
) -> Result<bool, Refused> {
    let spec: Spec = pieces.spec;
    let short = std::sync::atomic::AtomicBool::new(false);
    let w = pieces.width as usize;
    let size = spec.dtype.size;
    let band = pieces.seg_h as usize * w * spp * size;
    let across = pieces.across as usize;
    let bands: Vec<Mutex<&mut [u8]>> = raw.chunks_mut(band).map(Mutex::new).collect();
    // The buffers of the tasks that are done, and the refusal of the first piece that has one.
    let buffers: Mutex<Vec<(Vec<u8>, Vec<u8>)>> = Mutex::new(Vec::new());
    let failed: Mutex<Option<(usize, Refused)>> = Mutex::new(None);
    // (A picture that is all of the page is decoded on every thread; on a thread of the pool none may wait for others of it.)
    let each = if bands.len() == 1 || workers == 1 { all.max(1) } else { 1 };
    let done = run_tasks(bands.len(), workers, &AtomicI32::new(0), |r| {
        let mut chunk = bands[r].lock().unwrap_or_else(|p| p.into_inner());
        let (mut buf, mut scratch) = buffers.lock().unwrap_or_else(|p| p.into_inner()).pop().unwrap_or_default();
        for i in (0..planes * across).map(|k| k / across * per_plane + r * across + k % across) {
            let (plane, j) = (i / per_plane, i % per_plane);
            match piece_into(pieces, jpeg, i, j, plane, &mut chunk, spp, &mut buf, &mut scratch, each) {
                Ok(true) => short.store(true, std::sync::atomic::Ordering::Relaxed),
                Ok(false) => {}
                Err(e) => {
                    let mut failed = failed.lock().unwrap_or_else(|p| p.into_inner());
                    if failed.as_ref().is_none_or(|(at, _)| r < *at) {
                        *failed = Some((r, e));
                    }
                    return Err(Error::internal("a piece that is refused")); // (`failed` says how)
                }
            }
        }
        buffers.lock().unwrap_or_else(|p| p.into_inner()).push((buf, scratch));
        Ok(())
    });
    match failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
        Some((_, e)) => Err(e),
        None => done.map(|()| short.into_inner()).map_err(Refused::Error),
    }
}

/// Piece `i` (place `j` in plane `plane`) into `chunk`, the picture's rows
/// from the piece's top row on. Ok: whether it decoded short (the rest
/// zeros).
#[allow(clippy::too_many_arguments)]
fn piece_into(
    pieces: &Pieces,
    jpeg: Option<&JpegPieces>,
    i: usize,
    j: usize,
    plane: usize,
    chunk: &mut [u8],
    spp: usize,
    buf: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
    workers: usize,
) -> Result<bool, Refused> {
    if pieces.counts[i] == 0 || pieces.offsets[i] == 0 {
        // (A strip with a place and no length is lost; it isn't one that was left out.)
        return Ok(!pieces.tiled && pieces.offsets[i] != 0);
    }
    let mut short = false;
    let spec = pieces.spec;
    let (y, x, rows, cols) = pieces.shape(j);
    let n = spec.samples_len(rows, cols);
    if buf.len() < n {
        if buf.try_reserve_exact(n - buf.len()).is_err() {
            return Err(Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ)));
        }
        buf.resize(n, 0);
    }
    let mut read = Vec::new();
    let data = pieces.bytes(i, &mut read).map_err(Refused::Error)?;
    if let Some(jp) = jpeg {
        let fit = Fit::Tifffile { tiled: pieces.tiled };
        tiff_jpeg::turbo_piece(data, jp.tables.as_deref(), jp.bands, jp.colour, fit, rows, cols, scratch, &mut buf[..n]).map_err(|e| {
            if e == tiff_jpeg::NO_ROOM {
                Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ))
            } else if ljpeg_words(&e) {
                Refused::Later(format!("piece {i}: tifffile hands it to ljpeg_decode ({e})"))
            } else {
                Refused::Fails(e)
            }
        })?;
    } else {
        // What the codec gave short of the piece is zeros (tifffile's padding).
        let codec = |data: &[u8], out: &mut [u8]| spec.codec_decode(data, (rows, cols), out, &mut None, &AtomicI32::new(0), workers);
        let (got, want) = spec.decode_by(data, rows, cols, scratch, buf, codec).map_err(|e| {
            if e == tiff_jpeg::NO_ROOM {
                Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ))
            } else {
                Refused::Fails(e)
            }
        })?;
        short = got < want;
    }
    let (w, h) = (pieces.width as usize, pieces.height as usize);
    let size = spec.dtype.size;
    let pspp = spec.spp;
    let rr = rows.min(h.saturating_sub(y as usize));
    let cc = cols.min(w.saturating_sub(x as usize));
    for r in 0..rr {
        let src = &buf[r * cols * pspp * size..];
        let row = &mut chunk[r * w * spp * size..(r + 1) * w * spp * size];
        if pspp == spp {
            let at = x as usize * spp * size;
            row[at..at + cc * spp * size].copy_from_slice(&src[..cc * spp * size]);
        } else {
            for c in 0..cc {
                let at = ((x as usize + c) * spp + plane) * size;
                row[at..at + size].copy_from_slice(&src[c * size..(c + 1) * size]);
            }
        }
    }
    Ok(short)
}

/// `_tiff_pixels`' function over every row, a band of rows a task.
fn convert_rows(convert: &Convert, raw: &[u8], out: &mut [u8], w: usize, row_in: usize, workers: usize) -> Result<(), Error> {
    let rows = BAND as usize;
    let bands: Vec<Mutex<&mut [u8]>> = out.chunks_mut(rows * w * 3).map(Mutex::new).collect();
    run_tasks(bands.len(), workers, &AtomicI32::new(0), |b| {
        let mut out = bands[b].lock().unwrap_or_else(|p| p.into_inner());
        for (s, d) in raw[b * rows * row_in..].chunks_exact(row_in).zip(out.chunks_exact_mut(w * 3)) {
            convert.row(s, d, w);
        }
        Ok(())
    })
}

/// `convert_rows` of samples that take as much as their colours, to where they are.
fn convert_in_place(convert: &Convert, px: &mut [u8], w: usize, workers: usize) -> Result<(), Error> {
    if convert.plain() {
        return Ok(());
    }
    let bytes = convert.each_byte();
    let bands: Vec<Mutex<&mut [u8]>> = px.chunks_mut(BAND as usize * w * 3).map(Mutex::new).collect();
    run_tasks(bands.len(), workers, &AtomicI32::new(0), |b| {
        if let Some(bytes) = &bytes {
            bands[b].lock().unwrap_or_else(|p| p.into_inner()).iter_mut().for_each(|v| *v = bytes[*v as usize]);
            return Ok(());
        }
        let mut row = Vec::new();
        row.try_reserve_exact(w * 3).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        for px in bands[b].lock().unwrap_or_else(|p| p.into_inner()).chunks_exact_mut(w * 3) {
            row.clear();
            row.extend_from_slice(px);
            convert.row(&row, px, w);
        }
        Ok(())
    })
}

/// The finished pixels, handed over at load.
struct WholeTiff {
    pixels: Mutex<Option<Vec<u8>>>,
    /// `DAMAGED_PART` when a piece decoded short.
    warning: Option<String>,
}

impl Whole for WholeTiff {
    fn decode(&self, out: &mut [u8], _cancel: &AtomicI32, _workers: usize) -> Result<Option<String>, Error> {
        let pixels = self.pixels.lock().unwrap_or_else(|p| p.into_inner()).take();
        let Some(pixels) = pixels else { return Err(Error::internal("the TIFF's pixels were handed over already")) };
        if out.len() != pixels.len() {
            return Err(Error::internal("the TIFF's pixels and the frame differ in size"));
        }
        out.copy_from_slice(&pixels);
        Ok(self.warning.clone())
    }
}
