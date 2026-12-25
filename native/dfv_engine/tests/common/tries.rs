//! Marks on time, on a machine that others use too (P6-S5): a module by itself
//! (`#[path = "common/tries.rs"] mod tries;`). A busy PC, and more so a virtual
//! machine, stops any thread for 20 to 200 ms now and then. A mark that is right
//! on a quiet machine stays as it is; it has to be kept in one of a few tries.
//! What a fault of ours takes too long, it takes in every one of them.
#![allow(dead_code)]

use std::time::{Duration, Instant};

pub const TRIES: usize = 5;

/// A mark is never made longer than this many times: see `within`.
const MOST: f64 = 3.0;

/// `run` until it answers Ok; a panic with every try's words when none did.
pub fn one_of_five<T>(what: &str, mut run: impl FnMut() -> Result<T, String>) -> T {
    let mut said = Vec::new();
    for _ in 0..TRIES {
        match run() {
            Ok(done) => {
                if !said.is_empty() {
                    println!("{what}: after {said:?}");
                }
                return done;
            }
            Err(e) => said.push(e),
        }
    }
    panic!("{what}: {TRIES} tries, each too slow:\n{}", said.join("\n"));
}

/// How long work of ours that waits for nothing takes on `threads` threads: it
/// must keep its mark in one of five tries (None: there was nothing to time). The
/// marks are those of a quick PC. Where none of the tries kept it, the machine is
/// looked at too, beside each of them: the shortest try must be in the mark times
/// what the machine at its best is slower than that PC, 3 times at most: a fault
/// that only waits takes no longer on a slow machine, and is to be seen there too.
/// (Without that end a fault passed: a PC with all its threads busy says it is 6
/// times slower, while our own work, at its best, takes hardly longer. What needs
/// more has to run with nothing beside it: `QUIET` in native/ci/run_tests.py.)
pub fn within(what: &str, mark: Duration, threads: usize, mut run: impl FnMut() -> Option<Duration>) -> Option<Duration> {
    let (mut best, mut machine) = (Duration::MAX, f64::MAX);
    for _ in 0..TRIES {
        best = best.min(run()?);
        if best < mark {
            return Some(best);
        }
        machine = machine.min(slower(threads));
    }
    println!("{what}: {best:?} in the shortest of {TRIES} tries, on a machine {machine:.2} times slower at its best");
    let machine = machine.min(MOST);
    assert!(best < mark.mul_f64(machine), "{what}: {best:?} instead of {mark:?}, and {machine:.2} times that is allowed here");
    Some(best)
}

/// What a mark may count times here for work on `threads` threads, for a test that
/// can't use `within`: what the machine at its best is slower with as many threads as
/// it has processors for (`usable`), 3 times at most. Eight threads on two processors
/// would make it 4 times slower by themselves, and so hide what only waits too long.
pub fn allowed(threads: usize, usable: usize) -> f64 {
    (0..TRIES).map(|_| slower(threads.min(usable.max(1)))).fold(MOST, f64::min)
}

/// How many times slower `threads` threads at once are just now than on the PC
/// the marks were made on (1.0 at least). Measured by work that is always the
/// same and none of ours: bytes looked at one after the other, by all of them, and text taken
/// apart into small blocks of memory, by one (a translated program is much slower
/// at that); the slower of both counts. Each is the shortest of three, so that a
/// stop just then doesn't make the mark longer.
pub fn slower(threads: usize) -> f64 {
    /// What they take there: a Ryzen 9950X3D with nothing else to do.
    const BYTES: f64 = 2.8;
    const TEXT: f64 = 2.8;
    let bytes = || {
        std::hint::black_box((0..4_000_000u32).fold(0xCBF2_9CE4_8422_2325u64, |sum, i| {
            (sum ^ u64::from(std::hint::black_box(i) & 255)).wrapping_mul(0x100_0000_01B3)
        }));
    };
    let text = || {
        let text = "<r:D n000:a='1'/>".repeat(60_000);
        std::hint::black_box(text.split('<').map(str::to_owned).collect::<Vec<_>>());
    };
    let once = |work: &(dyn Fn() + Sync), threads| {
        let start = Instant::now();
        std::thread::scope(|s| {
            for _ in 1..threads {
                s.spawn(work);
            }
            work();
        });
        start.elapsed().as_secs_f64() * 1e3
    };
    let best = |work, threads| once(work, threads).min(once(work, threads)).min(once(work, threads));
    (best(&bytes, threads) / BYTES).max(best(&text, 1) / TEXT).max(1.0)
}

/// Work of a given length, in pieces of 0.1 ms.
pub fn work(pieces: usize) {
    for _ in 0..pieces {
        let start = Instant::now();
        while start.elapsed() < Duration::from_micros(100) {
            std::hint::spin_loop();
        }
    }
}

/// What the machine itself adds to `pieces` of 0.1 ms, at the worst in 0.2 s,
/// beside `others` threads that only work and wait for nothing.
pub fn the_machines_own(pieces: usize, others: usize) -> Duration {
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..others {
            s.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        let (start, mut worst) = (Instant::now(), Duration::ZERO);
        while start.elapsed() < Duration::from_millis(200) {
            let one = Instant::now();
            work(pieces);
            worst = worst.max(one.elapsed());
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        worst.saturating_sub(Duration::from_micros(100 * pieces as u64))
    })
}
