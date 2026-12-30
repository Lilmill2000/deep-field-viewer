//! JPEG XL opening (PHASE5_DESIGN 4.4, P5-4), beyond the pixels, which
//! `small.rs` holds against Python's: damaged files, memory that runs out,
//! several pictures at once, a cancel, a hundred opens, the bands, and a CPU
//! without AVX2.
//!
//! The files are make.py's fixtures and, where it is on this PC, photo.jxl of
//! the bench corpus (18 MP). What needs a process of its own (its memory
//! limited or counted, a small pool, another CPU) is a child of this binary.

mod common;
#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;
#[path = "common/tries.rs"]
mod tries;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use common::fixture::{dir, load, PLENTY};
use dfv_engine::{Budget, ErrorKind, Store};

/// photo.jxl, or the largest fixture.
fn big() -> PathBuf {
    let data = std::env::var_os("DFV_BENCH_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"));
    let photo = data.join("corpus").join("open").join("photo_jxl").join("photo.jxl");
    if photo.is_file() {
        photo
    } else {
        eprintln!("photo.jxl not in the corpus: a fixture instead");
        dir().join("jxl_lossless_groups.jxl")
    }
}

/// As `dfv_app` has it (main.rs): what is small and refused is answered from what is held
/// back. (On Windows on Arm the C libraries take from the same heap as Rust, and empty it;
/// GitHub, 2026-12-29: 288 and 600 bytes were refused, which ended the child. Linux and
/// macOS: `job`.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const FIXTURES: [&str; 6] = [
    "jxl_lossy.jxl",
    "jxl_lossless_groups.jxl",
    "jxl_from_jpeg_turn6.jxl",
    "jxl_lossy_alpha.jxl",
    "jxl_lossless_float.jxl",
    "jxl_lossy_anim.jxl",
];

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-jxl-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// The numbers of xorshift, the same at every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Runs a child test of this binary with `vars`, and gives what it printed.
fn child(test: &str, vars: &[(&str, &str)]) -> String {
    let out = job::felt(&mut Command::new(std::env::current_exe().unwrap()))
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "{test} failed ({}):\n{text}", out.status);
    text
}

const CHILD: &str = "DFV_TEST_JXL_CHILD";

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// Copies with bytes changed, cut out or missing at the end: a picture or an
/// error each time, never a crash or a wait. Most of the harm is near the
/// start, where the headers and the tables are.
#[test]
fn damaged_copies_end_in_a_picture_or_an_error() {
    let many = std::env::var("DFV_JXL_DAMAGED").ok().and_then(|n| n.parse().ok()).unwrap_or(300usize);
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut files: Vec<Vec<u8>> = FIXTURES.iter().map(|n| fs::read(dir().join(n)).unwrap()).collect();
    files.push(fs::read(big()).unwrap());
    let path = temp("damaged.jxl");
    let (mut opened, mut refused, mut longest) = (0, 0, Duration::ZERO);
    for i in 0..many {
        let whole = &files[i % files.len()];
        let mut data = whole.clone();
        let reach = if dice.below(2) == 0 { data.len().min(400) } else { data.len() };
        match dice.below(4) {
            0 => data.truncate(1 + dice.below(whole.len() - 1)),
            1 => {
                let from = dice.below(reach);
                let to = (from + 1 + dice.below(200)).min(data.len());
                data.drain(from..to);
            }
            _ => {
                for _ in 0..1 + dice.below(8) {
                    data[dice.below(reach)] = dice.below(256) as u8;
                }
            }
        }
        fs::write(&path, &data).unwrap();
        let started = Instant::now();
        match load(&path, PLENTY) {
            Ok(_) => opened += 1,
            Err(_) => refused += 1,
        }
        longest = longest.max(started.elapsed());
    }
    let _ = fs::remove_file(&path);
    println!("{opened} opened, {refused} refused, the longest {longest:?}");
    assert!(refused > many / 4 && opened > 0);
    assert!(longest < Duration::from_secs(20), "{longest:?}");
}

/// Several pictures at once, on a pool of any size: every load ends, with the
/// pixels of a load by itself.
fn at_once(rounds: usize) {
    let (a, b) = (big(), dir().join("jxl_lossless_groups.jxl"));
    let budget = Budget { workers: 28, ..PLENTY };
    let want = [load(&a, budget).unwrap().1, load(&b, budget).unwrap().1];
    let done = Arc::new(AtomicBool::new(false));
    let watch = done.clone();
    // A deadlock would keep the test running for ever: say so and end.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(100));
        if !watch.load(Ordering::Acquire) {
            eprintln!("DEADLOCK: the loads have not ended in 100 s");
            std::process::exit(3);
        }
    });
    for _ in 0..rounds {
        let start = Barrier::new(4);
        std::thread::scope(|s| {
            for i in 0..4 {
                let (a, b, want, start) = (&a, &b, &want, &start);
                s.spawn(move || {
                    start.wait();
                    let k = i % 2;
                    let (_, px, _) = load([a, b][k], budget).unwrap();
                    assert!(px == want[k], "another picture when loaded beside others");
                });
            }
        });
    }
    done.store(true, Ordering::Release);
}

#[test]
fn several_at_once_do_not_wait_for_each_other() {
    at_once(8);
}

#[test]
fn small_pool_child() {
    if is_child() {
        at_once(4);
        println!("child ok");
    }
}

#[test]
fn several_at_once_on_a_small_pool() {
    for threads in ["1", "2", "3"] {
        child("small_pool_child", &[("DFV_POOL_THREADS", threads)]);
    }
}

/// A cancel in the middle of a decode ends it soon, with the error that says so.
#[test]
fn a_cancel_stops_it() {
    let path = big();
    let whole = {
        let started = Instant::now();
        load(&path, Budget { workers: 1, ..PLENTY }).unwrap();
        started.elapsed()
    };
    for (workers, after) in [(1, 0), (1, 20), (8, 0), (8, 10)] {
        tries::within(&format!("{workers} workers, asked after {after} ms"), whole / 2 + Duration::from_millis(100), workers, || {
            let store = Arc::new(Store::open(&path, Budget { workers, ..PLENTY }).unwrap());
            let frame = Arc::new(store.frame().unwrap());
            let started = Instant::now();
            let stopper = store.clone();
            let mut stop = None;
            if after == 0 {
                // Here, not on a thread: on a busy PC the decode can be over before
                // a new thread has run at all.
                store.status().cancel();
            } else {
                stop = Some(std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(after));
                    stopper.status().cancel();
                    Instant::now()
                }));
            }
            let got = store.load(&*frame);
            let ended = Instant::now();
            let asked = stop.map_or(started, |s| s.join().unwrap());
            // (The decode may have won the race.)
            if let Err(e) = got {
                assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
                let took = ended.saturating_duration_since(asked);
                println!("{workers} workers, asked after {after} ms: ended {took:?} later, {:?} in all, of {whole:?}", ended - started);
                Some(took)
            } else {
                assert!(after > 0, "a load cancelled before its start went well");
                None
            }
        });
    }
}

/// The bands land once each, and are marked from the top as they do, before
/// the decode ends.
#[test]
fn bands_are_marked_as_they_land() {
    // (Without loss, which decodes slowest: 24 bands. The largest fixture has six, which
    // are over before anybody looks.)
    let (w, h) = (3000usize, 3000usize);
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % w / 12) as u8, (i / w / 12) as u8, (i % 251 * (i / w) % 256) as u8]).collect();
    let made = temp("bands.jxl");
    let view = dfv_engine::export::geometry::View { data: &px, stride: w * 3, w: w as u32, h: h as u32 };
    dfv_engine::export::jxl::write(&made, &view, dfv_engine::export::jxl::Settings::new(100, true), 8, 64 << 30, &Default::default()).unwrap();
    let photo = big();
    for path in [&made].into_iter().chain((photo.file_name() == Some("photo.jxl".as_ref())).then_some(&photo)) {
        bands_of(path);
    }
    let _ = fs::remove_file(&made);
}

fn bands_of(path: &Path) {
    // (On a busy PC the one who watches may sleep through them.)
    tries::tried("bands seen before the end", PLENTY.workers, || {
        let store = Arc::new(Store::open(path, PLENTY).unwrap());
        let frame = Arc::new(store.frame().unwrap());
        let bands = store.status().bands();
        let loading = store.clone().start(frame.clone());
        let mut seen = Vec::new();
        while !loading.is_finished() {
            let n = (0..bands).take_while(|&b| store.status().band_done(b)).count();
            if seen.last() != Some(&n) {
                seen.push(n);
            }
            std::thread::yield_now();
        }
        loading.join().unwrap();
        assert!(bands >= 10 && (0..bands).all(|b| store.status().band_done(b)));
        println!("{seen:?} of {bands}");
        if seen.iter().any(|&n| n > 0 && n < bands) { Ok(()) } else { Err(format!("no band before the end: {seen:?}")) }
    });
}

/// With the memory free that the engine asks for to hold a picture (the frame
/// and its smaller levels in 60% of it, as for every format), it opens: what
/// libjxl allocates and hardly touches, 12 bytes a pixel of a lossless one,
/// is not held against it.
#[test]
fn where_the_frame_has_room_the_picture_opens() {
    // 24 MP without loss: 72 MB of frame, 330 MB of planes.
    let (w, h) = (6000usize, 4000usize);
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % w / 25) as u8, (i / w / 16) as u8, (i % 7 * 30) as u8]).collect();
    let made = temp("lossless24.jxl");
    let view = dfv_engine::export::geometry::View { data: &px, stride: w * 3, w: w as u32, h: h as u32 };
    let lossless = dfv_engine::export::jxl::Settings::new(100, true);
    dfv_engine::export::jxl::write(&made, &view, lossless, 8, 64 << 30, &Default::default()).unwrap();
    for (path, want) in [(made.clone(), Some(px)), (dir().join("jxl_lossless_groups.jxl"), None)] {
        let (store, plenty, _) = load(&path, PLENTY).unwrap();
        assert!(want.is_none_or(|want| want == plenty));
        let frame = store.header().width as u64 * store.header().height as u64 * 3;
        let (mut refused, mut good) = (0, 0);
        for part in 0..20 {
            // From where the frame alone has room on: 120 MB, then to 192.
            let budget = Budget { ram: frame * 10 / 6 + 1000 + part * frame / 20, workers: 4 };
            match load(&path, budget) {
                Ok((_, got, _)) => {
                    assert!(got == plenty);
                    good += 1;
                }
                // (The viewer holds such a picture reduced.)
                Err(e) => {
                    assert!(e.kind == ErrorKind::TooBig && good == 0, "{} MB free: {e:?}", budget.ram >> 20);
                    refused += 1;
                }
            }
        }
        println!("{}: {refused} too big, {good} good", path.display());
        assert!(good >= 8, "{}: {good} good", path.display());
    }
    let _ = fs::remove_file(&made);
}

/// Run only as the child of `memory_that_runs_out_is_an_error_not_an_abort`:
/// the same files loaded with more and more memory to spare.
#[test]
fn low_memory_child() {
    if !is_child() {
        return;
    }
    const MB: u64 = 1 << 20;
    dfv_engine::sys::guard();
    let job = job::Job::of_this_process();
    let mut memory = 0;
    for name in ["jxl_lossy_anim.jxl", "jxl_lossless_groups.jxl", "jxl_lossless_float.jxl", "photo"] {
        let path = if name == "photo" { big() } else { dir().join(name) };
        let step = if name == "photo" { 4 * MB } else { MB / 2 };
        let want = load(&path, PLENTY).unwrap().1;
        let (start, held) = (job::committed(), job::held());
        let (mut spare, mut errors, mut good) = (0, 0, 0);
        while good < 3 {
            assert!(spare < 900 * MB, "{name}: still an error with {} MB to spare", spare / MB);
            // (The file, the frame and the decode's own memory.)
            job.set(Some(start + spare));
            let got = Store::open(&path, PLENTY).and_then(|store| {
                let (frame, _) = store.load_frame()?;
                Ok(frame)
            });
            job.set(None);
            match got {
                Ok(mut frame) => {
                    assert!(frame.rows() == &want[..], "{name}: another picture with little memory");
                    good += 1;
                }
                Err(e) => {
                    assert_eq!(e.kind, ErrorKind::Memory, "{name}, {} MB to spare: {e:?}", spare / MB);
                    (errors, good) = (errors + 1, 0);
                }
            }
            spare += step;
        }
        // (The last decoder is let go on the pool: up to 78 ms later in 560 runs on a full PC.)
        let left = || job::held().saturating_sub(held);
        for _ in 0..200 {
            if left() >= 10 * MB {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let left = left();
        println!("{name}: {errors} errors, then well with {} MB to spare; {} KB left behind", spare / MB, left >> 10);
        assert!(left < 40 * MB, "{name}: {} MB left behind", left / MB);
        memory += errors;
    }
    assert!(memory > 5, "the limit did not hold");
    println!("child ok");
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS holds no C library to a limit")]
fn memory_that_runs_out_is_an_error_not_an_abort() {
    child("low_memory_child", &[]);
}

/// Run only as the child of `a_hundred_opens_leave_nothing_behind`.
#[test]
fn hundred_opens_child() {
    if !is_child() {
        return;
    }
    let path = big();
    let held = || {
        // (The last decoder is let go on the pool.)
        std::thread::sleep(Duration::from_millis(100));
        (job::handles(), job::committed() >> 20)
    };
    let mut seen = Vec::new();
    for i in 1..=100 {
        load(&path, PLENTY).unwrap();
        if i % 20 == 0 {
            seen.push(held());
        }
    }
    println!("handles, MB after 20, 40, .. 100 pictures: {seen:?}");
    assert!(tries::settled(seen[0].0 as u64 + 10, || held().0 as u64) <= seen[0].0 as u64 + 10, "{seen:?}");
    // The heap keeps freed blocks and gives them back when it likes (7 and 69
    // MB on a full PC, up and down), so the least at the end against the most
    // at the start, as in jp2_life.rs.
    let most = seen[..3].iter().map(|s| s.1).max().unwrap();
    let least = seen[3..].iter().map(|s| s.1).min().unwrap();
    assert!(tries::settled(most + 10, || held().1.min(least)) <= most + 10, "{seen:?}");
    println!("child ok");
}

#[test]
fn a_hundred_opens_leave_nothing_behind() {
    child("hundred_opens_child", &[]);
}

/// Run only as the child of `without_avx2_the_same_picture`: the pixels of a
/// few files into the folder named.
#[test]
fn held_cpu_child() {
    let Some(out) = std::env::var_os("DFV_TEST_JXL_OUT").map(PathBuf::from).filter(|_| is_child()) else {
        return;
    };
    dfv_engine::budget::apply_sim_cpu();
    for (i, path) in FIXTURES.iter().map(|n| dir().join(n)).chain([big()]).enumerate() {
        fs::write(out.join(format!("{i}.rgb")), load(&path, PLENTY).unwrap().1).unwrap();
    }
    println!("child ok");
}

#[test]
fn without_avx2_the_same_picture() {
    let paths: Vec<PathBuf> = FIXTURES.iter().map(|n| dir().join(n)).chain([big()]).collect();
    let want: Vec<Vec<u8>> = paths.iter().map(|p| load(p, PLENTY).unwrap().1).collect();
    for cpu in ["sse41", "sse2"] {
        let out = temp(cpu);
        fs::create_dir_all(&out).unwrap();
        child("held_cpu_child", &[("DFV_SIM_CPU", cpu), ("DFV_TEST_JXL_OUT", out.to_str().unwrap())]);
        for (i, want) in want.iter().enumerate() {
            let got = fs::read(out.join(format!("{i}.rgb"))).unwrap();
            assert_eq!(got.len(), want.len());
            let far = got.iter().zip(want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            let differ = got.iter().zip(want).filter(|(a, b)| a != b).count();
            println!("{cpu}, {}: {differ} samples of {} differ, by {far} at most", paths[i].display(), want.len());
            // Lossless ones hold their samples; the rest is computed.
            let limit = if paths[i].to_string_lossy().contains("jxl_lossless") { 0 } else { 1 };
            assert!(far <= limit, "{cpu}, {}: {far} levels", paths[i].display());
        }
        let _ = fs::remove_dir_all(&out);
    }
}

/// A lossless RGBA picture whose colours are multiplied by their alpha.
fn premultiplied(px: &[u8], w: u32, h: u32) -> Vec<u8> {
    use dfv_engine::clib::jxl::*;
    use std::mem::zeroed;
    use std::ptr::null;
    let mut out = vec![0u8; px.len() + 4096];
    // SAFETY: the calls in the order encode.h gives, on one thread.
    unsafe {
        let enc = JxlEncoderCreate(null());
        let mut info: BasicInfo = zeroed();
        JxlEncoderInitBasicInfo(&mut info);
        (info.xsize, info.ysize, info.bits_per_sample) = (w, h, 8);
        (info.num_extra_channels, info.alpha_bits, info.alpha_premultiplied) = (1, 8, 1);
        info.uses_original_profile = 1;
        assert_eq!(JxlEncoderSetBasicInfo(enc, &info), ENC_SUCCESS);
        let mut srgb: ColorEncoding = zeroed();
        JxlColorEncodingSetToSRGB(&mut srgb, 0);
        assert_eq!(JxlEncoderSetColorEncoding(enc, &srgb), ENC_SUCCESS);
        let frame = JxlEncoderFrameSettingsCreate(enc, null());
        assert_eq!(JxlEncoderSetFrameLossless(frame, 1), ENC_SUCCESS);
        let format = PixelFormat { num_channels: 4, data_type: TYPE_UINT8, endianness: 0, align: 0 };
        assert_eq!(JxlEncoderAddImageFrame(frame, &format, px.as_ptr().cast(), px.len()), ENC_SUCCESS);
        JxlEncoderCloseInput(enc);
        let (mut next, mut left) = (out.as_mut_ptr(), out.len());
        assert_eq!(JxlEncoderProcessOutput(enc, &mut next, &mut left), ENC_SUCCESS);
        JxlEncoderDestroy(enc);
        out.truncate(out.len() - left);
    }
    out
}

/// Colours multiplied by their alpha are laid on the page as they are meant:
/// colour + page * (1 - alpha). (Python multiplies them again.)
#[test]
fn premultiplied_colours_are_not_multiplied_twice() {
    let (w, h) = (256u32, 4u32);
    // The colour (200, 120, 40) at every alpha.
    let colour = [200u32, 120, 40];
    let px: Vec<u8> = (0..w * h).flat_map(|i| {
        let a = i % w;
        colour.map(|c| ((c * a + 127) / 255) as u8).into_iter().chain([a as u8])
    }).collect();
    let path = temp("premultiplied.jxl");
    fs::write(&path, premultiplied(&px, w, h)).unwrap();
    let (_, got, _) = load(&path, PLENTY).unwrap();
    let _ = fs::remove_file(&path);
    for a in 0..w {
        for k in 0..3 {
            let want = (colour[k] * a + dfv_engine::PAGE[k] as u32 * (255 - a) + 127) / 255;
            let shown = got[(a as usize) * 3 + k] as u32;
            assert!(want.abs_diff(shown) <= 1, "alpha {a}: {shown} for {want}");
        }
    }
}
