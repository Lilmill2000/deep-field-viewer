//! How far a save is, for a bar (PHASE6_DESIGN 6.1, note of P6-E1).
//!
//! A save goes through stages (the load, a resample, the colours, the
//! writer), each with the share of the bar that its work is likely to be of
//! the whole. A stage begins where the bar stands, not where it was meant to:
//! when one ends sooner than thought, the next ones have more of the bar and
//! nothing jumps. The bar never goes back, and is full only once the file is in
//! its place.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

/// Steps of the bar: whoever is told is told at most so often.
const STEPS: u32 = 1000;

/// Told the share done, 0 to 1, from any thread.
pub(crate) type Told<'a> = &'a (dyn Fn(f64) + Sync);

/// How far a save is. Shared by the thread that saves and whoever looks on.
#[derive(Default)]
pub struct Progress {
    at: AtomicU32,
    told: Mutex<u32>,
    tell: Option<Box<dyn Fn(f64) + Send + Sync>>,
}

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Progress({})", self.get())
    }
}

impl Progress {
    /// To be asked (`get`), as a window does while it draws.
    pub fn new() -> Progress {
        Progress::default()
    }

    /// `tell` is told each step of the bar, on whichever thread took it.
    pub fn telling(tell: impl Fn(f64) + Send + Sync + 'static) -> Progress {
        Progress { tell: Some(Box::new(tell)), ..Progress::default() }
    }

    /// The share done, 0 to 1: 1 once the file is in its place.
    pub fn get(&self) -> f64 {
        self.at.load(Ordering::Relaxed) as f64 / STEPS as f64
    }

    fn rise(&self, to: u32) {
        if self.at.load(Ordering::Relaxed) >= to || self.at.fetch_max(to, Ordering::Relaxed) >= to {
            return;
        }
        if let Some(tell) = &self.tell {
            // (One at a time, so that they come in order.)
            let mut told = self.told.lock().unwrap_or_else(|p| p.into_inner());
            let at = self.at.load(Ordering::Relaxed);
            if at > *told {
                *told = at;
                tell(at as f64 / STEPS as f64);
            }
        }
    }

    /// The file is in its place.
    pub(super) fn finish(&self) {
        self.rise(STEPS);
    }
}

/// A stretch of the bar.
#[derive(Clone, Copy)]
pub(super) struct Stage<'a> {
    progress: Option<&'a Progress>,
    from: f64,
    to: f64,
}

impl<'a> Stage<'a> {
    /// Nobody looks on.
    pub(super) const NONE: Stage<'static> = Stage { progress: None, from: 0.0, to: 1.0 };

    /// Whether anybody looks on.
    pub(super) fn watched(&self) -> bool {
        self.progress.is_some()
    }

    /// All that is left of the bar, but for its last step.
    pub(super) fn all(progress: Option<&'a Progress>) -> Stage<'a> {
        let to = 1.0 - 1.0 / STEPS as f64;
        Stage { progress, from: progress.map_or(0.0, |p| p.get().min(to)), to }
    }

    /// The stage that begins now and ends `share` of the way through this one.
    pub(super) fn upto(&self, share: f64) -> Stage<'a> {
        let from = self.progress.map_or(self.from, |p| p.get().clamp(self.from, self.to));
        Stage { progress: self.progress, from, to: (self.from + (self.to - self.from) * share).max(from) }
    }

    /// As `at`, for whoever looks every ms or so: many bands of a load may have
    /// landed since, and the bar follows them a little at a time. (Where the
    /// load ends before it has caught up, what comes next has more of the bar.)
    pub(super) fn follow(&self, share: f64) {
        if let Some(p) = self.progress {
            let to = self.from + (self.to - self.from) * share.clamp(0.0, 1.0);
            p.rise((to.min(p.get() + 0.02) * STEPS as f64) as u32);
        }
    }

    /// `share` of the whole bar is.
    pub(super) fn to(&self, share: f64) {
        Stage { from: 0.0, ..*self }.at(share);
    }

    /// `share` of this stage is done.
    pub(super) fn at(&self, share: f64) {
        if let Some(p) = self.progress {
            p.rise(((self.from + (self.to - self.from) * share.clamp(0.0, 1.0)) * STEPS as f64) as u32);
        }
    }
}

/// Counts work done in pieces, from any thread.
pub(super) struct Meter<'a> {
    told: Told<'a>,
    of: u64,
    done: AtomicU64,
}

impl<'a> Meter<'a> {
    pub(super) fn new(told: Told<'a>, of: u64) -> Meter<'a> {
        Meter { told, of: of.max(1), done: AtomicU64::new(0) }
    }

    pub(super) fn add(&self, n: u64) {
        let done = self.done.fetch_add(n, Ordering::Relaxed) + n;
        (self.told)(done as f64 / self.of as f64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn it_only_rises_and_a_short_stage_leaves_no_jump() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let p = Progress::telling(move |x| s.lock().unwrap().push(x));
        let all = Stage::all(Some(&p));
        let load = all.upto(0.5);
        load.at(0.1);
        load.at(0.05); // (told late)
        // The load ended at a tenth of what it was thought to take.
        let rest = all.upto(1.0);
        let told = |x| rest.at(x);
        let meter = Meter::new(&told, 100);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| (0..25).for_each(|_| meter.add(1)));
            }
        });
        assert!(p.get() < 1.0);
        p.finish();
        let seen = seen.lock().unwrap();
        assert!(seen.windows(2).all(|w| w[0] < w[1] && w[1] - w[0] < 0.06), "{seen:?}");
        assert_eq!((seen[0], *seen.last().unwrap(), seen.len() > 90), (0.049, 1.0, true));
        Stage::all(None).upto(0.3).at(1.0); // (nobody looks on)
    }
}
