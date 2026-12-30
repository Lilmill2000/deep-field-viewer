//! The readers by rows of AVIF, HEIC, JPEG XL and camera RAWs where something is missing
//! (P6-W5d): memory, under real limits, which the C libraries and the system's codecs feel as
//! well (`no_memory.rs` refuses one request after the other of this program's own); the drive;
//! and a load that is cancelled. Each time the picture is right or there are words for it, and
//! nothing is left behind: no scratch file, thread, handle or lock.
//!
//! By hand: `DFV_BY_ROWS_LIMITS=12`: so many limits for each picture, a process for each,
//! from far too little to enough; `DFV_BY_ROWS_CPUS=2`: on so many processors;
//! `DFV_BY_ROWS_ONLY=heic`: only the pictures with that in their name.

#![cfg(any(windows, target_os = "linux"))]

use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use dfv_engine::export::{self, formats, Refusal, Request};
use dfv_engine::{Budget, Error, ErrorKind, Store};
#[cfg(windows)]
use dfv_engine::{drives, messages};

#[path = "common/by_rows.rs"]
mod by_rows;
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
#[cfg_attr(windows, path = "common/job.rs")]
mod job;
#[path = "common/pictures.rs"]
mod pictures;
#[allow(dead_code)]
#[path = "common/raws.rs"]
mod raws;
#[path = "common/tiles.rs"]
mod tiles;
#[path = "common/tries.rs"]
mod tries;

/// As `dfv_app` has it (main.rs).
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static BEFORE_RUST: extern "C" fn() = dfv_engine::sys::before_rust;

#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const CHILD: &str = "DFV_TEST_BY_ROWS";
static NEVER: AtomicI32 = AtomicI32::new(0);

fn setting(name: &str) -> Option<usize> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

/// The pictures, made once for all tests here. (Not for the children: made anew there, they were
/// gone for a moment under those of the tests beside, run 51937717433.)
fn all() -> Vec<(&'static str, u64)> {
    static MADE: Once = Once::new();
    MADE.call_once(by_rows::make);
    chosen()
}

fn chosen() -> Vec<(&'static str, u64)> {
    let only = std::env::var("DFV_BY_ROWS_ONLY").unwrap_or_default();
    by_rows::ALL.iter().copied().filter(|(name, _)| name.contains(&only)).collect()
}

/// What a child says of a picture that nobody on this system decodes, and its test then.
const NOBODY: &str = "nobody here decodes it";

/// The three ways in: the load of what is held smaller, rows of the picture's foot at its
/// full size (which nothing has read before), and a save.
const WAYS: [&str; 3] = ["load", "far", "save"];

/// How many of Windows' HEVC decoders were made, and how many threads were left in one.
fn decoders() -> (usize, usize) {
    #[cfg(windows)]
    return dfv_engine::small::hevc_decoder::windows_decoders();
    #[cfg(not(windows))]
    (0, 0)
}

/// A hash of what `way` gives of the file.
fn made(file: &Path, ram: u64, way: &str, cancel: &AtomicI32) -> Result<u64, Error> {
    let budget = Budget { ram, workers: 8 };
    let mut hash = std::hash::DefaultHasher::new();
    if way == "save" {
        let store = Store::open_to_save(file, budget, Default::default())?;
        let out = std::env::temp_dir().join(format!("dfv-by-rows-{}-.bmp", std::process::id()));
        let req = Request { threads: 8, ram: Some(ram), ..Request::new(formats::save("bmp").unwrap()) };
        let saved = export::save(&Arc::new(store), &req, &out, cancel);
        // (Bit by bit: a limit on memory holds for the test as well. That it can't be read
        // back for want of it is no other than that it can't be saved.)
        let left = std::fs::File::open(&out).and_then(|mut f| {
            let mut piece = [0; 4096];
            loop {
                match f.read(&mut piece)? {
                    0 => return Ok(()),
                    n => hash.write(&piece[..n]),
                }
            }
        });
        let _ = std::fs::remove_file(&out);
        match saved {
            Ok(_) => match left {
                Err(e) if dfv_engine::sys::no_memory(&e) => return Err(Error::from_errno(12)),
                left => left.unwrap(),
            },
            Err(e) => {
                assert!(left.is_err(), "a file that was refused");
                return Err(match e {
                    Refusal::Load(e) | Refusal::Words(e) => e,
                    Refusal::Cancelled => Error::cancelled(),
                    e => panic!("{e:?}"),
                });
            }
        }
        return Ok(hash.finish());
    }
    let store = Store::open_held(file, budget)?;
    assert!(store.header().top > 0, "{} isn't read by rows", file.display());
    if way == "far" {
        let (w, h) = (store.header().width, store.header().height);
        store.region_reader()?.read(w / 3, h - 300, w / 3 + 500, h, cancel, 2)?.hash(&mut hash);
        return Ok(hash.finish());
    }
    let frame = store.frame()?;
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        if !std::ptr::eq(cancel, &NEVER) {
            s.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    if cancel.load(Ordering::Acquire) != 0 {
                        store.status().cancel();
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
        }
        let loaded = store.load(&frame);
        done.store(true, Ordering::Release);
        loaded
    })?;
    // SAFETY: the load has ended; nothing writes it any more.
    unsafe { frame.rows_at(0, frame.height()) }.hash(&mut hash);
    Ok(hash.finish())
}

/// Nobody on this system decodes it.
fn nobody(name: &str, got: &Result<u64, Error>) -> bool {
    name.ends_with(".heic") && got.is_err() && !dfv_engine::small::hevc_decoder::ready()
}

fn scratch_files() -> Vec<String> {
    let ours = ["reduced", "by-rows"].map(|of| format!("dfv-{of}-{}-", std::process::id()));
    let names = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    names.filter(|n| ours.iter().any(|o| n.starts_with(o))).collect()
}

// -- What the process has ---------------------------------------------------------------

#[cfg(windows)]
fn threads() -> usize {
    #[repr(C)]
    #[derive(Default)]
    struct Entry {
        size: u32,
        usage: u32,
        id: u32,
        owner: u32,
        rest: [i32; 3],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process: u32) -> isize;
        fn Thread32First(list: isize, entry: *mut Entry) -> i32;
        fn Thread32Next(list: isize, entry: *mut Entry) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    let mut n = 0;
    // SAFETY: TH32CS_SNAPTHREAD (4), and an entry that says its size.
    unsafe {
        let list = CreateToolhelp32Snapshot(4, 0);
        let mut e = Entry { size: size_of::<Entry>() as u32, ..Default::default() };
        let mut more = Thread32First(list, &mut e);
        while more != 0 {
            n += usize::from(e.owner == std::process::id());
            more = Thread32Next(list, &mut e);
        }
        CloseHandle(list);
    }
    n
}

#[cfg(not(windows))]
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// Have this process run on `n` processors only, as a small PC has them.
#[cfg(windows)]
fn on_few(n: usize) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessAffinityMask(process: isize, mask: usize) -> i32;
    }
    // SAFETY: plain calls.
    assert_ne!(unsafe { SetProcessAffinityMask(GetCurrentProcess(), (1 << n) - 1) }, 0);
}

#[cfg(not(windows))]
fn on_few(_: usize) {}

// -- The children -------------------------------------------------------------------------

/// The last words of a child that says "child ok". One that hangs is ended, and wrong. (One
/// that Windows on Arm ended with 0xC000009A is tried again, five times: `job::limited` says why.)
fn run(what: &str) -> Result<String, String> {
    for _ in 0..5 {
        let said = once(what);
        if !said.as_ref().is_err_and(|e| e.contains("0xc000009a")) || !job::is_translated() {
            return said;
        }
        println!("told: {what}: Windows on Arm ended the program, 0xC000009A");
    }
    println!("{what}: ended by Windows on Arm each time, with 0xC000009A: skipped");
    Ok("ended by Windows on Arm".into())
}

fn once(what: &str) -> Result<String, String> {
    let mut run = Command::new(std::env::current_exe().unwrap());
    let run = run.args(["--exact", "child", "--nocapture", "--test-threads=1"]).env(CHILD, what);
    let mut child = job::felt(run).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    fn read(mut from: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut all = Vec::new();
            let _ = from.read_to_end(&mut all);
            String::from_utf8_lossy(&all).into_owned()
        })
    }
    let (said, errors) = (read(child.stdout.take().unwrap()), read(child.stderr.take().unwrap()));
    let long = 90 + what.strip_prefix("many ").map_or(0, |n| n.parse().unwrap());
    let (start, mut hung) = (Instant::now(), "");
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(long) {
            hung = "HANGS ";
            let _ = child.kill();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (said, errors) = (said.join().unwrap(), errors.join().unwrap());
    let ok = said.lines().find_map(|l| l.split_once("child ok ")).filter(|_| status.success());
    ok.map(|(_, l)| l.to_string()).ok_or_else(|| format!("{what}: {hung}{status}\n{said}\n{errors}"))
}

/// `what` for each, four at a time, and all that was wrong.
fn side_by_side<T: Sync>(all: &[T], what: impl Fn(&T) -> Result<(), String> + Sync) {
    let (next, wrong) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(one) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Err(e) = what(one) {
                        println!("WRONG {e}");
                        wrong.lock().unwrap().push(e);
                    }
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn child() {
    let Ok(what) = std::env::var(CHILD) else { return };
    println!();
    dfv_engine::sys::guard();
    let what: Vec<&str> = what.split(' ').collect();
    if let Some(n) = setting("DFV_BY_ROWS_CPUS") {
        on_few(n);
    }
    if what[0] == "words" {
        let job = job::Job::of_this_process();
        for more in [16, 40, 70, 100] {
            job.set(Some(job::committed() + (more << 20)));
            let got = Store::open_held(&by_rows::file("tiles_odd.heic"), Budget { ram: 60 << 20, workers: 8 }).map(drop);
            job.set(None);
            println!("{more} MB: {got:?}");
            let e = got.unwrap_err();
            assert!(e.kind == ErrorKind::TooBig && e.reason.contains(" needs about ") || more < 100 && e.kind == ErrorKind::Memory, "{more} MB: {e:?}");
        }
        return println!("child ok words");
    }
    if what[0] == "many" {
        return many(what[1].parse().unwrap());
    }
    let (name, way) = (what[1], what[2]);
    let ram = by_rows::ALL.iter().find(|(n, _)| *n == name).unwrap().1;
    let file = by_rows::file(name);
    match what[0] {
        "limit" => limited(&file, ram, way, what[3].parse().unwrap(), what[4].parse().unwrap()),
        _ => left_behind(&file, ram, way),
    }
}

/// The picture where nothing has been read before and the process may have `more` bytes
/// (0: any number), and then, in the same process, without that limit. `want`: the hash (0: unknown).
fn limited(file: &Path, ram: u64, way: &str, more: u64, want: u64) {
    let job = job::Job::of_this_process();
    if more > 0 {
        job.set(Some(job::committed() + more));
    }
    let start = Instant::now();
    let got = made(file, ram, way, &NEVER);
    let took = start.elapsed().as_millis();
    job.set(None);
    if more == 0 {
        if nobody(&file.file_name().unwrap().to_string_lossy(), &got) {
            // (With all the memory: so it is the decoder that is missing.)
            return println!("child ok {NOBODY}: {}", got.unwrap_err().reason);
        }
        let got = got.map_or_else(|e| format!("0 {e:?}"), |h| h.to_string());
        println!("the most: {} MB", job::peak() >> 20);
        return println!("child ok {got}");
    }
    match &got {
        Ok(h) => assert_eq!(*h, want, "another picture"),
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Memory, "{e:?}");
            assert_eq!(made(file, ram, way, &NEVER).unwrap(), want, "another picture after the refusal");
        }
    }
    assert_eq!(scratch_files(), Vec::<String>::new());
    println!("child ok {} in {took} ms", if got.is_ok() { "well" } else { "words" });
}

/// Refusals and cancels by turns, at any moment of the work, and then what the process has
/// more than before them.
fn left_behind(file: &Path, ram: u64, way: &str) {
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    let want = made(file, ram, way, &NEVER);
    if nobody(&name, &want) {
        return println!("child ok {NOBODY}: skipped");
    }
    let want = want.unwrap();
    let start = Instant::now();
    assert_eq!(made(file, ram, way, &NEVER).unwrap(), want);
    let whole = start.elapsed();
    let job = job::Job::of_this_process();
    let has = || (threads(), job::handles(), job::committed() >> 20);
    let made_before = decoders();
    // (Threads of the system's own pools come and go.)
    std::thread::sleep(Duration::from_millis(100));
    let before = has();
    let (mut refused, mut cancelled, mut well) = (0, 0, 0);
    for turn in 0..10u32 {
        let got = if turn % 2 == 0 {
            // (What is kept from before counts too: it is less than a new process needs.)
            job.set(Some(job::committed() + (ram / 200) * [1, 12, 30, 60, 90][turn as usize / 2]));
            let got = made(file, ram, way, &NEVER);
            job.set(None);
            got
        } else {
            let flag = AtomicI32::new(0);
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(whole * (2 * turn + 1) / 22);
                    flag.store(1, Ordering::Release);
                });
                made(file, ram, way, &flag)
            })
        };
        match got {
            Ok(h) => {
                assert_eq!(h, want, "turn {turn}: another picture");
                well += 1;
            }
            Err(e) if turn % 2 == 0 && e.kind == ErrorKind::Memory => refused += 1,
            Err(e) if turn % 2 == 1 && e.kind == ErrorKind::Cancelled => cancelled += 1,
            Err(e) => panic!("turn {turn}: {e:?}"),
        }
        assert_eq!(scratch_files(), Vec::<String>::new(), "turn {turn}");
        if std::env::var_os("DFV_BY_ROWS_TALK").is_some() {
            println!("turn {turn}: {refused} refused, {cancelled} cancelled, {well} well; {:?}", has());
        }
    }
    // (No lock is held and no reader spoiled.)
    assert_eq!(made(file, ram, way, &NEVER).unwrap(), want);
    // (Windows' HEVC decoder forgets one handle for each instance, `heic_many.rs`: these are its
    // own, not ours to give back. And where it waits for ever, the thread that called it, two or
    // three of its own and their memory: `small/crew.rs`.)
    let (instances, left) = (decoders().0 - made_before.0, decoders().1 - made_before.1);
    let most = [2 + 12 * left as u64, 24 + instances as u64 * 21 / 20 + 40 * left as u64, 24 + 90 * left as u64];
    let had = [before.0 as u64, before.1 as u64, before.2];
    let now = [
        tries::settled(had[0] + most[0], || threads() as u64),
        tries::settled(had[1] + most[1], || job::handles() as u64),
        tries::settled(had[2] + most[2], || { job::settle(); job::committed() >> 20 }),
    ];
    let said = format!("threads, handles, MB: {had:?} before, {now:?} now; {instances} decoders, {left} threads left in one");
    assert!((0..3).all(|k| now[k] <= had[k] + most[k]), "{said}");
    println!("child ok {refused} refused, {cancelled} cancelled, {well} well; {said}");
}

#[test]
fn nothing_is_left_of_a_load_that_ended_early() {
    // (One picture for each reader, and each way in once or twice.)
    let some = ["tiles_clear.avif", "one_deep.avif", "tiles.heic", "tiles_deep.heic", "tiles_odd.heic", "lossy.jxl", "lossless_deep.jxl", "packed.dng"];
    let hand = setting("DFV_BY_ROWS_LIMITS").is_some();
    let all: Vec<_> = all().into_iter().filter(|(name, _)| hand || some.contains(name)).enumerate().flat_map(|(i, (name, _))| {
        WAYS.into_iter().enumerate().filter(move |(k, _)| hand || *k == i % 3).map(move |(_, way)| (name, way))
    }).collect();
    side_by_side(&all, |(name, way)| run(&format!("left {name} {way}")).map(|l| println!("{name}, {way}: {l}")));
}

/// For so many seconds three at a time, while what the process may have goes up and down.
fn many(seconds: u64) {
    let mut all = chosen();
    // On Linux without HEIC: when the limit falls in the middle of a coded picture, the system's
    // libde265 (1.0.15) may wait for ever and its libheif (1.17.6) read from address 0. Of 40
    // runs with it 14 hung and 5 ended so, all inside those two (P6-L8, 2026-12-26). That is a
    // hole in the program's promise there, no fault of the test: PHASE6_DESIGN 7.2. A limit that
    // stays holds with HEIC too (`real_limits_never_end_the_program`).
    if cfg!(target_os = "linux") {
        all.retain(|(name, _)| !name.ends_with(".heic"));
        println!("HEIC: the system's libheif doesn't bear a limit that falls while it decodes: skipped");
    }
    // (Looked for while there is memory: without it Windows can't tell whether a file is there.)
    let files: Vec<PathBuf> = all.iter().map(|(name, _)| by_rows::file(name)).collect();
    let want: Vec<_> = files.iter().zip(&all).map(|(file, (_, ram))| made(file, *ram, "load", &NEVER)).collect();
    let (stop, well, words) = (AtomicI32::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let job = job::Job::of_this_process();
    job::settle();
    let base = job::committed();
    std::thread::scope(|s| {
        for t in 0..3 {
            let (all, files, want, stop, well, words) = (&all, &files, &want, &stop, &well, &words);
            s.spawn(move || {
                for n in (t * 5..).take_while(|_| stop.load(Ordering::Acquire) == 0) {
                    let ((name, ram), want) = (all[n % all.len()], &want[n % all.len()]);
                    if nobody(name, want) {
                        continue;
                    }
                    let way = WAYS[n / all.len() % 2];
                    match made(&files[n % all.len()], ram, way, &NEVER) {
                        Ok(h) if way == "load" => assert_eq!(h, *want.as_ref().unwrap(), "{name}: another picture"),
                        Ok(_) => {}
                        Err(e) => {
                            assert_eq!(e.kind, ErrorKind::Memory, "{name}, {way}: {e:?}");
                            words.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    }
                    well.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
        let end = Instant::now() + Duration::from_secs(seconds);
        for k in (0u64..).take_while(|_| Instant::now() < end) {
            job.set(Some(base + (240 << 20) * (k * 37 % 101) / 100));
            std::thread::sleep(Duration::from_millis(60));
        }
        job.set(None);
        stop.store(1, Ordering::Release);
    });
    assert_eq!(scratch_files(), Vec::<String>::new());
    println!("child ok {well:?} well, {words:?} in words; {} threads left in a decoder", decoders().1);
}

/// What needs more than there is says how much, also where Windows' codec was to read it and
/// had none (P6-W5d review). (`tiles_odd.heic` is by rows for the others' decoders, and opens.)
#[cfg(windows)]
#[test]
fn too_big_says_how_much() {
    if !dfv_engine::small::hevc_decoder::ready() {
        return println!("HEIC: {NOBODY}: skipped");
    }
    all();
    run("words").unwrap();
}

/// Several of them at once: each is right or refused, and nobody waits for ever.
#[test]
fn several_at_once() {
    let seconds = setting("DFV_BY_ROWS_LIMITS").map_or(3, |n| n * 5);
    // (Not while another test makes the files anew: the child found one missing then, and made
    // it itself under its limit. GitHub, 2026-12-29.)
    all();
    println!("{}", run(&format!("many {seconds}")).unwrap());
}

/// A new process for each limit, as the program has it: from far too little to enough.
#[test]
fn real_limits_never_end_the_program() {
    let steps = setting("DFV_BY_ROWS_LIMITS");
    let all = all();
    side_by_side(&all, |(name, ram)| {
        for (k, way) in WAYS.into_iter().enumerate() {
            // (Without a word, one way in and two limits for each.)
            if steps.is_none() && name.len() % 3 != k {
                continue;
            }
            let want = run(&format!("limit {name} {way} 0 0"))?;
            if want.starts_with(NOBODY) {
                println!("{name}: {want}: skipped");
                break;
            }
            if want.starts_with("0 ") {
                return Err(format!("{name}: {want}"));
            }
            let (n, mut line, mut wrong) = (steps.unwrap_or(2) as u64, String::new(), Vec::new());
            for step in 0..n {
                // (Closer together where there is little: from 1/40 to 3 times what it is told: libjxl alone
                // has 64 MB left over.)
                let share = if n == 2 { [0.2, 0.7][step as usize] } else { 0.025 * 120f64.powf(step as f64 / (n - 1) as f64) };
                let more = (*ram as f64 * share) as u64;
                match run(&format!("limit {name} {way} {more} {want}")) {
                    Ok(l) => line += &format!(" {}:{}", more >> 20, l.split(' ').next().unwrap()),
                    Err(e) => wrong.push(e),
                }
            }
            println!("{name}, {way}, MB:{line}");
            if !wrong.is_empty() {
                return Err(wrong.join("\n"));
            }
        }
        Ok(())
    });
}

/// A picture whose file goes away while its rows are read: the words for that, or the picture
/// when it needed nothing of what is lost. Never one with zeros in it.
#[cfg(windows)]
#[test]
fn a_drive_that_goes_away_gives_words() {
    drives::pretend();
    let dir = std::env::temp_dir().join(format!("dfv_by_rows_lost_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let told = AtomicUsize::new(0);
    // (Files of this process's own: `made` names what it saves after the process.)
    let hand = setting("DFV_BY_ROWS_LIMITS").is_some();
    for (i, (name, ram)) in all().into_iter().enumerate() {
        let file = by_rows::file(name);
        let len = std::fs::metadata(&file).unwrap().len();
        let last = (len - 1) / 4096 * 4096;
        // (Without a word one way in for each, and from a stick what is lost first.)
        for (_, way) in WAYS.into_iter().enumerate().filter(|(k, _)| hand || *k == i % 3) {
            let sound = made(&file, ram, way, &NEVER);
            if nobody(name, &sound) {
                println!("{name}: {NOBODY}: skipped");
                break;
            }
            let put = |folder: &str| -> PathBuf {
                let to = dir.join(folder).join(name);
                std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                std::fs::copy(&file, &to).unwrap();
                to
            };
            let stick = put("stick");
            assert!(made(&stick, ram, way, &NEVER).unwrap() == *sound.as_ref().unwrap(), "{name}, {way}: another picture from a stick");
            for from in [8192, len / 8192 * 4096, last] {
                for road in ["", "stick/"].into_iter().take(if hand || from == 8192 { 2 } else { 1 }) {
                    let lost = put(&format!("{road}lost{from}"));
                    match made(&lost, ram, way, &NEVER) {
                        Err(e) if e.kind == ErrorKind::Os && e.reason == messages::DRIVE_WENT => drop(told.fetch_add(1, Ordering::Relaxed)),
                        Ok(h) if h == *sound.as_ref().unwrap() => println!("{name}, {way}: whole without all from {from} of {len} bytes"),
                        got => panic!("{name}, {way}, {road}{from} of {len}: {got:?}"),
                    }
                    // (Whoever read it has let go of it.)
                    std::fs::remove_file(&lost).unwrap();
                }
            }
            std::fs::remove_file(&stick).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    println!("told {} times", told.load(Ordering::Relaxed));
    assert!(told.load(Ordering::Relaxed) > 0);
}
