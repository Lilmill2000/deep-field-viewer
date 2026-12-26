//! JPEG XR (`rare::jxr`): decoded once from its top down, on a thread of its own that
//! waits when a few parts of it are made and not yet taken (PHASE6_DESIGN 5.3 rule 7).
//! For rows far below it begins again at their row of tiles, if the file has tiles.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use super::{damaged, going_on, lock, said, show, At, Found, Rows, Source};
use crate::budget::usable_cpus;
use crate::error::Error;
use crate::messages;
use crate::rare::jxr::{Down, DecodedSamples};
use crate::rare::tone::bits_of;
use crate::store::Order;
use crate::{BAND, RAM_SHARE};

/// Parts that are made and not yet taken.
const AHEAD: usize = 1;

pub(super) fn find(from: &Source) -> Option<Found> {
    let down = Down::open(&from.data, |w, h| from.wants(w, h))?;
    let (width, height) = down.size();
    // (More threads than these find nothing to do in one part.)
    let threads = usable_cpus().unwrap_or(1).min(4);
    let spare = (from.ram as f64 * (1.0 - RAM_SHARE)) as usize;
    let work = |threads| down.holds(threads, AHEAD + 2) + 3 * width * BAND as usize;
    let threads = [threads, 1].into_iter().find(|&t| work(t) <= spare)?;
    let bytes = work(threads).div_ceil((1 << 18).max(width));
    let (got, turn, ppi) = down.look()?;
    let (bits, channels) = (got.bits.unwrap_or_else(|| bits_of(&got.array, got.tone)), got.array.channels);
    let more = crate::rich::rare::more(&got.array);
    let how = down.how();
    let rows = Jxr { down: Arc::new(down), threads, now: Mutex::new(None) };
    let found = Found::new((width, height), Order::Down, At::Byte(0, 0, 0), bytes, Box::new(rows), &how);
    Some(Found { bits, grey: channels <= 2, alpha: matches!(channels, 2 | 4), more, icc: got.icc, turn, ppi, ..found })
}

struct Jxr {
    down: Arc<Down>,
    threads: usize,
    now: Mutex<Option<Now>>,
}

/// A decode on its way.
struct Now {
    /// None once it is to stop.
    parts: Option<Receiver<DecodedSamples>>,
    thread: Option<JoinHandle<Result<(), Error>>>,
    stop: Arc<AtomicBool>,
    /// The rows of the last part, as they came or as RGB.
    first: usize,
    end: usize,
    came: Option<DecodedSamples>,
    rgb: Vec<u8>,
}

impl Drop for Now {
    fn drop(&mut self) {
        // (What it has for us next finds nobody.)
        self.stop.store(true, Ordering::Relaxed);
        self.parts = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Now {
    /// Go on to the next part.
    fn next(&mut self, down: &Down, cancel: &AtomicI32) -> Result<(), Error> {
        let part = loop {
            going_on(cancel)?;
            let parts = self.parts.as_ref().ok_or_else(damaged)?;
            match parts.recv_timeout(Duration::from_millis(20)) {
                Ok(part) => break part,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    let done = self.thread.take().map(JoinHandle::join);
                    return Err(match done {
                        Some(Ok(Err(e))) => e,
                        _ => damaged(),
                    });
                }
            }
        };
        self.first = self.end;
        self.end += down.rows_of(&part);
        self.came = Some(part);
        Ok(())
    }

    fn rgb(&mut self, down: &Down) -> Result<&[u8], Error> {
        if let Some(part) = self.came.take() {
            let (width, rows) = (down.size().0, self.end - self.first);
            self.rgb = match down.made(part, rows) {
                Ok(rgb) => rgb,
                Err(got) => {
                    let got = got.map_err(said)?;
                    let mut rgb = crate::rare::zeroed(rows * width * 3).map_err(said)?;
                    show(&got, 0, width, &mut rgb)?;
                    rgb
                }
            };
        }
        Ok(&self.rgb)
    }
}

impl Jxr {
    fn start(&self, top: usize) -> Result<Now, Error> {
        let memory = |_| Error::memory(messages::NO_MEMORY_TO_READ);
        let (to, parts) = sync_channel(AHEAD);
        let (down, threads) = (self.down.clone(), self.threads);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let mut take = move |part: DecodedSamples| !stopped.load(Ordering::Relaxed) && (part.is_empty() || to.send(part).is_ok());
        let decode = move || down.decode(top, threads, &mut take);
        let thread = dfv_core::api::room_for_a_thread().and_then(|()| Builder::new().name("jxr".into()).spawn(decode)).map_err(memory)?;
        Ok(Now { parts: Some(parts), thread: Some(thread), stop, first: top, end: top, came: None, rgb: Vec::new() })
    }
}

impl Rows for Jxr {
    fn rows(&self, _at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let row = self.down.size().0 * 3;
        let mut last = lock(&self.now);
        // (While it is worked on it isn't there: what fails or is stopped goes.)
        let top = self.down.begin(y0);
        let mut now = match last.take().filter(|now| now.first <= y0 && top <= now.end) {
            Some(now) => now,
            None => self.start(top)?,
        };
        let mut y = y0;
        while y < y1 {
            if y >= now.end {
                now.next(&self.down, cancel)?;
                continue;
            }
            let n = now.end.min(y1) - y;
            let from = (y - now.first) * row;
            out[(y - y0) * row..][..n * row].copy_from_slice(&now.rgb(&self.down)?[from..from + n * row]);
            y += n;
        }
        *last = Some(now);
        Ok(())
    }

    fn alone(&self) -> bool {
        true
    }

    fn marked(&self) -> bool {
        false
    }
}
