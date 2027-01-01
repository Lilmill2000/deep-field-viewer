//! The WebP writer (PHASE5_DESIGN 5.1, P5-10): the frame is what libwebp
//! writes in one go, byte for byte, with any number of threads, of any size
//! and content; the chunks round it; several at once; every request for memory
//! refused once; memory that runs out.
//! `tests_native/test_convert_webp.py` holds the files against Python's,
//! `export_cancel.rs` cancels it.

mod common;
#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

use std::ffi::{c_int, c_void};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use common::fixture::{load, PLENTY};
use dfv_engine::clib::webp::{dfv_webp_reference, dfv_webp_set_room, dfv_webp_user, Picture};
use dfv_engine::export::geometry::View;
use dfv_engine::export::webp::{self, Settings, Tags};
use dfv_engine::export::Refusal;
use dfv_engine::meta::Meta;
use dfv_engine::ErrorKind;

struct Noise(u32);

impl Noise {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

/// A smooth picture with `noise` levels of noise, `w` x `h`; one half of it
/// flat when `noise` is odd.
fn picture(w: usize, h: usize, noise: u32) -> Vec<u8> {
    let mut x = Noise(0x9E37_79B9 ^ (w * 7919 + h) as u32);
    let mut px = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let n = if noise == 0 || (noise % 2 == 1 && col < w / 2) { 0 } else { x.next() % noise };
            px.extend([col * 200 / w, row * 200 / h, (col + row) * 200 / (w + h)].map(|v| (v as u32 + n).min(255) as u8));
        }
    }
    px
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dfv-export-webp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// As `dfv_app` has it (main.rs): what is small and refused is answered from what is held
/// back. (On Windows on Arm the C libraries take from the same heap as Rust, and empty it;
/// GitHub, 2026-12-29: 288 and 600 bytes were refused, which ended the child. Linux and
/// macOS: `job`.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const TAGS: Tags = Tags { icc: None, ppi: 96.0, meta: &Meta::NONE };

fn view(px: &[u8], w: usize) -> View<'_> {
    View { data: px, stride: w * 3, w: w as u32, h: (px.len() / 3 / w) as u32 }
}

fn write(to: &Path, px: &[u8], w: usize, settings: Settings, threads: usize) -> Result<Vec<u8>, Refusal> {
    webp::write(to, &view(px, w), settings, TAGS, threads, &AtomicI32::new(0))?;
    Ok(std::fs::read(to).unwrap())
}

unsafe extern "C" fn collect(data: *const u8, size: usize, picture: *const Picture) -> c_int {
    // SAFETY: the Vec handed to dfv_webp_reference.
    unsafe { (*(dfv_webp_user(picture) as *mut Vec<u8>)).extend_from_slice(if size == 0 { &[] } else { std::slice::from_raw_parts(data, size) }) };
    1
}

/// libwebp's own file.
fn reference(px: &[u8], w: usize, s: Settings) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let user = &raw mut out as *mut c_void;
    let h = (px.len() / 3 / w) as c_int;
    // SAFETY: `w` x `h` pixels, and a Vec that is there.
    let e = unsafe { dfv_webp_reference(px.as_ptr(), w * 3, w as c_int, h, s.lossless as c_int, s.quality, s.method, collect, user) };
    assert_eq!(e, 0);
    out
}

/// The chunks of a file, whose sizes must add up.
fn chunks(file: &[u8]) -> Vec<(&[u8], &[u8])> {
    let u32_at = |i: usize| u32::from_le_bytes(file[i..i + 4].try_into().unwrap()) as usize;
    assert!(&file[..4] == b"RIFF" && &file[8..12] == b"WEBP" && u32_at(4) == file.len() - 8);
    let (mut at, mut out) = (12, Vec::new());
    while at < file.len() {
        let size = u32_at(at + 4);
        out.push((&file[at..at + 4], &file[at + 8..at + 8 + size]));
        at += 8 + size.next_multiple_of(2);
    }
    assert_eq!(at, file.len());
    out
}

fn same_as_libwebp(px: &[u8], w: usize, quality: i64, lossless: bool, threads: &[usize], d: &Path) {
    let settings = Settings::new(quality, lossless);
    let want = reference(px, w, settings);
    let want = chunks(&want);
    assert_eq!(want.len(), 1);
    for &n in threads {
        let file = write(&d.join("n"), px, w, settings, n).unwrap();
        let got = chunks(&file);
        let names: Vec<&[u8]> = got.iter().map(|c| c.0).collect();
        assert_eq!(names, [b"VP8X", want[0].0, b"EXIF"]);
        assert!(got[1].1 == want[0].1, "{w} px wide, quality {quality}, {n} threads: not libwebp's bytes");
    }
}

/// Of sizes round the macroblocks' (16), and narrower than the rows' lag.
#[test]
fn with_loss_the_frame_is_libwebp_s() {
    let d = folder("lossy");
    let sizes = [(1, 1), (2, 3), (16, 16), (17, 15), (33, 700), (700, 33), (129, 257), (15, 2100), (1601, 1203)];
    for (w, h) in sizes {
        for noise in [0, 9, 200] {
            let px = picture(w, h, noise);
            for quality in [1, 50, 90, 100] {
                same_as_libwebp(&px, w, quality, false, &[1, 3, 8], &d);
            }
        }
    }
    // Large enough for libwebp's counters to be halved many times over.
    same_as_libwebp(&picture(4100, 3000, 60), 4100, 97, false, &[1, 2, 8], &d);
    // One colour, and nothing but noise.
    for px in [vec![130; 1000 * 800 * 3], { let mut x = Noise(5); (0..1000 * 800 * 3).map(|_| (x.next() >> 11) as u8).collect() }] {
        for quality in [1, 90, 100] {
            same_as_libwebp(&px, 1000, quality, false, &[1, 8], &d);
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Pictures that take each its own way through `webp_lossless.c`, large enough
/// for its threads: copies from near and from far (that meet the longest
/// match), flat parts that go over the threads' borders, few colours, stars.
fn kinds(w: usize, h: usize) -> Vec<(&'static str, Vec<u8>)> {
    let mut x = Noise(77);
    let glyphs: Vec<u8> = (0..64 * 24 * 3).map(|_| if x.next() % 3 == 0 { (x.next() % 90) as u8 } else { 250 }).collect();
    let each = |f: &mut dyn FnMut(usize, usize) -> [u8; 3]| (0..w * h).flat_map(|i| f(i % w, i / w)).collect::<Vec<u8>>();
    let mut y = Noise(5);
    let mut z = Noise(6);
    vec![
        ("noise", picture(w, h, 200)),
        ("half flat", picture(w, h, 9)),
        ("flat", vec![201; w * h * 3]),
        ("flat but one", each(&mut |c, r| if (c, r) == (w / 3, h / 2) { [1, 2, 3] } else { [90, 91, 92] })),
        ("text", each(&mut |c, r| {
            let g = ((r % 24) * 64 + (c + r / 24 * 5) % 64) * 3;
            [glyphs[g], glyphs[g + 1], glyphs[g + 2]]
        })),
        ("few greys", each(&mut |c, r| [(((c * c / 900 + r * r / 700) >> 6) % 13 * 20) as u8; 3])),
        ("an index each", each(&mut |c, r| [(((c / 3 * 7) ^ (r / 5 * 3)) % 32 * 7) as u8, ((c + r) / 90 % 6 * 50) as u8, 90])),
        ("few colours", each(&mut |c, r| [[0, 0, 0], [255, 0, 9], [9, 200, 31], [7, 7, 7]][(c / 9 + r / 7 * 3) % 4])),
        ("rows again", {
            let few = picture(w, 97, 60);
            few.iter().copied().cycle().take(w * h * 3).collect()
        }),
        ("bands", each(&mut |c, r| if r / 50 % 2 == 0 { [10, 20, 30] } else { [(c % 251) as u8, (y.next() % 250) as u8, (r % 200) as u8] })),
        ("stars", each(&mut |_, _| {
            let n = z.next();
            if n % 1500 == 0 { [250, (n >> 12) as u8, 200] } else { [(n >> 8 & 3) as u8, (n >> 10 & 3) as u8 + 2, (n >> 14 & 7) as u8] }
        })),
    ]
}

#[test]
fn without_loss_every_thread_has_its_part_in_the_same_frame() {
    let d = folder("lossless-threads");
    for (w, h, threads) in [(1301, 1000, &[1, 2, 3, 8, 32][..]), (16_383, 90, &[3, 8]), (61, 16_383, &[3, 8])] {
        for (kind, px) in kinds(w, h) {
            println!("{kind} {w} x {h}");
            same_as_libwebp(&px, w, 90, true, threads, &d);
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn without_loss_the_frame_is_libwebp_s() {
    let d = folder("lossless");
    let few: Vec<u8> = (0..900 * 700).flat_map(|i| [[0, 0, 0], [255, 0, 9], [9, 200, 31]][(i / 37 + i / 9000) % 3]).collect();
    same_as_libwebp(&few, 900, 90, true, &[1, 8], &d);
    for (w, h) in [(1, 1), (2, 3), (17, 15), (33, 700), (700, 33), (1601, 1203)] {
        for noise in [0, 9, 200] {
            let px = picture(w, h, noise);
            same_as_libwebp(&px, w, 90, true, &[1, 3, 8], &d);
            let (_, got, _) = load(&d.join("n"), PLENTY).unwrap();
            assert!(got == px, "{w} x {h}: not the pixels that were saved");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_crop_is_read_in_place_and_the_chunks_are_in_order() {
    let d = folder("crop");
    let (w, h) = (1500, 1300);
    let px = picture(w, h, 9);
    let (x0, y0, cw, ch) = (131, 77, 901, 1100);
    let copied: Vec<u8> = (y0..y0 + ch).flat_map(|y| px[(y * w + x0) * 3..][..cw * 3].iter().copied()).collect();
    for lossless in [false, true] {
        let settings = Settings::new(90, lossless);
        let crop = View { data: &px[(y0 * w + x0) * 3..], stride: w * 3, w: cw as u32, h: ch as u32 };
        // (A profile of an odd length: a byte is added.)
        let tags = Tags { icc: Some(&[7; 301]), ppi: 300.0, meta: &Meta::NONE };
        webp::write(&d.join("crop"), &crop, settings, tags, 8, &AtomicI32::new(0)).unwrap();
        let file = std::fs::read(d.join("crop")).unwrap();
        let plain = write(&d.join("copy"), &copied, cw, settings, 8).unwrap();
        let (a, b) = (chunks(&file), chunks(&plain));
        assert_eq!((a[0].1[0], b[0].1[0]), (0x28, 0x08));
        assert_eq!(a[0].1[4..], [0x84, 3, 0, 0x4B, 4, 0]);
        assert!(a[1] == (b"ICCP", &[7; 301]) && a[2] == b[1] && a[3].0 == b"EXIF");
        assert_eq!(a[3].1.len(), 186);
        let (store, _, _) = load(&d.join("crop"), PLENTY).unwrap();
        assert_eq!((store.header().width, store.header().height), (cw as u32, ch as u32));
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn several_at_once() {
    let d = folder("many");
    let (w, h) = (1500, 1100);
    let px = picture(w, h, 9);
    let want = write(&d.join("want"), &px, w, Settings::new(90, false), 8).unwrap();
    std::thread::scope(|s| {
        for i in 0..4 {
            let (d, px, want) = (&d, &px, &want);
            s.spawn(move || {
                for _ in 0..10 {
                    assert!(&write(&d.join(i.to_string()), px, w, Settings::new(90, false), 8).unwrap() == want);
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_folder_that_is_not_there_is_an_io_error() {
    let gone = std::env::temp_dir().join("dfv-export-webp-not-there").join("a.webp");
    assert!(matches!(write(&gone, &picture(9, 9, 0), 9, Settings::new(90, false), 1), Err(Refusal::Words(e)) if e.kind == ErrorKind::FileNotFound));
}

const CHILD: &str = "DFV_TEST_EXPORT_WEBP_CHILD";

/// The request that is refused, and how many there were.
static REFUSED: AtomicUsize = AtomicUsize::new(usize::MAX);
static ASKED: AtomicUsize = AtomicUsize::new(0);

extern "C" fn all_but_one(_size: usize) -> bool {
    ASKED.fetch_add(1, Ordering::Relaxed) != REFUSED.load(Ordering::Relaxed)
}

/// Run only as the child of `any_request_for_memory_may_be_refused`: one
/// request after the other is refused, each in an encode of its own.
#[test]
fn refusals_child() {
    if std::env::var_os(CHILD).is_none_or(|v| v != "refusals") {
        return;
    }
    let d = folder("refusals");
    let part = d.join("a.part");
    let (w, h) = (1301, 900);
    for (kind, px) in kinds(w, h) {
        // (With loss every picture goes the same way.)
        for &(lossless, threads) in &[(true, 1), (true, 8), (false, 8)][..if kind == "noise" { 3 } else { 2 }] {
            let settings = Settings::new(90, lossless);
            REFUSED.store(usize::MAX, Ordering::Relaxed);
            let want = write(&part, &px, w, settings, threads).unwrap();
            // SAFETY: only sets whom to ask; the writer sets its own once, before.
            unsafe { dfv_webp_set_room(Some(all_but_one)) };
            ASKED.store(0, Ordering::Relaxed);
            write(&part, &px, w, settings, threads).unwrap();
            let all = ASKED.load(Ordering::Relaxed);
            let held = job::held();
            let (mut errors, mut well) = (0, 0);
            for n in (0..all).filter(|&n| n < 60 || n + 10 >= all || n % (all / 40).max(1) == 0) {
                REFUSED.store(n, Ordering::Relaxed);
                ASKED.store(0, Ordering::Relaxed);
                match write(&part, &px, w, settings, threads) {
                    Ok(file) => {
                        assert!(file == want, "{kind}, {settings:?}: another file without request {n}");
                        well += 1;
                    }
                    Err(Refusal::Words(e)) => {
                        assert_eq!(e.kind, ErrorKind::Memory, "{kind}, {settings:?}, without request {n} of {all}: {e:?}");
                        assert!(!part.exists());
                        errors += 1;
                    }
                    Err(e) => panic!("{kind}, {settings:?}, without request {n}: {e:?}"),
                }
            }
            let left = job::held().saturating_sub(held);
            println!("{kind}, {settings:?}, {threads} threads: {all} requests; {errors} errors, {well} well without; {} KB left behind", left >> 10);
            assert!(left < 20 << 20);
        }
    }
    let _ = std::fs::remove_dir_all(&d);
    println!("child ok");
}

/// Run only as the child of `memory_that_runs_out_is_an_error_not_an_abort`:
/// saved with more and more memory to spare. (`tests_native/test_low_memory_webp_avif.py`
/// does it with the program itself, a new process each time.)
#[test]
fn low_memory_child() {
    if std::env::var_os(CHILD).is_none_or(|v| v != "memory") {
        return;
    }
    const MB: u64 = 1 << 20;
    dfv_engine::sys::guard();
    let d = folder("memory");
    let job = job::Job::of_this_process();
    let part = d.join("a.part");
    let mut memory = 0;
    for (lossless, threads, (w, h)) in [(false, 1, (3000, 2100)), (false, 8, (3000, 2100)), (true, 8, (1300, 1000))] {
        let (settings, px) = (Settings::new(90, lossless), picture(w, h, 30));
        let want = write(&part, &px, w, settings, threads).unwrap();
        let (start, held) = (job::committed(), job::held());
        let (mut spare, mut errors, mut good) = (0, 0, 0);
        while good < 3 {
            assert!(spare < 1500 * MB, "{settings:?}: still an error with {} MB to spare", spare / MB);
            job.set(Some(start + spare));
            let got = webp::write(&part, &view(&px, w), settings, TAGS, threads, &AtomicI32::new(0));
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
            spare += 3 * MB;
        }
        let left = job::held().saturating_sub(held);
        println!("{settings:?}, {threads} threads: {errors} errors, then well with {} MB to spare; {} KB left behind", spare / MB, left >> 10);
        assert!(left < 20 * MB, "{} MB left behind", left / MB);
        memory += errors;
    }
    let _ = std::fs::remove_dir_all(&d);
    assert!(memory > 5, "the limit did not hold");
    println!("child ok");
}

fn child(test: &str, which: &str) {
    let out = job::felt(&mut Command::new(std::env::current_exe().unwrap()))
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, which)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "the child failed ({}):\n{text}", out.status);
}

/// Rows whose symbols were counted: all of them, and while the first was held up.
static ROWS: AtomicUsize = AtomicUsize::new(0);
static MEANWHILE: AtomicUsize = AtomicUsize::new(0);

/// The first row's counts (1056 of 24 bytes, and some) are long in coming.
extern "C" fn the_first_is_held_up(size: usize) -> bool {
    if size / 1000 == 25 && ROWS.fetch_add(1, Ordering::Relaxed) == 0 {
        std::thread::sleep(std::time::Duration::from_millis(400));
        MEANWHILE.store(ROWS.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    true
}

/// Run only as a child. What counts take waits for the rows above: were they not
/// held back, all rows' would, of noise a third of the picture.
#[test]
fn held_up_child() {
    if std::env::var_os(CHILD).is_none_or(|v| v != "held up") {
        return;
    }
    let d = folder("held");
    let (part, settings, threads) = (d.join("a.part"), Settings::new(90, false), 4);
    let (w, h) = (1000, 3200);
    let px = picture(w, h, 200);
    let want = write(&part, &px, w, settings, threads).unwrap();
    // SAFETY: only sets whom to ask; the writer sets its own once, before.
    unsafe { dfv_webp_set_room(Some(the_first_is_held_up)) };
    assert!(write(&part, &px, w, settings, threads).unwrap() == want);
    let (all, meanwhile) = (ROWS.load(Ordering::Relaxed), MEANWHILE.load(Ordering::Relaxed));
    println!("{meanwhile} of {all} rows counted while the first was held up");
    assert_eq!(all, h / 16);
    assert!((1..=2 * threads).contains(&meanwhile));
    let _ = std::fs::remove_dir_all(&d);
    println!("child ok");
}

#[test]
fn no_more_rows_than_a_few_wait_to_be_added_up() {
    child("held_up_child", "held up");
}

#[test]
fn any_request_for_memory_may_be_refused() {
    child("refusals_child", "refusals");
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS holds no process to a limit")]
fn memory_that_runs_out_is_an_error_not_an_abort() {
    child("low_memory_child", "memory");
}
