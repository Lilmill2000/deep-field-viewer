//! What Linux and macOS do otherwise than Windows, and the engine's answers
//! (PHASE6_DESIGN 3, `src/sys/`): memory that isn't there is refused, a mapped
//! file may be cut short, a scratch file leaves nothing behind.
//!
//! What must end a process, or changes something for all of it, runs in one of
//! its own: an ignored test of this file that another one starts (`alone`).

#![cfg(unix)]

use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::os::fd::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Barrier;

use dfv_engine::mapped::Mapped;
use dfv_engine::sys::{self, alloc::Alloc};
use dfv_engine::{ErrorKind, Frame};

#[global_allocator]
static ALLOC: Alloc = Alloc;

const MB: usize = 1 << 20;

/// `test` of this file in a process of its own.
fn alone(test: &str) -> Command {
    let mut run = Command::new(std::env::current_exe().unwrap());
    run.args(["--exact", test, "--ignored", "--nocapture", "--test-threads=1"]);
    run
}

fn passes(test: &str) {
    let done = alone(test).output().unwrap();
    assert!(done.status.success(), "{test}: {}\n{}", done.status, String::from_utf8_lossy(&done.stderr));
    print!("{}", String::from_utf8_lossy(&done.stdout));
}

/// The signal that ended `test`, and what it said.
fn ended_by(test: &str) -> (Option<i32>, String) {
    let done = alone(test).output().unwrap();
    (done.status.signal(), String::from_utf8_lossy(&done.stderr).into_owned())
}

/// A folder that goes when the test ends.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("dfv_unix_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, data).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Bytes none of which is 0.
fn bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8 + 1).collect()
}

fn cut(file: &Path, len: usize) {
    File::options().write(true).open(file).unwrap().set_len(len as u64).unwrap();
}

// -- Memory that isn't there -------------------------------------------------------

fn ask(len: usize) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).ok().map(|_| v)
}

/// A block that is promised and not written to yet takes no memory: whoever asks first
/// whether there is room hears of it all the same, or a library's plain request ends the
/// program after a "yes".
#[test]
fn what_is_promised_is_missing_in_the_answer() {
    passes("promised_and_asked");
}

#[test]
#[ignore = "run by what_is_promised_is_missing_in_the_answer"]
fn promised_and_asked() {
    sys::alloc::allow(1 << 30);
    assert!(sys::could_have(700 << 20));
    let zeroed = Layout::from_size_align(700 * MB, 16).unwrap();
    // SAFETY: a plain request, given back below as it was asked for.
    // (A block that nobody looks at isn't asked for at all: `black_box`.)
    let p = std::hint::black_box(unsafe { alloc_zeroed(zeroed) });
    assert!(!p.is_null());
    assert!(!sys::could_have(700 << 20) && std::hint::black_box(ask(700 * MB)).is_none() && sys::could_have(200 << 20));
    // SAFETY: the block's own bytes. Written to, it isn't counted twice.
    unsafe { p.write_bytes(1, 600 * MB) };
    std::hint::black_box(p);
    assert!(sys::could_have(200 << 20) && !sys::could_have(700 << 20));
    // SAFETY: as it was asked for.
    unsafe { dealloc(p, zeroed) };
    assert!(sys::could_have(700 << 20));
}

#[test]
fn a_program_told_it_may_have_1_gb() {
    passes("told_1_gb");
}

#[test]
#[ignore = "run by a_program_told_it_may_have_1_gb"]
fn told_1_gb() {
    let before = sys::alloc::held();
    sys::alloc::allow(1 << 30);
    let mut got: Vec<_> = (0..10).map(|_| ask(300 * MB)).collect();
    let given: Vec<bool> = got.iter().map(Option::is_some).collect();
    assert_eq!(given, [true, true, true, false, false, false, false, false, false, false]);
    // The engine's own answer to it.
    assert_eq!(Frame::new(10_000, 10_000).err().unwrap().kind, ErrorKind::Memory);
    // Small requests go on, and freed memory counts again.
    let small: Vec<_> = (0..100).map(|_| ask(MB / 2)).collect();
    assert!(small.iter().all(Option::is_some));
    got[1] = None;
    got[4] = ask(300 * MB);
    assert!(got[4].is_some() && ask(300 * MB).is_none());
    drop(Frame::new(10_000, 3_000).unwrap());
    // A block that can't grow stays as it was; one that shrinks makes room.
    let mut v = got[0].take().unwrap();
    v.extend_from_slice(&bytes(5 * MB));
    assert!(v.try_reserve_exact(600 * MB).is_err());
    assert!(v == bytes(5 * MB) && v.capacity() == 300 * MB);
    v.shrink_to_fit();
    assert!(v == bytes(5 * MB));
    assert!(v.try_reserve_exact(400 * MB).is_ok(), "600 + 405 MB fit");
    assert!(v == bytes(5 * MB));
    drop((v, got, small));
    assert_eq!(sys::alloc::held(), before);

    // Eight threads at once: never more than there is, and never less.
    for _ in 0..200 {
        let start = Barrier::new(8);
        let hold = Barrier::new(8);
        let one = || {
            start.wait();
            let v = ask(300 * MB);
            hold.wait();
            v.is_some() as usize
        };
        let given: usize = std::thread::scope(|s| {
            let all: Vec<_> = (0..8).map(|_| s.spawn(one)).collect();
            all.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(given, 3);
    }
    assert_eq!(sys::alloc::held(), before);
}

/// `mb` of memory the allocator doesn't count, written to: blocks of half a
/// MB, or a C library's.
fn other_memory(mb: usize, c: bool) -> Vec<Vec<u8>> {
    if !c {
        return (0..2 * mb).map(|_| vec![1; MB / 2]).collect();
    }
    for _ in 0..mb / 100 {
        // SAFETY: a new block, written inside its length and never freed.
        unsafe {
            let p = libc::malloc(100 * MB);
            assert!(!p.is_null());
            libc::memset(p, 1, 100 * MB);
            std::hint::black_box(p);
        }
    }
    Vec::new()
}

/// Ten requests of 300 MB beside `mb` of other memory: how many are given.
/// Those are written only when all have been asked for, and then have to fit.
fn promised_beside(mb: usize, c: bool) -> usize {
    let other = other_memory(mb, c);
    let mut got: Vec<Vec<u8>> = (0..10).filter_map(|_| ask(300 * MB)).collect();
    let n = got.len();
    for (i, v) in got.iter_mut().enumerate() {
        v.resize(300 * MB, i as u8 + 1);
        assert!(ask(300 * MB).is_none(), "{mb} MB beside {n} blocks, {} of them written", i + 1);
    }
    assert!(got.iter().enumerate().all(|(i, v)| v.iter().all(|&b| b as usize == i + 1)));
    // What comes back can be had again, written to or not.
    got.pop();
    got.extend(ask(300 * MB));
    assert!(got.len() == n && ask(300 * MB).is_none());
    drop((got, other));
    println!("{mb} MB{} beside them: {n} blocks of 300 MB", if c { " of C's" } else { "" });
    n
}

#[test]
fn what_else_the_program_holds_is_not_taken_for_room() {
    for (test, blocks) in [("beside_0", 3), ("beside_200", 2), ("beside_400", 2), ("beside_400_of_c", 2)] {
        let done = alone(test).output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        assert!(done.status.success(), "{test}: {}\n{said}{}", done.status, String::from_utf8_lossy(&done.stderr));
        assert!(said.contains(&format!("{blocks} blocks of 300 MB")), "{test}: {said}");
    }
}

/// Told it may have 1 GB, unless it is run in a control group of that size:
/// `systemd-run --user --scope -p MemoryMax=1G -p MemorySwapMax=0 <this
/// program> --exact --ignored --nocapture beside_200` (and the others).
fn beside(mb: usize, c: bool) {
    if sys::memory().unwrap() > 1 << 30 {
        sys::alloc::allow(1 << 30);
    }
    promised_beside(mb, c);
    // (With a little for the program itself.)
    assert!(sys::peak().unwrap() <= (1 << 30) + 16 * MB as u64);
}

#[test]
#[ignore = "run by what_else_the_program_holds_is_not_taken_for_room"]
fn beside_0() {
    beside(0, false);
}

#[test]
#[ignore = "run by what_else_the_program_holds_is_not_taken_for_room"]
fn beside_200() {
    beside(200, false);
}

#[test]
#[ignore = "run by what_else_the_program_holds_is_not_taken_for_room"]
fn beside_400() {
    beside(400, false);
}

#[test]
#[ignore = "run by what_else_the_program_holds_is_not_taken_for_room"]
fn beside_400_of_c() {
    beside(400, true);
}

/// Linux' allocator keeps what threads free in blocks of up to 32 MB: in 1 GB
/// there is still room for a block of 500 MB then.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn memory_freed_in_smaller_blocks_counts_again() {
    passes("freed_by_threads");
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
#[ignore = "run by memory_freed_in_smaller_blocks_counts_again"]
fn freed_by_threads() {
    let first = sys::memory().unwrap();
    if first > 1 << 30 {
        sys::alloc::allow(1 << 30);
    }
    beside_freed_blocks(|| {
        let kept = own_memory();
        let one = ask(500 * MB).map(|mut v| v.resize(500 * MB, 1));
        println!("all freed, {kept} MB kept; then 500 MB: {}", if one.is_some() { "given" } else { "refused" });
        assert!(one.is_some());
    });
    assert!(sys::peak().unwrap() <= (1 << 30) + 16 * MB as u64);
}

/// The viewer opens one picture after another: where little is left (here
/// `DFV_SIM_RAM_MB` says so), what the last ones took goes back before the
/// next one's plan is made.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn an_open_plans_with_what_was_freed_before() {
    for (mb, goes_back) in [("1500", true), ("16000", false)] {
        let done = alone("plans_an_open").env("DFV_SIM_RAM_MB", mb).output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        assert!(done.status.success(), "{}\n{said}{}", done.status, String::from_utf8_lossy(&done.stderr));
        println!("{said}");
        assert!(said.contains(if goes_back { "given back" } else { "left alone" }), "{mb} MB: {said}");
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
#[ignore = "run by an_open_plans_with_what_was_freed_before"]
fn plans_an_open() {
    beside_freed_blocks(|| {
        let before = own_memory();
        let (ram, now) = (dfv_engine::budget::ram_for_an_open() >> 20, own_memory());
        println!("{before} MB kept, {now} after the question: {ram} MB for an open");
        assert!(before > 300, "the allocator kept nothing: this test no longer tries what it is for");
        println!("{}", if now < 50 { "given back" } else { "left alone" });
    });
}

/// This process' own memory, in MB.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn own_memory() -> usize {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("RssAnon:")).unwrap();
    line.trim().trim_end_matches(" kB").parse::<usize>().unwrap() >> 10
}

/// Runs `then` while the allocator still keeps what 16 threads have freed.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn beside_freed_blocks(then: impl FnOnce()) {
    let (freed, end) = (Barrier::new(17), Barrier::new(17));
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| {
                // (The first ones teach it to keep blocks of this size.)
                for size in [30, 24, 20, 28] {
                    drop(std::hint::black_box(vec![1u8; size * MB]));
                }
                let (a, b, c) = (vec![1u8; 20 * MB], vec![1u8; 24 * MB], vec![1u8; 1000]);
                std::hint::black_box((&a, &b, &c));
                drop((a, b));
                freed.wait();
                end.wait();
                drop(c);
            });
        }
        freed.wait();
        // (Whatever it finds: the threads wait for the end.)
        let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(then));
        end.wait();
        went.unwrap();
    });
}

/// The same as `told_1_gb` without being told, in a container that is written
/// full (started like `beside`).
#[test]
#[ignore = "needs a control group of 1 GB"]
fn in_a_container_of_1_gb() {
    let ram = sys::memory().unwrap();
    println!("{} MB of memory can be had", ram / MB as u64);
    assert!(ram > 900 << 20 && ram <= 1 << 30, "{ram}");
    for _ in 0..3 {
        let mut got: Vec<Vec<u8>> = Vec::new();
        for i in 0..10 {
            let Some(mut v) = ask(300 * MB) else { break };
            v.resize(300 * MB, i + 1);
            got.push(v);
        }
        println!("{} blocks of 300 MB, then {} MB", got.len(), sys::memory().unwrap() / MB as u64);
        assert_eq!(got.len(), 3);
        assert!(got.iter().enumerate().all(|(i, v)| v.iter().all(|&b| b as usize == i + 1)));
    }
}

#[test]
fn a_healthy_system_refuses_nothing_the_planner_allows() {
    let free = sys::memory().expect("the system says how much memory it has");
    println!("{} MB of memory can be had", free / MB as u64);
    assert!(free > 64 << 20 && free < 64 << 40, "{free}");
    // (Asked for, never written to: it costs nothing.)
    assert!(ask((free as f64 * 0.6) as usize).is_some());
    assert!(ask(free as usize * 2).is_none());
}

#[test]
fn blocks_of_every_size_and_alignment() {
    passes("blocks");
}

#[test]
#[ignore = "run by blocks_of_every_size_and_alignment"]
fn blocks() {
    /// A block of `size` bytes, each set by its place and `size`.
    fn fill(p: *mut u8, size: usize, seed: usize) {
        for i in (0..size).step_by(511).chain(size.checked_sub(1)) {
            unsafe { *p.add(i) = (i / 511 + seed) as u8 };
        }
    }
    fn holds(p: *const u8, size: usize, seed: usize) -> bool {
        (0..size).step_by(511).all(|i| unsafe { *p.add(i) } == (i / 511 + seed) as u8)
    }
    let before = sys::alloc::held();
    let work = |t: usize| {
        // Around the size counted from; the first thread also the one checked from.
        let mut sizes = vec![1, 40, 5000, MB / 3, MB - 1, MB, MB + 1, 3 * MB, 2 * MB + 17];
        if t == 0 {
            // And the one from which an Apple chip's come straight from the system.
            sizes.extend([8 * MB - 1, 8 * MB, 8 * MB + 1, 20 * MB, 64 * MB - 1, 64 * MB, 130 * MB]);
        }
        for align in [1, 8, 16, 32, 64, 4096, 16384, 65536] {
            for (i, &size) in sizes.iter().enumerate() {
                let next = sizes[(i * 5 + t) % sizes.len()];
                let layout = Layout::from_size_align(size, align).unwrap();
                // SAFETY: each block is used with its own layout and freed once.
                unsafe {
                    let p = alloc_zeroed(layout);
                    assert!(!p.is_null() && p as usize % align == 0);
                    assert!((0..size).step_by(97).all(|i| *p.add(i) == 0), "{size} bytes not zero");
                    dealloc(p, layout);
                    let p = alloc(layout);
                    assert!(!p.is_null() && p as usize % align == 0);
                    fill(p, size, t);
                    let q = realloc(p, layout, next);
                    assert!(!q.is_null() && q as usize % align == 0);
                    // (The last byte of all may stand between two marks.)
                    assert!(holds(q, size.min(next).saturating_sub(1).max(1), t), "{size} to {next} bytes, alignment {align}");
                    dealloc(q, Layout::from_size_align(next, align).unwrap());
                }
            }
        }
    };
    std::thread::scope(|s| {
        for t in 0..6 {
            s.spawn(move || work(t));
        }
    });
    assert_eq!(sys::alloc::held(), before);
}

/// Blocks made shorter and longer again: where they are, and with something
/// right behind them, so that they have to move.
#[test]
fn blocks_that_grow_and_shrink() {
    passes("grows_and_shrinks");
}

#[test]
#[ignore = "run by blocks_that_grow_and_shrink"]
fn grows_and_shrinks() {
    let before = sys::alloc::held();
    let is = |size: usize| Layout::from_size_align(size * MB, 16).unwrap();
    let fill = |p: *mut u8, from: usize, to: usize| (from * MB..to * MB).step_by(4096).for_each(|i| unsafe { *p.add(i) = (i >> 12) as u8 });
    let holds = |p: *mut u8, to: usize| (0..to * MB).step_by(4096).all(|i| unsafe { *p.add(i) } == (i >> 12) as u8);
    // SAFETY: blocks used inside their size, with their own layout, freed once;
    // pages of our own put where nothing is.
    unsafe {
        let p = alloc(is(20));
        fill(p, 0, 20);
        let q = realloc(p, is(20), 10 * MB);
        assert!(holds(q, 10) && sys::alloc::held() == before + 10 * MB);
        let r = realloc(q, is(10), 20 * MB);
        assert!(holds(r, 10) && sys::alloc::held() == before + 20 * MB);
        // (There is room where it was cut.)
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        assert!(p == q && q == r);
        fill(r, 10, 20);
        let behind = libc::mmap(r.add(20 * MB).cast(), MB, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0);
        assert!(behind != libc::MAP_FAILED);
        behind.write_bytes(7, MB);
        let s = realloc(r, is(20), 40 * MB);
        println!("behind it: {}, moved: {}", behind == r.add(20 * MB).cast(), s != r);
        assert!(holds(s, 20) && sys::alloc::held() == before + 40 * MB);
        fill(s, 20, 40);
        assert!(holds(s, 40) && (0..MB).all(|i| *behind.cast::<u8>().add(i) == 7));
        libc::munmap(behind, MB);
        dealloc(s, is(40));
    }
    assert_eq!(sys::alloc::held(), before);
}

/// While one thread gives a big block back, there is still room for what
/// another asks for.
#[test]
fn nothing_is_refused_while_a_block_goes_back() {
    passes("asks_while_a_block_goes_back");
}

#[test]
#[ignore = "run by nothing_is_refused_while_a_block_goes_back"]
fn asks_while_a_block_goes_back() {
    sys::alloc::allow(1 << 30);
    let over = std::sync::atomic::AtomicBool::new(false);
    let (asked, refused) = std::thread::scope(|s| {
        let asks = s.spawn(|| {
            let (mut asked, mut refused) = (0, 0);
            while !over.load(std::sync::atomic::Ordering::Relaxed) {
                asked += 1;
                refused += ask(100 * MB).is_none() as usize;
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            (asked, refused)
        });
        for round in 0..12 {
            let mut v = vec![1u8; 500 * MB];
            if round % 2 == 0 {
                v.truncate(20 * MB);
                v.shrink_to_fit();
            }
            drop(std::hint::black_box(v));
        }
        over.store(true, std::sync::atomic::Ordering::Relaxed);
        asks.join().unwrap()
    });
    println!("{asked} asked, {refused} refused");
    assert!(asked > 20 && refused == 0, "{refused} of {asked} refused");
}

/// Free memory that each processor keeps for itself, since Linux 6.7 quite a
/// lot (1.6 GB of 16 seen). The system counts it neither as free nor as used,
/// so `memory` is too low by it.
fn kept_by_processors() -> i64 {
    let text = if cfg!(target_os = "linux") { std::fs::read_to_string("/proc/zoneinfo").unwrap() } else { String::new() };
    let pages = |line: &str| line.trim().strip_prefix("count:").map(|n| n.trim().parse::<i64>().unwrap());
    text.lines().filter_map(pages).sum::<i64>() * sys::page() as i64
}

/// The room that is left follows what this program takes, however often it
/// is asked: a Mac repeats its last answer for a while.
#[test]
#[ignore = "run by itself by ci/run_tests.py: the tests beside it take memory too"]
fn what_is_left_is_not_an_old_answer() {
    // Other programs take and give as well: one round of these has to be
    // undisturbed. An old answer is 300 MB out in all.
    let out = (0..20).map(|_| {
        let mut kept = vec![];
        let mut left = |times: usize| {
            let left = (0..times).map(|_| sys::memory().unwrap()).last().unwrap() as i64;
            kept.push(kept_by_processors() >> 20);
            left + (kept.last().unwrap() << 20)
        };
        let first = left(20);
        let v = std::hint::black_box(vec![1u8; 300 * MB]);
        let beside = left(1);
        drop(v);
        let after = left(1);
        println!("{} MB left, {} beside 300 more, {} after them; {kept:?} of it kept by the processors", first >> 20, beside >> 20, after >> 20);
        (first - beside - 300 * MB as i64).abs().max((after - first).abs()) >> 20
    });
    let best = out.min().unwrap();
    assert!(best < 60, "{best} MB out at best");
}

/// What the system says this program holds: a Mac's own count, which rises
/// and falls with it.
#[cfg(target_os = "macos")]
fn footprint() -> usize {
    // SAFETY: the structure this flavour fills in.
    unsafe {
        let mut now: libc::rusage_info_v2 = std::mem::zeroed();
        assert_eq!(libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, &mut now as *mut _ as *mut libc::rusage_info_t), 0);
        now.ri_phys_footprint as usize
    }
}

/// The allocator of Macs with an Apple chip keeps what was freed: big blocks
/// don't come from it.
#[cfg(target_os = "macos")]
#[test]
fn freed_blocks_go_back_to_the_system() {
    passes("three_blocks_come_and_go");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "run by freed_blocks_go_back_to_the_system"]
fn three_blocks_come_and_go() {
    let first = footprint();
    for size in [20 * MB, 300 * MB] {
        let blocks: Vec<Vec<u8>> = (1..4).map(|i| vec![i; size]).collect();
        let full = footprint();
        drop(std::hint::black_box(blocks));
        let after = footprint();
        println!("three blocks of {} MB: {} MB, freed {} MB", size / MB, (full - first) / MB, after.saturating_sub(first) / MB);
        assert!(full - first >= 3 * size - MB && after <= first + MB, "{first} {full} {after}");
    }
}

// -- Files that change while they are mapped ---------------------------------------

#[test]
fn a_mapped_file_cut_short_reads_as_zeros() {
    let dir = Folder::new("cut");
    let page = sys::page();
    let data = bytes(8 * MB + 100);
    let path = dir.file("a.tif", &data);
    let other = Mapped::open(&dir.file("b.tif", &data), 1 << 30, "TIFF").unwrap();
    let m = Mapped::open(&path, 1 << 30, "TIFF").unwrap();
    assert!(m.is_mapped() && m[..] == data[..]);
    cut(&path, 3 * page + 100);
    assert!(!sys::broken(m.as_ptr()), "nobody has looked yet");
    // From several threads at once, in different places.
    std::thread::scope(|s| {
        for t in 0..8 {
            let m = &m;
            s.spawn(move || assert!(m[(4 * page + t * MB)..].iter().all(|&b| b == 0)));
        }
    });
    assert!(m[..3 * page + 100] == data[..3 * page + 100]);
    assert!(sys::broken(m.as_ptr()) && sys::broken(m[MB..].as_ptr()));
    m.release(0, m.len());
    assert!(m[4 * page..].iter().all(|&b| b == 0));
    assert!(!sys::broken(other.as_ptr()) && other[..] == data[..]);
    // The file as it is now: too small to be mapped.
    let again = Mapped::open(&path, 1 << 30, "TIFF").unwrap();
    assert!(!again.is_mapped() && again[..] == data[..3 * page + 100]);
    // A picture shown straight from its file.
    let view = Mapped::open_view(&dir.file("c.tif", &data)).unwrap();
    assert!(view.is_mapped() && view[..] == data[..]);
}

/// Read a byte of a file of ours that was cut short under a mapping `sys`
/// doesn't know. The address read is in `AT` before.
fn fault_outside() {
    let dir = Folder::new("outside");
    let path = dir.file("a.bin", &bytes(MB));
    let file = File::open(&path).unwrap();
    // SAFETY: a mapping of our own, read inside its length.
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), MB, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0);
        assert!(p != libc::MAP_FAILED);
        cut(&path, 0);
        drop(dir);
        let at = p as usize + MB / 2;
        AT.store(at, std::sync::atomic::Ordering::SeqCst);
        println!("read {}", std::ptr::read_volatile(at as *const u8));
    }
}

static AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The handler in place, and busy with a mapping of its own.
fn guarded() {
    sys::guard();
    let dir = Folder::new("guarded");
    let path = dir.file("a.bin", &bytes(2 * MB));
    let m = Mapped::open(&path, 1 << 30, "TIFF").unwrap();
    cut(&path, 0);
    assert_eq!(m[MB], 0);
}

#[test]
fn other_faults_end_the_process_as_before() {
    assert_eq!(ended_by("plain_fault_outside").0, Some(libc::SIGBUS), "without the guard");
    assert_eq!(ended_by("guarded_fault_outside").0, Some(libc::SIGBUS), "with it");
    assert_eq!(ended_by("guarded_kill").0, Some(libc::SIGBUS), "a signal another program sends");
    let written = if cfg!(target_os = "macos") { libc::SIGBUS } else { libc::SIGSEGV };
    assert_eq!(ended_by("writes_to_a_mapped_file").0, Some(written), "our mistake, in a mapping of ours");
    let (signal, said) = ended_by("guarded_full_stack");
    assert_eq!(signal, Some(libc::SIGABRT));
    assert!(said.contains("has overflowed its stack"), "Rust's own report: {said}");
    passes("handler_before_ours");
}

#[test]
#[ignore = "run by other_faults_end_the_process_as_before"]
fn plain_fault_outside() {
    fault_outside();
}

#[test]
#[ignore = "run by other_faults_end_the_process_as_before"]
fn guarded_fault_outside() {
    guarded();
    fault_outside();
}

#[test]
#[ignore = "run by other_faults_end_the_process_as_before"]
fn guarded_kill() {
    // (Rust's own handler, there before ours, would let the first one pass.)
    // SAFETY: the system's own answer to a signal, and that signal to this process.
    unsafe { libc::signal(libc::SIGBUS, libc::SIG_DFL) };
    guarded();
    // (macOS doesn't tell it from a fault: the first may only put back the
    // system's own answer, for the fault to come again.)
    for _ in 0..2 {
        unsafe { libc::kill(libc::getpid(), libc::SIGBUS) };
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[test]
#[ignore = "run by other_faults_end_the_process_as_before"]
fn writes_to_a_mapped_file() {
    let dir = Folder::new("written");
    let m = Mapped::open(&dir.file("a.bin", &bytes(2 * MB)), 1 << 30, "TIFF").unwrap();
    assert!(m.is_mapped());
    drop(dir);
    // SAFETY: none: what a mistake would do, and it must not go unseen.
    unsafe { std::ptr::write_volatile(m[MB..].as_ptr() as *mut u8, 1) };
}

#[test]
#[ignore = "run by other_faults_end_the_process_as_before"]
#[allow(unconditional_recursion)]
fn guarded_full_stack() {
    fn deep(n: u64) -> u64 {
        std::hint::black_box([n; 64])[(n % 64) as usize] + deep(std::hint::black_box(n + 1))
    }
    guarded();
    println!("{}", deep(0));
}

#[test]
#[ignore = "run by other_faults_end_the_process_as_before"]
fn handler_before_ours() {
    extern "C" fn before(_: libc::c_int, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
        // SAFETY: the system's description of the fault; `_exit` may be called here.
        unsafe {
            let right = (*info).si_addr() as usize == AT.load(std::sync::atomic::Ordering::SeqCst) && !context.is_null();
            libc::_exit(if right { 0 } else { 9 });
        }
    }
    // SAFETY: a handler of the form SA_SIGINFO asks for.
    unsafe {
        let mut ours: libc::sigaction = std::mem::zeroed();
        ours.sa_sigaction = before as *const () as usize;
        ours.sa_flags = libc::SA_SIGINFO;
        assert_eq!(libc::sigaction(libc::SIGBUS, &ours, std::ptr::null_mut()), 0);
    }
    guarded();
    fault_outside();
    panic!("the handler that was there wasn't called");
}

// -- Pages and scratch files -------------------------------------------------------

#[test]
fn the_page_size_is_the_systems() {
    let said = Command::new("getconf").arg("PAGESIZE").output().unwrap();
    let said: usize = String::from_utf8(said.stdout).unwrap().trim().parse().unwrap();
    println!("a page is {said} bytes");
    assert_eq!(sys::page(), said);
}

/// Files of process `pid` that a folder still lists.
fn left(pid: u32) -> Vec<PathBuf> {
    let mark = format!("dfv-reduced-{pid}-");
    [Path::new("/var/tmp"), &std::env::temp_dir()]
        .iter()
        .flat_map(|dir| fs::read_dir(dir).unwrap())
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().contains(&mark))
        .collect()
}

#[test]
fn a_scratch_file_holds_its_bytes_and_leaves_nothing() {
    let len = 5 * MB + 12_345;
    let p = sys::scratch(len, None).unwrap();
    // SAFETY: `len` bytes that are ours until `unmap`.
    unsafe {
        let all = std::slice::from_raw_parts_mut(p, len);
        assert!(all.iter().all(|&b| b == 0));
        all.copy_from_slice(&bytes(len));
        sys::drop_pages(p, 5 * MB);
        assert!(*std::slice::from_raw_parts(p, len) == bytes(len)[..]);
        assert_eq!(left(std::process::id()), Vec::<PathBuf>::new(), "while it is used");
        assert!(!sys::broken(p));
        sys::unmap(p, len);
    }
    assert_eq!(left(std::process::id()), Vec::<PathBuf>::new());
    assert!(sys::scratch(1 << 50, None).is_err(), "no disk holds a petabyte");
}

#[test]
fn a_killed_process_leaves_no_scratch_file() {
    let mut child = alone("holds_a_scratch_file").stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|l| l.unwrap().contains("scratch file written")));
    assert_eq!(left(child.id()), Vec::<PathBuf>::new(), "while it is used");
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    assert_eq!(left(child.id()), Vec::<PathBuf>::new());
}

#[test]
#[ignore = "run by a_killed_process_leaves_no_scratch_file"]
fn holds_a_scratch_file() {
    let len = 32 * MB;
    let p = sys::scratch(len, None).unwrap();
    // SAFETY: `len` bytes that are ours.
    unsafe { std::ptr::write_bytes(p, 7, len) };
    println!("\nscratch file written");
    std::thread::sleep(std::time::Duration::from_secs(60));
}

/// Pages of files this process has in its memory now, in bytes.
#[cfg(target_os = "linux")]
fn file_pages() -> usize {
    let said = fs::read_to_string("/proc/self/statm").unwrap();
    said.split(' ').nth(2).unwrap().parse::<usize>().unwrap() * sys::page()
}

#[cfg(target_os = "linux")]
#[test]
fn pages_let_go_leave_the_process() {
    let dir = Folder::new("go");
    let data = bytes(96 * MB);
    let m = Mapped::open(&dir.file("a.tif", &data), 1 << 30, "TIFF").unwrap();
    assert!(m[..] == data[..]);
    let full = file_pages();
    m.release(0, m.len());
    let empty = file_pages();
    assert!(full > empty + 64 * MB, "{full} bytes before, {empty} after");
    assert!(m[..] == data[..]);
}

#[test]
fn reading_and_counting() {
    let dir = Folder::new("read");
    let file = File::open(dir.file("a.bin", &bytes(1000))).unwrap();
    let mut buf = [0u8; 64];
    assert_eq!((sys::read_at(&file, &mut buf, 990).unwrap(), buf[0]), (10, bytes(1000)[990]));
    assert_eq!(sys::read_at(&file, &mut buf, 1000).unwrap(), 0);
    assert_eq!(sys::read_at(&file, &mut buf, 5000).unwrap(), 0);
    let before = sys::cpu().unwrap();
    let v = std::hint::black_box(bytes(40 * MB));
    assert!(sys::cpu().unwrap() > before);
    assert!(sys::peak().unwrap() >= v.len() as u64);
}

/// What the allocator costs (`cargo test ... -- --ignored --nocapture what_it_costs`).
#[test]
#[ignore = "prints times"]
fn what_it_costs() {
    let time = |what: &str, n: u32, f: &mut dyn FnMut()| {
        let best = (0..9)
            .map(|_| {
                let t = std::time::Instant::now();
                (0..n).for_each(|_| f());
                t.elapsed().as_secs_f64() / n as f64
            })
            .fold(f64::MAX, f64::min);
        println!("{what}: {:.1} ns", best * 1e9);
    };
    use std::alloc::{GlobalAlloc, System};
    for size in [64, 4096, 2 * MB, 100 * MB] {
        let layout = Layout::from_size_align(size, 8).unwrap();
        let n = if size < MB { 1_000_000 } else { 2_000 };
        // SAFETY: a block freed as it was got.
        time(&format!("{size} bytes, the system's"), n, &mut || unsafe {
            System.dealloc(std::hint::black_box(System.alloc(layout)), layout)
        });
        time(&format!("{size} bytes, ours"), n, &mut || unsafe {
            Alloc.dealloc(std::hint::black_box(Alloc.alloc(layout)), layout)
        });
    }
    time("what memory is left", 2_000, &mut || {
        std::hint::black_box(sys::memory());
    });
    // Near the limit it is asked how much of the blocks was written to.
    sys::alloc::allow(1 << 30);
    let half: Vec<_> = (0..2).map(|_| vec![1u8; 300 * MB]).collect();
    time("300 MB beside 600 MB written, of 1 GB", 100, &mut || assert!(ask(300 * MB).is_some()));
    time("500 MB beside them, refused", 100, &mut || assert!(ask(500 * MB).is_none()));
    drop(half);
}
