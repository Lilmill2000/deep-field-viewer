//! Who works at once (PHASE6_DESIGN 6.5): many pictures share the PC's memory
//! and cores. Each one's thread asks here before it takes the memory, and
//! waits until there is room beside those at work.
//!
//! It can't get stuck. A picture that waits holds nothing the others need, one
//! that works never waits here again, and when none works the first in line
//! goes in, however much it wants: alone it gets what a single `convert` gets.
//!
//! They go in by their place in line. One further back may go before the first
//! only where that doesn't keep the first waiting any longer: when what it
//! takes would still be free with the first one in.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicI32;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dfv_engine::{available_ram, RAM_SHARE};

use crate::{stop, trace};

/// What a picture takes while it is converted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Share {
    /// Bytes.
    pub memory: u64,
    /// How much free memory the engine has to see before it, or it would do
    /// the work another way or refuse it.
    pub sees: u64,
    pub cores: usize,
}

impl Share {
    /// All there is: whoever wants it works by itself.
    pub const ALL: Share = Share { memory: 1 << 50, sees: 1 << 50, cores: 1 << 20 };
}

struct State {
    /// The PC's memory for us, what we hold of it included.
    memory: u64,
    asked: Option<Instant>,
    /// What those at work take, and those of them that passed the first in line.
    taken: Share,
    passed: Share,
    working: usize,
    waiting: BTreeMap<usize, Share>,
}

pub struct Gate<'a> {
    /// `--test-ram`: so much memory, whatever the PC has.
    told: Option<u64>,
    /// What this process held before, for other things (the viewer's pictures).
    held: u64,
    cores: usize,
    /// 1: nobody goes in any more (`stop::asked`).
    stop: &'a AtomicI32,
    state: Mutex<State>,
    changed: Condvar,
}

/// A picture's leave to work; ends when dropped.
pub struct Pass<'a> {
    gate: &'a Gate<'a>,
    share: Share,
    passed: bool,
    /// Others were at work when it went in.
    pub beside: bool,
    /// The free memory it may count on: all that the others don't take.
    pub memory: u64,
}

impl<'a> Gate<'a> {
    pub fn new(told: Option<u64>, held: u64, cores: usize, stop: &'a AtomicI32) -> Gate<'a> {
        // (What `DFV_SIM_RAM_MB` leaves free doesn't shrink by what we take.)
        let told = told.or_else(|| std::env::var_os("DFV_SIM_RAM_MB").map(|_| available_ram()));
        let state = State {
            memory: 0,
            asked: None,
            taken: Share::default(),
            passed: Share::default(),
            working: 0,
            waiting: BTreeMap::new(),
        };
        Gate { told, held, cores, stop, state: Mutex::new(state), changed: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The memory there is for us, what we hold of it included.
    pub fn memory(&self) -> u64 {
        let mut s = self.lock();
        self.ask(&mut s);
        s.memory
    }

    fn ask(&self, s: &mut State) {
        if s.asked.is_none_or(|at| at.elapsed() > Duration::from_millis(20)) {
            s.memory = self.told.unwrap_or_else(|| {
                available_ram() + ours(trace::memory_now().unwrap_or(0), self.held, s.taken.memory)
            });
            s.asked = Some(Instant::now());
        }
    }

    /// Wait for room for `want`. `place`: its place in line, a number of its
    /// own. None once it is to stop.
    pub fn enter(&self, place: usize, want: Share) -> Option<Pass<'_>> {
        self.enter_while(place, want, &|| true)
    }

    /// As `enter`, for as long as `go_on` says so: None when it doesn't, and its place
    /// in line is given up. It is asked at least every 50 ms, while the gate is held:
    /// it is to answer at once, and not to ask the gate anything.
    pub fn enter_while(&self, place: usize, want: Share, go_on: &dyn Fn() -> bool) -> Option<Pass<'_>> {
        let mut s = self.lock();
        s.waiting.insert(place, want);
        let mut waits = false;
        loop {
            let cancelled = stop::asked(self.stop) || !go_on();
            let passed = if cancelled { None } else { self.may_enter(&mut s, place, want) };
            if cancelled || passed.is_some() {
                s.waiting.remove(&place);
                // Another one is the first in line now.
                if !s.waiting.is_empty() {
                    self.changed.notify_all();
                }
            }
            if cancelled {
                return None;
            }
            if let Some(passed) = passed {
                let (beside, memory) = (s.working > 0, s.memory.saturating_sub(s.taken.memory));
                s.add(want, passed);
                return Some(Pass { gate: self, share: want, passed, beside, memory });
            }
            // (What this thread keeps may be what is missing.)
            if !std::mem::replace(&mut waits, true) {
                dfv_engine::export::give_back();
            }
            // (Other programs give memory back too, and Ctrl+C wakes no one.)
            let wait = self.changed.wait_timeout(s, Duration::from_millis(50));
            s = wait.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Whether `place` may go in now; Some(true): past the first in line.
    fn may_enter(&self, s: &mut State, place: usize, want: Share) -> Option<bool> {
        self.ask(s);
        let (&first, &its) = s.waiting.first_key_value()?;
        if s.working == 0 {
            return (place == first).then_some(false);
        }
        let room = |taken: Share| {
            (taken.memory + want.memory) as f64 <= s.memory as f64 * RAM_SHARE
                && s.memory.saturating_sub(taken.memory) >= want.sees
                && taken.cores + want.cores <= self.cores
        };
        if !room(s.taken) {
            None
        } else if place == first {
            Some(false)
        } else {
            let beside = Share { memory: s.passed.memory + its.memory, cores: s.passed.cores + its.cores, sees: 0 };
            room(beside).then_some(true)
        }
    }
}

/// What of the memory this process has `now` is the pictures'. In a process that
/// `held` some before (the viewer), no more than they were given (`taken`): it may
/// have taken more for itself since.
fn ours(now: u64, held: u64, taken: u64) -> u64 {
    now.saturating_sub(held).min(if held > 0 { taken } else { u64::MAX })
}

impl State {
    fn add(&mut self, share: Share, passed: bool) {
        self.working += 1;
        for sum in [Some(&mut self.taken), passed.then_some(&mut self.passed)].into_iter().flatten() {
            sum.memory += share.memory;
            sum.cores += share.cores;
        }
    }

    fn take_off(&mut self, share: Share, passed: bool) {
        self.working -= 1;
        for sum in [Some(&mut self.taken), passed.then_some(&mut self.passed)].into_iter().flatten() {
            sum.memory -= share.memory;
            sum.cores -= share.cores;
        }
    }
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        self.gate.lock().take_off(self.share, self.passed);
        self.gate.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    const MB: u64 = 1 << 20;
    static GO: AtomicI32 = AtomicI32::new(0);

    fn share(mb: u64, cores: usize) -> Share {
        Share { memory: mb * MB, sees: mb * MB * 2, cores }
    }

    /// Never more than there is, except for one alone; every one gets in.
    #[test]
    fn many_in_little_room() {
        for (memory, cores, threads) in [(1000, 4, 32), (100, 1, 7), (3000, 28, 28), (1, 2, 5)] {
            let gate = Gate::new(Some(memory * MB), 0, cores, &GO);
            let (next, held, used, working) = (AtomicUsize::new(0), AtomicU64::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= 300 {
                            return;
                        }
                        let want = share((i as u64 * 7919) % 400 + 1, i * 31 % 6 + 1);
                        let _pass = gate.enter(i, want).unwrap();
                        let others = working.fetch_add(1, Ordering::SeqCst);
                        let held_now = held.fetch_add(want.memory, Ordering::SeqCst) + want.memory;
                        let used_now = used.fetch_add(want.cores, Ordering::SeqCst) + want.cores;
                        if others > 0 {
                            assert!(held_now as f64 <= (memory * MB) as f64 * RAM_SHARE, "{held_now}");
                            assert!(used_now <= cores, "{used_now}");
                        }
                        std::thread::yield_now();
                        held.fetch_sub(want.memory, Ordering::SeqCst);
                        used.fetch_sub(want.cores, Ordering::SeqCst);
                        working.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
            let s = gate.lock();
            assert_eq!((s.working, s.taken.memory, s.taken.cores, s.passed.memory, s.waiting.len()), (0, 0, 0, 0, 0));
        }
    }

    /// The viewer opens a large picture while a batch runs: that isn't the batch's.
    #[test]
    fn others_in_the_process() {
        assert_eq!(ours(900 * MB, 0, 300 * MB), 900 * MB, "the command line has it all");
        assert_eq!(ours(700 * MB, 500 * MB, 300 * MB), 200 * MB);
        assert_eq!(ours(3700 * MB, 500 * MB, 300 * MB), 300 * MB);
        assert_eq!(ours(3700 * MB, 500 * MB, 0), 0);
        assert_eq!(ours(400 * MB, 500 * MB, 300 * MB), 0);
        // And as it is asked.
        let held = trace::memory_now().unwrap();
        let gate = Gate::new(None, held.max(1), 4, &GO);
        let mut theirs = vec![0u8; 400 << 20];
        theirs.iter_mut().step_by(4096).for_each(|b| *b = 1);
        let (before, there, after) = (available_ram(), gate.memory(), available_ram());
        // (Other programs take and give some in between.)
        assert!(there <= before.max(after) + 200 * MB, "{there} of {before}..{after}");
        assert!(theirs.iter().step_by(4096).all(|&b| b == 1));
    }

    #[test]
    fn who_goes_first() {
        let gate = Gate::new(Some(1000 * MB), 0, 8, &GO);
        let may = |place, want| {
            let mut s = gate.lock();
            s.waiting.insert(place, want);
            gate.may_enter(&mut s, place, want)
        };
        let at_work = gate.enter(0, share(300, 4)).unwrap();
        assert_eq!(at_work.memory, 1000 * MB);
        // 600 MB are given out at once: the next one doesn't fit; a small one
        // goes before it only if both would fit together.
        assert_eq!(may(1, share(400, 2)), None);
        assert_eq!(may(2, share(100, 1)), Some(true));
        assert_eq!(may(3, share(250, 1)), None, "it would fit now, but not beside the first");
        assert_eq!(may(4, share(100, 7)), None, "no cores");
        let small = gate.enter(5, share(150, 1)).unwrap();
        assert_eq!((small.passed, small.memory), (true, 700 * MB));
        assert_eq!(may(2, share(100, 1)), None, "too much has passed the first already");
        drop(at_work);
        assert_eq!(may(1, share(400, 2)), Some(false));
        drop(small);
        // What the engine must see: 450 fits in 600, but not twice in 1000.
        let one = gate.enter(0, share(120, 1)).unwrap();
        gate.lock().waiting.clear();
        assert_eq!(may(1, share(450, 1)), None);
        drop(one);
        assert_eq!(may(1, share(450, 1)), Some(false));
    }

    /// One that gives up: nobody waits for it, and nothing is held for it. The next in line
    /// goes in for that alone.
    #[test]
    fn given_up_while_waiting() {
        let gate = Gate::new(Some(1000 * MB), 0, 4, &GO);
        let asked = AtomicUsize::new(0);
        assert!(gate.enter_while(0, share(1, 1), &|| false).is_none(), "room or not");
        let at_work = gate.enter_while(0, share(300, 1), &|| true).unwrap();
        std::thread::scope(|scope| {
            // The first in line, which nothing small may pass.
            let first = scope.spawn(|| {
                let go_on = || asked.fetch_add(1, Ordering::SeqCst) < 5;
                gate.enter_while(1, share(600, 2), &go_on).is_none()
            });
            while asked.load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            let second = scope.spawn(|| {
                let pass = gate.enter(2, share(200, 1)).unwrap();
                (asked.load(Ordering::SeqCst), pass.passed, pass.beside)
            });
            assert!(first.join().unwrap(), "it went in beside another");
            assert_eq!(second.join().unwrap(), (6, false, true), "as the first in line, once the other had given up");
            drop(at_work);
        });
        let s = gate.lock();
        assert_eq!((s.working, s.taken.memory, s.waiting.len()), (0, 0, 0));
    }
}
