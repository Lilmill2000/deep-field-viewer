//! The compressed stream, cut into fixed-size segments as it is read.
//!
//! Only a window of segments is alive at any time: the reader stays a bounded
//! distance ahead of the decoder at the front, and segments behind the front
//! are dropped.
//!
//! Nobody ever waits for the task that reads to be given a thread: until it
//! has one, a decoder that needs a segment reads it itself.
use super::container::IdatReader;
use super::inflate::{Error, Seg, SegSource, PAD};
use crate::pool::TICK;
use crate::zeroed;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};


struct Inner {
    /// Index of `segs[0]`.
    base: usize,
    segs: VecDeque<Arc<Seg>>,
    /// Every segment has been published (or reading failed).
    eof: bool,
    err: Option<Error>,
    front_seg: usize,
    /// Present for as long as `get` does the reading itself: always when one
    /// thread decodes alone, and otherwise until the task that reads has
    /// been given a thread and takes it over (`read_loop`).
    reader: Option<Feeder>,
    /// One decoder alone: `get` keeps only the segments that one still needs.
    alone: bool,
    /// Segments read so far, including one still held back.
    read: usize,
    /// Somebody is waiting for a segment: read at least this many, however
    /// far behind the front is (it only reports its position now and then).
    want: usize,
}

pub struct Store {
    s: usize,
    m: Mutex<Inner>,
    cv: Condvar,
    pub cancel: AtomicBool,
    /// An IDAT chunk read so far did not match its checksum.
    crc_bad: AtomicBool,
    lookahead: usize,
}

/// Reads segments. A segment is handed over once the head of the next one is
/// known, because each carries a copy of it after its own payload.
pub struct Feeder {
    reader: IdatReader,
    s: usize,
    held: Option<Vec<u8>>,
    done: bool,
}

impl Feeder {
    pub fn new(reader: IdatReader, s: usize) -> Feeder {
        Feeder { reader, s, held: None, done: false }
    }

    /// Read one more segment; returns the segments now complete, in order.
    fn step(&mut self) -> Result<Vec<Seg>, Error> {
        let s = self.s;
        let mut b = zeroed(s + PAD)?;
        let n = self.reader.fill(&mut b[..s])?;
        let mut out = Vec::with_capacity(2);
        if let Some(mut a) = self.held.take() {
            a[s..s + PAD].copy_from_slice(&b[..PAD]);
            out.push(Seg::full(a, s, n, n < s));
        }
        if n < s {
            out.push(Seg::last(b, n));
            self.done = true;
        } else {
            self.held = Some(b);
        }
        Ok(out)
    }
}

impl Store {
    /// `alone`: no task reads ahead; the one decoder reads what it asks for.
    /// Otherwise `read_loop` is to be run by a task of its own, and until it
    /// starts whoever asks for a segment reads it.
    pub fn new(s: usize, lookahead: usize, feeder: Feeder, alone: bool) -> Store {
        debug_assert!(s >= PAD);
        Store {
            s,
            m: Mutex::new(Inner {
                base: 0,
                segs: VecDeque::new(),
                eof: false,
                err: None,
                front_seg: 0,
                reader: Some(feeder),
                alone,
                read: 0,
                want: 0,
            }),
            cv: Condvar::new(),
            cancel: AtomicBool::new(false),
            crc_bad: AtomicBool::new(false),
            lookahead,
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _g = self.m.lock().unwrap_or_else(|e| e.into_inner());
        self.cv.notify_all();
    }

    pub fn crc_bad(&self) -> bool {
        self.crc_bad.load(Ordering::Relaxed)
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The decoder at the front has reached segment `idx`: earlier ones can go.
    pub fn advance(&self, idx: usize) {
        let mut g = self.m.lock().unwrap_or_else(|e| e.into_inner());
        if idx > g.front_seg {
            g.front_seg = idx;
            while g.base < idx && !g.segs.is_empty() {
                g.segs.pop_front();
                g.base += 1;
            }
            self.cv.notify_all();
        }
    }

    /// Index of the last segment, once the whole stream has been read.
    pub fn last_index(&self) -> Option<usize> {
        let g = self.m.lock().unwrap_or_else(|e| e.into_inner());
        if g.eof && g.err.is_none() {
            Some((g.base + g.segs.len()).saturating_sub(1))
        } else {
            None
        }
    }

    /// The task that reads: keep up to `lookahead` segments ahead of the
    /// front. It takes the reading over from whoever has been doing it.
    pub fn read_loop(&self) {
        let taken = self.m.lock().unwrap_or_else(|e| e.into_inner()).reader.take();
        let Some(mut feeder) = taken else { return };
        loop {
            if feeder.done {
                // everything was read before this task was given a thread
                return;
            }
            {
                let mut g = self.m.lock().unwrap_or_else(|e| e.into_inner());
                while !self.cancelled() && g.read > (g.front_seg + self.lookahead).max(g.want) {
                    g = self.cv.wait_timeout(g, TICK).unwrap_or_else(|e| e.into_inner()).0;
                }
                if self.cancelled() {
                    g.eof = true;
                    g.err.get_or_insert(Error::Cancelled);
                    self.cv.notify_all();
                    return;
                }
            }
            let res = feeder.step();
            if feeder.reader.crc_bad {
                self.crc_bad.store(true, Ordering::Relaxed);
            }
            let mut g = self.m.lock().unwrap_or_else(|e| e.into_inner());
            match res {
                Ok(segs) => {
                    g.read += 1;
                    for sg in segs {
                        g.segs.push_back(Arc::new(sg));
                    }
                    if feeder.done {
                        g.eof = true;
                    }
                }
                Err(e) => {
                    g.eof = true;
                    g.err = Some(e);
                }
            }
            self.cv.notify_all();
            if g.eof {
                return;
            }
        }
    }
}

impl SegSource for Store {
    fn get(&self, idx: usize) -> Result<Arc<Seg>, Error> {
        let mut g = self.m.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.cancelled() {
                return Err(Error::Cancelled);
            }
            if idx < g.base {
                return Err(Error::Limit);
            }
            if idx - g.base < g.segs.len() {
                return Ok(g.segs[idx - g.base].clone());
            }
            if g.eof {
                return Err(g.err.unwrap_or(Error::Truncated));
            }
            if g.reader.is_some() {
                let res = g.reader.as_mut().unwrap().step();
                if g.reader.as_ref().unwrap().reader.crc_bad {
                    self.crc_bad.store(true, Ordering::Relaxed);
                }
                match res {
                    Ok(segs) => {
                        g.read += 1;
                        for sg in segs {
                            g.segs.push_back(Arc::new(sg));
                        }
                        if g.reader.as_ref().unwrap().done {
                            g.eof = true;
                        }
                        // One decoder alone needs no more than this; with
                        // several, `advance` says what can go.
                        while g.alone && g.segs.len() > 3 {
                            g.segs.pop_front();
                            g.base += 1;
                        }
                        self.cv.notify_all();
                    }
                    Err(e) => {
                        g.eof = true;
                        g.err = Some(e);
                    }
                }
            } else {
                // segment idx is handed over once idx + 1 has been read
                if g.want < idx + 1 {
                    g.want = idx + 1;
                    self.cv.notify_all();
                }
                g = self.cv.wait_timeout(g, TICK).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }
    fn seg_size(&self) -> usize {
        self.s
    }
}
