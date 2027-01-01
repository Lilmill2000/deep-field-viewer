//! Strips that no band of up to 4,096 rows is a multiple of (P6-W4's review for
//! LZMA; P6-F6 for the rest): each is decoded once, from its top to its bottom,
//! and its rows go into the frame as they come. The bands' own road
//! (`Strips::fill`) decodes a strip again for every band that has rows of it:
//! 28 times for 18 megapixels in one strip.
//!
//! - `Tall`: into a frame that holds the whole picture, several strips at once.
//!   Samples that are stretched (over 8 bits) are all decoded first: how they
//!   are stretched is asked of the whole picture.
//! - `InTurn`: for a picture that is never whole in memory, one band after the
//!   other, on one thread, which goes on where it was in the strip.
//!
//! Pictures of other formats (`inside.rs`) come out in one piece, whatever the
//! strip's height: `Tall` keeps no rows of them but the frame's.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

use super::samples::{self, Convert};
use super::scale::Scale;
use super::stream::Stream;
use super::strips::{Codec, Dictionaries, LZMA_USUAL};
use super::{jpeg, sample_step, tone, PieceData, PieceError, Pieces, Sampled};
use crate::budget::{Budget, LevelPlan};
use crate::error::Error;
use crate::messages;
use crate::store::{Fill, Header, Order, RowsDone, Whole};
use crate::work::{self, run_tasks};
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
    /// The stretch is measured at every so many rows and columns of the picture.
    grid: bool,
}

/// How samples become colours.
pub(super) enum Colour {
    Known(Convert),
    /// What of a pixel says how it is to be stretched; and the way, once that is known.
    Stretched(Scale, Box<dyn Fn(tone::Stretch) -> Convert + Send + Sync>),
}

/// Whether the page's strips are for this file, in bands of `band_h` rows.
pub(super) fn tall(p: &Pieces, band_h: u32) -> bool {
    !p.tiled && band_h % p.seg_h != 0
}

/// Bytes that a strip is decoded with, a part at a time.
fn in_parts(p: &Pieces) -> u128 {
    let row = p.spec.samples_len(1, p.width as usize) as u128;
    let read = if matches!(p.data, PieceData::Reads(_)) { p.counts.iter().copied().max().unwrap_or(0).min(p.data.size()) } else { 0 };
    Stream::memory(&p.spec) as u128 + 2 * row.max(PART as u128) + read as u128
}

impl Tall {
    /// The strips, when this road is theirs (the bands' rows are in `header`)
    /// and there is room for it, and the memory it takes; as they came when not.
    pub(super) fn new(pieces: Pieces, colour: Colour, header: &Header, budget: Budget) -> Result<(Tall, u128), (Pieces, Colour)> {
        let p = &pieces;
        let whole = LevelPlan::new(header.width, header.height, budget.ram, false).top == 0;
        let row = p.spec.samples_len(1, p.width as usize) as u128;
        let own = match p.spec.codec {
            Codec::Picture(of) => {
                let straight = match &colour {
                    Colour::Known(convert) => convert.plain(),
                    Colour::Stretched(..) => true,
                };
                of.memory() as u128 + if straight { 0 } else { row * p.seg_h as u128 }
            }
            _ if Stream::takes(&p.spec) => in_parts(p),
            _ => return Err((pieces, colour)),
        };
        if !tall(p, header.band_h) || !whole {
            return Err((pieces, colour));
        }
        let samples = if matches!(colour, Colour::Stretched(..)) { row * p.height as u128 } else { 0 };
        let share = (budget.ram as f64 * RAM_SHARE) as u128;
        let room = share.saturating_sub(p.width as u128 * p.height as u128 * 3 + samples) / own.max(1);
        let at_once = room.min(budget.workers.min(count(p)) as u128) as usize;
        if at_once == 0 {
            return Err((pieces, colour));
        }
        let grid = p.seg_h > 4096;
        Ok((Tall { pieces, colour, at_once, own, grid }, samples + at_once as u128 * own))
    }

    /// The memory `try_first` takes.
    pub(super) fn opening(&self) -> u128 {
        if matches!(self.pieces.spec.codec, Codec::Picture(_)) { 0 } else { self.own }
    }

    /// Whether the first strip that isn't empty begins as it should.
    pub(super) fn try_first(&self) -> Result<(), String> {
        try_first(&self.pieces)
    }

    /// Threads for strips, and for each of them.
    fn threads(&self, workers: usize) -> (usize, usize) {
        let strips = workers.min(self.at_once).min(count(&self.pieces)).max(1);
        // (A strip that is decoded on a thread of the pool must not wait for others of it.)
        (strips, if strips == 1 { workers } else { 1 })
    }

    /// Samples over 8 bits: all of them, then how they are to be stretched.
    #[allow(clippy::type_complexity)]
    fn stretched(
        &self,
        (scale, by): (&Scale, &dyn Fn(tone::Stretch) -> Convert),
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
        let (strips, each) = self.threads(workers);
        run_tasks(parts.len(), strips, cancel, |i| {
            let mut part = parts[i].lock().unwrap_or_else(|p| p.into_inner());
            if p.left_out(i) {
                return Ok(());
            }
            strip(p, i, cancel, each, Some(&mut **part), |_, _, _| {}).map(|_| ())
        })?;
        drop(parts);
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        let take = Take::of(p, scale, self.grid);
        let mut sample = Vec::new();
        for &i in &take.of {
            let (y, _, height, _) = p.shape(i);
            take.rows(p, (i, 0), &all[y as usize * row..(y as usize + height) * row], scale, &mut sample)?;
        }
        let convert = by(scale.stretch(&sample, workers)?);
        drop(sample);
        let band = BAND as usize;
        let done = Done::new(out.len() / (w * 3), band, rows);
        let bands: Vec<Mutex<&mut [u8]>> = out.chunks_mut(w * 3 * band).map(Mutex::new).collect();
        run_tasks(bands.len(), workers, cancel, |b| {
            let mut out = bands[b].lock().unwrap_or_else(|p| p.into_inner());
            for (y, (from, to)) in all[b * band * row..].chunks_exact(row).zip(out.chunks_exact_mut(w * 3)).enumerate() {
                let i = (b * band + y) / p.seg_h as usize;
                if p.counts[i] == 0 {
                    to.fill(p.blank(i, &convert));
                } else {
                    convert.row(from, to, w);
                }
            }
            done.add(b, out.len() / (w * 3));
            Ok(())
        })
    }
}

/// Whether the first strip that isn't empty begins as it should.
fn try_first(p: &Pieces) -> Result<(), String> {
    let Some(first) = p.counts[..count(p)].iter().position(|&n| n != 0) else { return Ok(()) };
    let mut read = Vec::new();
    let data = p.bytes(first, &mut read).map_err(|e| e.reason)?;
    let (_, _, rows, cols) = p.shape(first);
    if let Codec::Picture(of) = p.spec.codec {
        return of.fits(data, rows, cols);
    }
    let mut part = Vec::new();
    grow(&mut part, p.spec.coded_len(1, cols)).map_err(|_| jpeg::NO_ROOM.to_string())?;
    let mut stream = Stream::new(&p.spec, data, rows, cols)?;
    stream.read(&mut part).map(|_| ())
}

/// Decodes strip `i` and hands on its samples, `rows(first, count, samples)`
/// from the strip's top on. `straight`: where all of them go; then `rows` is
/// given none. Whether it was short of rows (the rest zeros), which `p` tells too.
fn strip(p: &Pieces, i: usize, cancel: &AtomicI32, workers: usize, mut straight: Option<&mut [u8]>, mut rows: impl FnMut(usize, usize, &[u8])) -> Result<bool, Error> {
    let failed = |words: String| p.failed(i, if words == jpeg::NO_ROOM { PieceError::Memory } else { PieceError::Decode(words) });
    let stopped = || cancel.load(Ordering::Relaxed) != 0;
    let (_, _, height, cols) = p.shape(i);
    let row = p.spec.samples_len(1, cols);
    let mut samples = Vec::new();
    if let Codec::Picture(of) = p.spec.codec {
        let mut read = Vec::new();
        let data = p.bytes(i, &mut read)?;
        let out = match &mut straight {
            Some(out) => &mut out[..height * row],
            None => {
                grow(&mut samples, height * row)?;
                &mut samples[..]
            }
        };
        let done = of.decode(data, height, cols, out, cancel, workers);
        if stopped() {
            return Err(Error::cancelled());
        }
        done.map_err(failed)?;
        rows(0, height, if straight.is_none() { &samples } else { &[] });
        p.done(i);
        return Ok(false);
    }
    let mut parts = InParts::new(p, i)?;
    let most = InParts::rows_of(p);
    if straight.is_none() {
        grow(&mut samples, most * row)?;
    }
    let mut short = false;
    for y in (0..height).step_by(most) {
        if stopped() {
            return Err(Error::cancelled());
        }
        let n = most.min(height - y);
        let out = match &mut straight {
            Some(out) => &mut out[y * row..(y + n) * row],
            None => &mut samples[..n * row],
        };
        short |= parts.next(p, n, out)?;
        rows(y, n, if straight.is_none() { &samples[..n * row] } else { &[] });
    }
    parts.end(p)?;
    p.done(i);
    Ok(short)
}

/// A strip on its way from its top to its bottom.
struct InParts {
    // (Dropped before what it reads from.)
    stream: Stream<'static>,
    /// The strip's bytes, where they are read and not mapped.
    _read: Vec<u8>,
    strip: usize,
    /// Rows done.
    row: usize,
    coded: Vec<u8>,
}

impl InParts {
    fn new(p: &Pieces, i: usize) -> Result<InParts, Error> {
        let (_, _, height, cols) = p.shape(i);
        let mut read = Vec::new();
        let data = p.bytes(i, &mut read)?;
        // SAFETY: the bytes are the mapping's, which `p` has, or `read`'s,
        // which doesn't move: they are there as long as the stream, which goes
        // first. An `InParts` never outlives its `Pieces` (`strip`, `InTurn`).
        let data: &'static [u8] = unsafe { std::slice::from_raw_parts(data.as_ptr(), data.len()) };
        let stream = Stream::new(&p.spec, data, height, cols).map_err(|words| Self::failed(p, i, words))?;
        Ok(InParts { stream, _read: read, strip: i, row: 0, coded: Vec::new() })
    }

    fn failed(p: &Pieces, i: usize, words: String) -> Error {
        p.failed(i, if words == jpeg::NO_ROOM { PieceError::Memory } else { PieceError::Decode(words) })
    }

    /// Rows to ask for at once.
    fn rows_of(p: &Pieces) -> usize {
        (PART / p.spec.samples_len(1, p.piece_w as usize).max(1)).clamp(1, BAND as usize)
    }

    /// The next bytes of the strip into `out`, zeros behind them (`Told::short`): how many.
    fn read(stream: &mut Stream, p: &Pieces, strip: usize, out: &mut [u8]) -> Result<usize, Error> {
        let made = stream.read(out).map_err(|words| Self::failed(p, strip, words))?;
        if made < out.len() {
            out[made..].fill(0);
            p.told.short();
        }
        Ok(made)
    }

    /// The samples of the next `n` rows into `out`. Whether there are fewer of
    /// them in the strip (zeros, as `Strips::piece` has it).
    fn next(&mut self, p: &Pieces, n: usize, out: &mut [u8]) -> Result<bool, Error> {
        let (spec, cols) = (&p.spec, p.piece_w as usize);
        if spec.in_two_steps() && self.coded.len() < out.len() {
            let more = out.len() - self.coded.len();
            self.coded.try_reserve_exact(more).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
            self.coded.resize(out.len(), 0);
        }
        let into = if spec.in_two_steps() { &mut self.coded[..] } else { &mut *out };
        let len = spec.coded_len(n, cols);
        let made = Self::read(&mut self.stream, p, self.strip, &mut into[..len])?;
        into[len..].fill(0);
        spec.finish(made, n, cols, &mut self.coded, out);
        self.row += n;
        Ok(made < len)
    }

    /// The next `n` rows of 1-bit samples into `out`, `stride` bytes apart, as RGB (`samples::bits`).
    fn next_bits(&mut self, p: &Pieces, n: usize, turned: bool, out: &mut [u8], stride: usize) -> Result<(), Error> {
        let (cols, row) = (p.piece_w as usize, p.spec.coded_len(1, p.piece_w as usize));
        if self.coded.len() < n * row {
            self.coded.clear();
            grow(&mut self.coded, n * row)?;
        }
        Self::read(&mut self.stream, p, self.strip, &mut self.coded[..n * row])?;
        for (from, to) in self.coded.chunks_exact(row).take(n).zip(out.chunks_mut(stride)) {
            samples::bits(from, &mut to[..cols * 3], turned);
        }
        self.row += n;
        Ok(())
    }

    /// Over the next rows, up to `row`.
    fn skip(&mut self, p: &Pieces, row: usize) -> Result<(), Error> {
        let cols = p.piece_w as usize;
        let (mut rest, whole) = (row - self.row, Self::rows_of(p));
        let mut some = Vec::new();
        grow(&mut some, p.spec.coded_len(rest.min(whole), cols))?;
        while rest > 0 {
            if work::stopped() {
                return Err(Error::cancelled());
            }
            let n = rest.min(whole); // (Whole rows: a fax page has no others.)
            let len = p.spec.coded_len(n, cols);
            if Self::read(&mut self.stream, p, self.strip, &mut some[..len])? < len {
                break;
            }
            rest -= n;
        }
        self.row = row;
        Ok(())
    }

    fn end(self, p: &Pieces) -> Result<(), Error> {
        if self.stream.end().map_err(|words| Self::failed(p, self.strip, words))?.is_some() {
            p.told.short(); // (Fax: rows that couldn't be read as they were written.)
        }
        Ok(())
    }
}

/// Which values the stretch is measured on, and the strips they are in.
pub(super) struct Take {
    pub of: Vec<usize>,
    /// Every so many rows and columns of the picture; None: as `Pieces::pick` has it.
    step: Option<usize>,
}

impl Take {
    pub(super) fn of(p: &Pieces, scale: &Scale, grid: bool) -> Take {
        let count = count(p);
        if !grid {
            return Take { of: p.few().into_iter().filter(|&i| i < count).collect(), step: None };
        }
        let step = sample_step(p.height as u64, p.width as u64, scale.colours as u64);
        Take { of: (0..count).collect(), step: Some(step) }
    }

    /// Those of strip `i`'s rows from `first` on, whose samples are in `buf`.
    fn rows(&self, p: &Pieces, (i, first): (usize, usize), buf: &[u8], scale: &Scale, out: &mut Vec<f64>) -> Result<(), Error> {
        let Some(step) = self.step else { return p.pick((i, first), self.of.len(), scale, buf, out) };
        let px = p.spec.spp * p.spec.dtype.size;
        let top = p.shape(i).0 as usize + first;
        for (_, row) in buf.chunks_exact(p.width as usize * px).enumerate().filter(|(y, _)| (top + y) % step == 0) {
            scale.room((p.width as usize).div_ceil(step), out)?;
            row.chunks_exact(px).step_by(step).for_each(|px| scale.take(px, out));
        }
        Ok(())
    }

    /// Those of strip `i`, which is decoded for them a part at a time.
    pub(super) fn strip(&self, p: &Pieces, i: usize, scale: &Scale) -> Result<Vec<f64>, Sampled> {
        let mut out = Vec::new();
        if p.left_out(i) {
            return Ok(out);
        }
        let mut full = Ok(());
        let short = strip(p, i, &AtomicI32::new(0), 1, None, |y, _, samples| {
            if full.is_ok() {
                full = self.rows(p, (i, y), samples, scale, &mut out);
            }
        });
        match full.and(short) {
            Ok(false) => Ok(out),
            Ok(true) if self.step.is_some() => Ok(out),
            Ok(true) => Err(Sampled::Short(format!("piece {i} decodes to fewer rows than it has"))),
            Err(e) if e.kind == crate::error::ErrorKind::Memory => Err(Sampled::Memory),
            Err(e) => Err(Sampled::Failed(e.reason)),
        }
    }
}

impl Whole for Tall {
    fn spreads(&self) -> bool {
        self.at_once > 1 || matches!(self.pieces.spec.codec, Codec::Picture(_))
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
            Colour::Stretched(scale, by) => {
                return self.stretched((scale, by), out, cancel, workers, rows).map(|()| p.told.words());
            }
        };
        let done = Done::new(p.height as usize, p.seg_h as usize, rows);
        let parts: Vec<Mutex<&mut [u8]>> = out.chunks_mut(w * 3 * p.seg_h as usize).map(Mutex::new).collect();
        let (strips, each) = self.threads(workers);
        run_tasks(parts.len(), strips, cancel, |i| {
            let mut out = parts[i].lock().unwrap_or_else(|p| p.into_inner());
            if p.left_out(i) {
                out.fill(p.blank(i, convert));
                done.add(i, out.len() / (w * 3));
                return Ok(());
            }
            if convert.plain() {
                return strip(p, i, cancel, each, Some(&mut **out), |_, n, _| done.add(i, n)).map(|_| ());
            }
            let row = p.spec.samples_len(1, w);
            strip(p, i, cancel, each, None, |y, n, samples| {
                for (from, to) in samples.chunks_exact(row).zip(out[y * w * 3..(y + n) * w * 3].chunks_exact_mut(w * 3)) {
                    convert.row(from, to, w);
                }
                done.add(i, n);
            })
            .map(|_| ())
        })?;
        Ok(p.told.words())
    }
}

/// Strips for a picture that is never whole in memory, a band at a time.
pub(super) struct InTurn {
    /// The strip that the last band ended in. (It reads from `pieces`: it is dropped first.)
    now: Mutex<Option<Resting>>,
    pieces: Pieces,
    convert: Convert,
    /// Black and white, whose samples stay eight to a byte: whether 0 is white.
    bits: Option<bool>,
}

/// A strip between two bands, which another thread may go on with.
struct Resting(InParts);

// SAFETY: what is in it are the decoders' own blocks of memory, plain pointers
// to them and into the file, which only who has the strip uses. The one thing
// that belongs to a thread, the lock of an LZMA decoder with a huge dictionary,
// is never there: `InTurn::new` allows none.
unsafe impl Send for Resting {}

impl InTurn {
    /// The strips and the memory it takes, when they are read so with less work
    /// than each again for every band by all the workers.
    pub(super) fn takes(p: &Pieces, header: &Header, budget: Budget) -> Option<u128> {
        let often = p.seg_h.div_ceil(BAND) as usize;
        let usual = p.spec.codec != Codec::Lzma || p.spec.lzma.each <= LZMA_USUAL;
        let ours = tall(p, header.band_h) && Stream::takes(&p.spec) && usual && (p.seg_h > 4096 || often >= budget.workers);
        // (Two rows of a damaged file can be too much by themselves: refused by `piece_fits`.)
        let fits = 2 * p.spec.samples_len(1, p.width as usize) as u128 <= budget.ram as u128;
        (ours && fits).then(|| in_parts(p))
    }

    pub(super) fn new(mut pieces: Pieces, convert: Convert) -> InTurn {
        pieces.spec.lzma = Dictionaries { each: LZMA_USUAL, most: pieces.spec.lzma.most.min(LZMA_USUAL) };
        let bits = convert.of_ink().filter(|_| pieces.spec.predictor == 1 && !pieces.spec.reverse);
        InTurn { now: Mutex::new(None), pieces, convert, bits }
    }

    /// Whether the first strip that isn't empty begins as it should.
    pub(super) fn try_first(&self) -> Result<(), String> {
        try_first(&self.pieces)
    }
}

impl Fill for InTurn {
    fn warning(&self) -> Option<String> {
        self.pieces.told.words()
    }

    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        let mut at = self.now.lock().unwrap_or_else(|p| p.into_inner());
        let p = &self.pieces;
        let (w, row) = (p.width as usize, p.spec.samples_len(1, p.width as usize));
        let most = InParts::rows_of(p);
        let mut samples = Vec::new();
        if self.bits.is_none() {
            grow(&mut samples, most * row)?;
        }
        let mut y = y0;
        while y < y1 {
            let i = (y / p.seg_h) as usize;
            let (top, _, height, _) = p.shape(i);
            let until = y1.min(top + height as u32);
            if p.left_out(i) {
                for y in y..until {
                    rows[(y - y0) as usize * stride..][..w * 3].fill(p.blank(i, &self.convert));
                }
                y = until;
                continue;
            }
            let from = (y - top) as usize;
            let mut now = match at.take().filter(|Resting(n)| n.strip == i && n.row <= from) {
                Some(Resting(now)) => now,
                None => InParts::new(p, i)?,
            };
            now.skip(p, from)?;
            while y < until {
                if work::stopped() {
                    return Err(Error::cancelled());
                }
                let n = most.min((until - y) as usize);
                let out = &mut rows[(y - y0) as usize * stride..];
                if let Some(turned) = self.bits {
                    now.next_bits(p, n, turned, out, stride)?;
                } else {
                    now.next(p, n, &mut samples[..n * row])?;
                    for (from, to) in samples[..n * row].chunks_exact(row).zip(out.chunks_mut(stride)) {
                        self.convert.row(from, to, w);
                    }
                }
                y += n as u32;
            }
            if now.row == height {
                now.end(p)?;
                p.done(i);
            } else {
                *at = Some(Resting(now));
            }
        }
        Ok(())
    }

    fn workers(&self, _cap: usize) -> usize {
        1
    }

    fn order(&self) -> Order {
        Order::Down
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

pub(super) struct Nobody;

impl RowsDone for Nobody {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

/// Rows done of parts that fill side by side, each from its top; tells how
/// far the picture is whole from its own.
pub(super) struct Done<'a> {
    height: usize,
    part: usize,
    /// The part that isn't whole yet, and of every part the rows done.
    state: Mutex<(usize, Vec<usize>)>,
    rows: &'a dyn RowsDone,
}

impl<'a> Done<'a> {
    pub(super) fn new(height: usize, part: usize, rows: &'a dyn RowsDone) -> Done<'a> {
        Done { height, part, state: Mutex::new((0, vec![0; height.div_ceil(part)])), rows }
    }

    pub(super) fn add(&self, i: usize, rows: usize) {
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
