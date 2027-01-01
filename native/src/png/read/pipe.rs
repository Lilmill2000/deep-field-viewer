//! Turning the compressed stream into inflated bytes, in order, as chunks.
//!
//! `SerialSource` inflates on the calling thread. `ParallelSource` inflates
//! one stream on many threads: the stream is cut into units of a fixed number
//! of compressed bytes; a worker finds the first deflate block starting in its
//! unit and decodes from there without knowing the 32 KiB before it (see
//! inflate.rs); a single "stitcher" walks the stream in order, checks that
//! each unit starts exactly where the one before it ended (anything else is
//! thrown away and decoded again the ordinary way), and hands the pieces on.
//! With no workers the stitcher inflates it all: one thread for the stream,
//! the calling one for the filters.
//!
//! The stitcher, the reader and the workers are tasks on the crate's shared
//! pool, alive for one call (`with_parallel`); the thread that called into the
//! DLL takes the inflated pieces from them and stays outside the pool. Nothing
//! here waits for a task that has not been given a thread: the stitcher is
//! queued first and leans on nobody (until the reader has a thread it reads
//! the file itself, see store.rs; while its workers have none it decodes by
//! itself), and pieces only wait for workers that are already running. So
//! calls that share a busy pool get slower, not stuck, as long as the
//! threads they hold can make progress, which is why the calling thread
//! serves the caller's callbacks and why a call made from inside such a
//! callback takes no pool thread at all (see pool.rs): the pool's threads
//! never wait for a callback to return.
//!
//! A zlib stream ends with the Adler-32 of everything it inflates to. It is
//! compared (`sum_bad`): of each piece the sum is taken by whichever pool
//! thread made the piece final, and the calling thread only joins those.
use super::super::zl;
use super::inflate::{
    check_zlib_header, find_candidate, Error, Inflater, OutBuf, SegSource, Stop, OUT_SLACK, WSIZE,
};
use super::store::Store;
use crate::pool::{lock, pool_for, InCallback, TICK};
use crate::{zeroed, NoMemory};
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Called on the thread that called into the DLL as rows `y0..y1` become
/// final, top to bottom; with `y0 == y1` (no new rows) when no band has been
/// due for a while. Returning non-zero asks for the decode to stop.
pub type Band = unsafe extern "C" fn(user: *mut c_void, y0: i32, y1: i32) -> i32;

/// The caller's two ways of following and stopping a decode: a flag it sets
/// (from any thread) and a callback. Both are served by the calling thread
/// only, wherever it gets to: after rows, and while it waits for the pool.
pub struct Watch {
    /// NULL, or an int set non-zero to stop.
    flag: *const AtomicI32,
    band: Option<Band>,
    user: *mut c_void,
    /// Rows the callback has been told of.
    told: Cell<i32>,
    /// When the callback was last called.
    last: Cell<Instant>,
}

impl Watch {
    /// # Safety
    /// `flag` must be NULL or point at an int that lives as long as this
    /// object; `band` must be callable with `user` for as long.
    pub unsafe fn new(flag: *const AtomicI32, band: Option<Band>, user: *mut c_void) -> Watch {
        Watch { flag, band, user, told: Cell::new(0), last: Cell::new(Instant::now()) }
    }

    /// Has the caller asked for the work to stop? A callback that has not
    /// been heard for a while is asked, with an empty band.
    #[inline]
    pub fn stopped(&self) -> bool {
        // SAFETY: see `new`.
        if !self.flag.is_null() && unsafe { (*self.flag).load(Ordering::Relaxed) } != 0 {
            return true;
        }
        match self.band {
            Some(_) if self.last.get().elapsed() >= TICK => self.rows(self.told.get()),
            _ => false,
        }
    }

    /// Rows up to `y1` are final: tell the callback. True if it says stop.
    pub fn rows(&self, y1: i32) -> bool {
        let Some(band) = self.band else { return false };
        let y0 = self.told.replace(y1);
        self.last.set(Instant::now());
        // What the callback calls in turn must not wait for the pool (pool.rs).
        let _inside = InCallback::enter();
        // SAFETY: see `new`; this is the calling thread (a Watch is not Sync,
        // so no other thread has it).
        unsafe { band(self.user, y0, y1) != 0 }
    }
}

/// Two runs of inflated bytes that follow one another.
pub type Parts = [(*const u8, usize); 2];

pub trait ChunkSource {
    /// The next piece of the inflated stream; valid until the next call.
    fn next(&mut self) -> Result<Option<Parts>, Error>;
    /// The stream has been read to its end (`next` gave None) and what
    /// follows its last block is not the Adler-32 of what it inflated to,
    /// or is missing. Always false when sums are not being checked.
    fn sum_bad(&self) -> bool;
}


// ---------------------------------------------------------------------------

pub struct SerialSource {
    inf: Inflater,
    out: OutBuf<u8>,
    chunk: usize,
    done: bool,
    err: Option<Error>,
    /// Adler-32 of what has been inflated so far, when it is wanted.
    adler: Option<u32>,
    sum_bad: bool,
}

impl SerialSource {
    pub fn new(store: Arc<Store>, chunk: usize, check: bool) -> Result<SerialSource, Error> {
        let seg0 = store.get(0)?;
        if seg0.valid < 2 {
            return Err(Error::Truncated);
        }
        check_zlib_header(seg0.data[0], seg0.data[1])?;
        let src: Arc<dyn SegSource> = store;
        let inf = Inflater::new(src, 16)?;
        Ok(SerialSource {
            inf,
            out: OutBuf { buf: zeroed(WSIZE + chunk + OUT_SLACK)?, pos: WSIZE, valid_start: WSIZE, marker_bound: 0 },
            chunk,
            done: false,
            err: None,
            adler: check.then_some(1),
            sum_bad: false,
        })
    }
}

impl ChunkSource for SerialSource {
    fn next(&mut self) -> Result<Option<Parts>, Error> {
        if let Some(e) = self.err {
            return Err(e);
        }
        if self.done {
            return Ok(None);
        }
        let o = &mut self.out;
        if o.pos > WSIZE {
            let keep = WSIZE.min(o.pos - o.valid_start);
            o.buf.copy_within(o.pos - keep..o.pos, WSIZE - keep);
            o.valid_start = WSIZE - keep;
            o.pos = WSIZE;
        }
        let res = self.inf.run(o, u64::MAX, WSIZE + self.chunk);
        let n = o.pos - WSIZE;
        if let Some(sum) = self.adler.as_mut() {
            *sum = zl::adler32_more(*sum, &o.buf[WSIZE..WSIZE + n]);
        }
        match res {
            Ok(Stop::Done) => {
                self.done = true;
                if let Some(sum) = self.adler {
                    self.sum_bad = self.inf.trailer() != Some(sum);
                }
            }
            Ok(_) => {}
            // What was decoded before the damage is still good.
            Err(e) => self.err = Some(e),
        }
        if n == 0 {
            return match self.err {
                Some(e) => Err(e),
                None => Ok(None),
            };
        }
        // SAFETY: the buffer is longer than WSIZE. The piece stays valid until
        // the next call, as the trait promises: only `next` touches the buffer.
        Ok(Some([(unsafe { o.buf.as_ptr().add(WSIZE) }, n), (std::ptr::null(), 0)]))
    }

    fn sum_bad(&self) -> bool {
        self.sum_bad
    }
}

// ---------------------------------------------------------------------------

/// How long the stitcher waits for a worker to pick a unit up before it
/// decodes that stretch itself. Workers that have a thread take a unit within
/// microseconds, so this only passes when the pool is busy elsewhere.
const STARVED: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
pub struct Tuning {
    /// Threads that inflate pieces ahead. 0: the stitcher inflates the whole
    /// stream itself, in order (`Road::Helper`), from a `Store` made `alone`.
    pub workers: usize,
    /// Units handed to the workers beyond the one the front is at.
    pub ahead: usize,
    /// Compressed bytes per unit.
    pub seg: usize,
    /// Most inflated bytes one unit may produce before it stops.
    pub unit_cap: usize,
    /// Inflated bytes per chunk when the stitcher decodes by itself.
    pub chunk: usize,
    /// Compare the stream's Adler-32.
    pub check: bool,
}

struct UnitResult {
    start_bit: u64,
    inf: Inflater,
    /// Symbols decoded before the window was free of markers:
    /// `sym.buf[WSIZE..sym.pos]`.
    sym: OutBuf<u16>,
    /// The rest, as bytes: `body.buf[WSIZE..body.pos]`.
    body: Option<OutBuf<u8>>,
    /// Adler-32 of those bytes (of nothing, without a body or the check).
    body_sum: u32,
}

struct SlotData {
    ready: bool,
    prefix: Option<Vec<u8>>,
    prefix_len: usize,
    body: Option<Vec<u8>>,
    body_end: usize,
    /// Adler-32 of the slot's bytes, prefix then body, once it is ready.
    sum: u32,
}

struct Slot {
    m: Mutex<SlotData>,
    cv: Condvar,
}

struct ResolveJob {
    slot: Arc<Slot>,
    sym: Vec<u16>,
    len: usize,
    window: Arc<Vec<u8>>,
    /// The slot's body: its Adler-32 and its length.
    body: (u32, usize),
}

struct Tasks {
    resolves: VecDeque<ResolveJob>,
    units: VecDeque<usize>,
    quit: bool,
}

struct OutQ {
    q: VecDeque<Arc<Slot>>,
    done: bool,
    err: Option<Error>,
    /// Once the stream's last block has been decoded: the four bytes after
    /// it (None inside: the stream ends before them).
    trailer: Option<Option<u32>>,
}

/// What a unit still being worked on has found out so far.
#[derive(Clone, Copy)]
enum Prog {
    /// No block starts before this bit.
    Scanned(u64),
    /// A block seems to start at this bit; it is being decoded.
    Cand(u64),
}

struct Results {
    map: HashMap<usize, Option<Box<UnitResult>>>,
    prog: HashMap<usize, Prog>,
    /// Units below this are no longer wanted.
    min_live: usize,
}

enum Polled {
    Result(Option<Box<UnitResult>>),
    Working(Prog),
}

struct Shared {
    store: Arc<Store>,
    tune: Tuning,
    tasks: Mutex<Tasks>,
    tasks_cv: Condvar,
    results: Mutex<Results>,
    results_cv: Condvar,
    outq: Mutex<OutQ>,
    outq_cv: Condvar,
    outq_cap: usize,
    front_bit: AtomicU64,
    /// The highest unit a worker has taken from the queue (they go in order).
    taken: AtomicUsize,
    /// Units accepted from the workers (for tests: was the stream really
    /// inflated in pieces?).
    accepted: AtomicUsize,
    pool8: Mutex<Vec<Vec<u8>>>,
    pool16: Mutex<Vec<Vec<u16>>>,
}

impl Shared {
    fn buf8(&self) -> Result<Vec<u8>, NoMemory> {
        if let Some(b) = lock(&self.pool8).pop() {
            return Ok(b);
        }
        zeroed(WSIZE + self.tune.unit_cap + OUT_SLACK)
    }
    fn put8(&self, b: Vec<u8>) {
        lock(&self.pool8).push(b);
    }
    fn buf16(&self) -> Result<Vec<u16>, NoMemory> {
        if let Some(b) = lock(&self.pool16).pop() {
            return Ok(b);
        }
        let mut b = zeroed(WSIZE + self.tune.unit_cap + OUT_SLACK)?;
        for (i, v) in b.iter_mut().take(WSIZE).enumerate() {
            *v = 256 + i as u16;
        }
        Ok(b)
    }
    fn put16(&self, b: Vec<u16>) {
        lock(&self.pool16).push(b);
    }
    fn recycle(&self, r: Box<UnitResult>) {
        let r = *r;
        self.put16(r.sym.buf);
        if let Some(b) = r.body {
            self.put8(b.buf);
        }
    }
    fn shutdown(&self) {
        self.store.cancel();
        lock(&self.tasks).quit = true;
        self.tasks_cv.notify_all();
        drop(lock(&self.results));
        self.results_cv.notify_all();
        drop(lock(&self.outq));
        self.outq_cv.notify_all();
    }
    fn set_prog(&self, k: usize, p: Prog) {
        let mut g = lock(&self.results);
        if k >= g.min_live {
            g.prog.insert(k, p);
            self.results_cv.notify_all();
        }
    }
    fn fail(&self, e: Error) {
        {
            let mut g = lock(&self.outq);
            g.done = true;
            g.err.get_or_insert(e);
        }
        self.shutdown();
    }
}

/// Decode unit `k`: from the first block that starts inside segment `k` to the
/// first block boundary at or after the end of that segment. (Without the
/// memory for it there is no unit, and the front decodes the stretch itself.)
fn decode_unit(sh: &Shared, k: usize) -> Option<Box<UnitResult>> {
    let s = sh.tune.seg;
    let s8 = s as u64 * 8;
    let region_start = k as u64 * s8;
    let region_end = region_start + s8;
    let seg = sh.store.get(k).ok()?;
    let seg_bits = if seg.last { seg.valid as u64 * 8 } else { s8 };
    let src: Arc<dyn SegSource> = sh.store.clone();
    let mut inf = Inflater::new_at(src, seg.clone(), k, region_start).ok()?;
    inf.max_seg = k + 1;
    let cap = sh.tune.unit_cap;
    let mut from = 0u64;
    let mut sym_buf: Option<Vec<u16>> = None;
    // The decode at the front has overtaken this point of the unit.
    let passed = |bit: u64| sh.front_bit.load(Ordering::Relaxed) > region_start + bit;
    loop {
        let front = sh.front_bit.load(Ordering::Relaxed);
        if sh.store.cancelled() || front >= region_end {
            break;
        }
        if front > region_start + from {
            // nothing before the front can be where the front will next stop
            from = front - region_start;
        }
        // Look a limited stretch at a time so a stale unit is dropped quickly.
        let stretch = (from + (64 << 13)).min(seg_bits);
        let cand = match find_candidate(&seg, from, stretch) {
            Some(c) => c,
            None => {
                if stretch >= seg_bits {
                    break;
                }
                from = stretch;
                sh.set_prog(k, Prog::Scanned(region_start + from));
                continue;
            }
        };
        from = cand + 1;
        if inf.seek(seg.clone(), k, region_start + cand).is_err() || inf.read_header(true).is_err() {
            continue;
        }
        sh.set_prog(k, Prog::Cand(region_start + cand));
        let mut o16 = OutBuf {
            buf: sym_buf.take().map_or_else(|| sh.buf16(), Ok).ok()?,
            pos: WSIZE,
            valid_start: 0,
            marker_bound: WSIZE,
        };
        // First with markers, a little at a time, until the last 32 KiB of
        // output no longer depend on anything before the unit.
        let first = loop {
            let lim = (o16.pos + 16384).min(WSIZE + cap);
            match inf.run(&mut o16, region_end, lim) {
                Err(e) => break Err(e),
                Ok(Stop::OutFull) => {
                    if o16.marker_bound + WSIZE <= o16.pos {
                        break Ok(None);
                    }
                    if o16.pos >= WSIZE + cap {
                        break Ok(Some(Stop::OutFull));
                    }
                    if sh.store.cancelled() || passed(cand) {
                        break Err(Error::Cancelled);
                    }
                }
                Ok(st) => break Ok(Some(st)),
            }
        };
        let mut body: Option<OutBuf<u8>> = None;
        let res = match first {
            Err(e) => Err(e),
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                let mut b = sh.buf8().ok()?;
                for (d, s) in b[..WSIZE].iter_mut().zip(&o16.buf[o16.pos - WSIZE..o16.pos]) {
                    *d = *s as u8;
                }
                let mut o8 = OutBuf { buf: b, pos: WSIZE, valid_start: 0, marker_bound: 0 };
                let total_lim = WSIZE + cap - (o16.pos - WSIZE);
                let r = loop {
                    let lim = (o8.pos + (256 << 10)).min(total_lim);
                    match inf.run(&mut o8, region_end, lim) {
                        Err(e) => break Err(e),
                        Ok(Stop::OutFull) => {
                            if o8.pos >= total_lim {
                                break Ok(());
                            }
                            if sh.store.cancelled() || passed(cand) {
                                break Err(Error::Cancelled);
                            }
                        }
                        Ok(_) => break Ok(()),
                    }
                };
                body = Some(o8);
                r
            }
        };
        match res {
            Ok(()) => {
                // The body is final as it stands: its sum is taken here, on
                // this worker (for nothing, if the unit is thrown away).
                let body_sum = match &body {
                    Some(b) if sh.tune.check => zl::adler32(&b.buf[WSIZE..b.pos]),
                    _ => 1,
                };
                return Some(Box::new(UnitResult { start_bit: region_start + cand, inf, sym: o16, body, body_sum }));
            }
            Err(e) => {
                if let Some(b) = body {
                    sh.put8(b.buf);
                }
                sym_buf = Some(o16.buf);
                // A stream that decoded cleanly for a while and then broke is
                // damaged, not a false start; leave it to the front to say so.
                if e == Error::Limit || (e != Error::Cancelled && inf.blocks_done >= 2) {
                    break;
                }
                sh.set_prog(k, Prog::Scanned(region_start + from));
            }
        }
    }
    if let Some(b) = sym_buf {
        sh.put16(b);
    }
    None
}

fn resolve(sh: &Shared, job: ResolveJob, lut: &mut Vec<u8>) {
    if lut.is_empty() {
        // 65536 entries so that any u16 is a valid index
        match zeroed(65536) {
            Ok(room) => *lut = room,
            Err(NoMemory) => return sh.fail(Error::NoMemory),
        }
        for (i, v) in lut.iter_mut().take(256).enumerate() {
            *v = i as u8;
        }
    }
    lut[256..256 + WSIZE].copy_from_slice(&job.window);
    let Ok(mut out) = sh.buf8() else { return sh.fail(Error::NoMemory) };
    let n = job.len;
    {
        let lut: &[u8; 65536] = lut.as_slice().try_into().unwrap();
        let src = &job.sym[WSIZE..WSIZE + n];
        let dst = &mut out[..n];
        for (d, s) in dst.iter_mut().zip(src) {
            *d = lut[*s as usize];
        }
    }
    sh.put16(job.sym);
    // The prefix is final only now; with the body's sum that makes the slot's.
    let sum = if sh.tune.check { zl::adler32_combine(zl::adler32(&out[..n]), job.body.0, job.body.1 as u64) } else { 1 };
    let mut g = lock(&job.slot.m);
    g.prefix = Some(out);
    g.prefix_len = n;
    g.sum = sum;
    g.ready = true;
    job.slot.cv.notify_all();
}

fn worker(sh: Arc<Shared>) {
    let mut lut: Vec<u8> = Vec::new();
    loop {
        enum T {
            R(ResolveJob),
            U(usize),
        }
        let task = {
            let mut g = lock(&sh.tasks);
            loop {
                if g.quit {
                    return;
                }
                if let Some(j) = g.resolves.pop_front() {
                    break T::R(j);
                }
                if let Some(k) = g.units.pop_front() {
                    sh.taken.fetch_max(k, Ordering::Relaxed);
                    break T::U(k);
                }
                g = sh.tasks_cv.wait_timeout(g, TICK).unwrap_or_else(|e| e.into_inner()).0;
            }
        };
        match task {
            T::R(j) => resolve(&sh, j, &mut lut),
            T::U(k) => {
                let r = decode_unit(&sh, k);
                let mut g = lock(&sh.results);
                g.prog.remove(&k);
                if k >= g.min_live {
                    g.map.insert(k, r);
                    sh.results_cv.notify_all();
                } else if let Some(r) = r {
                    drop(g);
                    sh.recycle(r);
                }
            }
        }
    }
}

struct Stitcher {
    sh: Arc<Shared>,
    front: Inflater,
    out: Option<OutBuf<u8>>,
    window: Vec<u8>,
    total_out: u64,
}

impl Stitcher {
    fn push_slot(&self, slot: Arc<Slot>) -> Result<(), Error> {
        let mut g = lock(&self.sh.outq);
        while g.q.len() >= self.sh.outq_cap {
            if self.sh.store.cancelled() {
                return Err(Error::Cancelled);
            }
            g = self.sh.outq_cv.wait_timeout(g, TICK).unwrap_or_else(|e| e.into_inner()).0;
        }
        g.q.push_back(slot);
        self.sh.outq_cv.notify_all();
        Ok(())
    }

    /// Hand on what the front decoder has produced.
    fn emit_front(&mut self) -> Result<(), Error> {
        let o = match self.out.take() {
            Some(o) => o,
            None => return Ok(()),
        };
        if o.pos == WSIZE {
            self.out = Some(o);
            return Ok(());
        }
        let n = o.pos - WSIZE;
        self.window.copy_from_slice(&o.buf[o.pos - WSIZE..o.pos]);
        self.total_out += n as u64;
        let sum = if self.sh.tune.check { zl::adler32(&o.buf[WSIZE..o.pos]) } else { 1 };
        let slot = Arc::new(Slot {
            m: Mutex::new(SlotData { ready: true, prefix: None, prefix_len: 0, body: Some(o.buf), body_end: o.pos, sum }),
            cv: Condvar::new(),
        });
        self.push_slot(slot)
    }

    /// Decode one chunk at the front, the ordinary way, stopping early at a
    /// block boundary at or past `stop_bit` or at the end of the stream.
    fn step_front(&mut self, stop_bit: u64) -> Result<Stop, Error> {
        if self.sh.store.cancelled() {
            return Err(Error::Cancelled);
        }
        if self.out.is_none() {
            let mut b = self.sh.buf8()?;
            b[..WSIZE].copy_from_slice(&self.window);
            let valid = WSIZE - (self.total_out.min(WSIZE as u64) as usize);
            self.out = Some(OutBuf { buf: b, pos: WSIZE, valid_start: valid, marker_bound: 0 });
        }
        let o = self.out.as_mut().unwrap();
        let res = self.front.run(o, stop_bit, WSIZE + self.sh.tune.chunk);
        // Whatever came out before an error is still good.
        let emitted = self.emit_front();
        let st = res?;
        emitted?;
        self.sh.front_bit.store(self.front.bitpos(), Ordering::Relaxed);
        self.sh.store.advance(self.front.seg_idx());
        Ok(st)
    }

    fn run_front(&mut self, stop_bit: u64) -> Result<(), Error> {
        while self.step_front(stop_bit)? == Stop::OutFull {}
        Ok(())
    }

    fn accept(&mut self, r: Box<UnitResult>) -> Result<(), Error> {
        let UnitResult { inf, sym, body, body_sum, .. } = *r;
        // An output buffer left over from a front run that produced nothing
        // starts with the window as it was then; it is out of date now.
        if let Some(o) = self.out.take() {
            self.sh.put8(o.buf);
        }
        let p_len = sym.pos - WSIZE;
        let mut new_window: Vec<u8> = zeroed(WSIZE)?;
        let (body_buf, body_end) = match body {
            Some(b) => {
                new_window.copy_from_slice(&b.buf[b.pos - WSIZE..b.pos]);
                let e = b.pos;
                (Some(b.buf), e)
            }
            None => {
                for (d, s) in new_window.iter_mut().zip(&sym.buf[sym.pos - WSIZE..sym.pos]) {
                    let s = *s as usize;
                    *d = if s < 256 { s as u8 } else { self.window[(s - 256) & (WSIZE - 1)] };
                }
                (None, WSIZE)
            }
        };
        let n = p_len + (body_end - WSIZE);
        self.sh.accepted.fetch_add(1, Ordering::Relaxed);
        self.total_out += n as u64;
        let slot = Arc::new(Slot {
            m: Mutex::new(SlotData { ready: false, prefix: None, prefix_len: 0, body: body_buf, body_end, sum: 1 }),
            cv: Condvar::new(),
        });
        self.push_slot(slot.clone())?;
        let old = std::mem::replace(&mut self.window, new_window);
        {
            let mut g = lock(&self.sh.tasks);
            let body = (body_sum, body_end - WSIZE);
            g.resolves.push_back(ResolveJob { slot, sym: sym.buf, len: p_len, window: Arc::new(old), body });
            self.sh.tasks_cv.notify_all();
        }
        self.front = inf;
        self.front.max_seg = usize::MAX;
        Ok(())
    }

    fn poll(&self, k: usize, region_start: u64) -> Polled {
        let mut g = lock(&self.sh.results);
        if let Some(r) = g.map.remove(&k) {
            return Polled::Result(r);
        }
        Polled::Working(g.prog.get(&k).copied().unwrap_or(Prog::Scanned(region_start)))
    }

    fn wait_news(&self) {
        let g = lock(&self.sh.results);
        let _ = self.sh.results_cv.wait_timeout(g, Duration::from_millis(2));
    }

    /// Units below `k` can no longer be used: forget them, finished or not.
    fn abandon_below(&self, k: usize) {
        let mut g = lock(&self.sh.results);
        g.min_live = k;
        g.prog.retain(|&i, _| i >= k);
        let dead: Vec<usize> = g.map.keys().copied().filter(|&i| i < k).collect();
        let mut gone = Vec::new();
        for i in dead {
            if let Some(Some(r)) = g.map.remove(&i) {
                gone.push(r);
            }
        }
        drop(g);
        for r in gone {
            self.sh.recycle(r);
        }
    }

    fn run(&mut self) -> Result<(), Error> {
        if self.sh.tune.workers == 0 {
            return self.run_front(u64::MAX);
        }
        let s8 = self.sh.tune.seg as u64 * 8;
        let ahead = self.sh.tune.ahead;
        let mut u = 1usize; // the unit expected to continue from the front
        let mut disp = 1usize; // next unit to hand to the workers
        let mut dispatched: VecDeque<bool> = VecDeque::new(); // for units u..disp
        let mut held: Option<Box<UnitResult>> = None;
        let mut fail_streak = 0u32;
        let mut backoff = 2usize;
        let mut skip_until = 0usize;
        // Since when the unit wanted next has been lying in the queue untaken.
        let mut untaken: Option<Instant> = None;
        loop {
            if self.front.is_done() {
                break;
            }
            if self.sh.store.cancelled() {
                return Err(Error::Cancelled);
            }
            let fb = self.front.bitpos();
            self.sh.front_bit.store(fb, Ordering::Relaxed);
            self.sh.store.advance(self.front.seg_idx());
            // Keep the workers busy on the units ahead.
            let last = self.sh.store.last_index();
            while disp <= u + ahead {
                let go = disp >= skip_until && last.is_none_or(|l| disp <= l);
                if go {
                    let mut g = lock(&self.sh.tasks);
                    g.units.push_back(disp);
                    self.sh.tasks_cv.notify_one();
                }
                dispatched.push_back(go);
                disp += 1;
            }
            let region_end = (u as u64 + 1) * s8;
            let was = *dispatched.front().unwrap_or(&false);
            let mut next_unit = false;
            if held.is_none() && fb >= region_end {
                // The front has passed this unit altogether.
                if was {
                    fail_streak += 1;
                }
                next_unit = true;
            } else if held.is_none() && !was {
                // Nobody is working on this unit: the front covers it.
                self.run_front(region_end)?;
                next_unit = true;
            } else {
                let st = match held.take() {
                    Some(r) => Polled::Result(Some(r)),
                    None => self.poll(u, u as u64 * s8),
                };
                match st {
                    Polled::Result(Some(r)) => {
                        if r.start_bit == fb && self.front.at_boundary() && self.total_out < WSIZE as u64 {
                            // The unit was decoded without knowing what came
                            // before it; whatever it copied from there is
                            // looked up in the window afterwards. Less than a
                            // window has come out so far, so a copy from
                            // further back than that reaches before the
                            // stream's start: a damaged stream, which only a
                            // decoder that knows how much there is can tell
                            // (a unit would be handed zeros for it). The
                            // front decodes this stretch, then.
                            self.sh.recycle(r);
                            self.run_front(region_end)?;
                            next_unit = true;
                        } else if r.start_bit == fb && self.front.at_boundary() {
                            self.accept(r)?;
                            untaken = None;
                            fail_streak = 0;
                            backoff = 2;
                            next_unit = true;
                        } else if r.start_bit > fb {
                            let stop = r.start_bit;
                            held = Some(r);
                            self.run_front(stop)?;
                        } else {
                            // it started in the middle of a block: a false hit
                            self.sh.recycle(r);
                            fail_streak += 1;
                            next_unit = true;
                        }
                    }
                    Polled::Result(None) => {
                        fail_streak += 1;
                        self.run_front(region_end)?;
                        next_unit = true;
                    }
                    Polled::Working(p) => {
                        let (Prog::Scanned(c) | Prog::Cand(c)) = p;
                        if c > fb {
                            // No block starts before c, so the front has to
                            // decode up to there whatever happens.
                            self.step_front(c)?;
                        } else if !self.front.at_boundary() {
                            self.step_front(region_end)?;
                        } else if self.sh.taken.load(Ordering::Relaxed) >= u {
                            // A worker is on it: its news is worth waiting for.
                            untaken = None;
                            self.wait_news();
                        } else if untaken.get_or_insert_with(Instant::now).elapsed() < STARVED {
                            self.wait_news();
                        } else {
                            // No worker has been given a thread for this unit
                            // (other calls keep the pool busy): don't wait
                            // for one, decode on.
                            self.step_front(region_end)?;
                        }
                    }
                }
            }
            if next_unit {
                dispatched.pop_front();
                u += 1;
                self.abandon_below(u);
            }
            // Speculation that keeps failing (one huge block, say) is wasted
            // work: pause it for a growing stretch.
            if fail_streak >= 4 {
                skip_until = disp + backoff;
                backoff = (backoff * 2).min(256);
                fail_streak = 0;
            }
        }
        Ok(())
    }
}

fn stitcher_main(sh: Arc<Shared>) {
    let res = (|| -> Result<Option<Option<u32>>, Error> {
        let seg0 = sh.store.get(0)?;
        if seg0.valid < 2 {
            return Err(Error::Truncated);
        }
        check_zlib_header(seg0.data[0], seg0.data[1])?;
        let src: Arc<dyn SegSource> = sh.store.clone();
        let front = Inflater::new(src, 16)?;
        let mut st = Stitcher { sh: sh.clone(), front, out: None, window: zeroed(WSIZE)?, total_out: 0 };
        st.run()?;
        // The stream's last block is done: what follows it?
        Ok(sh.tune.check.then(|| st.front.trailer()))
    })();
    let mut g = lock(&sh.outq);
    g.done = true;
    match res {
        Ok(trailer) => g.trailer = trailer,
        Err(e) => {
            g.err.get_or_insert(e);
        }
    }
    sh.outq_cv.notify_all();
}

/// The calling thread's end of the pipeline.
pub struct ParallelSource<'a> {
    sh: Arc<Shared>,
    watch: &'a Watch,
    cur: (Option<Vec<u8>>, Option<Vec<u8>>),
    /// Adler-32 of the pieces handed out so far, joined from the pieces' own.
    adler: u32,
    sum_bad: bool,
}

/// A task that dies takes the whole decode down with it rather than leaving
/// the others waiting for ever.
fn guarded(sh: &Arc<Shared>, f: impl FnOnce(Arc<Shared>)) {
    let inner = sh.clone();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || f(inner))).is_err() {
        sh.fail(Error::Internal);
    }
}

/// Inflate the stream of `store` on `tune.workers` pool threads (plus one
/// that reads the file and one that puts the pieces in order; with no workers
/// one thread does all of that) while `body`,
/// on the calling thread, takes the inflated pieces. Returns what `body`
/// returns, and how many units the workers contributed.
pub fn with_parallel<R>(
    store: Arc<Store>, tune: Tuning, watch: &Watch, body: impl FnOnce(&mut ParallelSource) -> R,
) -> (R, usize) {
    let workers = tune.workers;
    let sh = Arc::new(Shared {
        store,
        outq_cap: workers + 4,
        tasks: Mutex::new(Tasks { resolves: VecDeque::new(), units: VecDeque::new(), quit: false }),
        tasks_cv: Condvar::new(),
        results: Mutex::new(Results { map: HashMap::new(), prog: HashMap::new(), min_live: 0 }),
        results_cv: Condvar::new(),
        outq: Mutex::new(OutQ { q: VecDeque::new(), done: false, err: None, trailer: None }),
        outq_cv: Condvar::new(),
        front_bit: AtomicU64::new(0),
        taken: AtomicUsize::new(0),
        accepted: AtomicUsize::new(0),
        pool8: Mutex::new(Vec::new()),
        pool16: Mutex::new(Vec::new()),
        tune,
    });
    // The stitcher, the reader and the workers: one thread each when they can.
    let result = pool_for(if workers == 0 { 1 } else { workers + 2 }).in_place_scope(|scope| {
        // In this order: the pool starts tasks first come, first served, and
        // the stitcher is the one task that can do the whole job by itself
        // (it reads the file until the reader has a thread, and decodes what
        // no worker has taken). With the reader first, as it once was, as
        // many calls at once as the pool has threads could each get its
        // reader started and nothing else: every thread then held a reader
        // waiting for its stitcher to use up what it had read, for ever.
        scope.spawn(|_| guarded(&sh, stitcher_main));
        #[cfg(test)]
        tests_hook::between_spawns();
        if workers > 0 {
            scope.spawn(|_| guarded(&sh, |sh| sh.store.read_loop()));
        }
        for _ in 0..workers {
            scope.spawn(|_| guarded(&sh, worker));
        }
        // Dropped when `body` returns or panics: that tells every task to
        // stop, and the scope then waits for them.
        let mut source = ParallelSource { sh: sh.clone(), watch, cur: (None, None), adler: 1, sum_bad: false };
        body(&mut source)
    });
    (result, sh.accepted.load(Ordering::Relaxed))
}

impl ChunkSource for ParallelSource<'_> {
    fn next(&mut self) -> Result<Option<Parts>, Error> {
        if let Some(b) = self.cur.0.take() {
            self.sh.put8(b);
        }
        if let Some(b) = self.cur.1.take() {
            self.sh.put8(b);
        }
        let slot = {
            let mut g = lock(&self.sh.outq);
            loop {
                if let Some(s) = g.q.pop_front() {
                    self.sh.outq_cv.notify_all();
                    break s;
                }
                if g.done {
                    return match g.err {
                        Some(e) => Err(e),
                        None => {
                            if let Some(trailer) = g.trailer {
                                self.sum_bad = trailer != Some(self.adler);
                            }
                            Ok(None)
                        }
                    };
                }
                let (back, wait) = self.sh.outq_cv.wait_timeout(g, TICK).unwrap_or_else(|e| e.into_inner());
                g = back;
                if wait.timed_out() {
                    // Nothing for a while: see whether the caller wants to
                    // stop. Its callback may take its time, so the queue is
                    // let go of meanwhile.
                    drop(g);
                    if self.watch.stopped() {
                        return Err(Error::Cancelled);
                    }
                    g = lock(&self.sh.outq);
                }
            }
        };
        let mut g = lock(&slot.m);
        while !g.ready {
            if self.sh.store.cancelled() {
                // a task died or the decode was stopped
                drop(g);
                let e = lock(&self.sh.outq).err.unwrap_or(Error::Cancelled);
                return Err(e);
            }
            let (back, wait) = slot.cv.wait_timeout(g, TICK).unwrap_or_else(|e| e.into_inner());
            g = back;
            if wait.timed_out() {
                drop(g);
                if self.watch.stopped() {
                    return Err(Error::Cancelled);
                }
                g = lock(&slot.m);
            }
        }
        if self.sh.tune.check {
            // Joining two sums is a few multiplications: the bytes were
            // summed by the pool threads that made them.
            self.adler = zl::adler32_combine(self.adler, g.sum, (g.prefix_len + g.body_end.saturating_sub(WSIZE)) as u64);
        }
        let mut parts: Parts = [(std::ptr::null(), 0), (std::ptr::null(), 0)];
        if let Some(p) = g.prefix.take() {
            parts[0] = (p.as_ptr(), g.prefix_len);
            self.cur.0 = Some(p);
        }
        if let Some(b) = g.body.take() {
            // SAFETY: a body buffer is longer than WSIZE. Both buffers are
            // kept in `cur` (moving a Vec does not move its bytes) until the
            // next call, so the pieces stay valid as long as the trait says.
            parts[1] = (unsafe { b.as_ptr().add(WSIZE) }, g.body_end - WSIZE);
            self.cur.1 = Some(b);
        }
        Ok(Some(parts))
    }

    fn sum_bad(&self) -> bool {
        self.sum_bad
    }
}

/// For the tests: something to do between queuing a decode's first task and
/// its others, so that a test can make the pool start them far apart.
#[cfg(test)]
pub mod tests_hook {
    use std::cell::Cell;
    thread_local! {
        /// For decodes called from this thread.
        pub static PAUSE_MS: Cell<u64> = const { Cell::new(0) };
    }
    pub fn between_spawns() {
        let ms = PAUSE_MS.with(|p| p.get());
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

impl Drop for ParallelSource<'_> {
    fn drop(&mut self) {
        self.sh.shutdown();
    }
}
