//! P6-W5: running out of memory when several pictures are opened at once, as the
//! viewer does it and a batch: each is right, or there are words for it. And a C
//! library that is refused memory: that is no fault of the file, for which another
//! reader would be asked, who shows some pictures otherwise.
//!
//! What ends the program would end the test, so all of it runs in child processes,
//! each under a limit of its own (`common/job.rs`).
//!
//! `DFV_NO_MEMORY_SECONDS=20`: so long for each child of the first test, not 2.

#![cfg(any(windows, target_os = "linux"))]

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dfv_engine::sys::spare;
use dfv_engine::{Budget, Error, ErrorKind, Store};

#[cfg_attr(not(windows), path = "common/job_linux.rs")]
#[cfg_attr(windows, path = "common/job.rs")]
mod job;

/// As `dfv_app` has it (main.rs).
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static BEFORE_RUST: extern "C" fn() = dfv_engine::sys::before_rust;

#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const CHILD: &str = "DFV_TEST_NO_MEMORY_MANY";
const BUDGET: Budget = Budget { ram: 4 << 30, workers: 8 };

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures").join(name)
}

/// The pixels, who read them, and the warning.
type Shown = (Vec<u8>, String, Option<String>);

fn load(name: &str) -> Result<Shown, Error> {
    let store = Store::open(&fixture(name), BUDGET)?;
    let (mut frame, outcome) = store.load_frame()?;
    Ok((frame.rows().to_vec(), outcome.how, outcome.warning))
}

/// What is wrong with `got`, if anything.
fn wrong(name: &str, got: &Result<Shown, Error>, want: &Shown) -> Option<String> {
    match got {
        Ok(got) if got == want => None,
        Ok(got) => {
            let n = got.0.iter().zip(&want.0).filter(|(a, b)| a != b).count();
            Some(format!("{name}: another picture, {n} values differ, by {} and not {}, with {:?}", got.1, want.1, got.2))
        }
        Err(e) if e.kind == ErrorKind::Memory => None,
        Err(e) => Some(format!("{name}: {:?} {}", e.kind, e.reason)),
    }
}

/// What a child said and how it ended.
fn ended(what: &str) -> std::process::Output {
    let mut run = Command::new(std::env::current_exe().unwrap());
    job::felt(run.args(["--exact", "child", "--nocapture", "--test-threads=1"]).env(CHILD, what)).output().unwrap()
}

fn run(what: &str) {
    let out = ended(what);
    let said = String::from_utf8_lossy(&out.stdout);
    println!("{what}: {}", said.lines().filter(|l| l.contains("child ok")).collect::<String>());
    assert!(out.status.success() && said.contains("child ok"), "{what}: {}\n{said}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
}

#[test]
fn child() {
    let Ok(what) = std::env::var(CHILD) else { return };
    println!();
    dfv_engine::sys::guard();
    let what: Vec<&str> = what.split(' ').collect();
    match what[0] {
        "many" => many(what[1].parse().unwrap(), what[2].parse().unwrap()),
        #[cfg(windows)]
        "code" => emulated::code(what[1] == "known"),
        _ => library(what[1]),
    }
}

/// `threads` open one picture after the other, while the process may have up to
/// `most` MB more than at the beginning, or nothing more, by turns.
fn many(threads: usize, most: u64) {
    const FILES: [&str; 25] = [
        "jpeg_cmyk_press.jpg", "jpeg_420.jpg", "jpeg_progressive.jpg", "jpeg_12bit.jpg", "png_rgb16.png", "gif_photo.gif", "webp_lossy.webp",
        "tif_strip_lzw_p2.tif", "tif_jpeg_ycbcr.tif", "exr_comp_piz.exr", "jxl_lossy.jxl", "jp2_rgb.jp2", "psd_cmyk8.psd", "bmp_embedded_jpeg.bmp",
        "jls_rgb16.jls", "jls_planes.jls", "dds_all_bc7.dds", "more/xcf_tiles.xcf", "more/xcf_zlib.xcf", "more/dicom_deflated.dcm",
        "more/pict_jpeg.pict", "more/dpx_10.dpx", "avif_alpha_10.avif", "jxl_lossless_16.jxl", "webp_lossless_alpha.webp",
    ];
    let want: HashMap<&str, Shown> = FILES.iter().map(|f| (*f, load(f).unwrap_or_else(|e| panic!("{f}: {e:?}")))).collect();
    let seconds = std::env::var("DFV_NO_MEMORY_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let (stop, bad) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let (well, words, longest) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let job = job::Job::of_this_process();
    let base = job::committed() + floor();
    std::thread::scope(|s| {
        for t in 0..threads {
            let (want, stop, bad, well, words, longest) = (&want, &stop, &bad, &well, &words, &longest);
            s.spawn(move || {
                let mut n = t as u32 * 7919 + 1;
                while !stop.load(Ordering::Acquire) {
                    n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    // (Every other one is the kind that another reader shows otherwise.)
                    let name = if n >> 16 & 1 == 0 { FILES[0] } else { FILES[(n >> 17) as usize % FILES.len()] };
                    let from = Instant::now();
                    let got = load(name);
                    longest.fetch_max(from.elapsed().as_millis() as usize, Ordering::Relaxed);
                    if got.is_ok() { well } else { words }.fetch_add(1, Ordering::Relaxed);
                    if let Some(wrong) = wrong(name, &got, &want[name]) {
                        bad.lock().unwrap().push(wrong);
                    }
                }
            });
        }
        let end = Instant::now() + Duration::from_secs(seconds);
        for k in 0u64.. {
            if Instant::now() > end {
                break;
            }
            job.set(Some(base + (most << 20) * (k * 37 % 101) / 100));
            std::thread::sleep(Duration::from_millis(60));
        }
        stop.store(true, Ordering::Release);
    });
    job.set(None);
    let bad = bad.into_inner().unwrap();
    assert!(bad.is_empty(), "{} wrong: {:?}", bad.len(), &bad[..bad.len().min(5)]);
    // (With memory again all is as before.)
    for f in FILES {
        assert_eq!(wrong(f, &load(f), &want[f]), None);
    }
    println!(
        "child ok: {} right, {} in words, {} ms at most, {} KB of what is held back",
        well.into_inner(), words.into_inner(), longest.into_inner(), spare::used().1 >> 10
    );
}

/// `name` is opened again and again while the C heap finds nothing, and the
/// process may have a little more each time.
fn library(name: &str) {
    let want = load(name).unwrap();
    let job = job::Job::of_this_process();
    let (mut well, mut words) = (0, 0);
    for turn in 0..200u64 {
        // (By 8 KB at first, up to 40 MB: enough for each of them.)
        let more = (turn * 8 + turn.pow(3) / 200) << 10;
        let blocks = fill(&job);
        job.set(Some(job::committed() + floor() + more));
        let got = load(name);
        job.set(None);
        drop(blocks);
        assert_eq!(wrong(name, &got, &want), None, "with {} KB", more >> 10);
        if got.is_ok() { well += 1 } else { words += 1 }
    }
    assert!(well > 0, "{words} in words");
    println!("child ok: {well} right, {words} in words");
}

/// What the process may have in any case, beyond what a test gives it.
fn floor() -> u64 {
    std::env::var("DFV_NO_MEMORY_FLOOR").ok().and_then(|v| v.parse().ok()).unwrap_or(if cfg!(windows) && is_emulated() { 32 } else { 0 }) << 20
}

#[cfg(not(windows))]
fn is_emulated() -> bool {
    false
}

#[cfg(windows)]
use emulated::is_emulated;

/// Windows on Arm runs this program, made for x86-64, by translating it as it goes.
#[cfg(windows)]
mod emulated {
    use std::hint::black_box;

    pub fn is_emulated() -> bool {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn IsWow64Process2(process: isize, its: *mut u16, machine: *mut u16) -> i32;
        }
        let (mut its, mut machine) = (0, 0);
        // SAFETY: this process's pseudo handle and two live numbers.
        assert_ne!(unsafe { IsWow64Process2(GetCurrentProcess(), &mut its, &mut machine) }, 0);
        machine == 0xAA64 // IMAGE_FILE_MACHINE_ARM64
    }

    /// Code that is another for each `A` and `B`.
    #[inline(never)]
    fn piece<const A: u64, const B: u64>(mut x: u64) -> u64 {
        for i in 0..black_box(3) {
            x = (x ^ (A * 977 + B)).rotate_left((A + B) as u32 % 63 + 1).wrapping_mul(A * 128 + B * 2 + 1);
            x = black_box(x).wrapping_add(A << 32 | B << 7 | i) ^ x >> (B % 31 + 1);
            x = if x & (1 << (B % 60)) == 0 { x.wrapping_sub(B * 31 + A) } else { x.rotate_right(A as u32 % 60 + 2) };
        }
        x
    }

    fn row<const A: u64>() -> Vec<fn(u64) -> u64> {
        macro_rules! pieces { ($($b:literal)*) => { vec![$(piece::<A, $b> as fn(u64) -> u64),*] } }
        pieces!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63)
    }

    /// 1,024 pieces of code run while the process gets no more memory. They ask for none.
    /// `known`: they have run before.
    pub fn code(known: bool) {
        let pieces = [row::<0>(), row::<1>(), row::<2>(), row::<3>(), row::<4>(), row::<5>(), row::<6>(), row::<7>()];
        let more = [row::<8>(), row::<9>(), row::<10>(), row::<11>(), row::<12>(), row::<13>(), row::<14>(), row::<15>()];
        let all = |x: u64| pieces.iter().chain(&more).flatten().fold(x, |x, piece| piece(x));
        // (The loop itself has run in any case.)
        let first = |x: u64| [&[piece::<16, 0> as fn(u64) -> u64][..]].iter().copied().flatten().fold(x, |x, piece| piece(x));
        black_box(first(1));
        if known {
            black_box(all(1));
        }
        let job = super::job::Job::of_this_process();
        drop(super::fill(&job));
        job.set(None);
        let blocks = super::fill(&job);
        let got = black_box(all(1));
        job.set(None);
        drop(blocks);
        println!("child ok: {got}");
    }
}

struct Blocks(Vec<*mut u8>);

const BLOCK: std::alloc::Layout = std::alloc::Layout::new::<[u64; 1 << 10]>();

/// The process gets no more, and all that its heap still has is taken.
fn fill(job: &job::Job) -> Blocks {
    use std::alloc::{GlobalAlloc, System};
    let mut all = Blocks(Vec::with_capacity(200_000));
    job.set(Some(job::committed()));
    while all.0.len() < all.0.capacity() {
        // SAFETY: a plain request; given back in `drop`.
        let p = unsafe { System.alloc(BLOCK) };
        if p.is_null() {
            break;
        }
        all.0.push(p);
    }
    all
}

impl Drop for Blocks {
    fn drop(&mut self) {
        use std::alloc::{GlobalAlloc, System};
        // SAFETY: `System`'s, of this size, and nobody's any more.
        self.0.drain(..).for_each(|p| unsafe { System.dealloc(p, BLOCK) });
    }
}

#[test]
fn several_at_once_are_right_or_in_words() {
    for (threads, most) in [(2, 0), (2, 8), (6, 24), (16, 60)] {
        run(&format!("many {threads} {most}"));
    }
}

#[test]
fn a_library_without_memory_is_no_damaged_file() {
    for name in ["jpeg_cmyk_press.jpg", "jpeg_lossless.jpg", "tif_jpeg_ycbcr.tif", "bmp_embedded_jpeg.bmp", "old_blp.blp", "more/dicom_jpeg.dcm", "more/pict_jpeg.pict", "webp_lossy_alpha.webp"] {
        run(&format!("library {name}"));
    }
}

/// What kind of end it is that a program has on Windows on Arm when nothing can be had.
#[cfg(windows)]
#[test]
fn what_the_emulator_of_windows_on_arm_takes() {
    if !is_emulated() {
        println!("this program isn't emulated here: skipped");
        return;
    }
    let told = |out: std::process::Output| {
        let said = String::from_utf8_lossy(&out.stdout).lines().find(|l| l.contains("child ok")).map(str::to_string);
        format!("{}, {said:?} {}", out.status, String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or_default())
    };
    for what in ["code known", "code new", "code known", "code new"] {
        println!("told: {what}: {}", told(ended(what)));
    }
    for floor in ["0", "1", "2", "4", "8", "16", "32", "64"] {
        for what in ["many 2 0", "many 2 0", "many 6 24", "library tif_jpeg_ycbcr.tif", "library webp_lossy_alpha.webp"] {
            let mut run = Command::new(std::env::current_exe().unwrap());
            run.args(["--exact", "child", "--nocapture", "--test-threads=1"]).env(CHILD, what).env("DFV_NO_MEMORY_FLOOR", floor);
            println!("told: {what}, {floor} MB more: {}", told(run.output().unwrap()));
        }
    }
}
