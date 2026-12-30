//! A picture made smaller while it is still loading (P6-R5z, PHASE6_DESIGN 7.3):
//! the rows for a writer that follows (`follow`), or for one that takes the
//! picture whole.
//!
//! A thread of its own goes down the output, `ROWS` rows at a time, as soon as
//! the rows of the source that they are made from are there; more of them at once
//! go to what threads of the pool are free. It makes rows itself and waits for
//! nobody but the load, so it goes on where every thread of the pool waits for its rows.
//! The rows are the ones that `api::resize_rows` makes of the finished picture.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use dfv_core::api::{self, Resizer};

use super::follow::{Follower, Source, LOOK_AGAIN};
use super::geometry::{pixels, ResizeCall, View};
use super::jpeg::Stop;
use super::cancelled;
use crate::error::Error;
use crate::work::spread;

/// Rows of the output made in one go: of a picture made half as wide their
/// source rows fit the cache of a core.
const ROWS: u32 = 32;

/// What is to be made, with room for it.
pub(super) struct Smaller {
    resizer: Resizer,
    crop: [f64; 4],
    size: (u32, u32),
    out: Vec<u8>,
}

impl Smaller {
    /// `call` of a crop of the picture (its region); None without the memory for it.
    pub(super) fn new(call: &ResizeCall) -> Option<Smaller> {
        let [_, _, w, h] = call.region;
        let crop = call.crop.unwrap_or([0.0, 0.0, w as f64, h as f64]);
        let resizer = Resizer::new((w, h), crop, (call.w, call.h), call.linear as u32).ok()?;
        Some(Smaller { resizer, crop, size: (call.w, call.h), out: pixels(call.w, call.h).ok()? })
    }

    pub(super) fn view(&self) -> View<'_> {
        View { data: &self.out, stride: self.size.0 as usize * 3, w: self.size.0, h: self.size.1 }
    }

    /// Make it from what `from` follows, while `write` has the rows that are
    /// there. How `write` ended, and the ms that making them took.
    pub(super) fn made_for(&mut self, from: &Follower, threads: usize, write: impl FnOnce(&dyn Source) -> Result<(), Stop>) -> (Result<(), Stop>, f64) {
        let (w, h) = self.size;
        debug_assert!((from.width(), from.height()) >= (self.crop[2] as u32, self.crop[3] as u32));
        let rows = Shrunk {
            resizer: &self.resizer,
            from,
            size: (w, h),
            to: self.out.as_mut_ptr(),
            made: (0..h.div_ceil(ROWS)).map(|_| AtomicBool::new(false)).collect(),
            threads,
            left: AtomicBool::new(false),
            ended: Mutex::new(None),
            changed: Condvar::new(),
            busy_ns: AtomicU64::new(0),
        };
        let written = std::thread::scope(|s| {
            let started = api::room_for_a_thread().and_then(|()| std::thread::Builder::new().name("dfv-shrink".into()).spawn_scoped(s, || rows.make()));
            if started.is_err() {
                rows.make(); // (first all of them then)
            }
            struct Leaves<'a>(&'a AtomicBool);
            impl Drop for Leaves<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _leaves = Leaves(&rows.left);
            write(&rows)
        });
        let ended = rows.ended.into_inner().unwrap_or_else(|p| p.into_inner());
        let written = match (written, ended) {
            // (The writer was only told that there will be no more.)
            (Err(Stop::LoadEnded), Some(stop)) => Err(stop),
            (written, _) => written,
        };
        (written, rows.busy_ns.into_inner() as f64 / 1e6)
    }
}

struct Shrunk<'a> {
    resizer: &'a Resizer,
    from: &'a Follower<'a>,
    size: (u32, u32),
    /// Its rows are written once, before `made` says so, and only read from then on.
    to: *mut u8,
    /// Which `ROWS` of it are there.
    made: Vec<AtomicBool>,
    threads: usize,
    /// The writer is through: nobody wants the rest.
    left: AtomicBool,
    /// Why there will be no more rows.
    ended: Mutex<Option<Stop>>,
    changed: Condvar,
    busy_ns: AtomicU64,
}

// SAFETY: `to` is written and read as said there; the rest is Sync by itself.
unsafe impl Sync for Shrunk<'_> {}

impl Shrunk<'_> {
    fn span(&self, i: u32) -> (u32, u32) {
        (i * ROWS, ((i + 1) * ROWS).min(self.size.1))
    }

    fn end(&self, stop: Stop) {
        self.ended.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(stop);
        self.changed.notify_all();
    }

    /// Make all rows as those of the source come.
    fn make(&self) {
        /// (The writer waits for as long as nobody says that it is over.)
        struct Over<'a, 'b>(&'a Shrunk<'b>);
        impl Drop for Over<'_, '_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0.end(Stop::Words(Error::internal("the picture could not be made smaller")));
                }
            }
        }
        let _over = Over(self);
        let (n, mut next) = (self.made.len() as u32, 0);
        while next < n && !self.left.load(Ordering::Acquire) {
            let there = |i: u32| {
                let (a, b) = self.resizer.source_rows(self.span(i));
                self.from.ready(a, b)
            };
            let end = (next..n).find(|&i| !there(i)).unwrap_or(n);
            if end == next {
                if let Err(stop) = self.from.wait() {
                    return self.end(stop);
                }
                continue;
            }
            spread((end - next) as usize, self.threads, |i| self.some(next + i as u32));
            if self.ended.lock().unwrap_or_else(|p| p.into_inner()).is_some() {
                return;
            }
            next = end;
        }
    }

    /// Make the `i`th `ROWS` of it.
    fn some(&self, i: u32) {
        if self.left.load(Ordering::Acquire) {
            return;
        }
        let (t, row, cancel) = (Instant::now(), self.size.0 as usize * 3, self.from.cancel());
        // SAFETY: `ready` said that the rows it is made from are there (what comes of a road that
        // begins again is thrown away: `Follower::kept`); of the output's each is made by one task.
        let made = unsafe { self.resizer.rows((self.from.first_row(), self.from.stride()), (self.to, row), self.span(i), cancel) };
        self.busy_ns.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        match made {
            Ok(()) => {
                self.made[i as usize].store(true, Ordering::Release);
                // (Behind the lock, or `wait` could look before this and sleep after it.)
                drop(self.ended.lock());
                self.changed.notify_all();
            }
            Err(e) => self.end(if cancelled(cancel) { Stop::Cancelled } else { Stop::Core(e) }),
        }
    }
}

impl Source for Shrunk<'_> {
    fn width(&self) -> u32 {
        self.size.0
    }
    fn height(&self) -> u32 {
        self.size.1
    }
    fn stride(&self) -> usize {
        self.size.0 as usize * 3
    }
    fn first_row(&self) -> *const u8 {
        self.to
    }
    fn rows(&self, y0: u32, y1: u32) -> &[u8] {
        // SAFETY: inside the output, and `ready(y0, y1)` said that nobody writes these any more.
        unsafe { std::slice::from_raw_parts(self.to.add(y0 as usize * self.stride()), (y1 - y0) as usize * self.stride()) }
    }
    fn ready(&self, y0: u32, y1: u32) -> bool {
        (y0 / ROWS..=(y1 - 1) / ROWS).all(|i| self.made[i as usize].load(Ordering::Acquire))
    }
    fn wait(&self) -> Result<(), Stop> {
        if cancelled(self.from.cancel()) {
            return Err(Stop::Cancelled);
        }
        let ended = self.ended.lock().unwrap_or_else(|p| p.into_inner());
        if ended.is_some() {
            return Err(Stop::LoadEnded);
        }
        drop(self.changed.wait_timeout(ended, LOOK_AGAIN));
        Ok(())
    }
}
