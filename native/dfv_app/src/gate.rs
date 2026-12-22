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
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dfv_engine::{available_ram, RAM_SHARE};

use crate::cmd_decode::cancel_asked;
use crate::trace;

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

pub struct Gate {
    /// `--test-ram`: so much memory, whatever the PC has.
    told: Option<u64>,
    cores: usize,
    state: Mutex<State>,
    changed: Condvar,
}

/// A picture's leave to work; ends when dropped.
pub struct Pass<'a> {
    gate: &'a Gate,
    share: Share,
    passed: bool,
    /// Others were at work when it went in.
    pub beside: bool,
    /// The free memory it may count on: all that the others don't take.
    pub memory: u64,
}

impl Gate {
    pub fn new(told: Option<u64>, cores: usize) -> Gate {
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
        Gate { told, cores, state: Mutex::new(state), changed: Condvar::new() }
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
            s.memory = self.told.unwrap_or_else(|| available_ram() + trace::memory_now().unwrap_or(0));
            s.asked = Some(Instant::now());
        }
    }

    /// Wait for room for `want`. `place`: its place in line, a number of its
    /// own. None after Ctrl+C.
    pub fn enter(&self, place: usize, want: Share) -> Option<Pass<'_>> {
        let mut s = self.lock();
        s.waiting.insert(place, want);
        loop {
            let cancelled = cancel_asked();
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

    fn share(mb: u64, cores: usize) -> Share {
        Share { memory: mb * MB, sees: mb * MB * 2, cores }
    }

    /// Never more than there is, except for one alone; every one gets in.
    #[test]
    fn many_in_little_room() {
        for (memory, cores, threads) in [(1000, 4, 32), (100, 1, 7), (3000, 28, 28), (1, 2, 5)] {
            let gate = Gate::new(Some(memory * MB), cores);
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

    #[test]
    fn who_goes_first() {
        let gate = Gate::new(Some(1000 * MB), 8);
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
}
