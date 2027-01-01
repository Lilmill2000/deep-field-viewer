//! A page too big for the memory, band by band (P6-F20b): inks, a palette, planes
//! stored apart, JPEG of YCbCr, a picture stored turned, whatever `VipsTiff` reads, and
//! most of what only `whole.rs` does (`Colours::Whole`).
//!
//! The rows are made as for the whole picture, a row of pieces at a time (`chunk`,
//! then `row`). Strips too tall for that are read from their top down, a part at a
//! time, those of all planes side by side (`stream`); what is stored as plain
//! numbers is read where it lies.

use std::ops::Range;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use super::{room, rows_of, Budget, Codec, Colours, Error, Failed, Heard, Mapped, PieceData, Pieces, Said, Straight, Stream, VipsTiff};
use crate::jpeg::rare;
use crate::messages;
use crate::store::{Fill, Order};
use crate::tiff::lcm;
use crate::tiff::strips::{Dictionaries, LZMA_USUAL};
use crate::{BAND, RAM_SHARE};

/// How the pieces are read.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Way {
    /// Whole, as many rows of them as make up a band.
    Whole,
    /// Strips of plain numbers, from any row on.
    Plain,
    /// Strips from their top down.
    Down,
}

pub(super) struct ByRows {
    /// The strips that the last band ended in, one of every plane. (They read from
    /// `pieces`: they are dropped first.)
    now: Mutex<Option<Strips>>,
    pieces: Pieces,
    tiff: VipsTiff,
    way: Way,
    heard: Mutex<Heard>,
}

struct Strips {
    /// The row of strips, and how many of its rows are read.
    r: usize,
    done: usize,
    of: Vec<Stream<'static>>,
    /// Where in the file they begin to read, if they are plain numbers.
    plain: Vec<usize>,
}

// SAFETY: as `tall::Resting`: what is in it are the decoders' own blocks of memory,
// and only who has the strips uses them; no LZMA decoder with a huge dictionary, whose
// lock belongs to a thread, is among them (`ByRows::new`).
unsafe impl Send for Strips {}

impl Way {
    /// The way for a page, the rows of a band, and what is held to read one. None: a
    /// piece of it is more than there is memory for. `task`: what a row of pieces takes.
    pub(super) fn of(t: &VipsTiff, task: u128, budget: Budget) -> Option<(Way, u32, u128)> {
        let (w, spec) = (t.width as usize, &t.spec);
        let samples = (w * t.model.spp * spec.dtype.size) as u128;
        let spare = (budget.ram as f64 * (1.0 - RAM_SHARE)) as u128;
        let band = lcm(t.seg_h as u64, BAND as u64);
        // (The rows of RGB go to the band by way of the samples.)
        let task = task + if t.straight == Straight::Picture { samples * t.seg_h as u128 } else { 0 };
        let strips = !t.tiled && t.jpeg.is_none() && Stream::takes(spec);
        let part = 3 * rows_of(spec, w) as u128 * samples;
        if matches!(t.model.colours, Colours::NoPage(_)) {
            None
        } else if strips && spec.codec == Codec::None {
            Some((Way::Plain, BAND, part))
        } else if band <= 4096 && band as u128 * w as u128 * 3 + task <= spare {
            Some((Way::Whole, band as u32, task))
        } else if strips {
            Some((Way::Down, BAND, part + Stream::memory(spec) as u128 * t.planes as u128))
        } else {
            None
        }
    }
}

impl ByRows {
    pub(super) fn new(mut tiff: VipsTiff, way: Way) -> Result<ByRows, Error> {
        if way == Way::Down {
            tiff.spec.lzma = Dictionaries { each: LZMA_USUAL, most: tiff.spec.lzma.most.min(LZMA_USUAL) };
        }
        let data = PieceData::Mapped(Arc::new(Mapped::open(&tiff.file, tiff.ram, "TIFF")?));
        Ok(ByRows { now: Mutex::new(None), pieces: tiff.pieces(data), tiff, way, heard: Mutex::default() })
    }

    fn whole(&self, rows: &mut [u8], y: Range<usize>, said: &mut Said, cancel: &AtomicI32) -> Result<(), Failed> {
        let t = &self.tiff;
        let (w, seg_h) = (t.width as usize, t.seg_h as usize);
        let (line, per_plane) = (w * t.model.spp * t.spec.dtype.size, (t.height as usize).div_ceil(seg_h) * t.across as usize);
        let (mut raw, mut buf, mut scratch) = (Vec::new(), Vec::new(), Vec::new());
        for r in y.start / seg_h..y.end.div_ceil(seg_h) {
            let top = r * seg_h;
            let n = seg_h.min(t.height as usize - top);
            if !room(&mut raw, n * line) {
                return Err(Failed::Memory);
            }
            if cancel.load(Relaxed) != 0 {
                return Ok(()); // (`fill_or_stop` sees it too)
            }
            t.chunk(&self.pieces, r, per_plane, &mut raw[..n * line], &mut buf, &mut scratch, said)?;
            for at in top.max(y.start)..(top + n).min(y.end) {
                if cancel.load(Relaxed) != 0 {
                    return Ok(());
                }
                t.line(&mut raw[(at - top) * line..][..line], &mut rows[(at - y.start) * w * 3..][..w * 3]);
            }
        }
        Ok(())
    }

    /// The strips `r` of every plane, from row `from` on where they are plain numbers.
    fn open(&self, r: usize, from: usize, said: &mut Said) -> Result<Strips, Failed> {
        let t = &self.tiff;
        let plain = self.way == Way::Plain;
        let (mut of, mut starts) = (Vec::new(), Vec::new());
        for plane in 0..t.planes {
            let (data, (_, _, height, cols)) = t.strip_data(&self.pieces, r, plane, said)?;
            // SAFETY: the bytes are the mapping's, which `pieces` has as long as this
            // is there: `now` goes first, and nothing else keeps a stream.
            let data: &'static [u8] = unsafe { std::slice::from_raw_parts(data.as_ptr(), data.len()) };
            let skip = if plain { t.spec.coded_len(from, cols).min(data.len()) } else { 0 };
            of.push(Stream::new(&t.spec, &data[skip..], height, cols).map_err(|e| t.failed(&e, r))?);
            if let PieceData::Mapped(m) = &self.pieces.data {
                starts.extend(plain.then(|| data[skip..].as_ptr() as usize - m.as_ptr() as usize));
            }
        }
        Ok(Strips { r, done: if plain { from } else { 0 }, of, plain: starts })
    }

    fn strips(&self, rows: &mut [u8], y: Range<usize>, said: &mut Said, cancel: &AtomicI32) -> Result<(), Failed> {
        let t = &self.tiff;
        let (w, seg_h, spec) = (t.width as usize, t.seg_h as usize, &t.spec);
        let (part, line) = (spec.samples_len(1, w), w * t.model.spp * spec.dtype.size);
        let most = rows_of(spec, w);
        let mut kept = (self.way == Way::Down).then(|| self.now.lock().unwrap_or_else(|p| p.into_inner()));
        let (mut raw, mut buf, mut scratch) = (Vec::new(), Vec::new(), Vec::new());
        if !(room(&mut raw, most * line) && room(&mut buf, most * part) && room(&mut scratch, most * part)) {
            return Err(Failed::Memory);
        }
        let mut at = y.start;
        while at < y.end {
            let (r, from) = (at / seg_h, at % seg_h);
            let height = seg_h.min(t.height as usize - r * seg_h);
            let until = height.min(from + y.end - at);
            let last = kept.as_mut().and_then(|k| k.take()).filter(|s| s.r == r && s.done <= from);
            let mut strips = match last {
                Some(strips) => strips,
                None => self.open(r, from, said)?,
            };
            while strips.done < until {
                if cancel.load(Relaxed) != 0 {
                    return Ok(());
                }
                let wanted = strips.done >= from;
                let n = most.min(if wanted { until } else { from } - strips.done);
                for (plane, stream) in strips.of.iter_mut().enumerate() {
                    let coded = spec.coded_len(n, w);
                    let made = match t.planes {
                        _ if !wanted => stream.read(&mut buf[..coded]),
                        1 => t.part(stream, n, w, &mut raw[..n * line], &mut scratch),
                        _ => t.part(stream, n, w, &mut buf[..n * part], &mut scratch),
                    };
                    said.tile_lost |= made.map_err(|e| t.failed(&e, r))? < coded;
                    if wanted && t.planes > 1 {
                        t.put(plane, 0, (n, w), &buf, &mut raw);
                    }
                }
                if wanted {
                    let out = &mut rows[(at - y.start) * w * 3..][..n * w * 3];
                    for (s, d) in raw.chunks_exact_mut(line).zip(out.chunks_exact_mut(w * 3)) {
                        if cancel.load(Relaxed) != 0 {
                            return Ok(());
                        }
                        t.line(s, d);
                    }
                    at += n;
                }
                strips.done += n;
            }
            // (Pages by the hundred thousand would hold up the end of a load.)
            if let PieceData::Mapped(m) = &self.pieces.data {
                strips.plain.iter().for_each(|&start| m.release(start, spec.coded_len(until - from, w)));
            }
            if let Some(kept) = &mut kept {
                if strips.done < height {
                    **kept = Some(strips);
                }
            }
        }
        Ok(())
    }
}

impl Fill for ByRows {
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        self.fill_or_stop(rows, stride, y0, y1, &AtomicI32::new(0))
    }

    fn fill_or_stop(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32, cancel: &AtomicI32) -> Result<(), Error> {
        let t = &self.tiff;
        if stride != t.width as usize * 3 {
            return Err(Error::internal("rows to decode into are not packed"));
        }
        if let Colours::Inks(inks) = &t.model.colours {
            inks.ready(1, cancel)?;
        }
        let mut said = Said { cancel: Some(cancel), workers: 1, ..Said::default() };
        let y = y0 as usize..y1 as usize;
        let done = if self.way == Way::Whole { self.whole(rows, y, &mut said, cancel) } else { self.strips(rows, y, &mut said, cancel) };
        if cancel.load(Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        match done {
            Ok(()) => {
                if said.tile_lost || !said.lines.is_empty() {
                    self.heard.lock().unwrap_or_else(|p| p.into_inner()).add((y0 / t.seg_h) as usize, said);
                }
                Ok(())
            }
            Err(Failed::Memory) => Err(Error::memory(messages::NO_MEMORY_TO_READ)),
            Err(Failed::Said(words)) => Err(rare::vips_damaged(&words)),
        }
    }

    fn workers(&self, cap: usize) -> usize {
        if self.way == Way::Down { 1 } else { cap }
    }

    fn unit(&self, band_h: u32) -> u32 {
        match self.way {
            Way::Whole => self.tiff.seg_h.min(band_h),
            _ => (rows_of(&self.tiff.spec, self.tiff.width as usize) as u32 + 1).next_power_of_two().min(band_h * 2) / 2,
        }
    }

    fn dear(&self) -> bool {
        self.tiff.spec.codec != Codec::None || matches!(self.tiff.model.colours, Colours::Inks(_) | Colours::Whole(_))
    }

    fn order(&self) -> Order {
        if self.way == Way::Down { Order::Down } else { Order::Any }
    }

    fn warning(&self) -> Option<String> {
        self.tiff.warning(self.heard.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }
}
