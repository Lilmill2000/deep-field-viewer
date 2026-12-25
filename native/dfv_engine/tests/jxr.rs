//! P6-F12: JPEG XR read and written on every system.
//!
//! - Lossless: every pixel back, from 1 x 1 up, and a crop that is read in place.
//! - The same bytes on any number of threads (of lossy files on Windows on any
//!   from four on, and on any below: those are its own encoder's).
//! - A quality has the loss it stands for; the profile and the resolution
//!   come back.
//! - A full disk is an error in words; a cancel leaves no file.
//! - Damaged files end in words or as a picture, and soon.
//!
//! (The two readers against each other, and what is written with transparency
//! or more bits: src/rare/jxr/tests.rs.) The files are kept in
//! native/target/jxr-writer with the pixels beside them: `fixtures/check_jxr.py`
//! has jxrlib and Windows' codec read them, and compares them with the files
//! Python writes.

mod common;
#[path = "common/tries.rs"]
mod tries;

use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use common::fixture::{self, load, PLENTY};
use dfv_engine::export::extra::{self, Out, Page, Pixels};
use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, formats, Refusal, Request};
use dfv_engine::{plain_words, Doing, ErrorKind, How, Store};

fn folder() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("jxr-writer");
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Numbers that look random, the same in every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 16
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Look {
    /// Slow changes, edges and a little grain.
    Photo,
    /// The same without colour.
    Grey,
    Noise,
    /// Pure colours next to each other.
    Extreme,
    Black,
}

const LOOKS: [Look; 5] = [Look::Photo, Look::Grey, Look::Noise, Look::Extreme, Look::Black];

fn picture(look: Look, w: u32, h: u32) -> Vec<u8> {
    let mut dice = Dice(w as u64 * 65537 + h as u64 + 1);
    let mut v = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h {
        for x in 0..w {
            let r = dice.roll();
            let (fx, fy) = (x as f32, y as f32);
            let edge = ((x / 97 + y / 61) % 3) as f32 * 30.0;
            let grain = (r % 9) as f32;
            let base = 90.0 + 50.0 * (fx / 71.0).sin() * (fy / 43.0).cos() + 12.0 * (fx / 3.0 + fy / 7.0).sin();
            v.extend(match look {
                Look::Photo => [base + edge + grain, base * 0.8 + edge + grain * 0.7, 40.0 + base * 0.5 + grain].map(|v| v.clamp(0.0, 255.0) as u8),
                Look::Grey => [(base + edge + grain) as u8; 3],
                Look::Noise => [r as u8, (r >> 8) as u8, (r >> 16) as u8],
                Look::Extreme => [r as u8 & 1, (r >> 8) as u8 & 1, (x + y) as u8 & 1].map(|b| b * 255),
                Look::Black => [0; 3],
            });
        }
    }
    v
}

fn view(data: &[u8], w: u32, h: u32) -> View<'_> {
    View { data, stride: w as usize * 3, w, h }
}

fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    (extra::of("jxr").unwrap().write.unwrap())(page, out)
}

fn to_memory(page: &Page) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    write(page, &mut out).unwrap();
    out.into_inner()
}

/// The mean squared error.
fn loss(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a.iter().zip(b).map(|(a, b)| (a.abs_diff(*b) as u64).pow(2)).sum();
    sum as f64 / a.len() as f64
}

#[test]
fn it_is_ready_everywhere() {
    assert!(extra::ready("jxr") && dfv_engine::kinds::of(dfv_engine::Kind::JpegXr).unwrap().ready());
    let f = formats::save("jxr").unwrap();
    assert!(f.lossless && f.icc && f.quality == 90);
}

#[test]
fn lossless_is_exact() {
    let sizes = [
        (1, 1), (1, 2), (2, 1), (5, 7), (15, 17), (16, 16), (17, 15), (1, 999), (999, 1), (64, 64), (127, 63), (333, 211),
        (512, 128), (1030, 700), (40_000, 3), (3, 33_000), (65_535, 2),
    ];
    for (n, (w, h)) in sizes.into_iter().enumerate() {
        for look in LOOKS {
            let pixels = picture(look, w, h);
            let page = Page { lossless: true, threads: 1 + n % 4, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
            let name = format!("{w}x{h}-{look:?}").to_lowercase();
            let path = folder().join(format!("{name}.jxr"));
            extra::save(&path, "jxr", &page).unwrap();
            std::fs::write(folder().join(format!("{name}.rgb")), &pixels).unwrap();
            let (store, read, outcome) = load(&path, PLENTY).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(outcome.warning, None, "{name}");
            let hd = store.header();
            assert_eq!((hd.width, hd.height, hd.grey), (w, h, matches!(look, Look::Grey | Look::Black)), "{name}");
            assert!(read == pixels, "{name}: other pixels");
        }
    }
}

/// Quality 100 is lossless, as in Python.
#[test]
fn the_best_quality_is_lossless() {
    let pixels = picture(Look::Photo, 300, 200);
    let page = Page::new(Pixels::Plain(view(&pixels, 300, 200)));
    assert!(to_memory(&Page { quality: 100, ..page }) == to_memory(&Page { lossless: true, ..page }));
}

/// A crop is read from the bigger picture's rows: the file is the one its own
/// pixels alone make, on any number of threads.
#[test]
fn a_crop_is_read_in_place() {
    let (w, h) = (2501u32, 1603u32);
    for look in [Look::Photo, Look::Grey] {
        let pixels = picture(look, w, h);
        let crop = view(&pixels, w, h).crop(7, 11, 2101, 1407);
        let alone: Vec<u8> =
            (0..crop.h as usize).flat_map(|y| &crop.data[y * crop.stride..][..crop.w as usize * 3]).copied().collect();
        for quality in [30, 90, 100] {
            let want = |threads| to_memory(&Page { threads, quality, ..Page::new(Pixels::Plain(view(&alone, crop.w, crop.h))) });
            let (one, four) = (want(1), want(4));
            assert!(one == four || cfg!(windows) && quality < 100, "{look:?}, quality {quality}");
            for (threads, want) in [(1, &one), (3, &one), (5, &four), (16, &four)] {
                let got = to_memory(&Page { threads, quality, ..Page::new(Pixels::Plain(crop)) });
                assert!(got == *want, "{look:?}, quality {quality} on {threads} threads");
            }
        }
    }
}

/// More quality is never a smaller file nor a greater loss. (`check_jxr.py`
/// compares with Python's files.)
#[test]
fn a_quality_is_what_it_says() {
    let pictures = [(Look::Photo, 1600, 1100), (Look::Grey, 1500, 1000), (Look::Noise, 900, 700), (Look::Photo, 300, 211), (Look::Photo, 23, 41)];
    for (look, w, h) in pictures {
        let pixels = picture(look, w, h);
        let name = format!("{w}x{h}-{look:?}").to_lowercase();
        std::fs::write(folder().join(format!("{name}.rgb")), &pixels).unwrap();
        let (mut before, mut lost) = (0, f64::INFINITY);
        for quality in [1, 20, 50, 70, 80, 90, 95, 99] {
            let path = folder().join(format!("{name}-q{quality}.jxr"));
            extra::save(&path, "jxr", &Page { quality, threads: 4, ..Page::new(Pixels::Plain(view(&pixels, w, h))) }).unwrap();
            let bytes = std::fs::metadata(&path).unwrap().len();
            let (_, read, outcome) = load(&path, PLENTY).unwrap();
            assert_eq!(outcome.warning, None);
            let now = loss(&pixels, &read);
            println!("{name}, quality {quality}: mean squared error {now:.3} in {bytes} bytes");
            assert!(bytes >= before, "{name}: quality {quality} has {bytes} bytes, the one before {before}");
            assert!(now <= lost, "{name}: quality {quality} loses {now}, the one before {lost}");
            (before, lost) = (bytes, now);
        }
        assert!(lost < 1.0, "{name}: {lost}");
    }
}

/// A picture of greys is saved as grey, without a profile, and the words about its
/// colours say so; of one with colours they are as for any format.
#[test]
fn the_words_about_the_colours_are_true() {
    let (w, h) = (90u32, 70u32);
    for look in [Look::Photo, Look::Grey] {
        let from = folder().join("words.ppm");
        std::fs::write(&from, [format!("P6\n{w} {h}\n255\n").as_bytes(), &picture(look, w, h)].concat()).unwrap();
        for threads in [1, 4] {
            let store = std::sync::Arc::new(Store::open_to_save(&from, PLENTY, How::default()).unwrap());
            let to = folder().join("words.jxr");
            let req = Request { threads, ..Request::new(formats::save("jxr").unwrap()) };
            let saved = export::save(&store, &req, &to, &AtomicI32::new(0)).unwrap();
            let (words, tagged) = match look {
                Look::Grey => ("no profile in source; saved as grey, without a profile", false),
                _ => ("no profile in source; tagged as sRGB", true),
            };
            assert_eq!((saved.colour.as_str(), load(&to, PLENTY).unwrap().0.header().icc.is_some()), (words, tagged));
        }
    }
    for (words, without) in [
        ("kept sRGB IEC61966-2.1", "sRGB IEC61966-2.1 in source; saved as grey, without a profile"),
        ("converted Dot Gain 20% to sRGB", "converted Dot Gain 20% to sRGB; saved as grey, without a profile"),
        ("X can't be used; pixels unchanged, tagged as sRGB", "X can't be used; pixels unchanged; saved as grey, without a profile"),
    ] {
        assert_eq!(extra::jxr::words_without_profile(words, false), without);
    }
}

#[test]
fn the_profile_and_the_resolution_come_back() {
    let (w, h) = (500u32, 300u32);
    let icc = std::fs::read(fixture::dir().join("jp2_icc_adobe.jp2")).unwrap();
    let at = icc.windows(4).position(|b| b == b"acsp").unwrap() - 36;
    let len = u32::from_be_bytes(icc[at..at + 4].try_into().unwrap()) as usize;
    let icc = &icc[at..at + len];
    let path = folder().join("facts.jxr");
    for look in [Look::Photo, Look::Grey] {
        let pixels = picture(look, w, h);
        for lossless in [true, false] {
            for (icc, ppi) in [(None, 96.0), (Some(icc), 300.0), (None, 72.5), (Some(icc), 1.0), (None, 299.999), (None, 9600.0)] {
                let page = Page { icc, ppi, lossless, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
                extra::save(&path, "jxr", &page).unwrap();
                let (store, read, _) = load(&path, PLENTY).unwrap();
                assert_eq!(store.header().icc.as_deref(), icc);
                // (Grey numbers of another colour space than sRGB stay colours.)
                assert_eq!(store.header().grey, look == Look::Grey && icc.is_none());
                let got = store.header().ppi.unwrap();
                assert!((got / ppi - 1.0).abs() < 1e-6, "{ppi} ppi came back as {got}");
                assert!(!lossless || read == pixels);
            }
            // Without a resolution there is none.
            for ppi in [0.0, f64::NAN, -5.0] {
                let page = Page { ppi, lossless, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
                extra::save(&path, "jxr", &page).unwrap();
                assert_eq!(load(&path, PLENTY).unwrap().0.header().ppi, None);
            }
        }
    }
}

/// Swallows what is written, and fails once it is full as a disk does.
struct Disk {
    room: u64,
    held: u64,
}

impl Write for Disk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.held + buf.len() as u64 > self.room {
            // ERROR_DISK_FULL, ENOSPC
            return Err(io::Error::from_raw_os_error(if cfg!(windows) { 112 } else { 28 }));
        }
        self.held += buf.len() as u64;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Disk {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Ok(self.held)
    }
}

#[test]
fn what_can_t_be_done_is_said_in_words() {
    let (w, h) = (901u32, 701u32);
    let pixels = picture(Look::Noise, w, h);
    for lossless in [true, false] {
        let page = Page { threads: 4, lossless, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
        for room in [0, 1000] {
            let Err(Refusal::Words(e)) = write(&page, &mut Disk { room, held: 0 }) else { panic!("written") };
            let said = plain_words(&e, Doing::Save);
            assert!(said.contains("The disk is full"), "{said}");
        }
        for (w, h) in [(0, 5), (5, 0), (0, 0)] {
            let page = Page { lossless, ..Page::new(Pixels::Plain(View { data: &[0; 15], stride: 15, w, h })) };
            let Err(Refusal::Words(e)) = write(&page, &mut Cursor::new(Vec::new())) else { panic!("took {w} x {h}") };
            assert!(e.reason.contains("the picture has no pixels"), "{}", e.reason);
        }
        let part = folder().join("stopped.part");
        let page = Page { cancel: &AtomicI32::new(1), ..page };
        assert!(matches!(extra::save(&part, "jxr", &page), Err(Refusal::Cancelled)) && !part.exists());
    }
}

/// A cancel is heard while the picture is coded, which takes one thread a second and more
/// here: soon after it, wherever that is, and no file stays.
#[test]
fn a_cancel_stops_the_coding() {
    let (w, h) = (6000u32, 4000u32);
    let pixels = picture(Look::Noise, w, h);
    let part = folder().join("cancelled.part");
    for threads in [1, 2, 8] {
        let page = Page { threads, lossless: true, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
        let began = Instant::now();
        extra::save(&part, "jxr", &page).unwrap();
        let whole = began.elapsed();
        std::fs::remove_file(&part).unwrap();
        for share in [0.1, 0.4, 0.7] {
            let what = format!("JPEG XR on {threads} threads, cancelled at {share} of {whole:?}");
            tries::within(&what, Duration::from_millis(100), threads, || {
                let cancel = AtomicI32::new(0);
                std::thread::scope(|s| {
                    let asked = s.spawn(|| {
                        std::thread::sleep(whole.mul_f64(share));
                        let now = Instant::now();
                        cancel.store(1, Ordering::Release);
                        now
                    });
                    let ended = extra::save(&part, "jxr", &Page { cancel: &cancel, ..page });
                    let asked = asked.join().unwrap();
                    if ended.is_ok() {
                        // (It was faster this time.)
                        std::fs::remove_file(&part).unwrap();
                        return None;
                    }
                    assert!(matches!(ended, Err(Refusal::Cancelled)) && !part.exists(), "{ended:?}");
                    println!("{what}: stopped after {:?}", asked.elapsed());
                    Some(asked.elapsed())
                })
            });
        }
    }
}

/// Files with bytes changed, cut out or put in: each ends in words or as a
/// picture, within 3 s and without taking the program down. `DFV_DAMAGED` says
/// how many of them (300 unless told).
#[test]
fn damaged_files_end_in_words_or_a_picture() {
    let n: usize = std::env::var("DFV_DAMAGED").ok().and_then(|n| n.parse().ok()).unwrap_or(300);
    let mut whole: Vec<(String, Vec<u8>)> = std::fs::read_dir(fixture::dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "jxr"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()))
        .collect();
    whole.sort();
    for (look, quality) in [(Look::Photo, 90), (Look::Photo, 100), (Look::Grey, 40), (Look::Noise, 60)] {
        let pixels = picture(look, 700, 500);
        whole.push((format!("own-{look:?}-{quality}"), to_memory(&Page { quality, ..Page::new(Pixels::Plain(view(&pixels, 700, 500))) })));
    }
    let path = std::env::temp_dir().join(format!("dfv-jxr-damaged-{}.jxr", std::process::id()));
    let mut dice = Dice(20_261_222);
    let (mut opened, mut worst) = (0, (Duration::ZERO, 0));
    for i in 0..n {
        let (name, sound) = &whole[i % whole.len()];
        let mut data = sound.clone();
        // Half of them in the first 300 bytes, where the directory and the headers are.
        for _ in 0..1 + dice.roll() % 4 {
            let reach = if dice.roll() % 2 == 0 { data.len().min(300) } else { data.len() };
            let at = dice.roll() as usize % reach.max(1);
            match dice.roll() % 5 {
                0 if data.len() > 8 => data.truncate(at.max(4)),
                1 => drop(data.splice(at..(at + 1 + dice.roll() as usize % 9).min(data.len()), [])),
                2 => data.insert(at, dice.roll() as u8),
                3 => data[at] ^= 1 << (dice.roll() % 8),
                _ => data[at] = dice.roll() as u8,
            }
            if data.is_empty() {
                break;
            }
        }
        std::fs::write(&path, &data).unwrap();
        let timed = || {
            let begun = Instant::now();
            (load(&path, PLENTY), begun.elapsed())
        };
        let (ended, mut took) = timed();
        if took > Duration::from_secs(1) {
            // (A full PC can hold any of them up, but not twice.)
            took = took.min(timed().1);
        }
        worst = worst.max((took, i));
        match ended {
            Ok(_) => opened += 1,
            Err(e) => {
                assert!(e.kind != ErrorKind::Internal, "{i} ({name}): {e:?}");
                assert!(!plain_words(&e, Doing::Read).is_empty());
            }
        }
        assert!(took < Duration::from_secs(3), "{i} ({name}): {took:?}");
    }
    let name = &whole[worst.1 % whole.len()].0;
    println!("{n} damaged files: {opened} open, the longest took {:?} (number {}, {name})", worst.0, worst.1);
    let _ = std::fs::remove_file(&path);
}

/// `cargo test --release -p dfv_engine --test jxr -- --ignored --nocapture speed`
/// How long the writer takes, to memory, on the picture named by DFV_PHOTO,
/// else a made one of 18 megapixels.
#[test]
#[ignore]
fn speed() {
    let (pixels, w, h) = match std::env::var_os("DFV_PHOTO") {
        Some(path) => {
            let (store, px, _) = load(&PathBuf::from(path), PLENTY).unwrap();
            (px, store.header().width, store.header().height)
        }
        None => (picture(Look::Photo, 5202, 3464), 5202, 3464),
    };
    let mut out = Cursor::new(vec![0u8; pixels.len()]);
    for quality in [100, 90] {
        for threads in [1, 2, 4, 16, 32] {
            let page = Page { threads, quality, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
            let mut took: Vec<Duration> = (0..5)
                .map(|_| {
                    out.set_position(0);
                    let begun = Instant::now();
                    write(&page, &mut out).unwrap();
                    begun.elapsed()
                })
                .collect();
            took.sort();
            println!("quality {quality}, {threads} threads: {:?}, at best {:?}; {} bytes", took[2], took[0], out.position());
        }
    }
}
