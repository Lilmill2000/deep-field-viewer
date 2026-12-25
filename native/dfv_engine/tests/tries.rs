//! `common/tries.rs` itself: which misses it forgives, and which it doesn't, on a
//! PC that is quiet (`DFV_QUIET_PC` says so to a process of its own) and on one
//! that a load of this test's keeps busy for a moment.

#[path = "common/tries.rs"]
mod tries;

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MS: fn(u64) -> Duration = Duration::from_millis;

/// Run by `what_is_forgiven`, on a PC that is said to be quiet or that is busy.
#[test]
#[ignore = "run by another test, in a process of its own"]
fn one_of_them() {
    let how = std::env::var("DFV_TRIES").unwrap();
    let mut n = 0;
    let mut nth = |slow: fn(u32) -> bool| {
        n += 1;
        MS(if slow(n) { 500 } else { 5 })
    };
    let began = Instant::now();
    match &how[..] {
        "always" => drop(tries::within("it", MS(50), 1, || Some(nth(|_| true)))),
        "first" => drop(tries::within("it", MS(50), 1, || Some(nth(|n| n == 1)))),
        "every second" => (0..20).for_each(|_| {
            let _ = tries::within("it", MS(50), 1, || Some(nth(|n| n % 2 == 0)));
        }),
        // Four races are none, five are a fault.
        "races" => tries::tried("it", 1, || if nth(|n| n < 5) > MS(50) { Err(tries::raced("over before")) } else { Ok(()) }),
        "a race each time" => tries::tried("it", 1, || Err::<(), _>(tries::raced("over before"))),
        // (The last moment at which it wasn't over: how late this thread runs doesn't matter.)
        _ => {
            let most = MS(how.strip_prefix("waits ").unwrap().parse().unwrap());
            let mut last = Duration::ZERO;
            loop {
                let now = began.elapsed();
                if tries::over(began, most) {
                    break println!("waited {} ms", last.as_millis());
                }
                last = now;
                std::thread::sleep(MS(5));
            }
        }
    }
}

/// Its answer to that, and what it said.
fn answer(how: &str, quiet: bool) -> (bool, String) {
    let mut run = Command::new(std::env::current_exe().unwrap());
    run.args(["--exact", "one_of_them", "--ignored", "--nocapture"]).env("DFV_TRIES", how).env_remove("CI").env_remove("DFV_QUIET_PC");
    if quiet {
        run.env("DFV_QUIET_PC", "1");
    }
    let out = run.output().unwrap();
    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    println!("{how}, quiet {quiet}: {} {said}", out.status);
    (out.status.success(), said)
}

fn waited(said: &str) -> u64 {
    said.split("waited ").nth(1).and_then(|s| s.split(' ').next()).unwrap().parse().unwrap()
}

#[test]
fn what_is_forgiven() {
    for how in ["always", "first", "every second", "a race each time"] {
        let (kept, said) = answer(how, true);
        assert!(!kept && said.contains("too slow, on a quiet PC"), "{how}: {said}");
    }
    assert!(answer("races", true).0);
    let (_, said) = answer("waits 500", true);
    assert!(waited(&said) <= 500, "{said}");

    // Most processors have work, and each fault gets another try but the one that is always there.
    // (Three of four, and more of fewer: of 2 of 3 one counts as the test's own, and the other was
    // seen for 0.4 of one in the 50 ms looked at, which is quiet. On an M1 Mac, 2026-12-25.)
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..(std::thread::available_parallelism().unwrap().get() * 3).div_ceil(4) {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        let seen = std::panic::catch_unwind(|| {
            assert!(answer("first", false).0);
            assert!(answer("races", false).0);
            // (One that had no turn in all of that time says nothing: a longer one, then.)
            let goes_on = |most: u64| (most + 1..=5 * most).contains(&waited(&answer(&format!("waits {most}"), false).1));
            assert!([500, 1000, 2000, 4000, 8000].into_iter().any(goes_on));
        });
        done.store(true, Ordering::Relaxed);
        seen.unwrap();
    });
}
