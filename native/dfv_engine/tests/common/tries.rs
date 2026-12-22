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

/// How many times slower one thread is just now than on the PC the marks in ms
/// were made on (1.0 at least): for work of ours that waits for nothing, but
/// takes longer on a slower or a fuller machine. Measured by work of the same
/// kind each time, bytes looked at one after the other.
pub fn slower() -> f64 {
    /// What it takes there: a Ryzen 9950X3D with nothing else to do.
    const THERE: f64 = 2.8;
    let start = Instant::now();
    let sum = (0..4_000_000u32).fold(0xCBF2_9CE4_8422_2325u64, |sum, i| (sum ^ u64::from(std::hint::black_box(i) & 255)).wrapping_mul(0x100_0000_01B3));
    std::hint::black_box(sum);
    (start.elapsed().as_secs_f64() * 1e3 / THERE).max(1.0)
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
