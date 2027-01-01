//! libwebp fills its tables of functions when the first picture is encoded, and here
//! several threads may do that together (P6-L9). On Windows it did so without a lock:
//! the AVX2 functions called themselves for ever, in one of 14,000 converts to a small
//! animated WebP (`third_party/build_deps.py`, the edit of cpu.h).
#![cfg(target_arch = "x86_64")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dfv_engine::clib::webp::hold_simd;

extern "C" {
    /// `src/dsp/lossless_enc.c`: fills the tables, if it is asked for another level than last.
    fn VP8LEncDspInit();
    /// The best functions, and those the AVX2 ones hand the last pixels of a row to.
    static VP8LPredictorsSub: [usize; 16];
    static VP8LPredictorsSub_SSE: [usize; 16];
}

fn tables() -> [[usize; 16]; 2] {
    // SAFETY: no thread is in `VP8LEncDspInit` while this looks.
    unsafe { [std::ptr::read_volatile(&raw const VP8LPredictorsSub), std::ptr::read_volatile(&raw const VP8LPredictorsSub_SSE)] }
}

/// Until `there`; now and then somebody else may, where there are fewer processors than threads.
fn wait(there: impl Fn() -> bool) {
    let mut looks = 0u32;
    while !there() {
        looks += 1;
        if looks % 1000 == 0 {
            std::thread::yield_now();
        }
        std::hint::spin_loop();
    }
}

#[test]
fn threads_that_start_together_leave_the_tables_right() {
    const THREADS: usize = 4;
    /// (17 of these were wrong before.)
    const ROUNDS: usize = 200_000;
    const LONGEST: Duration = Duration::from_secs(15);
    // SAFETY: may be called at any time.
    let fill = || unsafe { VP8LEncDspInit() };
    let level = |round: usize| [2, 3][round % 2];
    let alone = [0, 1].map(|round| {
        hold_simd(level(round));
        fill();
        tables()
    });
    // Each round begins when all have ended the last one.
    let (round, ended) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let (mut wrong, mut rounds, begun) = (0, 0, Instant::now());
    std::thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| {
                for n in 1.. {
                    wait(|| round.load(Ordering::Acquire) >= n);
                    if round.load(Ordering::Acquire) == usize::MAX {
                        break;
                    }
                    fill();
                    ended.fetch_add(1, Ordering::AcqRel);
                }
            });
        }
        for n in (1..=ROUNDS).take_while(|_| begun.elapsed() < LONGEST) {
            hold_simd(level(n));
            ended.store(0, Ordering::Release);
            round.store(n, Ordering::Release);
            wait(|| ended.load(Ordering::Acquire) == THREADS);
            wrong += (tables() != alone[n % 2]) as usize;
            rounds = n;
        }
        round.store(usize::MAX, Ordering::Release);
    });
    hold_simd(0);
    assert_eq!(wrong, 0, "of {rounds} rounds left other functions than one thread does");
}
