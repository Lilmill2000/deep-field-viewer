//! Marks on time and memory, on a PC that others use too (P6-S5, P6-N4): a module
//! by itself (`#[path = "common/tries.rs"] mod tries;`), for the tests of all
//! three crates.
//!
//! A busy PC, and more so a virtual machine, stops any thread for 20 to 200 ms now
//! and then, and gives it half a core besides. No mark is loosened for that. When
//! one is missed, the system says how many of its processors had other work during
//! the try, looked at every 50 ms:
//!
//! - Never more than a quarter of them: the PC was quiet, and the program is too
//!   slow. A failure at once, at the first try as well.
//! - More: the try says nothing about the program, and is made again. From then
//!   on, and as long as it goes on trying, this process goes before those of normal
//!   priority where the system lets it (Windows): that is what a quiet PC would
//!   give it.
//! - No try kept the mark, and the PC was never quiet: a failure too, whose words
//!   say so. A mark that nobody measured is not one that was kept, and a line that
//!   says "skipped" is read by nobody.
//!
//! So what a fault of ours takes too long each time fails on a busy PC as well.
//! One that strikes only the first time, or now and then, a busy PC can hide: a
//! quiet one shows it. (`DFV_QUIET_PC=1`: whoever runs the tests says that it is one.)
//!
//! The machines that run the tests for GitHub (`CI` is set there) can't see from the inside what
//! stops them, and are slower: a mark must be missed five times, and counts times
//! what the machine is slower, as P6-S5 had it (`allowed`).
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

/// How long, and how often, a try that the PC spoiled is made again: three times
/// at least, however long one takes.
const PATIENCE: Duration = Duration::from_secs(60);
const TRIES: usize = 100;

/// So often may one be missed on a quiet PC that is no matter of speed alone.
const RACES: usize = 5;

/// A mark is never made longer than this many times (`allowed`).
const MOST: f64 = 3.0;

/// Why a try didn't do it: too slow, unless `raced` made it.
pub struct Miss {
    words: String,
    /// So many on a quiet PC are a failure.
    may: usize,
}

impl From<String> for Miss {
    fn from(words: String) -> Miss {
        Miss { words, may: 1 }
    }
}

/// The try missed the moment it was to look at (the work was over before the
/// cancel, say): no fault by itself, also on a quiet PC. Five times is one.
pub fn raced(words: impl Into<String>) -> Miss {
    missed(RACES, words)
}

/// `may` of these on a quiet PC are a failure.
pub fn missed(may: usize, words: impl Into<String>) -> Miss {
    Miss { words: words.into(), may }
}

/// `run`, which works on `threads` threads, until it answers Ok; a panic when it
/// is too slow, or never got the PC it needs.
pub fn tried<T, M: Into<Miss>>(what: &str, threads: usize, mut run: impl FnMut() -> Result<T, M>) -> T {
    let began = Instant::now();
    let (mut said, mut misses, mut first) = (Vec::new(), 0, None);
    loop {
        let from = look();
        let miss: Miss = match run() {
            Ok(done) => {
                if !said.is_empty() {
                    println!("{what}: kept at try {}, after {said:?}", said.len() + 1);
                }
                return done;
            }
            Err(miss) => miss.into(),
        };
        let others = others_since(from, threads);
        said.push(format!("{} ({others:.1} of {} processors had other work)", miss.words, cpus()));
        misses += usize::from(on_a_runner() || is_quiet(others));
        if misses >= if on_a_runner() { RACES } else { miss.may } {
            panic!("{what}: too slow, on a quiet PC:\n{}", said.join("\n"));
        }
        if said.len() == TRIES || said.len() >= 3 && began.elapsed() > PATIENCE {
            panic!(
                "{what}: not kept in {} tries, and not measured on a quiet PC (to be run again on one):\n{}",
                said.len(),
                said.join("\n")
            );
        }
        first.get_or_insert_with(First::new);
    }
}

/// What `run` measures of its work on `threads` threads has to stay below `mark`
/// (None: there was nothing to measure).
pub fn within(what: &str, mark: Duration, threads: usize, mut run: impl FnMut() -> Option<Duration>) -> Option<Duration> {
    tried(what, threads, || match run() {
        Some(took) if took >= mark && took >= mark.mul_f64(allowed(threads)) => Err(format!("{took:?} instead of {mark:?}")),
        took => Ok(took),
    })
}

/// Whether the wait that began at `began` for something that must come by itself,
/// and that can't be begun anew, is over: it has `most`. Only the time counts in
/// which the PC was quiet; five times `most` is the end in any case.
pub fn over(began: Instant, most: Duration) -> bool {
    watched();
    let waited = began.elapsed();
    if waited <= most || waited > 5 * most {
        return waited > most;
    }
    look();
    quiet_since(began) >= most
}

/// `over`, where the wait is for a thread that gives way to all others (the one that reads
/// ahead). While every processor has work, this program's other tests among it, such a
/// thread has no turn for seconds: with 8 busy threads on 4 processors 2.1 to more than 8 s
/// each time. So only the time counts in which a processor was free; ten times `most` is
/// the end in any case.
pub fn over_for_one_that_gives_way(began: Instant, most: Duration) -> bool {
    watched();
    let waited = began.elapsed();
    if waited <= most || waited > 10 * most {
        return waited > most;
    }
    look();
    let full: Duration = pieces(began, 0).iter().filter(|p| p.1 > cpus() as f64 * 0.9).map(|p| p.0).sum();
    waited.saturating_sub(full) >= most
}

// --- Whether the PC is quiet ---------------------------------------------------

/// A moment: what the system and this process had done until then.
#[derive(Clone, Copy)]
struct Moment {
    at: Instant,
    /// The time of all processors, and what of it they had nothing to do, in any unit.
    all: u64,
    idle: u64,
    /// The processors' time that this process has had, in seconds.
    ours: f64,
}

/// The last quarter of an hour, a moment every 50 ms.
static SEEN: Mutex<VecDeque<Moment>> = Mutex::new(VecDeque::new());
const EVERY: Duration = Duration::from_millis(50);
/// So many moments.
const MOMENTS: usize = 18_000;

/// (The system counts in steps of 10 to 16 ms.)
const SHORTEST: Duration = Duration::from_millis(40);

fn cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

fn on_a_runner() -> bool {
    std::env::var_os("CI").is_some()
}

/// Looks now, and from now on.
fn look() -> Instant {
    watched();
    now_seen()
}

fn now_seen() -> Instant {
    let (all, idle, ours) = system();
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    let at = Instant::now();
    // (All of its room at once: it grew on whatever test was going on, and ended the one that has
    // every request for memory refused. Windows on Arm, 2026-12-25: 32,768 moments, 1,310,720 bytes.)
    if seen.capacity() < MOMENTS {
        let _ = seen.try_reserve_exact(MOMENTS);
    }
    if seen.len() == MOMENTS.min(seen.capacity()) {
        seen.pop_front();
    }
    seen.push_back(Moment { at, all, idle, ours });
    at
}

/// (Where memory is too short for one more thread, only the ends of a try are looked at.)
fn watched() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        now_seen();
        let _ = std::thread::Builder::new().name("tries".into()).stack_size(64 << 10).spawn(|| loop {
            std::thread::sleep(EVERY);
            now_seen();
        });
    });
}

/// The pieces of the time since `from` that were looked at: how long each is, and how many
/// processors had work in it that isn't that of our `threads` threads.
fn pieces(from: Instant, threads: usize) -> Vec<(Duration, f64)> {
    let seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    let begin = seen.partition_point(|m| m.at <= from).saturating_sub(1);
    let mut ends: Vec<Moment> = Vec::new();
    for m in seen.iter().skip(begin) {
        // (A system that answers with what it said before has told nothing: that piece ends later.)
        if ends.last().is_none_or(|last| m.at.saturating_duration_since(last.at) >= SHORTEST && m.all != last.all) {
            ends.push(*m);
        }
    }
    // (A short one at the end belongs to the one before.)
    if let (Some(last), true) = (seen.back(), ends.len() > 1) {
        *ends.last_mut().unwrap() = *last;
    }
    drop(seen);
    let piece = |a: &Moment, b: &Moment| {
        let (all, idle) = (b.all.wrapping_sub(a.all), b.idle.wrapping_sub(a.idle));
        let long = b.at.saturating_duration_since(a.at);
        let busy = if all == 0 { 0.0 } else { cpus() as f64 * (1.0 - (idle as f64 / all as f64).min(1.0)) };
        // (Threads for more than half of the processors: what they really had, or they would
        // hide the others. For fewer the others may well be tests of this process.)
        let own = if threads * 2 > cpus() { (b.ours - a.ours) / long.as_secs_f64() } else { threads as f64 };
        (long, (busy - own).max(0.0))
    };
    ends.windows(2).map(|w| piece(&w[0], &w[1])).collect()
}

/// How many processors others kept busy since `from`, in the worst of its pieces.
fn others_since(from: Instant, threads: usize) -> f64 {
    std::thread::sleep(SHORTEST.saturating_sub(from.elapsed()));
    look();
    // (Until the system has something new to tell.)
    while from.elapsed() < Duration::from_secs(2) && !moved_since(from) {
        std::thread::sleep(EVERY / 5);
        look();
    }
    pieces(from, threads).iter().map(|p| p.1).fold(0.0, f64::max)
}

/// Whether the system's count has gone on since the look at `from`.
fn moved_since(from: Instant) -> bool {
    let seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    let begin = seen.partition_point(|m| m.at <= from).saturating_sub(1);
    seen.get(begin).zip(seen.back()).is_some_and(|(first, last)| first.all != last.all)
}

/// Whether a PC is, where others keep so many busy.
fn is_quiet(others: f64) -> bool {
    others <= cpus() as f64 / 4.0 || std::env::var_os("DFV_QUIET_PC").is_some()
}

/// How much of the time since `began` the PC was quiet; what nobody looked at counts.
fn quiet_since(began: Instant) -> Duration {
    let busy: Duration = pieces(began, 4).iter().filter(|p| !is_quiet(p.1)).map(|p| p.0).sum();
    began.elapsed().saturating_sub(busy)
}

/// What the processors have had to do since the system began: (all their time, idle), and ours.
#[cfg(windows)]
fn system() -> (u64, u64, f64) {
    #[allow(clashing_extern_declarations)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetSystemTimes(idle: *mut [u32; 2], kernel: *mut [u32; 2], user: *mut [u32; 2]) -> i32;
        fn GetProcessTimes(process: isize, made: *mut [u32; 2], ended: *mut [u32; 2], kernel: *mut [u32; 2], user: *mut [u32; 2]) -> i32;
    }
    let mut t = [[0u32; 2]; 7];
    let [idle, kernel, user, made, ended, k, u] = &mut t;
    // SAFETY: live numbers of the size of a FILETIME.
    unsafe {
        GetSystemTimes(idle, kernel, user);
        GetProcessTimes(GetCurrentProcess(), made, ended, k, u);
    }
    let [idle, kernel, user, _, _, k, u] = t.map(|t| u64::from(t[1]) << 32 | u64::from(t[0]));
    (kernel + user, idle, (k + u) as f64 / 1e7) // (The kernel's has the idle time in it.)
}

#[cfg(unix)]
fn system() -> (u64, u64, f64) {
    unsafe extern "C" {
        fn clock() -> std::ffi::c_long;
    }
    let (all, idle) = processors();
    // SAFETY: asks for a number: this process's time, in millionths of a second.
    (all, idle, unsafe { clock() } as f64 / 1e6)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn processors() -> (u64, u64) {
    // user, nice, system, idle, iowait, irq, softirq, steal
    let told = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let line = told.lines().next().unwrap_or_default();
    let n: Vec<u64> = line.split_whitespace().skip(1).take(8).filter_map(|n| n.parse().ok()).collect();
    (n.iter().sum(), n.iter().skip(3).take(2).sum())
}

/// (Of each processor by itself: `host_statistics`, which has the sum, answers a program that isn't
/// Apple's only some times a second, and with its last answer in between. An Intel Mac that nobody
/// used seemed to have three of its four processors busy so, 2026-12-25.)
#[cfg(target_os = "macos")]
fn processors() -> (u64, u64) {
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn mach_host_self() -> u32;
        fn host_processor_info(host: u32, what: i32, processors: *mut u32, told: *mut *mut u32, numbers: *mut u32) -> i32;
        fn vm_deallocate(task: u32, at: usize, bytes: usize) -> i32;
    }
    static HOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let (mut processors, mut told, mut numbers) = (0, std::ptr::null_mut(), 0);
    // SAFETY: PROCESSOR_CPU_LOAD_INFO (2) gives four numbers for each processor (user, system, idle,
    // nice) in memory made for this process, which is given back.
    unsafe {
        if host_processor_info(*HOST.get_or_init(|| mach_host_self()), 2, &mut processors, &mut told, &mut numbers) != 0 || told.is_null() {
            return (0, 0);
        }
        let n = std::slice::from_raw_parts(told, numbers as usize);
        let sums = n.chunks_exact(4).fold((0, 0), |(all, idle), n| (all + n.iter().map(|&n| u64::from(n)).sum::<u64>(), idle + u64::from(n[2])));
        vm_deallocate(mach_task_self_, told as usize, numbers as usize * 4);
        sums
    }
}

// --- Slower machines -------------------------------------------------------------

/// What a mark counts times on this machine for work on `threads` threads: 1 on
/// the PC the marks were made on, and on every one that is busy with others. On a slower
/// PC that is quiet, and on a runner, what it is slower at its best, 3 at most: a
/// fault that only waits takes no longer there, and is to be seen there too.
pub fn allowed(threads: usize) -> f64 {
    let best = |threads| (0..5).map(|_| slower(threads)).fold(MOST, f64::min);
    if on_a_runner() {
        return best(threads);
    }
    let (from, threads) = (look(), threads.min(cpus().div_ceil(2)));
    let times = best(threads);
    if times >= 1.4 && is_quiet(others_since(from, threads)) { times } else { 1.0 }
}

/// How many times slower `threads` threads at once are just now than on the PC
/// the marks were made on (1.0 at least). Measured by work that is always the
/// same and none of ours: bytes looked at one after the other, by all of them, and text taken
/// apart into small blocks of memory, by one (a translated program is much slower
/// at that); the slower of both counts. Each is the shortest of three, so that a
/// stop just then doesn't make the mark longer.
fn slower(threads: usize) -> f64 {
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

// --- Before the others -------------------------------------------------------------

/// While one lives, this process goes before those of normal priority.
struct First;

/// How many live, and what this process had before the first (0: unknown).
static FIRST: Mutex<(usize, u32)> = Mutex::new((0, 0));

impl First {
    fn new() -> First {
        let mut lives = FIRST.lock().unwrap_or_else(|p| p.into_inner());
        if lives.0 == 0 {
            lives.1 = priority(ABOVE_NORMAL_PRIORITY_CLASS);
        }
        lives.0 += 1;
        First
    }
}

impl Drop for First {
    fn drop(&mut self) {
        let mut lives = FIRST.lock().unwrap_or_else(|p| p.into_inner());
        lives.0 -= 1;
        if lives.0 == 0 {
            priority(lives.1);
        }
    }
}

const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x8000;

/// For `creation_flags` of a program that is tried (it doesn't inherit this).
pub fn first() -> u32 {
    let lives = FIRST.lock().unwrap_or_else(|p| p.into_inner()).0;
    if lives > 0 { ABOVE_NORMAL_PRIORITY_CLASS } else { 0 }
}

/// Give this process that priority; which one it had.
#[cfg(windows)]
fn priority(class: u32) -> u32 {
    #[allow(clashing_extern_declarations)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetPriorityClass(process: isize) -> u32;
        fn SetPriorityClass(process: isize, class: u32) -> i32;
    }
    // SAFETY: plain calls. (A class of 0 changes nothing.)
    unsafe {
        let had = GetPriorityClass(GetCurrentProcess());
        SetPriorityClass(GetCurrentProcess(), class);
        had
    }
}

/// (Only the superuser may.)
#[cfg(not(windows))]
fn priority(_: u32) -> u32 {
    0
}

/// What `now` says once it is no more than `most`, or the least it says in some
/// seconds: heaps and pools let go of what they had when they get to it, later
/// on a busy PC. What is never given back is there to the end.
pub fn settled(most: u64, mut now: impl FnMut() -> u64) -> u64 {
    let began = Instant::now();
    let mut least = now();
    while least > most && began.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
        least = least.min(now());
    }
    least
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
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..others {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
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
        done.store(true, Ordering::Relaxed);
        worst.saturating_sub(Duration::from_micros(100 * pieces as u64))
    })
}
