//! Marks on time, on a machine that others use too (P6-S5): a module by itself
//! (`#[path = "common/tries.rs"] mod tries;`). A busy PC, and more so a virtual
//! machine, stops any thread for 20 to 200 ms now and then. A mark that is right
//! on a quiet machine stays as it is; it has to be kept in one of a few tries.
//! What a fault of ours takes too long, it takes in every one of them.
#![allow(dead_code)]

use std::time::{Duration, Instant};

pub const TRIES: usize = 5;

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
