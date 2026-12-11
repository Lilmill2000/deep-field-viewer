//! The parallel PNG writer.
//!
//! The image is cut into slabs of rows. Each slab is filtered and deflated on
//! its own thread into a piece of raw deflate that ends on a byte boundary, so
//! the pieces join into one valid zlib stream. Every slab is its own IDAT and
//! a private `dfSL` chunk records the slab height, so a reader that knows the
//! scheme can inflate and unfilter the slabs in parallel. The first row of a
//! slab never refers to the row above it (filter None or Sub only).

use super::{filter, huff, zl};
use crate::cpu::{self, Level};
use crate::pool::{self, lock};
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
}

pub const DEFAULT_EFFORT: i32 = 5;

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
        }
    }
}

/// 8-bit RGB pixels: `h` rows of `w * 3` bytes, `pitch` bytes apart.
pub struct Source {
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
}

#[derive(Debug)]
pub enum Stop {
    Cancelled,
    Io(io::Error),
    Bad(&'static str),
    /// A worker died; its panic is on its way to the caller.
    Failed,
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

struct Slab {
    chunk: Vec<u8>, // a complete IDAT chunk
    adler: u32,
    raw: u64,
    lz: bool,
}

struct Worker<'a> {
    o: &'a Options<'a>,
    level: Level,
    stop: &'a AtomicBool,
    filtered: Vec<u8>,
    scratch: filter::Scratch,
    deflater: Option<zl::Deflater>,
    trial: Vec<u8>,
}

impl Worker<'_> {
    fn deflater(&mut self) -> &mut zl::Deflater {
        let o = self.o;
        self.deflater.get_or_insert_with(|| {
            let mut d = zl::Deflater::new(o.level, o.strategy, o.mem_level);
            d.tune = o.tune;
            d
        })
    }

    /// Does LZ77 pay on this slab? Compare zlib with literal-only coding on two samples.
    fn lz_pays(&mut self, line: usize) -> bool {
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
        for (r0, r1) in ranges {
            if r1 > r0 {
                let part = &filtered[r0 * line..r1 * line];
                trial.clear();
                self.deflater().run(part, false, &mut trial, None);
                lz += trial.len() as u64;
                hf += huff::cost_bytes(part, block) + 5;
            }
        }
        self.trial = trial;
        self.filtered = filtered;
        (lz as f64) < hf as f64 * self.o.auto_margin
    }

    fn slab(&mut self, src: &Source, y0: usize, y1: usize, first: bool, last: bool) -> Slab {
        let stride = src.w * 3;
        let line = stride + 1;
        let rows = y1 - y0;
        self.filtered.resize(rows * line, 0);
        unsafe {
            filter::filter_slab(self.level, self.o.filter, src.ptr.offset(y0 as isize * src.pitch), src.pitch, stride, rows,
                                &mut self.filtered, &mut self.scratch);
        }
        let adler = zl::adler32(&self.filtered);
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&[0, 0, 0, 0]);
        chunk.extend_from_slice(b"IDAT");
        if first {
            chunk.extend_from_slice(&[0x78, 0x9C]);
        }
        let codec = match self.o.codec {
            Codec::Auto => {
                if self.lz_pays(line) { Codec::Zlib } else { Codec::Huffman }
            }
            c => c,
        };
        match codec {
            Codec::Huffman => huff::deflate_literals(&self.filtered, self.o.huff_block, last, &mut chunk),
            Codec::Zlib => {
                // Given up half-way when the encode is stopped: the slab is then never written.
                let filtered = std::mem::take(&mut self.filtered);
                let stop = self.stop;
                self.deflater().run(&filtered, last, &mut chunk, Some(stop));
                self.filtered = filtered;
            }
            Codec::Stored => {
                let parts = self.filtered.len().div_ceil(65535);
                for (j, part) in self.filtered.chunks(65535).enumerate() {
                    chunk.push((last && j + 1 == parts) as u8);
                    chunk.extend_from_slice(&(part.len() as u16).to_le_bytes());
                    chunk.extend_from_slice(&(!(part.len() as u16)).to_le_bytes());
                    chunk.extend_from_slice(part);
                }
            }
            Codec::Auto => unreachable!(),
        }
        let n = (chunk.len() - 8) as u32;
        chunk[..4].copy_from_slice(&n.to_be_bytes());
        let crc = zl::crc32(0, &chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        Slab { chunk, adler, raw: (rows * line) as u64, lz: codec == Codec::Zlib && self.o.codec == Codec::Auto }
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
}

struct Shared {
    next: AtomicUsize,
    stop: AtomicBool,
    queue: Mutex<Queue>,
    ready: Condvar, // a slab was finished
    room: Condvar,  // the writer moved on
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
    let stride = w * 3;
    let rows_per = if o.rows_per == 0 { default_rows_per(stride) } else { o.rows_per };
    if (rows_per as u64) * (stride as u64 + 1) >= 1 << 31 {
        return Err(Stop::Bad("This picture is too wide to be saved as a PNG here."));
    }
    let n_slabs = h.div_ceil(rows_per);
    // Never every thread of the pool: its workers wait for this thread to
    // write what they made, and while this thread is inside the caller's
    // progress callback they would otherwise hold the whole pool.
    let threads = pool::tasks_for(o.threads).min(pool::pool().current_num_threads().saturating_sub(1).max(1)).min(n_slabs);
    let mut stats = Stats { slabs: n_slabs, rows_per, ..Stats::default() };
    let mut put = |bytes: &[u8], stats: &mut Stats| -> Result<(), Stop> {
        stats.bytes += bytes.len() as u64;
        sink(bytes).map_err(Stop::Io)
    };

    put(b"\x89PNG\r\n\x1a\n", &mut stats)?;
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    put(&chunk(b"IHDR", &ihdr), &mut stats)?;
    match o.icc {
        Some(icc) if !icc.is_empty() => {
            let mut data = b"ICC Profile\0\0".to_vec();
            data.extend_from_slice(&zl::zlib_compress(icc));
            put(&chunk(b"iCCP", &data), &mut stats)?;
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

    let shared = Shared {
        next: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
        queue: Mutex::new(Queue { done: (0..n_slabs).map(|_| None).collect(), written: 0 }),
        ready: Condvar::new(),
        room: Condvar::new(),
    };
    let window = 2 * threads; // slabs that may be in flight or waiting to be written
    let level = cpu::level();
    let mut adler = 1u32;
    let mut result: Result<(), Stop> = Ok(());

    if pool::in_callback() {
        // Called from inside a callback of another call into this library,
        // which may hold pool threads that wait for that callback to return:
        // nothing here may wait for the pool. Slab by slab on this thread.
        let never = AtomicBool::new(false);
        let mut worker =
            Worker { o, level, stop: &never, filtered: Vec::new(), scratch: filter::Scratch::new(stride), deflater: None, trial: Vec::new() };
        for i in 0..n_slabs {
            let y0 = i * rows_per;
            let slab = worker.slab(src, y0, (y0 + rows_per).min(h), i == 0, i + 1 == n_slabs);
            adler = zl::adler32_combine(adler, slab.adler, slab.raw);
            stats.lz_slabs += slab.lz as usize;
            put(&slab.chunk, &mut stats)?;
            drop(slab);
            if !poll(Some(100.0 * (i + 1) as f64 / n_slabs as f64)) && i + 1 < n_slabs {
                return Err(Stop::Cancelled);
            }
        }
        put(&chunk(b"IDAT", &adler.to_be_bytes()), &mut stats)?;
        put(&chunk(b"IEND", &[]), &mut stats)?;
        return Ok(stats);
    }

    // The workers run on the shared pool; this thread stays outside it and
    // writes the slabs in order as they come.
    pool::pool().in_place_scope(|scope| {
        for _ in 0..threads {
            let shared = &shared;
            scope.spawn(move |_| {
                let _bail = Bail(shared);
                let mut worker = Worker {
                    o,
                    level,
                    stop: &shared.stop,
                    filtered: Vec::new(),
                    scratch: filter::Scratch::new(stride),
                    deflater: None,
                    trial: Vec::new(),
                };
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
                            if i < q.written + window {
                                shared.next.store(i + 1, Ordering::Relaxed);
                                break i;
                            }
                            q = shared.room.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let y0 = i * rows_per;
                    let slab = worker.slab(src, y0, (y0 + rows_per).min(h), i == 0, i + 1 == n_slabs);
                    if shared.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    lock(&shared.queue).done[i] = Some(slab);
                    shared.ready.notify_all();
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
                        break Some(s);
                    }
                    if shared.stop.load(Ordering::Relaxed) {
                        break None;
                    }
                    let (guard, wait) = shared.ready.wait_timeout(q, pool::TICK).unwrap_or_else(|e| e.into_inner());
                    q = guard;
                    if wait.timed_out() && q.done[i].is_none() && !poll(None) {
                        break None;
                    }
                }
            };
            shared.room.notify_all();
            let Some(slab) = slab else {
                result = Err(if shared.stop.load(Ordering::Relaxed) { Stop::Failed } else { Stop::Cancelled });
                break;
            };
            adler = zl::adler32_combine(adler, slab.adler, slab.raw);
            stats.lz_slabs += slab.lz as usize;
            if let Err(e) = put(&slab.chunk, &mut stats) {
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
    put(&chunk(b"IDAT", &adler.to_be_bytes()), &mut stats)?;
    put(&chunk(b"IEND", &[]), &mut stats)?;
    Ok(stats)
}
