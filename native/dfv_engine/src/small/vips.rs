//! GIF and WebP, which Python reads with libvips (`_plan_vips`,
//! imaging.py:1227-1270; `_to_srgb8`, imaging.py:376-394): libvips' gifload
//! (nsgif) and webpload (libwebp) give 8-bit RGB or RGBA, and transparency
//! is laid on PAGE (white) by `flatten`, which for 8-bit samples is
//! `(ink * a + 255 * (255 - a)) // 255` (checked against libvips 8.18 for
//! every ink and alpha).
//!
//! WebP is `small::webp` (P5-5). A GIF is read as Python reads it
//! (PHASE5_DESIGN 4.6, P5-6), its planners in their order:
//! 1. libvips with `fail_on=error` (`small::nsgif`, libnsgif's scan and
//!    first-frame decode, ported): the canvas, the warning it logs; at load,
//!    the first frame's LZW. When that decode fails, `_load_again`: the rows
//!    shown so far are to be drawn again, and Pillow's whole picture
//!    (`pil::read_gif`) takes the place of all of them, or the damaged-file
//!    error.
//! 2. Pillow (`_plan_array`), where libvips can't open the file.
//! 3. libvips without `fail_on`: what there is of a first frame cut short,
//!    with Python's warning, or its damaged-file error when nothing of the
//!    picture came through.
//! When all three fail: `_unreadable`'s words, libvips' first.
//!
//! The first frame's LZW runs at load (P4-9). For a file whose first frame
//! is whole and covers the canvas it is the gif crate's, streamed band by
//! band; where the crate stops early (an end code before the last pixel,
//! a bad code), or for any other file, it is the port of libnsgif's.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

use super::{nsgif, pil, Refused};
use crate::budget::{Budget, LevelPlan};
use crate::error::{Error, ErrorKind};
use crate::work::next_reader;
use crate::mapped::Mapped;
use crate::messages;
use crate::rich::{Got, More};
use crate::sniff::Kind;
use crate::store::{whole_fits, Coarse, Header, Opaque, Plan, RowsDone, Whole};
use crate::BAND;

/// libvips' `flatten` onto PAGE for 8-bit RGBA.
pub fn flatten(rgba: &[u8], out: &mut [u8]) {
    for (px, o) in rgba.chunks_exact(4).zip(out.chunks_exact_mut(3)) {
        let a = px[3] as u32;
        for k in 0..3 {
            o[k] = ((px[k] as u32 * a + crate::PAGE[k] as u32 * (255 - a)) / 255) as u8;
        }
    }
}

/// libvips' `flatten` onto PAGE, in place: the RGBA samples in `buf`
/// become its first three quarters, RGB (each pixel is read before its
/// RGB is written, and never written over a pixel still to be read).
#[cfg(test)]
fn flatten_in_place(buf: &mut Vec<u8>) {
    let n = buf.len() / 4;
    for i in 0..n {
        let px = [buf[4 * i], buf[4 * i + 1], buf[4 * i + 2], buf[4 * i + 3]];
        flatten(&px, &mut buf[3 * i..3 * i + 3]);
    }
    buf.truncate(n * 3);
}

/// The gif crate's per-frame limit: the default 50 MB, or one RGBA frame
/// of the canvas when that is larger.
fn gif_limit(w: usize, h: usize) -> gif::MemoryLimit {
    const DEFAULT: u64 = 50_000_000;
    let n = (w as u64 * h as u64 * 4).max(DEFAULT);
    gif::MemoryLimit::Bytes(std::num::NonZeroU64::new(n).unwrap())
}

/// The rows of an interlaced GIF in the order the file holds them (the
/// gif crate's `InterlaceIterator`: every 8th from 0, every 8th from 4,
/// every 4th from 2, every 2nd from 1).
fn interlaced_rows(height: usize) -> impl Iterator<Item = usize> {
    [(0, 8), (4, 8), (2, 4), (1, 2)].into_iter().flat_map(move |(start, step)| (start..height).step_by(step))
}

/// A band of the frame whose rows hold their indices in their last third
/// (`3 * width` bytes a row): the palette expanded in place. `seen`: whether
/// `skipped`, the index that isn't drawn, was met.
fn expand_band(band: &mut [u8], width: usize, lut: &[[u8; 3]; 256], indices: &mut Vec<u8>, skipped: Option<u8>, seen: &AtomicBool) {
    indices.resize(width, 0);
    let mut look = skipped.filter(|_| !seen.load(Ordering::Relaxed));
    for row in band.chunks_exact_mut(width * 3) {
        indices.copy_from_slice(&row[width * 2..]);
        if look.is_some_and(|i| indices.contains(&i)) {
            seen.store(true, Ordering::Relaxed);
            look = None;
        }
        for (o, &i) in row.chunks_exact_mut(3).zip(indices.iter()) {
            o.copy_from_slice(&lut[i as usize]);
        }
    }
}

/// Nothing to tell (`Whole::decode`).
struct NoMarks;

impl RowsDone for NoMarks {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

/// Pool threads that expand the palette beside the LZW: one. The LZW is
/// the slow part (photo.gif: see `GIF_HELPERS` in the commit of P4-9) and
/// a band's expansion takes a fraction of the time its LZW took, so a
/// second helper would only wait.
const GIF_HELPERS: usize = 1;

/// Why the gif crate's road stopped before the end.
enum Off {
    /// The crate gave up or ran out (its words do not matter: libnsgif's
    /// decode takes over); the rows above this were marked final.
    Crate(usize),
    /// Cancelled, or no memory.
    Error(Error),
}

/// A GIF's first frame, decoded at load (see the top of this file).
pub(crate) struct GifStream {
    data: Mapped,
    scan: nsgif::Scan,
    /// Opened with `fail_on=error` (planner 1), else without (planner 3).
    strict: bool,
    path: PathBuf,
    budget: Budget,
    /// "GIF via Pillow" once `_load_again` has read it so.
    how: Mutex<Option<String>>,
    opaque: Opaque,
}

impl GifStream {
    /// A sound file whose picture may be seen through.
    fn sees_through(&self) -> bool {
        self.strict && self.scan.warning.is_none() && self.scan.see_through()
    }

    /// The gif crate's road: a first frame (whole, as libvips opened the
    /// file with `fail_on=error`) at the canvas' corner and its size, with
    /// a code size the crate takes as libnsgif does.
    fn crate_road(&self) -> bool {
        let f = &self.scan.frames[0];
        self.strict && (f.x, f.y, f.w, f.h) == (0, 0, self.scan.width, self.scan.height) && (2..=8).contains(&self.data[f.start])
    }

    /// The first frame through the gif crate's LZW, a row at a time (rows
    /// in the file's order: an interlaced GIF's four passes put each row
    /// where it belongs), each row's indices kept at the end of its own
    /// row of the frame; every band whose rows are all in is a task on a
    /// pool thread that expands the palette in place and marks the band
    /// done, so bands appear top to bottom while the LZW runs.
    fn crate_stream<'a>(&self, out: &'a mut [u8], cancel: &AtomicI32, workers: usize, marks: &dyn RowsDone) -> Result<(), Off> {
        let (w, h) = (self.scan.width as usize, self.scan.height as usize);
        let row = w * 3;
        let lut = nsgif::lut(&self.data, &self.scan);
        let band_h = BAND as usize;
        let nb = h.div_ceil(band_h);
        let (skipped, seen) = (self.scan.frames[0].skipped(), AtomicBool::new(false));
        let mut bands: Vec<Option<&'a mut [u8]>> = out.chunks_mut(band_h * row).map(Some).collect();
        let mut rows_in = vec![0usize; nb];
        // Bands expanded, and how many from the top are.
        let progress = Mutex::new((vec![false; nb], 0usize));
        let finish = |b: usize, band: &mut [u8], indices: &mut Vec<u8>| {
            expand_band(band, w, &lut, indices, skipped, &seen);
            let mut p = progress.lock().unwrap_or_else(|p| p.into_inner());
            p.0[b] = true;
            while p.1 < nb && p.0[p.1] {
                p.1 += 1;
            }
            marks.rows_done((p.1 * band_h).min(h) as u32);
        };
        // The LZW, a row at a time; `ready(b, band)` for each band whose rows are in.
        let mut lzw = |ready: &mut dyn FnMut(usize, &'a mut [u8])| -> Result<(), Off> {
            let mut o = gif::DecodeOptions::new();
            o.set_color_output(gif::ColorOutput::Indexed);
            o.set_memory_limit(gif_limit(w, h));
            let off = |_| Off::Crate(0);
            let mut d = o.read_info(&self.data[..]).map_err(off)?;
            let f = d.next_frame_info().map_err(off)?.ok_or(Off::Crate(0))?;
            let f = (f.left as u32, f.top as u32, f.width as u32, f.height as u32, f.interlaced);
            let ours = &self.scan.frames[0];
            if f != (ours.x, ours.y, ours.w, ours.h, ours.interlaced) {
                return Err(Off::Crate(0));
            }
            let interlaced = f.4;
            let order: Box<dyn Iterator<Item = usize>> = if interlaced { Box::new(interlaced_rows(h)) } else { Box::new(0..h) };
            // An interlaced GIF's first pass is every 8th row: a coarse look
            // at the whole picture (`Coarse`, one pixel for each 8 x 8 block,
            // its top-left pixel), shown while the other passes come
            // (PHASE4_DESIGN 6.4a).
            let scale = Coarse::SCALE as usize;
            let (lw, lh) = (w.div_ceil(scale), h.div_ceil(scale));
            let mut look = (interlaced && lh < h).then(|| vec![0u8; lw * lh * 3]);
            for (n, y) in order.enumerate() {
                if cancel.load(Ordering::Relaxed) != 0 {
                    return Err(Off::Error(Error::cancelled()));
                }
                let b = y / band_h;
                let band = bands[b].as_deref_mut().ok_or_else(|| Off::Error(Error::internal("a GIF row came twice")))?;
                let at = (y - b * band_h) * row;
                let indices = &mut band[at + 2 * w..at + row];
                if !d.fill_buffer(indices).map_err(|_| Off::Crate(0))? {
                    return Err(Off::Crate(0));
                }
                if let Some(rgb) = look.as_mut() {
                    let line = &mut rgb[(y / scale) * lw * 3..(y / scale + 1) * lw * 3];
                    for (o, &i) in line.chunks_exact_mut(3).zip(indices.iter().step_by(scale)) {
                        o.copy_from_slice(&lut[i as usize]);
                    }
                    if n + 1 == lh {
                        let rgb = look.take().expect("the look was there");
                        marks.coarse(Coarse { width: lw as u32, height: lh as u32, rgb });
                    }
                }
                rows_in[b] += 1;
                if rows_in[b] == band_h.min(h - b * band_h) {
                    let band = bands[b].take().expect("the band was there");
                    ready(b, band);
                }
            }
            Ok(())
        };
        let mut result = Ok(());
        if workers < 2 {
            let mut indices = Vec::new();
            result = lzw(&mut |b, band| finish(b, band, &mut indices));
        } else {
            let finish = &finish;
            dfv_core::api::pool_for(GIF_HELPERS).in_place_scope(|s| {
                result = lzw(&mut |b, band| s.spawn(move |_| finish(b, band, &mut Vec::new())));
            });
        }
        if result.is_ok() && !seen.load(Ordering::Relaxed) {
            self.opaque.tell();
        }
        match result {
            Err(Off::Crate(_)) => {
                let p = progress.lock().unwrap_or_else(|p| p.into_inner());
                Err(Off::Crate((p.1 * band_h).min(h)))
            }
            other => other,
        }
    }

    /// libnsgif's decode of the first frame into `out`, whose rows above
    /// `kept` are final already (the crate's road got them right) and are
    /// not written again. Err(Ok(words)): libvips' error at load.
    fn libnsgif(&self, out: &mut [u8], kept: usize) -> Result<(), Result<&'static str, Error>> {
        let row = self.scan.width as usize * 3;
        let told = |all: bool| if all { self.opaque.tell() };
        if kept == 0 {
            return nsgif::decode(&self.data, &self.scan, out).map(told).map_err(Ok);
        }
        let mut all = Vec::new();
        all.try_reserve_exact(out.len()).map_err(|_| Err(Error::memory(messages::NO_MEMORY_TO_READ)))?;
        all.resize(out.len(), 0);
        let r = nsgif::decode(&self.data, &self.scan, &mut all);
        out[kept * row..].copy_from_slice(&all[kept * row..]);
        r.map(told).map_err(Ok)
    }

    /// The warning libvips' scan leaves with `fail_on=error`: `_load_vips`'s
    /// DAMAGED_READ with its words.
    fn strict_warning(&self) -> Option<String> {
        self.scan.warning.map(messages::damaged_read)
    }

    fn stream(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, marks: &dyn RowsDone) -> Result<Option<String>, Error> {
        let (w, h) = (self.scan.width as usize, self.scan.height as usize);
        if out.len() != w * h * 3 {
            return Err(Error::internal("the GIF and the frame differ in size"));
        }
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        let damaged = |words: &str| Error::damaged(messages::damaged_said(words)).final_();
        if !self.strict {
            // `_load_vips(strict=False)`: the frame as far as it goes, and
            // DAMAGED_PART, unless libvips complained and nothing of the
            // picture came through (its deepest level is one grey).
            if let Err(words) = nsgif::decode(&self.data, &self.scan, out) {
                return Err(damaged(words));
            }
            if let Some(heard) = self.scan.warning {
                if uniform(out, w, h)? {
                    return Err(damaged(heard));
                }
            }
            marks.rows_done(h as u32);
            return Ok(Some(messages::DAMAGED_PART.to_string()));
        }
        let kept = if self.crate_road() {
            match self.crate_stream(out, cancel, workers, marks) {
                Ok(()) => return Ok(self.strict_warning()),
                Err(Off::Error(e)) => return Err(e),
                Err(Off::Crate(kept)) => kept,
            }
        } else {
            0
        };
        match self.libnsgif(out, kept) {
            Ok(()) => {
                marks.rows_done(h as u32);
                Ok(self.strict_warning())
            }
            Err(Ok(words)) => {
                // `_load_again` (imaging.py:1692-1706): every band is to be
                // drawn again (`band_done[:] = False`), and Pillow reads the
                // file whole; if it gives a picture of this size, all of it
                // goes in place of what had arrived (`np.copyto`), with
                // DAMAGED_READ and libvips' words. That includes the rows
                // above `kept` the crate's road showed: Pillow colours some
                // indices otherwise (a grey ramp it reads as L, where libvips
                // has black past the table). Else libvips again without
                // `fail_on`, whose decode fails the same way.
                marks.again();
                next_reader();
                if let Ok(d) = pil::read_gif(&self.path, &self.data, self.budget) {
                    if (d.width, d.height) == (w, h) {
                        let (rgb, _) = super::to_rgb8(&d)?;
                        out.copy_from_slice(&rgb);
                        *self.how.lock().unwrap_or_else(|p| p.into_inner()) = Some("GIF via Pillow".into());
                        marks.rows_done(h as u32);
                        return Ok(Some(messages::damaged_read(words)));
                    }
                }
                Err(damaged(words))
            }
            Err(Err(e)) => Err(e),
        }
    }
}

impl Whole for GifStream {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.stream(out, cancel, workers, &NoMarks)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        self.stream(out, cancel, workers, rows)
    }

    fn how(&self) -> Option<String> {
        self.how.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn rich(&self, _floats: bool, budget: Budget, cancel: &AtomicI32) -> Option<Result<Got, Error>> {
        self.sees_through().then(|| nsgif::decode_rgba(&self.data, &self.scan, budget, cancel).map(Got::shown))
    }
}

/// `_load_vips`' test of a picture with nothing in it: its deepest level
/// (`LevelPlan`'s, built as the levels are, `Frame::build_levels`) all one
/// value.
pub(crate) fn uniform(rgb: &[u8], w: usize, h: usize) -> Result<bool, Error> {
    let deepest = LevelPlan::new(w as u32, h as u32, u64::MAX, true).deepest;
    let mut level: Vec<u8> = Vec::new();
    let (mut lw, mut lh) = (w as u32, h as u32);
    for _ in 0..deepest {
        let (nw, nh) = (lw / 2, lh / 2);
        if nw == 0 || nh == 0 {
            break;
        }
        let mut next = Vec::new();
        next.try_reserve_exact(nw as usize * nh as usize * 3).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        next.resize(nw as usize * nh as usize * 3, 0);
        let src: &[u8] = if level.is_empty() { rgb } else { &level };
        dfv_core::api::half_rgb8(src, lw as usize * 3, nw, nh, &mut next, nw as usize * 3).map_err(|e| Error::internal(e.message))?;
        level = next;
        (lw, lh) = (nw, nh);
    }
    let level: &[u8] = if level.is_empty() { rgb } else { &level };
    Ok(!level.is_empty() && level.iter().all(|&v| v == level[0]))
}

/// `_vips_decode_memory`: what libvips' decoder holds besides the levels.
fn scratch(w: usize, h: usize) -> u128 {
    w as u128 * h as u128 * 15 / 2
}

/// The header `_plan_vips` gives for a `w` x `h` GIF.
fn header_for(path: &Path, w: usize, h: usize) -> Header {
    let mut header = Header::new(path, Kind::Gif);
    header.width = w as u32;
    header.height = h as u32;
    header.bits = 8;
    header.grey = false;
    header.icc = None;
    header.ppi = None;
    header.band_h = BAND;
    header.streamable = true;
    header.how = "GIF via libvips".into();
    header
}

/// `_plan_vips` for GIF and WebP (`small::webp`). `Ok(None)` for other kinds.
pub(crate) fn plan_vips(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    match kind {
        Kind::Webp => super::webp::plan_webp(path, budget),
        Kind::Gif => plan_gif(path, budget).map(Some),
        _ => Ok(None),
    }
}

/// A GIF's planners, in Python's order (see the top of this file). A plan
/// libvips would read is put through the budget rules `Store::with_plan`
/// applies (`store::whole_fits`, Python's `_allocate`): a picture there is
/// no room for gets that answer before anything is unpacked.
fn plan_gif(path: &Path, budget: Budget) -> Result<(Header, Plan), Error> {
    let data = Mapped::open_later(path, budget.ram, "GIF").map_err(|e| match e.kind {
        ErrorKind::Memory => e,
        _ => e.final_(),
    })?;
    let scanned = nsgif::scan(&data);
    let planned = |data: Mapped, scan: nsgif::Scan, strict: bool| -> Result<(Header, Plan), Error> {
        let (w, h) = (scan.width as usize, scan.height as usize);
        let mut header = Header { alpha: scan.see_through(), moves: scan.count > 1, ..header_for(path, w, h) };
        whole_fits(&header, scratch(w, h), budget)?;
        let opaque = header.opaque.clone();
        let stream = GifStream { data, scan, strict, path: path.to_path_buf(), budget, how: Mutex::new(None), opaque };
        header.more = stream.sees_through().then_some(More { alpha: true, bits: 8, brightened: false, measured: Some(false) });
        Ok((header, Plan::Whole { decode: Box::new(stream), scratch: scratch(w, h) }))
    };
    let first = match scanned.open(true) {
        Ok(scan) => return planned(data, scan, true),
        Err(words) => words,
    };
    // Pillow (`_plan_array`): its TooBig is kept for the end, as Python
    // tries libvips again first.
    next_reader();
    let mut too_big = None;
    let pillow = match pil::read_gif(path, &data, budget) {
        Ok(d) => {
            let mut header = Header::new(path, Kind::Gif);
            header.how = "GIF via Pillow".into();
            header.moves = scanned.count > 1;
            return super::whole_from_decoded(header, d);
        }
        Err(Refused::Said(words)) => words,
        Err(Refused::Unidentified) => pil::cannot_identify(path),
        Err(Refused::Error(e)) if e.kind == ErrorKind::TooBig => {
            too_big = Some(e);
            String::new()
        }
        Err(Refused::Error(e)) => return Err(e),
    };
    let second = match scanned.open(false) {
        Ok(scan) => return planned(data, scan, false),
        Err(words) => words,
    };
    if let Some(e) = too_big {
        return Err(e);
    }
    let mut said = vec![format!("libvips: {first}")];
    if second != first {
        said.push(format!("libvips: {second}"));
    }
    said.push(format!("Pillow: {pillow}"));
    Err(Error::unreadable(messages::unreadable_kind(Kind::Gif.display_name()), said).final_())
}

#[cfg(test)]
mod tests {
    fn one_frame_gif(w: u16, h: u16) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut e = gif::Encoder::new(&mut out, w, h, &[0, 0, 0, 255, 255, 255]).unwrap();
            let px: Vec<u8> = (0..w as usize * h as usize).map(|i| (i % 2) as u8).collect();
            let f = gif::Frame { width: w, height: h, buffer: std::borrow::Cow::Owned(px), ..gif::Frame::default() };
            e.write_frame(&f).unwrap();
        }
        out
    }

    #[test]
    fn gif_over_the_crate_default_limit_is_read() {
        // 4000 x 4000 RGBA is 64 MB, over the crate's 50 MB default.
        let data = one_frame_gif(4000, 4000);
        let (got, _) = streamed(&data, 1);
        let got = got.unwrap();
        assert_eq!(got.len(), 4000 * 4000 * 3);
        assert_eq!(&got[..6], &[0, 0, 0, 255, 255, 255]);
    }

    #[test]
    fn gif_frame_larger_than_its_screen_grows_the_canvas() {
        // libnsgif: the first frame grows the canvas to cover itself; the
        // crate's road is not taken (the frame is not the screen it read).
        let mut data = one_frame_gif(300, 200);
        data[6..10].copy_from_slice(&[10, 0, 10, 0]);
        let scan = super::nsgif::scan(&data).open(true).unwrap();
        assert_eq!((scan.width, scan.height), (300, 200));
        let want = whole(&data).unwrap();
        assert_eq!(&want[..6], &[0, 0, 0, 255, 255, 255]);
        assert_eq!(streamed(&data, 1).0.unwrap(), want);
    }

    #[test]
    fn flatten_truncates_as_libvips() {
        let mut out = [0u8; 6];
        super::flatten(&[239, 0, 0, 17, 10, 20, 30, 255], &mut out);
        // (239*17 + 255*238) // 255 = 253 (253.9...), not rounded up
        assert_eq!(out, [253, 238, 238, 10, 20, 30]);
    }

    #[test]
    fn flatten_in_place_is_flatten() {
        let rgba: Vec<u8> = (0..4 * 37).map(|i| (i * 89 % 256) as u8).collect();
        let mut want = vec![0u8; 3 * 37];
        super::flatten(&rgba, &mut want);
        let mut buf = rgba.clone();
        super::flatten_in_place(&mut buf);
        assert_eq!(buf, want);
    }

    // -- the streamed GIF (P4-9) against the whole decode -----------------------------

    use super::{nsgif, GifStream};
    use crate::budget::Budget;
    use crate::mapped::Mapped;
    use crate::store::{Coarse, RowsDone};
    use std::sync::atomic::AtomicI32;
    use std::sync::Mutex;

    struct Frame1 {
        w: u16,
        h: u16,
        interlaced: bool,
        transparent: Option<u8>,
        /// A palette of its own (else the global one).
        local: Option<Vec<u8>>,
        /// Indices 0..colours (past the palette's end when colours is larger).
        colours: u16,
    }

    fn frame1(w: u16, h: u16) -> Frame1 {
        Frame1 { w, h, interlaced: false, transparent: None, local: None, colours: 4 }
    }

    /// A GIF with a 4-colour global palette (or 2: `short`), its first frame
    /// `f` and `more` later frames of the same size.
    fn gif_file(f: &Frame1, short: bool, more: usize) -> Vec<u8> {
        let global: Vec<u8> = if short { vec![200, 10, 20, 30, 220, 40] } else { vec![200, 10, 20, 30, 220, 40, 5, 6, 7, 90, 91, 92] };
        let mut out = Vec::new();
        {
            let mut e = gif::Encoder::new(&mut out, f.w, f.h, &global).unwrap();
            for k in 0..=more {
                let px: Vec<u8> = (0..f.w as usize * f.h as usize)
                    .map(|i| ((i / 3 + i / f.w as usize * 7 + k) % f.colours as usize) as u8)
                    .collect();
                let frame = gif::Frame {
                    width: f.w,
                    height: f.h,
                    interlaced: f.interlaced,
                    transparent: f.transparent,
                    palette: f.local.clone(),
                    buffer: std::borrow::Cow::Owned(px),
                    ..gif::Frame::default()
                };
                e.write_frame(&frame).unwrap();
            }
        }
        out
    }

    #[derive(Default)]
    struct Marks {
        upto: Mutex<Vec<u32>>,
        looks: Mutex<Vec<Coarse>>,
        /// For each `again`, how many `rows_done` calls came before it.
        again: Mutex<Vec<usize>>,
    }

    impl RowsDone for Marks {
        fn rows_done(&self, upto: u32) {
            self.upto.lock().unwrap().push(upto);
        }
        fn again(&self) {
            let told = self.upto.lock().unwrap().len();
            self.again.lock().unwrap().push(told);
        }
        fn coarse(&self, look: Coarse) {
            self.looks.lock().unwrap().push(look);
        }
    }

    /// libnsgif's decode alone (the port), opened with `fail_on=error`.
    fn whole(data: &[u8]) -> Result<Vec<u8>, String> {
        let scan = nsgif::scan(data).open(true)?;
        let mut out = vec![0u8; scan.width as usize * scan.height as usize * 3];
        nsgif::decode(data, &scan, &mut out)?;
        Ok(out)
    }

    fn stream_of(data: &[u8], strict: bool) -> GifStream {
        let scan = nsgif::scan(data).open(strict).expect("libvips opens it");
        let budget = Budget { ram: 1 << 30, workers: 4 };
        GifStream { data: Mapped::from_vec(data.to_vec()), scan, strict, path: "t.gif".into(), budget, how: Mutex::new(None), opaque: Default::default() }
    }

    /// The load as the store runs it (the crate's road where it can).
    fn streamed_with(data: &[u8], workers: usize) -> (Result<(Vec<u8>, Option<String>), crate::Error>, Marks) {
        let marks = Marks::default();
        let s = stream_of(data, true);
        let mut out = vec![0u8; s.scan.width as usize * s.scan.height as usize * 3];
        let r = s.stream(&mut out, &AtomicI32::new(0), workers, &marks).map(|w| (out, w));
        (r, marks)
    }

    fn streamed(data: &[u8], workers: usize) -> (Result<Vec<u8>, crate::Error>, Marks) {
        let (r, marks) = streamed_with(data, workers);
        (r.map(|(px, _)| px), marks)
    }

    /// The streamed load gives the whole decode's pixels, marks the rows
    /// from the top in order up to the last, on one worker and on several.
    fn same(data: &[u8], what: &str) -> Marks {
        let want = whole(data).unwrap_or_else(|e| panic!("{what}: the whole decode refused: {e}"));
        let mut last = None;
        for workers in [1, 4] {
            let (got, marks) = streamed(data, workers);
            let got = got.unwrap_or_else(|e| panic!("{what}, {workers} workers: {e}"));
            assert!(got == want, "{what}, {workers} workers: pixels differ");
            let upto = marks.upto.lock().unwrap().clone();
            assert!(upto.windows(2).all(|p| p[0] <= p[1]), "{what}: rows marked out of order: {upto:?}");
            let h = (want.len() / 3 / u16::from_le_bytes([data[6], data[7]]) as usize) as u32;
            assert_eq!(upto.last(), Some(&h), "{what}: not every row marked");
            assert!(marks.again.lock().unwrap().is_empty(), "{what}: rows drawn again");
            last = Some(marks);
        }
        last.unwrap()
    }

    #[test]
    fn streamed_gif_equals_the_whole_decode() {
        for (w, h) in [(1, 1), (7, 1), (13, 7), (13, 9), (61, 128), (61, 129), (33, 300), (5, 257)] {
            for interlaced in [false, true] {
                let f = Frame1 { interlaced, ..frame1(w, h) };
                let m = same(&gif_file(&f, false, 0), &format!("{w}x{h} interlaced {interlaced}"));
                let looks = m.looks.lock().unwrap();
                if interlaced && h > 1 {
                    assert_eq!(looks.len(), 1, "{w}x{h}: one coarse look");
                    assert_eq!((looks[0].width, looks[0].height), ((w as u32).div_ceil(8), (h as u32).div_ceil(8)));
                } else {
                    assert!(looks.is_empty(), "{w}x{h} interlaced {interlaced}: no coarse look");
                }
            }
        }
    }

    #[test]
    fn streamed_gif_coarse_look_is_every_eighth_pixel() {
        let f = Frame1 { interlaced: true, ..frame1(37, 300) };
        let data = gif_file(&f, false, 0);
        let want = whole(&data).unwrap();
        let (_, m) = streamed(&data, 1);
        let look = m.looks.lock().unwrap().pop().unwrap();
        for ly in 0..look.height as usize {
            for lx in 0..look.width as usize {
                let p = ((ly * 8) * 37 + lx * 8) * 3;
                assert_eq!(&look.rgb[(ly * look.width as usize + lx) * 3..][..3], &want[p..p + 3], "look ({lx}, {ly})");
            }
        }
    }

    #[test]
    fn streamed_gif_transparency_palettes_and_later_frames() {
        same(&gif_file(&Frame1 { transparent: Some(2), ..frame1(40, 150) }, false, 0), "transparent index");
        same(&gif_file(&Frame1 { transparent: Some(9), ..frame1(40, 150) }, false, 0), "transparent index past the palette");
        same(&gif_file(&Frame1 { colours: 4, ..frame1(40, 150) }, true, 0), "indices past a 2-colour palette");
        let local = (0..48u8).map(|i| i.wrapping_mul(37)).collect();
        same(&gif_file(&Frame1 { local: Some(local), colours: 16, interlaced: true, ..frame1(40, 150) }, false, 0), "a palette of its own");
        same(&gif_file(&frame1(40, 150), false, 3), "three later frames");
        // See-through is the page, past the table is black, as in the frames of a film.
        let data = gif_by_hand(4, 1, [200, 0, 0, 0, 200, 0], Some(0), false, 8, &lzw_literals(8, &[0, 1, 2, 255], None));
        same(&data, "an index past the palette beside a transparent one");
        assert_eq!(whole(&data).unwrap(), [crate::PAGE, [0, 200, 0], [0; 3], [0; 3]].concat());
    }

    #[test]
    fn streamed_gif_hands_over_to_libnsgif_where_the_crate_stops() {
        // Cut in the LZW: the structure says more rows than the data holds.
        // The crate stops; libnsgif's decode gives the rows there are and
        // leaves the rest, with no complaint (libvips has none).
        let mut tall = gif_file(&frame1(30, 40), false, 0);
        let at = tall.iter().position(|&b| b == 0x2c).unwrap();
        tall[8] = 80; // screen height 40 -> 80
        tall[at + 7] = 80; // frame height 40 -> 80
        let want = whole(&tall).unwrap();
        assert_eq!(&want[want.len() - 3..], &crate::PAGE, "the rows past the data are the page");
        for workers in [1, 4] {
            let (got, marks) = streamed_with(&tall, workers);
            let (px, warning) = got.unwrap();
            assert!(px == want, "{workers} workers: pixels differ");
            assert_eq!(warning, None);
            assert_eq!(marks.upto.lock().unwrap().last(), Some(&80));
        }
        // A bad code at the start of the frame: libvips' error at load,
        // and Pillow can't read it either: the damaged-file error.
        let mut bad = gif_file(&frame1(30, 40), false, 0);
        let lzw = at + 10 + 1;
        bad[lzw + 1] = 0xFF; // the first codes: past the table
        let (got, _) = streamed_with(&bad, 1);
        let e = got.expect_err("read a bad first code");
        assert_eq!(e.kind, crate::error::ErrorKind::Damaged, "{e:?}");
        assert!(e.reason.ends_with("(What the reader said: Invalid frame data)"), "{e:?}");
        // A file cut short after its first frame, or without its trailer:
        // the first frame, no complaint.
        let good = gif_file(&frame1(30, 40), false, 2);
        let want = whole(&good).unwrap();
        for (what, data) in [("cut", good[..good.len() - 40].to_vec()), ("no trailer", good[..good.len() - 1].to_vec())] {
            let (got, _) = streamed_with(&data, 1);
            assert_eq!(got.unwrap(), (want.clone(), None), "{what}");
        }
    }

    /// GIF LZW codes of code size `min` for `values`: literals only, with a
    /// clear before the width would pass `min + 2` bits; with `trick`,
    /// "clear, end, clear" before value `trick`, then the rest.
    fn lzw_literals(min: u32, values: &[u8], trick: Option<usize>) -> Vec<u8> {
        struct Bits {
            out: Vec<u8>,
            acc: u64,
            n: u32,
            min: u32,
            width: u32,
            entry: u32,
            first: bool,
        }
        impl Bits {
            fn put(&mut self, code: u32) {
                let clear = 1 << self.min;
                self.acc |= (code as u64) << self.n;
                self.n += self.width;
                while self.n >= 8 {
                    self.out.push(self.acc as u8);
                    self.acc >>= 8;
                    self.n -= 8;
                }
                if code == clear {
                    (self.width, self.entry, self.first) = (self.min + 1, clear + 2, true);
                } else if code != clear + 1 {
                    // The decoder's table grows by one for each code after
                    // the first, and its width by one at 2^width - 1.
                    if self.first {
                        self.first = false;
                    } else if self.entry < 4096 {
                        if self.entry == (1 << self.width) - 1 && self.width < 12 {
                            self.width += 1;
                        }
                        self.entry += 1;
                    }
                }
            }
        }
        let clear = 1u32 << min;
        let mut b = Bits { out: Vec::new(), acc: 0, n: 0, min, width: min + 1, entry: clear + 2, first: true };
        b.put(clear);
        for (i, &v) in values.iter().enumerate() {
            if trick == Some(i) {
                b.put(clear);
                b.put(clear + 1);
                b.put(clear);
            }
            if b.width > min + 2 {
                b.put(clear);
            }
            b.put(v as u32);
        }
        b.put(clear + 1);
        if b.n > 0 {
            b.out.push(b.acc as u8);
        }
        b.out
    }

    /// A GIF of one `w` x `h` frame at (0, 0): a 2-entry global table, a
    /// transparent index when asked, LZW `codes` of code size `min`.
    fn gif_by_hand(w: u16, h: u16, table: [u8; 6], transparent: Option<u8>, interlaced: bool, min: u8, codes: &[u8]) -> Vec<u8> {
        let mut g = b"GIF89a".to_vec();
        g.extend(w.to_le_bytes());
        g.extend(h.to_le_bytes());
        g.extend([0x80, 0, 0]);
        g.extend(table);
        if let Some(t) = transparent {
            g.extend([0x21, 0xF9, 4, 1, 0, 0, t, 0]);
        }
        g.extend([0x2C, 0, 0, 0, 0]);
        g.extend(w.to_le_bytes());
        g.extend(h.to_le_bytes());
        g.extend([if interlaced { 0x40 } else { 0 }, min]);
        for block in codes.chunks(255) {
            g.push(block.len() as u8);
            g.extend(block);
        }
        g.extend([0, 0x3B]);
        g
    }

    #[test]
    fn gif_read_again_by_pillow_replaces_the_rows_already_shown() {
        // P5-6 review. The LZW holds "clear, end, clear" after some rows,
        // then the rest. The gif crate stops at the end code, after it has
        // shown the bands above it; libnsgif's decode fails there (Invalid
        // frame data); Pillow, fed the file 65536 bytes at a time, reads on
        // past the end code. `_load_again` puts Pillow's whole picture in
        // place of what had arrived (imaging.py:1692-1706). (Index 2, past
        // the 2-entry table, is black in both.)
        use crate::store::Whole;
        let (w, h) = (128u16, 512u16);
        let values: Vec<u8> = (0..w as usize * h as usize).map(|i| if i % 3 == 0 { 1 } else { 2 }).collect();
        // (interlaced, rows before the end code, rows the crate's road shows)
        for (interlaced, rows, kept) in [(false, 200, 128u32), (true, 400, 256)] {
            let codes = lzw_literals(8, &values, Some(rows * w as usize));
            let data = gif_by_hand(w, h, [200, 0, 0, 0, 200, 0], Some(0), interlaced, 8, &codes);
            assert!(data.len() > 65536 + 64, "{} bytes: Pillow reads it all in one go", data.len());
            let budget = Budget { ram: 1 << 30, workers: 4 };
            let pillow = super::pil::read_gif(std::path::Path::new("t.gif"), &data, budget).expect("Pillow reads it");
            let (want, _) = super::super::to_rgb8(&pillow).unwrap();
            assert_eq!((&want[..3], &want[3..6]), (&[0, 200, 0][..], &[0, 0, 0][..]), "Pillow's colours");
            for workers in [1, 4] {
                let what = format!("interlaced {interlaced}, {workers} workers");
                let s = stream_of(&data, true);
                assert!(s.crate_road(), "{what}");
                let marks = Marks::default();
                let mut out = vec![0u8; want.len()];
                let warning = s.stream(&mut out, &AtomicI32::new(0), workers, &marks).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(warning, Some(crate::messages::damaged_read(nsgif::BAD_FRAME)), "{what}");
                assert_eq!(s.how().as_deref(), Some("GIF via Pillow"), "{what}");
                let differ = out.chunks(w as usize * 3).zip(want.chunks(w as usize * 3)).position(|(a, b)| a != b);
                assert_eq!(differ, None, "{what}: first row that differs from Pillow's");
                let upto = marks.upto.lock().unwrap().clone();
                let again = marks.again.lock().unwrap().clone();
                assert_eq!(again.len(), 1, "{what}: drawn again once");
                assert_eq!(upto[..again[0]].last(), Some(&kept), "{what}: the crate's rows shown first ({upto:?})");
                assert_eq!(&upto[again[0]..], &[h as u32], "{what}: every row marked after");
            }
        }
    }

    #[test]
    fn gif_cut_in_its_first_frame_is_read_without_fail_on() {
        // libvips with `fail_on=error` can't open it; without, the rows
        // in the whole sub-blocks there are (the frame counts as
        // transparent: PAGE below), with DAMAGED_PART.
        let good = gif_file(&Frame1 { colours: 37, local: Some((0..111).collect()), ..frame1(300, 200) }, false, 0);
        let cut = &good[..good.len() - 300];
        assert_eq!(nsgif::scan(cut).open(true).err(), Some(nsgif::CUT));
        let s = stream_of(cut, false);
        let mut out = vec![0u8; 300 * 200 * 3];
        let w = s.stream(&mut out, &AtomicI32::new(0), 1, &Marks::default()).unwrap();
        assert_eq!(w.as_deref(), Some(crate::messages::DAMAGED_PART));
        assert_eq!(&out[out.len() - 3..], &crate::PAGE);
        assert_eq!(&out[..3], &[0, 1, 2]);
        // Cut inside its only sub-block: nothing came through, and libvips
        // complained: the damaged-file error with its words.
        let small = gif_file(&frame1(30, 40), false, 0);
        let s = stream_of(&small[..small.len() / 2], false);
        let mut out = vec![0u8; 30 * 40 * 3];
        let e = s.stream(&mut out, &AtomicI32::new(0), 1, &Marks::default()).expect_err("nothing came through");
        assert!(e.reason.ends_with("(What the reader said: Unexpected end of GIF source data)"), "{e:?}");
    }

    /// The LZW floor (PHASE4_DESIGN 6.4: MEASURE the LZW alone): the first
    /// frame's indices decoded by the gif crate and nothing else, against
    /// the streamed load on one worker and on several. Run by hand:
    /// `DFV_GIF_FLOOR=photo.gif cargo test --release -p dfv_engine gif_lzw_floor -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn gif_lzw_floor() {
        let path = std::env::var("DFV_GIF_FLOOR").expect("DFV_GIF_FLOOR names a GIF");
        let data = std::fs::read(path).unwrap();
        let ms = |f: &mut dyn FnMut()| {
            let mut t: Vec<f64> = (0..11)
                .map(|_| {
                    let s = std::time::Instant::now();
                    f();
                    s.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            t.sort_by(|a, b| a.partial_cmp(b).unwrap());
            (t[5], t[0])
        };
        let scan = nsgif::scan(&data);
        let lzw = ms(&mut || {
            let mut o = gif::DecodeOptions::new();
            o.set_color_output(gif::ColorOutput::Indexed);
            o.set_memory_limit(super::gif_limit(scan.width as usize, scan.height as usize));
            let mut d = o.read_info(&data[..]).unwrap();
            d.next_frame_info().unwrap().unwrap();
            let mut idx = vec![0u8; d.buffer_size()];
            d.read_into_buffer(&mut idx).unwrap();
            std::hint::black_box(&idx);
        });
        let walk = ms(&mut || {
            std::hint::black_box(nsgif::scan(&data));
        });
        let one = ms(&mut || std::hint::black_box(streamed(&data, 1).0.is_ok()).then_some(()).unwrap());
        let many = ms(&mut || std::hint::black_box(streamed(&data, 4).0.is_ok()).then_some(()).unwrap());
        let before = ms(&mut || std::hint::black_box(whole(&data).is_ok()).then_some(()).unwrap());
        println!("LZW alone (median, min ms) {lzw:?}; open-time scan {walk:?}; streamed, 1 worker {one:?}; streamed, pool helper {many:?}; libnsgif's decode (the port) {before:?}");
    }
}
