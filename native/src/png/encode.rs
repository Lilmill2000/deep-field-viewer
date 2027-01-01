//! The parallel PNG writer.
//!
//! The image is cut into slabs of rows. Each slab is filtered and deflated on
//! its own thread into a piece of raw deflate that ends on a byte boundary, so
//! the pieces join into one valid zlib stream. Every slab is its own IDAT and
//! a private `dfSL` chunk records the slab height, so a reader that knows the
//! scheme can inflate and unfilter the slabs in parallel. The first row of a
//! slab never refers to the row above it (filter None or Sub only).
//!
//! Memory: every buffer here is asked for, not demanded, so memory that is
//! not there ends the write with Stop::NoMemory (the caller then has a way
//! that needs less) instead of ending the process. Compressed slabs are kept
//! in pieces of a few megabytes that hold what was written and little more,
//! and the workers take on a new slab only while what is in flight (their
//! filtered rows, what they have compressed, and the slabs waiting to be
//! written) stays within IN_FLIGHT bytes. At the slab sizes of ordinary
//! pictures that never holds anyone back; a picture tens of thousands of
//! pixels wide, whose slabs are tens of megabytes each, is written by fewer
//! threads at a time rather than with gigabytes of working memory.

use super::filter::Pixels;
use super::zl::Sink;
use super::{filter, huff, zl};
use crate::cpu::{self, Level};
use crate::pool::{self, lock};
use crate::{grow, NoMemory};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Codec {
    /// Per slab: literal-only Huffman coding, or zlib when a trial on samples says LZ77 pays.
    Auto,
    /// Literal-only dynamic Huffman blocks (this crate's own writer).
    Huffman,
    /// zlib-rs at `level` / `strategy`.
    Zlib,
    /// Stored blocks (no compression): measures everything but the deflate step.
    Stored,
}

#[derive(Clone)]
pub struct Options<'a> {
    /// filter::NONE..=PAETH for a fixed filter, filter::ADAPTIVE / ADAPTIVE_FAST for per-row choice.
    pub filter: u8,
    pub codec: Codec,
    /// zlib level 1..=9 (for Codec::Zlib and the LZ slabs of Codec::Auto).
    pub level: i32,
    pub strategy: i32,
    pub mem_level: i32,
    /// good_length, max_lazy, nice_length, max_chain overriding the level's own (zeros: keep them).
    pub tune: [i32; 4],
    /// Most pool threads to use at once.
    pub threads: i32,
    /// Rows per slab; 0 picks the app's rule (a multiple of 128 rows, about 4 MB).
    pub rows_per: usize,
    /// Bytes per Huffman block of the literal-only writer.
    pub huff_block: usize,
    /// Codec::Auto takes zlib for a slab when its trial is below this fraction of the Huffman size.
    pub auto_margin: f64,
    pub icc: Option<&'a [u8]>,
    /// Pixels per metre for pHYs, 0 for none.
    pub ppm: u32,
    /// Most bytes in flight (see the top of this file).
    pub in_flight: usize,
    /// Who gives the rows and is told how far the work is.
    pub watch: Option<&'a dyn Watch>,
}

/// For a caller whose rows come as they are asked for, or who shows a bar.
/// Called on the workers' threads.
pub trait Watch: Sync {
    /// Rows `y0..y1` are about to be read: false when they can't be had, and
    /// the encode ends with `Stop::Failed`.
    fn need(&self, _y0: usize, _y1: usize) -> bool {
        true
    }
    /// The slab of rows `y0..y1` has been read: it comes back to them no more.
    fn read(&self, _y0: usize, _y1: usize) {}
    /// So many more bytes of the file's rows (each a byte longer than the
    /// pixels') are compressed.
    fn done(&self, _bytes: usize) {}
}

pub const DEFAULT_EFFORT: i32 = 5;

/// What the workers may hold at once: filtered rows, compressed pieces and
/// slabs waiting to be written. A 4 MB slab of an ordinary picture never
/// comes near it on any PC (120 slabs); a slab of a picture 55,000 pixels
/// wide is 21 MB, and 28 threads held 1.2 to 1.8 GB before there was a
/// limit. Measured at that width on 28 threads: 0.6 to 0.9 GB now, in the
/// same time; at 768 MB grainy pictures took 17% longer.
pub const IN_FLIGHT: usize = 1024 << 20;

impl Options<'_> {
    /// Set how hard zlib works on the slabs it compresses, 1 (fastest) to 9 (smallest).
    ///
    /// Apart from 1, every step uses zlib's lazy matcher with Z_FILTERED, which
    /// drops matches of 5 bytes or less: in filtered pixels those cost more
    /// bits than the literals they replace. zlib's own levels 3-6 use another
    /// matcher that ignores Z_FILTERED, so steps 2-6 are the lazy matcher of
    /// level 7 tuned down (deflateTune) to the search effort of those levels.
    /// Measured on smooth pictures it is smaller at the same speed, and on
    /// pictures that mix noise with flat areas much smaller.
    pub fn effort(mut self, effort: i32) -> Self {
        let effort = if effort <= 0 { DEFAULT_EFFORT } else { effort.min(9) };
        self.strategy = zl::Z_FILTERED;
        (self.level, self.tune) = match effort {
            1 => (2, [0; 4]),
            2 => (7, [4, 4, 8, 4]),
            3 => (7, [4, 6, 16, 6]),
            4 => (7, [4, 12, 32, 24]),
            5 => (7, [8, 16, 32, 32]),
            6 => (7, [8, 16, 64, 64]),
            e => (e, [0; 4]),
        };
        self
    }
}

impl Default for Options<'_> {
    fn default() -> Self {
        Options {
            filter: filter::ADAPTIVE,
            codec: Codec::Auto,
            level: 7,
            strategy: zl::Z_FILTERED,
            mem_level: 8,
            tune: [8, 16, 32, 32], // = effort(DEFAULT_EFFORT)
            threads: 8,
            rows_per: 0,
            huff_block: 64 << 10,
            auto_margin: 0.97,
            icc: None,
            ppm: 0,
            in_flight: IN_FLIGHT,
            watch: None,
        }
    }
}

/// Pixels: `h` rows of `w`, `pitch` bytes apart.
pub struct Source {
    pub px: Pixels,
    pub ptr: *const u8,
    pub pitch: isize,
    pub w: usize,
    pub h: usize,
}
unsafe impl Sync for Source {}

#[derive(Debug, Default, Clone, Copy)]
#[cfg_attr(not(test), allow(dead_code))] // the tests read every field
pub struct Stats {
    pub bytes: u64,
    pub slabs: usize,
    /// Slabs that Codec::Auto gave to zlib.
    pub lz_slabs: usize,
    pub rows_per: usize,
    /// Most slabs that were being made at once.
    pub most_busy: usize,
}

#[derive(Debug)]
pub enum Stop {
    Cancelled,
    Io(io::Error),
    Bad(&'static str),
    /// A worker died; its panic is on its way to the caller.
    Failed,
    /// Working memory could not be had.
    NoMemory,
}

impl From<NoMemory> for Stop {
    fn from(_: NoMemory) -> Stop {
        Stop::NoMemory
    }
}

pub fn default_rows_per(stride: usize) -> usize {
    128 * ((4usize << 20) / (stride * 128)).clamp(1, 32)
}

/// Version byte of the dfSL chunk. 1: every row uses Sub (what the first
/// Python writer made, and what its reader insists on). 2: any filter, with
/// the first row of each slab restricted to None or Sub.
pub fn slab_version(filter: u8) -> u8 {
    if filter == filter::SUB { 1 } else { 2 }
}

/// Bytes in a piece of compressed output.
const PIECE: usize = 2 << 20;

/// Compressed bytes in pieces: what is written, in blocks of up to PIECE
/// bytes, never the room for the worst case of a whole slab.
pub struct Pieces {
    full: Vec<Vec<u8>>,
    cur: Vec<u8>,
    len: usize,
    held: usize,
    /// Size of the first piece (a small slab needs no more).
    first: usize,
}

impl Pieces {
    pub fn new(expected: usize) -> Pieces {
        Pieces { full: Vec::new(), cur: Vec::new(), len: 0, held: 0, first: expected.clamp(64, PIECE) }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Bytes of memory the pieces hold.
    pub fn held(&self) -> usize {
        self.held
    }

    pub fn put(&mut self, bytes: &[u8]) -> Result<(), NoMemory> {
        let (at, _) = self.spare(bytes.len())?;
        // SAFETY: spare gave room for at least bytes.len().
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            self.commit(bytes.len());
        }
        Ok(())
    }

    /// Literal-only deflate blocks of `data` (see huff::deflate_literals).
    fn huffman(&mut self, data: &[u8], block: usize, last: bool) -> Result<(), NoMemory> {
        self.spare(huff::bound(data.len(), block.max(1024)))?;
        let before = self.cur.len();
        huff::deflate_literals(data, block, last, &mut self.cur)?;
        self.len += self.cur.len() - before;
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        self.full.iter().map(|v| v.as_slice()).chain(std::iter::once(self.cur.as_slice()))
    }

    fn head_mut(&mut self) -> &mut [u8] {
        match self.full.first_mut() {
            Some(v) => v,
            None => &mut self.cur,
        }
    }
}

impl Sink for Pieces {
    fn spare(&mut self, min: usize) -> Result<(*mut u8, usize), NoMemory> {
        if self.cur.capacity() - self.cur.len() < min {
            let size = min.max(if self.held == 0 { self.first } else { PIECE });
            self.full.try_reserve(1).map_err(|_| NoMemory)?;
            let mut next = Vec::new();
            crate::reserve(&mut next, size)?;
            self.held += next.capacity();
            let old = std::mem::replace(&mut self.cur, next);
            if old.is_empty() {
                self.held -= old.capacity();
            } else {
                self.full.push(old);
            }
        }
        let room = (self.cur.capacity() - self.cur.len()).min(1 << 30);
        // SAFETY: len <= capacity.
        Ok((unsafe { self.cur.as_mut_ptr().add(self.cur.len()) }, room))
    }

    unsafe fn commit(&mut self, n: usize) {
        self.cur.set_len(self.cur.len() + n);
        self.len += n;
    }
}

struct Slab {
    chunk: Pieces, // a complete IDAT chunk
    adler: u32,
    raw: u64,
    lz: bool,
}

struct Worker<'a> {
    o: &'a Options<'a>,
    level: Level,
    stop: &'a AtomicBool,
    stride: usize,
    filtered: Vec<u8>,
    scratch: Option<filter::Scratch>,
    deflater: Option<zl::Deflater>,
    trial: Vec<u8>,
}

impl<'a> Worker<'a> {
    fn new(o: &'a Options<'a>, level: Level, stop: &'a AtomicBool, stride: usize) -> Worker<'a> {
        Worker { o, level, stop, stride, filtered: Vec::new(), scratch: None, deflater: None, trial: Vec::new() }
    }

    /// Let go of the big buffers while this worker waits.
    fn release(&mut self) {
        self.filtered = Vec::new();
        self.trial = Vec::new();
    }

    fn deflater(&mut self) -> Result<&mut zl::Deflater, NoMemory> {
        if self.deflater.is_none() {
            let mut d = zl::Deflater::try_new(self.o.level, self.o.strategy, self.o.mem_level)?;
            d.tune = self.o.tune;
            self.deflater = Some(d);
        }
        Ok(self.deflater.as_mut().unwrap())
    }

    /// Does LZ77 pay on this slab? Compare zlib with literal-only coding on two samples.
    fn lz_pays(&mut self, line: usize) -> Result<bool, NoMemory> {
        let len = self.filtered.len();
        let rows = len / line;
        let sample_rows = (65536usize.div_ceil(line)).max(2);
        let mut lz = 0u64;
        let mut hf = 0u64;
        let block = self.o.huff_block;
        let mut trial = std::mem::take(&mut self.trial);
        let filtered = std::mem::take(&mut self.filtered);
        let ranges: [(usize, usize); 2] = if rows <= 4 * sample_rows {
            [(0, rows), (0, 0)]
        } else {
            let a = rows / 4 - sample_rows / 2;
            let b = 3 * rows / 4 - sample_rows / 2;
            [(a, a + sample_rows), (b, b + sample_rows)]
        };
        let mut outcome = Ok(());
        for (r0, r1) in ranges {
            if r1 > r0 {
                let part = &filtered[r0 * line..r1 * line];
                trial.clear();
                outcome = self.deflater().and_then(|d| d.try_run(part, false, &mut trial, None).map(|_| ()));
                if outcome.is_err() {
                    break;
                }
                lz += trial.len() as u64;
                hf += huff::cost_bytes(part, block) + 5;
            }
        }
        self.trial = trial;
        self.filtered = filtered;
        outcome?;
        Ok((lz as f64) < hf as f64 * self.o.auto_margin)
    }

    fn slab(&mut self, src: &Source, y0: usize, y1: usize, first: bool, last: bool) -> Result<Slab, NoMemory> {
        let stride = self.stride;
        let line = stride + 1;
        let rows = y1 - y0;
        let n = rows * line;
        if self.filtered.len() > n {
            self.filtered.truncate(n);
        } else {
            grow(&mut self.filtered, n)?;
        }
        if self.scratch.is_none() {
            self.scratch = Some(filter::Scratch::try_new(src.px, stride)?);
        }
        unsafe {
            filter::filter_slab(self.level, src.px, self.o.filter, src.ptr.offset(y0 as isize * src.pitch), src.pitch, stride, rows,
                                &mut self.filtered, self.scratch.as_mut().unwrap(), self.stop);
        }
        if let Some(watch) = self.o.watch {
            watch.read(y0, y1);
        }
        let watch = self.o.watch;
        let told = |bytes| {
            if let Some(watch) = watch {
                watch.done(bytes);
            }
        };
        let adler = zl::adler32(&self.filtered);
        let mut chunk = Pieces::new(n + 64);
        chunk.put(&[0, 0, 0, 0])?;
        chunk.put(b"IDAT")?;
        if first {
            chunk.put(&[0x78, 0x9C])?;
        }
        let codec = match self.o.codec {
            Codec::Auto => {
                if self.lz_pays(line)? { Codec::Zlib } else { Codec::Huffman }
            }
            c => c,
        };
        match codec {
            Codec::Huffman => {
                // A few blocks at a time, so that no piece has to hold the
                // worst case of the whole slab: each run but the last ends
                // with an empty stored block (5 bytes), as a sync flush does.
                let run = 4 * self.o.huff_block.max(1024);
                let parts = self.filtered.len().div_ceil(run);
                for (j, part) in self.filtered.chunks(run).enumerate() {
                    if self.stop.load(Ordering::Relaxed) {
                        break;      // (As for zlib below.)
                    }
                    chunk.huffman(part, self.o.huff_block, last && j + 1 == parts)?;
                    told(part.len());
                }
            }
            Codec::Zlib => {
                // Given up half-way when the encode is stopped: the slab is then never written.
                let filtered = std::mem::take(&mut self.filtered);
                let stop = self.stop;
                let done = self.deflater().and_then(|d| d.try_run_told(&filtered, last, &mut chunk, stop, &told));
                self.filtered = filtered;
                done?;
            }
            Codec::Stored => {
                let parts = self.filtered.len().div_ceil(65535);
                for (j, part) in self.filtered.chunks(65535).enumerate() {
                    let mut head = [0u8; 5];
                    head[0] = (last && j + 1 == parts) as u8;
                    head[1..3].copy_from_slice(&(part.len() as u16).to_le_bytes());
                    head[3..].copy_from_slice(&(!(part.len() as u16)).to_le_bytes());
                    chunk.put(&head)?;
                    chunk.put(part)?;
                    told(part.len());
                }
            }
            Codec::Auto => unreachable!(),
        }
        let size = (chunk.len() - 8) as u32;
        chunk.head_mut()[..4].copy_from_slice(&size.to_be_bytes());
        // The first piece holds at least the 8 bytes of length and name.
        let crc = chunk.iter().enumerate().fold(0, |crc, (i, p)| zl::crc32(crc, if i == 0 { &p[4..] } else { p }));
        chunk.put(&crc.to_be_bytes())?;
        Ok(Slab { chunk, adler, raw: n as u64, lz: codec == Codec::Zlib && self.o.codec == Codec::Auto })
    }
}

fn chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(data.len() + 12);
    v.extend_from_slice(&(data.len() as u32).to_be_bytes());
    v.extend_from_slice(tag);
    v.extend_from_slice(data);
    let crc = zl::crc32(0, &v[4..]);
    v.extend_from_slice(&crc.to_be_bytes());
    v
}

struct Queue {
    done: Vec<Option<Slab>>,
    written: usize,
    /// Workers making a slab now.
    busy: usize,
    most_busy: usize,
    /// Bytes held by slabs waiting to be written.
    queued: usize,
    /// Compressed bytes held per filtered byte, leaning to the most seen lately.
    ratio: f64,
}

struct Shared {
    next: AtomicUsize,
    stop: AtomicBool,
    no_memory: AtomicBool,
    queue: Mutex<Queue>,
    ready: Condvar, // a slab was finished
    room: Condvar,  // the writer moved on, or a worker finished
}

/// Sets the stop flag if a worker thread dies, so that nobody waits for it for ever.
struct Bail<'a>(&'a Shared);
impl Drop for Bail<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.halt();
        }
    }
}

/// Stops the workers when the writing thread is done with them.
struct Halt<'a>(&'a Shared);
impl Drop for Halt<'_> {
    fn drop(&mut self) {
        self.0.halt();
    }
}

impl Shared {
    /// Tell every thread to stop. The flag is set under the lock so that no
    /// thread can check it and then sleep through the wake-up.
    fn halt(&self) {
        let _guard = lock(&self.queue);
        self.stop.store(true, Ordering::SeqCst);
        self.ready.notify_all();
        self.room.notify_all();
    }
}

/// Encode `src` as a PNG, handing the file's bytes to `sink` in order.
///
/// `poll` is called on the calling thread only: with Some(percentage) after
/// every slab written, and with None every 20 ms or so while it waits for the
/// workers. Returning false stops the encode (Stop::Cancelled).
pub fn encode(
    src: &Source,
    o: &Options,
    sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    poll: &mut dyn FnMut(Option<f64>) -> bool,
) -> Result<Stats, Stop> {
    let (w, h) = (src.w, src.h);
    if w == 0 || h == 0 || w > 0x7FFF_FFFF || h > 0x7FFF_FFFF {
        return Err(Stop::Bad("A PNG must be between 1 and 2,147,483,647 pixels on each side."));
    }
    let stride = w * src.px.size();
    let rows_per = if o.rows_per == 0 { default_rows_per(stride) } else { o.rows_per };
    if (rows_per as u64) * (stride as u64 + 1) >= 1 << 31 {
        return Err(Stop::Bad("This picture is too wide to be saved as a PNG here."));
    }
    let n_slabs = h.div_ceil(rows_per);
    // Never every thread of the pool: its workers wait for this thread to
    // write what they made, and while this thread is inside the caller's
    // progress callback they would otherwise hold the whole pool.
    let threads = pool::tasks_for(o.threads).min(pool::pool().current_num_threads().saturating_sub(1).max(1)).min(n_slabs);
    let mut stats = Stats { slabs: n_slabs, rows_per, most_busy: 1, ..Stats::default() };
    let mut put = |bytes: &[u8], stats: &mut Stats| -> Result<(), Stop> {
        stats.bytes += bytes.len() as u64;
        sink(bytes).map_err(Stop::Io)
    };

    put(b"\x89PNG\r\n\x1a\n", &mut stats)?;
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&src.px.header());
    ihdr.extend_from_slice(&[0, 0, 0]);
    put(&chunk(b"IHDR", &ihdr), &mut stats)?;
    match o.icc {
        Some(icc) if !icc.is_empty() => {
            // A profile may be big: no copy of the chunk is made.
            let data = zl::try_zlib_compress(b"ICC Profile\0\0", icc)?;
            put(&(data.len() as u32).to_be_bytes(), &mut stats)?;
            put(b"iCCP", &mut stats)?;
            put(&data, &mut stats)?;
            put(&zl::crc32(zl::crc32(0, b"iCCP"), &data).to_be_bytes(), &mut stats)?;
        }
        _ => put(&chunk(b"sRGB", &[0]), &mut stats)?,
    }
    if o.ppm != 0 {
        let mut phys = Vec::new();
        phys.extend_from_slice(&o.ppm.to_be_bytes());
        phys.extend_from_slice(&o.ppm.to_be_bytes());
        phys.push(1);
        put(&chunk(b"pHYs", &phys), &mut stats)?;
    }
    let mut dfsl = vec![slab_version(o.filter)];
    dfsl.extend_from_slice(&(rows_per as u32).to_be_bytes());
    put(&chunk(b"dfSL", &dfsl), &mut stats)?;

    let level = cpu::level();
    let mut adler = 1u32;

    if pool::in_callback() || pool::pool().current_thread_index().is_some() {
        // On a thread of the pool (a frame of an animation, made beside others): the
        // workers would need another one, and there is none on a PC with one CPU, when
        // no more could be started, or when all are here (P6-W5b's review: it hung).
        // Or called from inside a callback of another call into this library,
        // which may hold pool threads that wait for that callback to return:
        // nothing here may wait for the pool. Slab by slab on this thread.
        let never = AtomicBool::new(false);
        let mut worker = Worker::new(o, level, &never, stride);
        for i in 0..n_slabs {
            let (y0, y1) = (i * rows_per, ((i + 1) * rows_per).min(h));
            if o.watch.is_some_and(|w| !w.need(y0.saturating_sub(1), y1)) {
                return Err(Stop::Failed);
            }
            let slab = worker.slab(src, y0, y1, i == 0, i + 1 == n_slabs)?;
            adler = zl::adler32_combine(adler, slab.adler, slab.raw);
            stats.lz_slabs += slab.lz as usize;
            for piece in slab.chunk.iter() {
                put(piece, &mut stats)?;
            }
            drop(slab);
            if !poll(Some(100.0 * (i + 1) as f64 / n_slabs as f64)) && i + 1 < n_slabs {
                return Err(Stop::Cancelled);
            }
        }
        put(&chunk(b"IDAT", &adler.to_be_bytes()), &mut stats)?;
        put(&chunk(b"IEND", &[]), &mut stats)?;
        return Ok(stats);
    }

    let mut done = Vec::new();
    done.try_reserve_exact(n_slabs).map_err(|_| Stop::NoMemory)?;
    done.resize_with(n_slabs, || None);
    let shared = Shared {
        next: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
        no_memory: AtomicBool::new(false),
        queue: Mutex::new(Queue { done, written: 0, busy: 0, most_busy: 0, queued: 0, ratio: 1.0 }),
        ready: Condvar::new(),
        room: Condvar::new(),
    };
    let window = 2 * threads; // slabs that may be in flight or waiting to be written
    let slab_bytes = (rows_per * (stride + 1)) as f64;
    let budget = o.in_flight as f64;
    let mut result: Result<(), Stop> = Ok(());

    // The workers run on the shared pool; this thread stays outside it and
    // writes the slabs in order as they come.
    pool::pool_for(threads).in_place_scope(|scope| {
        for _ in 0..threads {
            let shared = &shared;
            scope.spawn(move |_| {
                let _bail = Bail(shared);
                let mut worker = Worker::new(o, level, &shared.stop, stride);
                loop {
                    let i = {
                        let mut q = lock(&shared.queue);
                        loop {
                            if shared.stop.load(Ordering::Relaxed) {
                                return;
                            }
                            let i = shared.next.load(Ordering::Relaxed);
                            if i >= n_slabs {
                                return;
                            }
                            // A slab costs its filtered rows and what they
                            // compress to. With nobody busy the next slab is
                            // always taken (it may be the one the writer waits for).
                            let fits = q.busy == 0
                                || q.queued as f64 + (q.busy + 1) as f64 * slab_bytes * (1.0 + q.ratio) <= budget;
                            if i < q.written + window && fits {
                                shared.next.store(i + 1, Ordering::Relaxed);
                                q.busy += 1;
                                q.most_busy = q.most_busy.max(q.busy);
                                break i;
                            }
                            if !fits {
                                worker.release();
                            }
                            q = shared.room.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let (y0, y1) = (i * rows_per, ((i + 1) * rows_per).min(h));
                    // (The filters look at the row above.)
                    if o.watch.is_some_and(|w| !w.need(y0.saturating_sub(1), y1)) {
                        shared.halt();
                        return;
                    }
                    let made = worker.slab(src, y0, y1, i == 0, i + 1 == n_slabs);
                    let mut q = lock(&shared.queue);
                    q.busy -= 1;
                    let slab = match made {
                        Ok(slab) => slab,
                        Err(NoMemory) => {
                            shared.no_memory.store(true, Ordering::SeqCst);
                            drop(q);
                            shared.halt();
                            return;
                        }
                    };
                    if shared.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let r = slab.chunk.held() as f64 / slab.raw as f64;
                    q.ratio = r.max(0.75 * q.ratio + 0.25 * r);
                    q.queued += slab.chunk.held();
                    q.done[i] = Some(slab);
                    drop(q);
                    shared.ready.notify_all();
                    shared.room.notify_all();
                }
            });
        }
        // This thread writes the slabs in order. However it leaves this
        // block, the workers are told to stop: the pool waits for them.
        let _halt = Halt(&shared);
        for i in 0..n_slabs {
            let slab = {
                let mut q = lock(&shared.queue);
                loop {
                    if let Some(s) = q.done[i].take() {
                        q.written = i + 1;
                        q.queued -= s.chunk.held();
                        break Some(s);
                    }
                    if shared.stop.load(Ordering::Relaxed) {
                        break None;
                    }
                    let (guard, wait) = shared.ready.wait_timeout(q, pool::TICK / 4).unwrap_or_else(|e| e.into_inner());
                    q = guard;
                    if wait.timed_out() && q.done[i].is_none() && !poll(None) {
                        break None;
                    }
                }
            };
            shared.room.notify_all();
            let Some(slab) = slab else {
                result = Err(if shared.no_memory.load(Ordering::SeqCst) {
                    Stop::NoMemory
                } else if shared.stop.load(Ordering::Relaxed) {
                    Stop::Failed
                } else {
                    Stop::Cancelled
                });
                break;
            };
            adler = zl::adler32_combine(adler, slab.adler, slab.raw);
            stats.lz_slabs += slab.lz as usize;
            if let Err(e) = slab.chunk.iter().try_for_each(|piece| put(piece, &mut stats)) {
                result = Err(e);
                break;
            }
            drop(slab);
            if !poll(Some(100.0 * (i + 1) as f64 / n_slabs as f64)) && i + 1 < n_slabs {
                result = Err(Stop::Cancelled);
                break;
            }
        }
    });
    result?;
    stats.most_busy = lock(&shared.queue).most_busy;
    put(&chunk(b"IDAT", &adler.to_be_bytes()), &mut stats)?;
    put(&chunk(b"IEND", &[]), &mut stats)?;
    Ok(stats)
}
