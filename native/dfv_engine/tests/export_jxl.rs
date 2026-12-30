//! The JPEG XL writer (PHASE5_DESIGN 5.3, P5-12): what it writes opens again
//! in the engine, exact when lossless; the same bytes with any number of
//! threads and for a crop read in place; several at once; memory that runs
//! out. `tests_native/test_convert_jxl.py` holds the files against Python's,
//! `export_cancel.rs` cancels it.

mod common;
#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicI32;

use common::fixture::{load, PLENTY};
use dfv_engine::export::geometry::View;
use dfv_engine::export::jxl::{self, Settings};
use dfv_engine::export::Refusal;
use dfv_engine::ErrorKind;

/// As `dfv_app` has it (main.rs): what is small and refused is answered from what is held
/// back. (On Windows on Arm the C libraries take from the same heap as Rust, and empty it;
/// GitHub, 2026-12-29: 288 and 600 bytes were refused, which ended the child. Linux and
/// macOS: `job`.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

/// What libjxl may take: enough.
const MOST: u64 = 64 << 30;

/// A smooth picture with some noise, `w` x `h`.
fn picture(w: usize, h: usize) -> Vec<u8> {
    let mut x: u32 = 0x9E37_79B9;
    let mut px = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let noise = x % 9;
            px.extend([col * 240 / w, row * 240 / h, (col + row) * 240 / (w + h)].map(|v| (v as u32 + noise) as u8));
        }
    }
    px
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dfv-export-jxl-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write(to: &Path, px: &[u8], w: usize, settings: Settings, threads: usize) -> Result<Vec<u8>, Refusal> {
    let view = View { data: px, stride: w * 3, w: w as u32, h: (px.len() / 3 / w) as u32 };
    jxl::write(to, &view, settings, threads, MOST, &AtomicI32::new(0))?;
    Ok(std::fs::read(to).unwrap())
}

/// Around the sizes of libjxl's groups (256) and of the pieces it fetches
/// (2048), and the smallest.
#[test]
fn what_it_writes_opens_again() {
    let d = folder("again");
    let sizes = [(1, 1), (3, 2), (9, 300), (257, 256), (700, 500), (2048, 2048), (2049, 70), (90, 4100), (4099, 2060)];
    for (w, h) in sizes {
        let px = picture(w, h);
        for quality in [100, 95, 60, 1] {
            let out = d.join(format!("{w}x{h}-{quality}.jxl"));
            write(&out, &px, w, Settings::new(quality, false), 8).unwrap();
            let (store, got, _) = load(&out, PLENTY).unwrap();
            assert_eq!((store.header().width as usize, store.header().height as usize), (w, h));
            let mean = got.iter().zip(&px).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / px.len() as f64;
            match quality {
                100 => assert!(got == px, "{w}x{h}: lossless, and not the same"),
                // (A few pixels far apart come out as one colour.)
                _ if w * h < 100 => {}
                1 => assert!(mean < 25.0, "{w}x{h}, quality 1: off by {mean} on average"),
                _ => assert!(mean < 6.0, "{w}x{h}, quality {quality}: off by {mean} on average"),
            }
            std::fs::remove_file(&out).unwrap();
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_same_bytes_with_any_number_of_threads_and_in_place() {
    let d = folder("threads");
    let (w, h) = (4500, 2300);
    let px = picture(w, h);
    // The crop, copied out.
    let (x0, y0, cw, ch) = (131, 77, 2700, 2100);
    let copied: Vec<u8> = (y0..y0 + ch).flat_map(|y| px[(y * w + x0) * 3..][..cw * 3].iter().copied()).collect();
    for settings in [Settings::new(90, false), Settings::new(90, true)] {
        let one = write(&d.join("1"), &px, w, settings, 1).unwrap();
        for threads in [3, 8] {
            assert!(write(&d.join("n"), &px, w, settings, threads).unwrap() == one, "{settings:?}, {threads} threads");
        }
        let view = View { data: &px[(y0 * w + x0) * 3..], stride: w * 3, w: cw as u32, h: ch as u32 };
        jxl::write(&d.join("crop"), &view, settings, 8, MOST, &AtomicI32::new(0)).unwrap();
        assert!(std::fs::read(d.join("crop")).unwrap() == write(&d.join("copy"), &copied, cw, settings, 8).unwrap());
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn several_at_once() {
    let d = folder("many");
    let (w, h) = (2300, 1100);
    let px = picture(w, h);
    let want = write(&d.join("want"), &px, w, Settings::new(90, false), 8).unwrap();
    std::thread::scope(|s| {
        for i in 0..4 {
            let (d, px, want) = (&d, &px, &want);
            s.spawn(move || {
                for _ in 0..5 {
                    assert!(&write(&d.join(i.to_string()), px, w, Settings::new(90, false), 8).unwrap() == want);
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_folder_that_is_not_there_is_an_io_error() {
    let gone = std::env::temp_dir().join("dfv-export-jxl-not-there").join("a.jxl");
    assert!(matches!(write(&gone, &picture(9, 9), 9, Settings::new(90, false), 1), Err(Refusal::Words(e)) if e.kind == ErrorKind::FileNotFound));
}

const CHILD: &str = "DFV_TEST_EXPORT_JXL_CHILD";

/// Run only as the child of `memory_that_runs_out_is_an_error_not_an_abort`:
/// saved with more and more memory to spare. (`tests_native/test_low_memory_jxl.py`
/// does it with the program itself, a new process each time.)
#[test]
fn low_memory_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    const MB: u64 = 1 << 20;
    dfv_engine::sys::guard();
    let d = folder("memory");
    let job = job::Job::of_this_process();
    let (w, h) = (3000, 2100);
    let px = picture(w, h);
    let part = d.join("a.part");
    let mut memory = 0;
    for (settings, threads) in [(Settings::new(90, false), 1), (Settings::new(90, false), 8), (Settings::new(90, true), 8)] {
        let want = write(&part, &px, w, settings, threads).unwrap();
        let (start, held) = (job::committed(), job::held());
        let (mut spare, mut errors, mut good) = (0, 0, 0);
        while good < 3 {
            assert!(spare < 1500 * MB, "{settings:?}: still an error with {} MB to spare", spare / MB);
            job.set(Some(start + spare));
            let view = View { data: &px, stride: w * 3, w: w as u32, h: h as u32 };
            let got = jxl::write(&part, &view, settings, threads, MOST, &AtomicI32::new(0));
            job.set(None);
            match got {
                Ok(()) => {
                    assert!(std::fs::read(&part).unwrap() == want, "{settings:?}: another file with little memory");
                    good += 1;
                }
                Err(Refusal::Words(e)) => {
                    assert_eq!(e.kind, ErrorKind::Memory, "{settings:?}, {} MB to spare: {e:?}", spare / MB);
                    assert!(!part.exists(), "{settings:?}: the .part stayed");
                    (errors, good) = (errors + 1, 0);
                }
                Err(other) => panic!("{settings:?}, {} MB to spare: {other:?}", spare / MB),
            }
            spare += 12 * MB;
        }
        let left = job::held().saturating_sub(held);
        println!("{settings:?}, {threads} threads: {errors} errors, then well with {} MB to spare; {} KB left behind", spare / MB, left >> 10);
        assert!(left < 40 * MB, "{} MB left behind", left / MB);
        memory += errors;
    }
    let _ = std::fs::remove_dir_all(&d);
    assert!(memory > 5, "the limit did not hold");
    println!("child ok");
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS holds no C library to a limit")]
fn memory_that_runs_out_is_an_error_not_an_abort() {
    let out = job::felt(&mut Command::new(std::env::current_exe().unwrap()))
        .args(["--exact", "low_memory_child", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "the child failed ({}):\n{text}", out.status);
}
