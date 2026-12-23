//! LZMA strips that no band of up to 4,096 rows is a multiple of (P6-W4's
//! review): each is decoded once, from its top to its bottom, and its rows go
//! into the frame as they come. The bands' own road (`Strips::fill`) decodes a
//! strip again for every band that has rows of it: 28 times for 18 megapixels
//! in one strip, in the slowest of TIFF's compressions.
//!
//! Samples that are stretched (over 8 bits) are all decoded first: how they
//! are stretched is asked of the whole picture.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

use super::samples::Convert;
use super::strips::{Codec, LzmaStream};
use super::{jpeg, tone, PieceError, Pieces};
use crate::budget::{Budget, LevelPlan};
use crate::error::Error;
use crate::messages;
use crate::store::{Header, RowsDone, Whole};
use crate::work::run_tasks;
use crate::{BAND, RAM_SHARE};

/// Decoded bytes between two looks at whether to stop: a hundredth of a second.
const PART: usize = 1 << 18;

/// The strips of a page, to be decoded each in one go.
pub(super) struct Tall {
    pieces: Pieces,
    colour: Colour,
    /// Strips decoded at the same time, at most, and what each takes.
    at_once: usize,
    own: u128,
}

/// How samples become colours.
pub(super) enum Colour {
    Known(Convert),
    /// Of a pixel, the samples that are colour; and the way, once the stretch is known.
    Stretched(usize, Box<dyn Fn(tone::Stretch) -> Convert + Send + Sync>),
}

impl Tall {
    /// The strips, when this road is theirs (the bands' rows are in `header`)
    /// and there is room for it, and the memory it takes; as they came when not.
    pub(super) fn new(pieces: Pieces, colour: Colour, header: &Header, budget: Budget) -> Result<(Tall, u128), Pieces> {
        let p = &pieces;
        let whole = LevelPlan::new(header.width, header.height, budget.ram, false).top == 0;
        if p.spec.codec != Codec::Lzma || p.spec.reverse || p.tiled || header.band_h % p.seg_h == 0 || !whole {
            return Err(pieces);
        }
        let row = p.spec.samples_len(1, p.width as usize) as u128;
        let own = p.spec.lzma.each as u128 + 2 * row.max(PART as u128);
        let samples = if matches!(colour, Colour::Stretched(..)) { row * p.height as u128 } else { 0 };
        let share = (budget.ram as f64 * RAM_SHARE) as u128;
        let room = share.saturating_sub(p.width as u128 * p.height as u128 * 3 + samples) / own;
        let at_once = room.min(budget.workers.min(count(p)) as u128) as usize;
        if at_once == 0 {
            return Err(pieces);
        }
        Ok((Tall { pieces, colour, at_once, own }, samples + at_once as u128 * own))
    }

    /// The memory `try_first` takes.
    pub(super) fn opening(&self) -> u128 {
        self.own
    }

    /// Whether the first strip that isn't empty begins as it should.
    pub(super) fn try_first(&self) -> Result<(), String> {
        let p = &self.pieces;
        let Some(first) = p.counts[..count(p)].iter().position(|&n| n != 0) else { return Ok(()) };
        let mut read = Vec::new();
        let mut stream = LzmaStream::new(p.bytes(first, &mut read).map_err(|e| e.reason)?, p.spec.lzma)?;
        let mut part = Vec::new();
        grow(&mut part, p.spec.coded_len(1, p.piece_w as usize)).map_err(|_| jpeg::NO_ROOM.to_string())?;
        stream.read(&mut part).map(|_| ())
    }

    /// Decodes strip `i` and hands on its samples, `rows(first, count, samples)`
    /// from the strip's top on. `straight`: where all of them go; then `rows`
    /// is given none.
    fn strip(&self, i: usize, cancel: &AtomicI32, mut straight: Option<&mut [u8]>, mut rows: impl FnMut(usize, usize, &[u8])) -> Result<(), Error> {
        let p = &self.pieces;
        let failed = |words: String| p.failed(i, if words == jpeg::NO_ROOM { PieceError::Memory } else { PieceError::Decode(words) });
        let (_, _, height, cols) = p.shape(i);
        let (spec, row) = (&p.spec, p.spec.samples_len(1, cols));
        let most = (PART / row).clamp(1, BAND as usize).min(height);
        let (mut read, mut coded, mut samples) = (Vec::new(), Vec::new(), Vec::new());
        if spec.in_two_steps() {
            grow(&mut coded, most * row)?;
        }
        if straight.is_none() {
            grow(&mut samples, most * row)?;
        }
        let mut stream = LzmaStream::new(p.bytes(i, &mut read)?, p.spec.lzma).map_err(failed)?;
        for y in (0..height).step_by(most) {
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            let n = most.min(height - y);
            let out = match &mut straight {
                Some(out) => &mut out[y * row..(y + n) * row],
                None => &mut samples[..n * row],
            };
            let into = if spec.in_two_steps() { &mut coded[..] } else { &mut *out };
            let len = spec.coded_len(n, cols);
            // (What the strip is short of is zeros, as `Strips::piece` has it.)
            let made = stream.read(&mut into[..len]).map_err(failed)?;
            into[made..].fill(0);
            spec.finish(made, n, cols, &mut coded, out);
            rows(y, n, if straight.is_none() { &samples[..n * row] } else { &[] });
        }
        stream.end().map_err(failed)?;
        p.done(i);
        Ok(())
    }

    /// Samples over 8 bits: all of them, then how they are to be stretched.
    #[allow(clippy::type_complexity)]
    fn stretched(
        &self,
        (colours, by): (usize, &dyn Fn(tone::Stretch) -> Convert),
        out: &mut [u8],
        cancel: &AtomicI32,
        workers: usize,
        rows: &dyn RowsDone,
    ) -> Result<(), Error> {
        let p = &self.pieces;
        let (w, row) = (p.width as usize, p.spec.samples_len(1, p.width as usize));
        let mut all = Vec::new();
        grow(&mut all, row * p.height as usize)?;
        let parts: Vec<Mutex<&mut [u8]>> = all.chunks_mut(row * p.seg_h as usize).map(Mutex::new).collect();
        run_tasks(parts.len(), workers.min(self.at_once), cancel, |i| {
            let mut part = parts[i].lock().unwrap_or_else(|p| p.into_inner());
            if p.counts[i] == 0 {
                return Ok(());
            }
            self.strip(i, cancel, Some(&mut **part), |_, _, _| {})
        })?;
        drop(parts);
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        let few = p.few();
        let mut sample = Vec::new();
        for &i in few.iter().filter(|&&i| i < count(p)) {
            let (y, _, height, _) = p.shape(i);
            p.pick(i, few.len(), colours, &all[y as usize * row..(y as usize + height) * row], &mut sample);
        }
        let convert = by(tone::tiff_stretch(sample, p.spec.dtype));
        let band = BAND as usize;
        let done = Done::new(out.len() / (w * 3), band, rows);
        let bands: Vec<Mutex<&mut [u8]>> = out.chunks_mut(w * 3 * band).map(Mutex::new).collect();
        run_tasks(bands.len(), workers, cancel, |b| {
            let mut out = bands[b].lock().unwrap_or_else(|p| p.into_inner());
            for (y, (from, to)) in all[b * band * row..].chunks_exact(row).zip(out.chunks_exact_mut(w * 3)).enumerate() {
                if p.counts[(b * band + y) / p.seg_h as usize] == 0 {
                    to.fill(0); // (A hole: black, whatever a sample of 0 is.)
                } else {
                    convert.row(from, to, w);
                }
            }
            done.add(b, out.len() / (w * 3));
            Ok(())
        })
    }
}

impl Whole for Tall {
    fn spreads(&self) -> bool {
        self.at_once > 1
    }

    /// (With more threads than it was opened with, more strips at once; and the
    /// sample for the stretch.)
    fn holds(&self) -> u64 {
        let more = count(&self.pieces).saturating_sub(self.at_once) as u128 * self.own;
        let sample = if matches!(self.colour, Colour::Stretched(..)) { 2_000_000 * super::STRETCHED } else { 0 };
        crate::how::long(more + sample)
    }

    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &Nobody)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        let p = &self.pieces;
        let w = p.width as usize;
        if out.len() != w * p.height as usize * 3 {
            return Err(Error::internal("the frame and the picture differ in size"));
        }
        let convert = match &self.colour {
            Colour::Known(convert) => convert,
            Colour::Stretched(colours, by) => {
                return self.stretched((*colours, by), out, cancel, workers, rows).map(|()| None);
            }
        };
        let done = Done::new(p.height as usize, p.seg_h as usize, rows);
        let parts: Vec<Mutex<&mut [u8]>> = out.chunks_mut(w * 3 * p.seg_h as usize).map(Mutex::new).collect();
        run_tasks(parts.len(), workers.min(self.at_once), cancel, |i| {
            let mut out = parts[i].lock().unwrap_or_else(|p| p.into_inner());
            if p.counts[i] == 0 {
                out.fill(0); // (A hole in a sparse file: black.)
                done.add(i, out.len() / (w * 3));
                return Ok(());
            }
            if convert.plain() {
                return self.strip(i, cancel, Some(&mut **out), |_, n, _| done.add(i, n));
            }
            let row = p.spec.samples_len(1, w);
            self.strip(i, cancel, None, |y, n, samples| {
                for (from, to) in samples.chunks_exact(row).zip(out[y * w * 3..(y + n) * w * 3].chunks_exact_mut(w * 3)) {
                    convert.row(from, to, w);
                }
                done.add(i, n);
            })
        })?;
        Ok(None)
    }
}

/// The strips that the picture's height calls for.
fn count(p: &Pieces) -> usize {
    p.height.div_ceil(p.seg_h) as usize
}

/// Room for `n` bytes in all, zeros.
pub(super) fn grow(v: &mut Vec<u8>, n: usize) -> Result<(), Error> {
    v.try_reserve_exact(n).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    v.resize(n, 0);
    Ok(())
}

struct Nobody;

impl RowsDone for Nobody {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

/// Rows done of parts that fill side by side, each from its top; tells how
/// far the picture is whole from its own.
struct Done<'a> {
    height: usize,
    part: usize,
    /// The part that isn't whole yet, and of every part the rows done.
    state: Mutex<(usize, Vec<usize>)>,
    rows: &'a dyn RowsDone,
}

impl<'a> Done<'a> {
    fn new(height: usize, part: usize, rows: &'a dyn RowsDone) -> Done<'a> {
        Done { height, part, state: Mutex::new((0, vec![0; height.div_ceil(part)])), rows }
    }

    fn add(&self, i: usize, rows: usize) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (at, done) = &mut *state;
        done[i] += rows;
        if i != *at {
            return;
        }
        while *at < done.len() && done[*at] == self.part.min(self.height - *at * self.part) {
            *at += 1;
        }
        let upto = *at * self.part + done.get(*at).copied().unwrap_or(0);
        self.rows.rows_done(upto.min(self.height) as u32);
    }
}
