//! A big JPEG saved as a JPEG of the same size, without the picture ever being held
//! (PHASE6_DESIGN 7.3, P6-R5x).
//!
//! Each task of the decoder's second stage makes sixteen rows of pixels, codes them at once,
//! and goes on: the pixels never leave the processor's cache, and there is neither a
//! frame nor, where the memory wouldn't hold one, a scratch file. What is in memory is the
//! decoder's ring of coefficients and what waits to be written.
//!
//! The Huffman tables must be there before the first row is coded. They are made from small
//! pieces of the picture that lie all over it (`likely`), which can be had
//! without reading what is before them. So the file is not quite that which the other roads
//! write (every eighth strip counted): its pixels are the same, and its size is meant to be within 1 %.
//! That is why this road is for big pictures alone (`jpeg::BIG`). Whether the pieces were right is seen at the end:
//! those same strips are counted here as well, while they are coded. Where the old road's tables would do
//! by more than `WRONG` better, which is rare, the picture is read once more and coded with them. How often it was
//! read, and why, is in the trace (`"reads"`, `"pieces"`).
//!
//! Where the pieces don't tell enough for that, the same strips are counted that the other roads
//! count, so that every byte is theirs. A picture that would need a scratch file is read twice for it.
//! Of any other what counting found is kept (`Kept`: less than half of what its pixels take, as a rule), and
//! coded once the tables are there: when the last of those strips is read. It is read while the pieces are asked, and what is read before they have
//! answered is kept as well: so to have asked them costs next to nothing, whatever they say.

use std::collections::BTreeMap;
use std::io::Write;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use dfv_core::api::{self, CoreError, JpegCodes, JpegPlanes};

use super::jpeg::{self, is_cancelled, Layout, Stop};
use super::progress::{Stage, Told};
use super::{likely, ms_since, refusal, steps, Job, Refusal, Request, Road, Saved};
use crate::budget::or_with_fewer;
use crate::error::{Error, ErrorKind};
use crate::jpeg::parallel::ParallelJpeg;
use crate::jpeg::spread::Spread;
use crate::jpeg::two_stage::{Give, BAND_H};
use crate::jpeg::whole::WholeJpeg;
use crate::room::{filled, more};
use crate::store::Store;
use crate::work::run_tasks;

/// The quality above which they don't tell enough: its steps are so fine that the rounding
/// of colours is seen in them, and that depends on what colours they are.
const FINE: i64 = 95;

/// The share of the bar for the first time that a picture is read which is read twice, and for
/// the only time where what was found is kept.
const READ_TWICE: f64 = 0.4;
const READ_KEEPING: f64 = 0.85;

/// How much larger the file may be than with the old road's tables, by the strips that these are made
/// from. (All that is counted in them, an eighth of the picture, so what it is on the whole may differ a little.)
const WRONG: f64 = 0.007;

/// Threads up to which one reads all the codes of a picture with restart markers, as it
/// must of one without; and the rows of a run that more of them take each.
const FEW: usize = 4;
const RUN: u32 = 256;

/// Threads above which a picture is held where it is known at once that the pieces tell nothing. (Of 28,
/// noise saved at 97 took 218 ms this way and 208 that.)
const MANY: usize = 8;

/// Bytes that may wait to be written before those who make more wait, too.
const WAITING: usize = 16 << 20;

/// Bytes that must be left when memory is asked for to keep what was found.
const BESIDE: u64 = 64 << 20;

/// Bands of what was kept that a task codes with each of its own while the last of the picture is read,
/// where there are more than `FEW` threads: the decoder doesn't wait for so many.
const BESIDE_ITS_OWN: usize = 4;

/// Rows of the least that is kept by itself: an MCU row of the lowest kind.
const LEAST: usize = 8;

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// `save` for a picture that can go this way. None: it can't, and nothing was done.
pub(super) fn save(store: &Store, req: &Request, out: &Path, cancel: &AtomicI32) -> Option<Result<Saved, Refusal>> {
    let h = store.header();
    if req.fmt.key != "jpeg" || !req.overlap || req.dump_pixels.is_some() || req.into.is_some() || (h.width as u64 * h.height as u64) < jpeg::BIG {
        return None;
    }
    // (What is refused is said by the road that everything takes.)
    let s = steps(h, req, out, req.ram, None).ok()?;
    if !s.whole(h) || s.convert || (s.out_w, s.out_h) != (h.width, h.height) || !matches!(req.subsampling, (1, 1) | (2, 1) | (2, 2)) {
        return None;
    }
    let mut job = Job::new(store, req, out, &s, cancel).ok()?;
    let written = store.as_jpeg(|picture, by_runs| {
        let mut done = Ok(None);
        let read = store.reading(|| {
            done = write_or_with_fewer(&mut job, picture, by_runs, store.on_disk());
            store.still(Ok::<(), Error>(()))
        });
        match (done, read) {
            (Ok(None), _) => None,
            (Err(stop), Ok(())) => Some((Err(refusal("jpeg", stop, cancel)), None)),
            (Err(Stop::Cancelled), Err(_)) => Some((Err(Refusal::Cancelled), None)),
            (_, Err(e)) => {
                super::target::remove(&job.part);
                Some((Err(Refusal::Load(e)), None))
            }
            (Ok(Some(warning)), Ok(())) => Some((Ok(()), warning)),
        }
    })?;
    Some(written.and_then(|()| job.finish(None)))
}

/// `write`, once more with few threads where there isn't the memory for all of them.
fn write_or_with_fewer(job: &mut Job, picture: &WholeJpeg, by_runs: Option<&ParallelJpeg>, twice: bool) -> Result<Option<Option<String>>, Stop> {
    let (mut why, cancel) = (None, job.cancel);
    let done = or_with_fewer(
        job.threads,
        cancel,
        |threads| match write(job, threads, picture, by_runs, twice) {
            Err(stop) if no_memory(&stop) => {
                why = Some(stop);
                Err(Error::memory(crate::messages::NO_MEMORY_SAVE))
            }
            done => Ok(done),
        },
        || (),
    );
    done.unwrap_or_else(|e| Err(why.unwrap_or(Stop::Words(e))))
}

fn no_memory(stop: &Stop) -> bool {
    match stop {
        Stop::Core(e) => e.code == dfv_core::ERR_MEMORY,
        Stop::Words(e) => e.kind == ErrorKind::Memory,
        Stop::Io(e) => crate::sys::no_memory(e),
        _ => false,
    }
}

/// `write_with`, and once more with the right tables where those of the pieces have proved wrong.
fn write(job: &mut Job, threads: usize, picture: &WholeJpeg, by_runs: Option<&ParallelJpeg>, twice: bool) -> Result<Option<Option<String>>, Stop> {
    match write_with(job, threads, picture, by_runs, twice, None)? {
        Written::Wrong(tables) => match write_with(job, threads, picture, by_runs, twice, Some(Ready::new(tables)?))? {
            Written::Wrong(_) => Err(Stop::Words(Error::internal("the tables of a JPEG that were counted are wrong"))),
            Written::Not => Ok(None),
            Written::Whole(warning) => Ok(Some(warning)),
        },
        Written::Not => Ok(None),
        Written::Whole(warning) => Ok(Some(warning)),
    }
}

/// What has come of writing a file.
enum Written {
    /// It is there, with the warning to show.
    Whole(Option<String>),
    /// The picture isn't of a kind that can be read so, or is damaged, or there is no memory to keep
    /// what was found in it.
    Not,
    /// The pieces told it wrongly: the file would be more than `WRONG` larger than with these tables, the old road's.
    Wrong(Tables),
}

/// Write the `.part` file of `job`; `twice`: the picture is too big to be held in any way. With the tables
/// `given`, or those that are found. Nothing is left of the file but where it is whole.
fn write_with(job: &mut Job, threads: usize, picture: &WholeJpeg, by_runs: Option<&ParallelJpeg>, twice: bool, given: Option<Ready>) -> Result<Written, Stop> {
    let cancel = job.cancel;
    let (data, (width, height)) = picture.file();
    let (hs, vs) = (job.req.subsampling.0 as u32, job.req.subsampling.1 as u32);
    let quality = job.quality.clamp(1, 100);
    let layout = jpeg::strip_layout(width, height, hs, vs);
    let quant = jpeg::quant_tables(quality);
    let begun = Instant::now();

    let all = Stage::all(job.req.progress.as_deref());
    let source = Source { picture, by_runs: by_runs.filter(|jpeg| threads > FEW && RUN % jpeg.unit() == 0), threads, cancel };

    // What the pieces say: tables, or that they don't tell enough.
    let known = given.is_some();
    let spread = if quality <= FINE && !known { Spread::new(data, (width, height)) } else { None };
    // (Nothing to ask, and room: the old road's bytes, and it has more to do for so many threads.)
    if spread.is_none() && !known && !twice && threads > MANY {
        return Ok(Written::Not);
    }
    // (In words for `--trace`: why a picture is read twice can't be told by the file.)
    let why = OnceLock::new();
    let ask = |threads| {
        let Some(spread) = &spread else { return Ok(None) };
        match likely::tables(spread, (hs, vs), &quant, threads, cancel)? {
            Ok(tables) => Ready::new(tables).map(Some),
            Err(said) => {
                let _ = why.set(said);
                Ok(None)
            }
        }
    };
    let said = OnceLock::new();
    let mut from_pieces = !known;
    // (Two threads have enough to do. They ask first.)
    if known {
        let _ = said.set(given);
    } else if twice || threads <= 2 || spread.is_none() {
        let mut tables = ask(threads)?;
        if tables.is_none() && twice {
            from_pieces = false;
            job.phases.reads += 1;
            let Some(counted) = source.counted(&layout, &quant, &|share| all.at(READ_TWICE * share))? else { return Ok(Written::Not) };
            tables = Some(Ready::new(counted)?);
        }
        let _ = said.set(tables);
    }
    job.phases.count_start = Some(begun);
    job.phases.reads += 1;

    let part = job.part.0.clone();
    let (embed, ppi, details) = (job.embed, job.ppi, &job.details.bytes);
    let head = |ready: &Ready| {
        let mut head = Vec::new();
        jpeg::begin(&mut head, width, height, &layout, quality, embed, ppi, details, &ready.tables.1).map(|_| head)
    };
    let answered = OnceLock::new();
    let right = OnceLock::new();
    let written = jpeg::into_part(&part, |sink| {
        let coded = Coded {
            cancel,
            bands: Bands::new(sink),
            stop: Mutex::new(None),
            idle: Mutex::new(Vec::new()),
            coded: Mutex::new(Vec::new()),
            said: &said,
            from_pieces,
            counted: OnceLock::new(),
            kept: Kept::new(height).map_err(Stop::Words)?,
            total: Mutex::new(Total { of: Box::new([0; 1024]), rows: (0..layout.mcu_rows).filter(|row| layout.counts(row * layout.mcu_h)).count() }),
            head: &head,
            beside: if threads > FEW { BESIDE_ITS_OWN } else { 0 },
            quant,
            layout,
            width,
        };
        if let Some(Some(tables)) = said.get() {
            coded.bands.begin(&head(tables)?).map_err(Stop::Io)?;
        }
        let look = || {
            let tables = ask(threads - 1).and_then(|tables| {
                if let Some(tables) = &tables {
                    coded.bands.begin(&head(tables)?).map_err(Stop::Io)?;
                }
                Ok(tables)
            });
            let _ = answered.set(ms_since(begun));
            match tables {
                Ok(tables) => {
                    let _ = said.set(tables);
                    coded.count_may_be_in();
                    if matches!(said.get(), Some(Some(_))) {
                        coded.code_what_was_kept(usize::MAX);
                    }
                }
                Err(stop) => {
                    coded.stopped(stop);
                    coded.bands.fail();
                }
            }
        };
        let read = |share| all.at(if matches!(said.get(), Some(Some(_))) { share } else { READ_KEEPING * share });
        let given = std::thread::scope(|s| {
            if said.get().is_none() && dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().spawn_scoped(s, look)).is_err() {
                look();
            }
            source.give(&|b, of, give| coded.band(b, of, give), &read)
        });
        // (Those that waited for nobody are at an end.)
        coded.bands.all_may_wait.store(false, Ordering::Relaxed);
        let done = |given: Result<_, Error>| match (lock(&coded.stop).take(), given) {
            (Some(stop), _) => Err(stop),
            (None, Err(e)) => Err(stopped(e)),
            _ if is_cancelled(cancel) => Err(Stop::Cancelled),
            (None, Ok(given)) => Ok(given),
        };
        let warning = done(given)?.ok_or(Stop::Again)?;
        let left = lock(&coded.kept.bands).len();
        done(run_tasks(left, threads, cancel, |i| {
            coded.code_what_was_kept(1);
            all.at(READ_KEEPING + (1.0 - READ_KEEPING) * (i + 1) as f64 / left as f64);
            Ok(())
        }).map(|()| None))?;
        if !lock(&coded.kept.bands).is_empty() {
            return Err(Stop::Words(Error::internal("rows of a JPEG that were kept and not coded")));
        }
        if let (true, Some(Some(pieces))) = (from_pieces, said.get()) {
            // (Only by what is in the picture: so it is the same on any number of threads.)
            let total = lock(&coded.total);
            let tables = jpeg::tables(&total.of, coded.layout.every == 1, cancel)?;
            let larger = likely::size_of_all(&total.of, &pieces.tables.0) / likely::size_of_all(&total.of, &tables.0) - 1.0;
            if total.rows == 0 && larger > WRONG {
                let _ = why.set(format!("wrong, {:.2} % larger", 100.0 * larger));
                let _ = right.set(tables);
                return Err(Stop::Again);
            }
        }
        Ok(warning)
    });
    job.phases.count_ms = Some(answered.get().copied().unwrap_or(0.0));
    job.phases.road = if let Some(None) = said.get() { Road::Memory } else { Road::Parts };
    job.phases.encode_ms = Some(ms_since(begun));
    if !known {
        let of_none = if quality > FINE { "not asked: a high quality" } else if spread.is_none() { "none can be had" } else { "taken" };
        job.phases.pieces = Some(why.into_inner().unwrap_or_else(|| of_none.into()));
    }
    match written {
        // (Or its reader has given it up, or there was no memory to keep it.)
        Err(Stop::Again) => Ok(right.into_inner().map_or(Written::Not, Written::Wrong)),
        written => written.map(Written::Whole),
    }
}

/// Tables, and the codes made of them once for all that is coded.
struct Ready {
    tables: Tables,
    codes: JpegCodes,
}

impl Ready {
    fn new(tables: Tables) -> Result<Ready, Stop> {
        let codes = JpegCodes::new(&tables.0).map_err(Stop::Core)?;
        Ok(Ready { tables, codes })
    }
}

/// The JPEG that is read, and how.
struct Source<'a> {
    picture: &'a WholeJpeg,
    /// It has restart markers, and there are threads for runs of it.
    by_runs: Option<&'a ParallelJpeg>,
    threads: usize,
    cancel: &'a AtomicI32,
}

impl Source<'_> {
    /// `each(b, rows, give)` for every band `b` of the picture, which is of `rows`; what comes of it is
    /// `WholeJpeg::give`'s.
    fn give(&self, each: &(dyn Fn(usize, Range<u32>, &mut Give) -> Result<(), Error> + Sync), read: Told) -> Result<Option<Option<String>>, Error> {
        let (threads, height) = (self.threads, self.picture.file().1 .1);
        let rows = |b: usize, of: u32| b as u32 * of..height.min((b as u32 + 1) * of);
        // (Runs read what is next to them, too. Few threads do better with all codes read by one.)
        match self.by_runs {
            Some(jpeg) => {
                let runs = height.div_ceil(RUN) as f64;
                let each = |r: usize, give: &mut Give| each(r, rows(r, RUN), give).inspect(|()| read((r + 1) as f64 / runs));
                jpeg.give(RUN, threads, self.cancel, &each).map(|whole| whole.then_some(None))
            }
            None => self.picture.give(self.cancel, threads, &|b, give| each(b, rows(b, BAND_H as u32), give), read),
        }
    }

    /// Tables from the strips that the other roads count (`jpeg::encode`).
    fn counted(&self, layout: &Layout, quant: &[u8; 128], read: Told) -> Result<Option<Tables>, Stop> {
        let (width, cancel) = (self.picture.file().1 .0, self.cancel);
        let row = width as usize * 3;
        let total = Mutex::new(Box::new([0u64; 1024]));
        let stop = Mutex::new(None);
        let idle: Mutex<Vec<JpegPlanes>> = Mutex::default();
        let given = self.give(
            &|_, of, give| {
                // (A strip isn't lower than one MCU row, nor cut by one.)
                if !of.clone().step_by(layout.mcu_h as usize).any(|y| layout.counts(y)) {
                    return Ok(());
                }
                let (mut found, mut planes) = (Box::new([0u64; 1024]), lock(&idle).pop().unwrap_or_default());
                give(&mut |y, rows| {
                    for (k, rows) in rows.chunks(layout.mcu_h as usize * row).enumerate() {
                        if layout.counts(y as u32 + k as u32 * layout.mcu_h) {
                            api::jpeg_count(&mut planes, rows, row, width, (rows.len() / row) as u32, 3, layout.hs, layout.vs, quant, 1, &mut found, cancel).map_err(|e| {
                                lock(&stop).get_or_insert(Stop::Core(e));
                                Error::cancelled()
                            })?;
                        }
                    }
                    Ok(())
                })?;
                lock(&idle).push(planes);
                lock(&total).iter_mut().zip(found.iter()).for_each(|(all, one)| *all += one);
                Ok(())
            },
            read,
        );
        match (stop.into_inner().unwrap_or_else(|p| p.into_inner()), given) {
            (Some(stop), _) => Err(stop),
            (None, Err(e)) => Err(stopped(e)),
            (None, Ok(None)) => Ok(None),
            (None, Ok(Some(_))) => jpeg::tables(&total.into_inner().unwrap_or_else(|p| p.into_inner()), layout.every == 1, cancel).map(Some),
        }
    }
}

/// Whether so many bytes can be had to keep what was found in, with some left.
fn could_have(bytes: usize) -> bool {
    crate::sys::could_have(bytes as u64 + BESIDE)
}

/// What counting found in each MCU row (`api::jpeg_count_keeping`), by the first of its rows.
struct Kept {
    rows: Vec<Mutex<Vec<u16>>>,
    /// The bands all of whose rows are there and haven't been coded, and which rows these are.
    bands: Mutex<BTreeMap<usize, Range<u32>>>,
}

impl Kept {
    fn new(height: u32) -> Result<Kept, Error> {
        let n = height as usize / LEAST + 1;
        let mut rows = Vec::new();
        rows.try_reserve_exact(n).map_err(|_| Error::memory(crate::messages::NO_MEMORY_SAVE))?;
        rows.extend((0..n).map(|_| Mutex::default()));
        Ok(Kept { rows, bands: Mutex::default() })
    }

    /// False: there is no memory for it.
    fn put(&self, y: usize, symbols: &[u16]) -> bool {
        let Some(mut own) = could_have(2 * symbols.len()).then(|| filled(symbols.len()).ok()).flatten() else { return false };
        own.copy_from_slice(symbols);
        *lock(&self.rows[y / LEAST]) = own;
        true
    }

    /// The data of the rows `rows` of pixels behind what `bytes` has, with a marker after each MCU row;
    /// `one` is used for each of these.
    fn code(&self, rows: Range<u32>, codes: &JpegCodes, layout: &Layout, bytes: &mut Vec<u8>, one: &mut Vec<u8>, cancel: &AtomicI32) -> Result<(), CoreError> {
        for y in rows.step_by(layout.mcu_h as usize) {
            let symbols = std::mem::take(&mut *lock(&self.rows[y as usize / LEAST]));
            api::jpeg_kept_strip(&symbols, codes, 0, one, cancel)?;
            more(bytes, one.len() + 2).map_err(|_| CoreError { code: dfv_core::ERR_MEMORY, message: String::new() })?;
            bytes.extend_from_slice(one);
            bytes.extend_from_slice(&marker(y / layout.mcu_h, layout));
        }
        Ok(())
    }
}

/// What comes behind MCU row `row`.
fn marker(row: u32, layout: &Layout) -> [u8; 2] {
    if row + 1 == layout.mcu_rows { [0xFF, 0xD9] } else { [0xFF, 0xD0 + (row % 8) as u8] }
}

/// What `jpeg::tables` makes.
pub(super) type Tables = (Box<[u8; 4 * 272]>, Vec<Vec<u8>>);

pub(super) fn stopped(e: Error) -> Stop {
    if e.kind == crate::error::ErrorKind::Cancelled { Stop::Cancelled } else { Stop::Words(e) }
}

/// What the tasks code with.
struct Coded<'a> {
    cancel: &'a AtomicI32,
    bands: Bands<'a>,
    /// The first thing that went wrong here.
    stop: Mutex<Option<Stop>>,
    /// What each works in: the encoder's memory, and symbols.
    idle: Mutex<Vec<(JpegPlanes, Vec<u16>)>>,
    /// And who codes what was kept: an MCU row's bytes.
    coded: Mutex<Vec<Vec<u8>>>,
    /// The tables, once it is known that there are some; or that there are none, and all is kept.
    said: &'a OnceLock<Option<Ready>>,
    /// Those are of the pieces, and the strips that the other roads count tell whether they are right.
    from_pieces: bool,
    /// In that case: those from the strips that the other roads count, once all of these are read.
    counted: OnceLock<Ready>,
    kept: Kept,
    total: Mutex<Total>,
    /// The file's header with such tables.
    head: &'a (dyn Fn(&Ready) -> Result<Vec<u8>, Stop> + Sync),
    beside: usize,
    quant: [u8; 128],
    layout: Layout,
    width: u32,
}

/// What those strips have, and how many of their MCU rows are still to come.
struct Total {
    of: Box<[u64; 1024]>,
    rows: usize,
}

impl Coded<'_> {
    fn codes(&self) -> Option<&JpegCodes> {
        self.said.get()?.as_ref().or_else(|| self.counted.get()).map(|ready| &ready.codes)
    }

    /// Make tables of what was counted, if all of it is and the pieces told too little. (Whoever comes last
    /// of those who count and the one who asks the pieces finds it so.)
    fn count_may_be_in(&self) {
        let total = lock(&self.total);
        if total.rows > 0 || !matches!(self.said.get(), Some(None)) || self.counted.get().is_some() {
            return;
        }
        let made = jpeg::tables(&total.of, self.layout.every == 1, self.cancel).and_then(Ready::new).and_then(|ready| {
            self.bands.begin(&(self.head)(&ready)?).map_err(Stop::Io)?;
            Ok(ready)
        });
        match made {
            Ok(ready) => {
                // (What comes now is behind what was kept, which may not be coded until all is read.)
                self.bands.all_may_wait.store(true, Ordering::Relaxed);
                let _ = self.counted.set(ready);
            }
            Err(stop) => {
                self.stopped(stop);
                self.bands.fail();
            }
        }
    }

    /// Band `b` of the picture: the rows `of`, which `give` gives.
    fn band(&self, b: usize, of: Range<u32>, give: &mut Give) -> Result<(), Error> {
        const { assert!(BAND_H % crate::jpeg::two_stage::GIVEN == 0) };
        if lock(&self.stop).is_some() {
            return Err(Error::cancelled());
        }
        // (Whatever ends this without its bytes: nobody waits for them.)
        let whole = Whole(&self.bands);
        let (mut planes, mut symbols) = lock(&self.idle).pop().unwrap_or_default();
        let codes = self.codes();
        let row = self.width as usize * 3;
        let mcu_h = self.layout.mcu_h as usize;
        let (l, quant, cancel) = (&self.layout, &self.quant, self.cancel);
        let mut bytes = if codes.is_some() { self.bands.spare() } else { Vec::new() };
        let (mut found, mut counted) = ([0u64; 1024], 0);
        give(&mut |y, rows| {
            for (k, rows) in rows.chunks(mcu_h * row).enumerate() {
                let (y, high) = (y + k * mcu_h, (rows.len() / row) as u32);
                let counts = l.counts(y as u32);
                if let Some(codes) = codes {
                    let of_all = counts && self.from_pieces;
                    counted += usize::from(of_all);
                    api::jpeg_strip_behind(&mut planes, rows, row, self.width, high, 3, l.hs, l.vs, quant, codes, &mut bytes, of_all.then_some(&mut found))
                        .map_err(|e| self.stopped(Stop::Core(e)))?;
                    more(&mut bytes, 2)?;
                    bytes.extend_from_slice(&marker((y / mcu_h) as u32, l));
                    continue;
                }
                let mut others = [0u64; 1024];
                counted += usize::from(counts);
                let to = if counts { &mut found } else { &mut others };
                let there = api::jpeg_count_keeping(&mut planes, rows, row, self.width, high, 3, l.hs, l.vs, quant, 1, to, &mut symbols, &could_have, cancel)
                    .map_err(|e| self.stopped(Stop::Core(e)))?;
                if !there || !self.kept.put(y, &symbols) {
                    // (While the pieces may still say that nothing needs keeping it is worth another try, with
                    // the few threads that ask them first.)
                    let may_do = self.said.get().is_none();
                    return Err(self.stopped(if may_do { Stop::Words(Error::memory(crate::messages::NO_MEMORY_SAVE)) } else { Stop::Again }));
                }
            }
            Ok(())
        })
        .map_err(|e| if e.kind == ErrorKind::Memory { self.stopped(Stop::Words(e)) } else { e })?;
        lock(&self.idle).push((planes, symbols));
        let add = || {
            let mut total = lock(&self.total);
            total.of.iter_mut().zip(found).for_each(|(all, one)| *all += one);
            total.rows -= counted;
        };
        if codes.is_some() {
            add();
            std::mem::forget(whole);
            self.bands.put(b, bytes, self.cancel).map_err(|e| self.stopped(Stop::Io(e)))?;
            if self.counted.get().is_some() {
                self.code_what_was_kept(self.beside);
            }
            return Ok(());
        }
        lock(&self.kept.bands).insert(b, of);
        std::mem::forget(whole);
        if counted > 0 {
            add();
            self.count_may_be_in();
        }
        // (Whoever has the pieces' answer looks for such bands after he has given it. This one may have come later.)
        if matches!(self.said.get(), Some(Some(_))) {
            let own = lock(&self.kept.bands).remove(&b);
            if let Some(rows) = own {
                self.code_kept(b, rows);
            }
        }
        Ok(())
    }

    /// Code the first `most` of the bands that were kept before there were tables.
    fn code_what_was_kept(&self, most: usize) {
        for _ in 0..most {
            if self.bands.failed.load(Ordering::Relaxed) {
                return;
            }
            // (Taken in one step, or two would take the same one, and one stay behind.)
            let Some((b, rows)) = ({ let first = lock(&self.kept.bands).pop_first(); first }) else { return };
            self.code_kept(b, rows);
        }
    }

    /// Code band `b`, which nobody else does.
    fn code_kept(&self, b: usize, rows: Range<u32>) {
        let Some(codes) = self.codes() else { return };
        let whole = Whole(&self.bands);
        let mut bytes = self.bands.spare();
        let mut one = lock(&self.coded).pop().unwrap_or_default();
        if let Err(e) = self.kept.code(rows, codes, &self.layout, &mut bytes, &mut one, self.cancel) {
            self.stopped(Stop::Core(e));
            return;
        }
        lock(&self.coded).push(one);
        std::mem::forget(whole);
        if let Err(e) = self.bands.put(b, bytes, self.cancel) {
            self.stopped(Stop::Io(e));
        }
    }

    /// Note why this ends. (What is given to the decoder only stops it.)
    fn stopped(&self, stop: Stop) -> Error {
        lock(&self.stop).get_or_insert(stop);
        Error::cancelled()
    }
}

/// Dropped by a band that has come to nothing.
struct Whole<'a, 'b>(&'a Bands<'b>);

impl Drop for Whole<'_, '_> {
    fn drop(&mut self) {
        self.0.fail();
    }
}

/// The coded bands, on their way to the file: whichever task has the next one writes it, and
/// what has come behind it.
struct Bands<'a> {
    held: Mutex<Held<'a>>,
    changed: Condvar,
    failed: AtomicBool,
    /// However many wait to be written, nobody waits for them.
    all_may_wait: AtomicBool,
}

struct Held<'a> {
    /// None while somebody writes.
    file: Option<&'a mut (dyn Write + Send)>,
    /// The next to be written.
    next: usize,
    waiting: BTreeMap<usize, Vec<u8>>,
    bytes: usize,
    spare: Vec<Vec<u8>>,
}

impl<'a> Bands<'a> {
    fn new(file: &'a mut (dyn Write + Send)) -> Bands<'a> {
        let held = Held { file: Some(file), next: 0, waiting: BTreeMap::new(), bytes: 0, spare: Vec::new() };
        Bands { held: Mutex::new(held), changed: Condvar::new(), failed: AtomicBool::new(false), all_may_wait: AtomicBool::new(false) }
    }

    /// What comes before the first band.
    fn begin(&self, head: &[u8]) -> std::io::Result<()> {
        lock(&self.held).file.as_mut().map_or(Ok(()), |file| file.write_all(head))
    }

    /// Memory of a band that is written, or none yet.
    fn spare(&self) -> Vec<u8> {
        lock(&self.held).spare.pop().unwrap_or_default()
    }

    /// Band `b` has these bytes. (Each comes once, and those above it have been begun:
    /// so whoever waits here waits for one that is at work.)
    fn put(&self, b: usize, bytes: Vec<u8>, cancel: &AtomicI32) -> std::io::Result<()> {
        let mut held = lock(&self.held);
        held.bytes += bytes.len();
        held.waiting.insert(b, bytes);
        if held.waiting.contains_key(&held.next) {
            if let Some(file) = held.file.take() {
                while let Some(mut bytes) = { let next = held.next; held.waiting.remove(&next) } {
                    drop(held);
                    let done = if self.failed.load(Ordering::Relaxed) { Ok(()) } else { file.write_all(&bytes) };
                    held = lock(&self.held);
                    held.bytes -= bytes.len();
                    held.next += 1;
                    bytes.clear();
                    held.spare.push(bytes);
                    self.changed.notify_all();
                    if done.is_err() {
                        drop(held);
                        self.fail();
                        return done;
                    }
                }
                held.file = Some(file);
            }
        }
        // (A band that was never begun for a cancel tells nobody.)
        while held.bytes > WAITING && b > held.next && !self.all_may_wait.load(Ordering::Relaxed) && !self.failed.load(Ordering::Relaxed) && !is_cancelled(cancel) {
            held = self.changed.wait_timeout(held, Duration::from_millis(50)).unwrap_or_else(|p| p.into_inner()).0;
        }
        Ok(())
    }

    /// Nothing more is written, and nobody waits.
    fn fail(&self) {
        let held = lock(&self.held);
        self.failed.store(true, Ordering::Relaxed);
        drop(held);
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disk with room for so many bytes.
    struct Disk(Vec<u8>, usize);

    impl Write for Disk {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0.len() + bytes.len() > self.1 {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Three threads put bands of 5 MB, begun in order and ended in any.
    fn put_all(room: usize, broken: usize, cancel: &AtomicI32) -> (Vec<u8>, usize) {
        const EACH: usize = 5 << 20;
        let mut disk = Disk(Vec::new(), room);
        let errors = std::sync::atomic::AtomicUsize::new(0);
        let bands = Bands::new(&mut disk);
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| loop {
                    let b = next.fetch_add(1, Ordering::Relaxed);
                    if b >= 24 || bands.failed.load(Ordering::Relaxed) {
                        return;
                    }
                    if b % 5 == 0 {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if b == broken {
                        return drop(Whole(&bands));
                    }
                    let mut bytes = bands.spare();
                    bytes.resize(EACH, b as u8);
                    if bands.put(b, bytes, cancel).is_err() {
                        errors.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                });
            }
        });
        (disk.0.iter().step_by(EACH).copied().collect(), errors.into_inner())
    }

    #[test]
    fn bands_are_written_in_order_and_nobody_waits_for_ever() {
        let go = AtomicI32::new(0);
        let all: Vec<u8> = (0..24).collect();
        assert_eq!(put_all(usize::MAX, 99, &go), (all.clone(), 0));
        // A full disk: said once.
        let (written, errors) = put_all(52 << 20, 99, &go);
        assert_eq!((&written[..], errors), (&all[..10], 1));
        // A band that comes to nothing (0 is one that all others wait for).
        for broken in [0, 7] {
            let (written, errors) = put_all(usize::MAX, broken, &go);
            assert!(written.len() <= broken && written == all[..written.len()] && errors == 0, "{written:?}");
        }
    }
}
