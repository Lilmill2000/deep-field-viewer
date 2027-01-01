//! P6-F10 review: a camera RAW developed beside other work. flashraw asks for
//! its memory in a way that ends the program when there is none, and works on
//! every thread of the pool. So: with too little memory a RAW is refused,
//! never the end of the program, alone or with a second one at the same time;
//! two that don't fit side by side come one after the other; and a drawing
//! meanwhile never waits for the development.
//!
//! What may end the program runs in children: this test's own program, held
//! to so much memory by a job, on a pool of 32 threads, as each of them
//! wants some. On Windows only: a limit on addresses, which Linux has, refuses
//! small blocks too, and no real Linux does. In control groups of 100 to 800 MB
//! a CR2 and a RAF were refused in words or came (WSL, 2026-12-22, by hand).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dfv_engine::{raw, work, Budget, Error, ErrorKind, Store};

#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;
#[path = "common/raws.rs"]
mod raws;
#[path = "common/tries.rs"]
mod tries;

/// As `dfv_app` has it: a RAW's memory is held for it, and `Alloc` hands it out (`sys::kept`).
/// (Linux: job_linux.rs has one.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

/// The child's files, one a line, after the MB it may have.
const CHILD: &str = "DFV_TEST_RAW_CHILD";
/// The child's answer for a refusal in words.
const REFUSED: i32 = 3;

const PLENTY: Budget = Budget { ram: 16 << 30, workers: 16 };

/// One test at a time: they measure time, and fill the processor.
static ALONE: Mutex<()> = Mutex::new(());

fn load(path: &Path) -> Result<(), Error> {
    let store = Store::open(path, PLENTY)?;
    let frame = store.frame()?;
    let outcome = store.load(&frame)?;
    assert_eq!((outcome.how.as_str(), &outcome.warning), (raw::HOW, &None), "{path:?}");
    Ok(())
}

/// Not a test of its own: loads its files, all at once.
#[test]
fn child() {
    let Ok(told) = std::env::var(CHILD) else { return };
    let mut told = told.lines();
    let mb: u64 = told.next().unwrap().parse().unwrap();
    let job = job::Job::of_this_process();
    job.set(Some(mb << 20));
    let ends: Vec<Result<(), Error>> = std::thread::scope(|s| {
        let loads: Vec<_> = told.map(|f| s.spawn(move || load(Path::new(f)))).collect();
        loads.into_iter().map(|l| l.join().expect("a panic")).collect()
    });
    let refused = |e: &Error| e.kind == ErrorKind::Memory;
    assert!(ends.iter().all(|r| r.as_ref().err().is_none_or(refused)), "{ends:?}");
    std::process::exit(if ends.iter().all(|r| r.is_ok()) { 0 } else { REFUSED });
}

/// Whether `files` all came in `mb` MB; a panic if anything but a refusal in
/// words kept one from it.
fn comes_in(files: &[&Path], mb: u64) -> bool {
    let told = files.iter().fold(mb.to_string(), |t, f| t + "\n" + f.to_str().unwrap());
    let out = job::felt(&mut Command::new(std::env::current_exe().unwrap()))
        .args(["child", "--exact", "--nocapture"])
        .env(CHILD, told)
        .env("DFV_POOL_THREADS", "32")
        .env_remove("DFV_RAW")
        .output()
        .unwrap();
    match out.status.code() {
        Some(0) => true,
        Some(REFUSED) => false,
        other => panic!("{files:?} in {mb} MB ended with {other:x?}: {}", String::from_utf8_lossy(&out.stderr)),
    }
}

/// The MB from which `files` come at once, in steps of `step`: from below
/// what the first of them needs, until they came five times running.
fn least(files: &[&Path], step: u64) -> u64 {
    let (mut mb, mut came) = (40, 0);
    while !comes_in(files, mb) {
        mb += 40;
        assert!(mb < 2000, "{files:?} never came");
    }
    // Every step from well below to well above.
    let (mut first, mut at) = (0, mb.saturating_sub(120).max(20));
    while came < 5 || at < mb + 40 {
        if comes_in(files, at) {
            came += 1;
            if came == 1 {
                first = at;
            }
        } else {
            came = 0;
        }
        at += step;
    }
    first
}

/// The files here that a test asks for, and one made up, `high` rows of 4,800.
fn files(names: &[&str], high: u32) -> (Vec<PathBuf>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("dfv_raw_beside_{}_{}", std::process::id(), names.len()));
    std::fs::create_dir_all(&dir).unwrap();
    let made = dir.join("made.dng");
    std::fs::write(&made, raws::dng(4800, high, 1, false)).unwrap();
    (names.iter().filter_map(|n| raws::sample(n)).chain([made]).collect(), dir)
}

#[test]
#[cfg_attr(not(windows), ignore = "no limit there is like a full PC")]
fn too_little_memory_never_ends_the_program() {
    let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
    let (files, dir) = files(&["photo.CR2", "google_pixel_7_pro.dng", "fujifilm_x_t4.raf", "canon_eos_5d_mark_iii_sraw.cr2"], 3200);
    for f in &files {
        eprintln!("{f:?} comes from {} MB", least(&[f], 5));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[cfg_attr(not(windows), ignore = "no limit there is like a full PC")]
fn two_at_once_that_do_not_fit_come_one_after_the_other() {
    let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
    let (files, dir) = files(&["photo.CR2", "canon_eos_2000d.cr2"], 3200);
    // (Without the cameras' files the made one, twice.)
    let (a, b) = (&files[0], files.get(1).unwrap_or(&files[0]));
    let (one, other, both) = (least(&[a], 20), least(&[b], 20), least(&[a, b], 10));
    eprintln!("{a:?} comes from {one} MB, {b:?} from {other}, both from {both}");
    // Beside the greater need there are only the other's frame and its header.
    assert!(both < one + other - 60, "{both}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A drawing as the window does it: 64 pieces of 0.1 ms, spread as the
/// threads allow. How many threads drew, and how long it took.
fn a_drawing() -> (usize, Duration) {
    let threads = Mutex::new(HashSet::new());
    let start = Instant::now();
    work::spread(64, 3, |_| {
        threads.lock().unwrap().insert(std::thread::current().id());
        tries::work(1);
    });
    let took = start.elapsed();
    (threads.into_inner().unwrap().len(), took)
}

/// Drawings while `f` is developed, one after the other: what was wrong.
fn drawings_meanwhile(f: &Path) -> Result<(), String> {
    // On a runner a full pool alone holds a thread up, whatever it does (Linux:
    // 34 ms on average beside 40 others, once 185).
    let own = match std::env::var_os("CI") {
        Some(_) => tries::the_machines_own(64, std::thread::available_parallelism().unwrap().get()),
        None => Duration::ZERO,
    };
    // (Two workers: more of the pool is free by their count than is.)
    let store = Store::open(f, Budget { workers: 2, ..PLENTY }).unwrap();
    let frame = store.frame().unwrap();
    let start = Instant::now();
    let (drawings, whole) = std::thread::scope(|s| {
        let load = s.spawn(|| {
            store.load(&frame).unwrap();
            start.elapsed()
        });
        let mut drawings = Vec::new();
        // (Also when it fails: a PC with little free memory refuses it.)
        while !load.is_finished() {
            drawings.push((start.elapsed(), a_drawing()));
        }
        (drawings, load.join().unwrap())
    });
    // At its start and end a load isn't developing (how long that takes
    // depends on what else the PC does). In between every drawing is by
    // its own thread alone: without a break for a third of the time.
    let alone = drawings.chunk_by(|a, b| (a.1 .0 == 1) == (b.1 .0 == 1)).filter(|run| run[0].1 .0 == 1);
    let alone = alone.map(|run| run.iter().map(|d| d.1 .1).sum::<Duration>()).max().unwrap_or_default();
    let longest = drawings.iter().map(|d| d.1 .1).max().unwrap_or_default();
    let said = format!("{whole:?}, {} drawings, the longest {longest:?}, alone for {alone:?}", drawings.len());
    eprintln!("{f:?}: {said}");
    if alone > whole / 3 && longest < Duration::from_millis(150) + own { Ok(()) } else { Err(said) }
}

#[test]
fn a_drawing_meanwhile_waits_for_nobody() {
    let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
    // (Its development must last longer than the mark: 0.1 s for 3,200 rows on
    // 32 processors, 3 s on an Intel Mac's four.)
    let processors = std::thread::available_parallelism().unwrap().get() as u32;
    let (files, dir) = files(&["photo.CR2", "fujifilm_x_t4.raf"], 3200 * (processors / 6).clamp(1, 5));
    for f in &files {
        tries::tried(&f.to_string_lossy(), 3, || drawings_meanwhile(f));
    }
    std::fs::remove_dir_all(dir).unwrap();
}
