//! P6-W4: the JPEG 2000 writer.
//!
//! - Lossless: every pixel back through the engine's reader and through
//!   OpenJPEG's decoder, from 1 x 1 up, with the pictures that ask most of
//!   the numbers, and a crop that is read in place.
//! - The same bytes on any number of threads.
//! - A quality has the loss it stands for; the profile and the resolution
//!   come back.
//! - A full disk is an error in words; a cancel leaves no file and is quick.
//!
//! The files are kept in native/target/jp2-writer with the pixels beside
//! them: `fixtures/check_jp2.py` has Python read them, and compares them with
//! the files Python writes.

mod common;
#[path = "common/jpeg2000.rs"]
mod jpeg2000;
#[path = "common/tries.rs"]
mod tries;

use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::fixture::{load, PLENTY};
use dfv_engine::export::extra::{self, Out, Page, Pixels};
use dfv_engine::export::geometry::View;
use dfv_engine::export::Refusal;
use dfv_engine::{plain_words, Doing};

fn folder() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("jp2-writer");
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
    Noise,
    /// Pure colours next to each other: the largest numbers that the colour
    /// transform and the wavelet can make.
    Extreme,
    /// Few colours in large areas.
    Flat,
    Black,
}

const LOOKS: [Look; 5] = [Look::Photo, Look::Noise, Look::Extreme, Look::Flat, Look::Black];

fn picture(look: Look, w: u32, h: u32) -> Vec<u8> {
    let mut dice = Dice(w as u64 * 65537 + h as u64 + 1);
    let mut v = Vec::with_capacity(w as usize * h as usize * 3);
    const PURE: [[u8; 3]; 8] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [0, 255, 255], [255, 0, 255], [255, 255, 0], [255; 3], [0; 3]];
    for y in 0..h {
        for x in 0..w {
            v.extend(match look {
                Look::Photo => {
                    let (fx, fy) = (x as f32, y as f32);
                    let edge = ((x / 97 + y / 61) % 3) as f32 * 30.0;
                    let grain = (dice.roll() % 9) as f32;
                    let base = 90.0 + 50.0 * (fx / 71.0).sin() * (fy / 43.0).cos() + 12.0 * (fx / 3.0 + fy / 7.0).sin();
                    [base + edge + grain, base * 0.8 + edge + grain * 0.7, 40.0 + base * 0.5 + grain].map(|v| v.clamp(0.0, 255.0) as u8)
                }
                Look::Noise => {
                    let r = dice.roll();
                    [r as u8, (r >> 8) as u8, (r >> 16) as u8]
                }
                // (Changes in every pixel, in every second one, and so on.)
                Look::Extreme => PURE[match y / 32 % 4 {
                    0 => (x + y) as usize % 2 * 3,
                    1 => (x / 2 % 2 + y / 2 % 2 * 2) as usize + 1,
                    2 => dice.roll() as usize % 8,
                    _ => (x >> (y / 128 % 5) & 1) as usize * 2 + 3,
                }],
                Look::Flat => [[200, 30, 30], [255, 255, 255], [20, 40, 200]][(x / 40 + y / 25) as usize % 3],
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
    (extra::of("jp2").unwrap().write.unwrap())(page, out)
}

fn to_memory(page: &Page) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    write(page, &mut out).unwrap();
    out.into_inner()
}

/// OpenJPEG's own decoder.
fn by_openjpeg(file: &[u8]) -> Vec<u8> {
    let planes = jpeg2000::decode(file, true).expect("OpenJPEG reads it");
    assert!(planes.len() == 3 && planes.iter().all(|p| p.bits == 8 && !p.signed));
    let mut v = vec![0; planes[0].data.len() * 3];
    for (c, p) in planes.iter().enumerate() {
        v.iter_mut().skip(c).step_by(3).zip(&p.data).for_each(|(to, &from)| *to = u8::try_from(from).unwrap());
    }
    v
}

/// The mean squared error.
fn loss(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a.iter().zip(b).map(|(a, b)| (a.abs_diff(*b) as u64).pow(2)).sum();
    sum as f64 / a.len() as f64
}

#[test]
fn lossless_is_exact() {
    let sizes = [
        (1, 1), (1, 2), (2, 1), (2, 3), (3, 2), (5, 7), (1, 999), (999, 1), (64, 64), (65, 129), (127, 63), (333, 211), (512, 128),
        (513, 257), (1030, 700), (40_000, 3), (3, 33_000),
    ];
    for (n, (w, h)) in sizes.into_iter().enumerate() {
        for look in LOOKS {
            let pixels = picture(look, w, h);
            let page = Page { lossless: true, threads: 1 + n % 4, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
            let name = format!("{w}x{h}-{look:?}").to_lowercase();
            let path = folder().join(format!("{name}.jp2"));
            extra::save(&path, "jp2", &page).unwrap();
            std::fs::write(folder().join(format!("{name}.rgb")), &pixels).unwrap();
            let (store, read, outcome) = load(&path, PLENTY).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(outcome.warning, None, "{name}");
            assert_eq!((store.header().width, store.header().height), (w, h), "{name}");
            assert!(read == pixels, "{name}: other pixels");
            assert!(by_openjpeg(&std::fs::read(&path).unwrap()) == pixels, "{name}: other pixels for OpenJPEG");
        }
    }
}

/// The colours are mixed where that makes the smaller file, and else not:
/// OpenJPEG, which never mixes them here as Python asks for it, writes no
/// smaller one. (A small picture is coded both ways, a large one in part.)
#[test]
fn colours_are_mixed_where_it_helps() {
    for (w, h) in [(500, 300), (1500, 1100), (3000, 1400)] {
        let photo = picture(Look::Photo, w, h);
        let two = |v: &u8| if *v > 128 { 255 } else { 0 };
        let made: [(&str, Vec<u8>, Option<bool>); 5] = [
            ("photo", photo.clone(), Some(true)),
            ("black and white in every colour", photo.iter().map(two).collect(), Some(false)),
            ("very dark", photo.iter().map(|v| v / 60).collect(), None),
            ("plain colours", picture(Look::Flat, w, h), None),
            ("noise", picture(Look::Noise, w, h), Some(false)),
        ];
        for (name, pixels, mixed) in made {
            let file = to_memory(&Page { lossless: true, threads: 4, ..Page::new(Pixels::Plain(view(&pixels, w, h))) });
            let cod = file.windows(4).position(|b| b == [0xFF, 0x52, 0, 12]).unwrap();
            let own = file[cod + 8] == 1;
            assert!(by_openjpeg(&file) == pixels, "{name}");
            let plane = |c: usize| jpeg2000::Plane {
                dx: 1, dy: 1, w: w as usize, h: h as usize, bits: 8, signed: false,
                data: pixels.iter().skip(c).step_by(3).map(|&v| v as i32).collect(),
            };
            let spec = jpeg2000::Spec::new(w, h);
            let theirs = jpeg2000::encode(&spec, &[plane(0), plane(1), plane(2)]).unwrap();
            println!("{w} x {h}, {name}: {} bytes, mixed {own}; OpenJPEG {}", file.len(), theirs.len());
            assert!(mixed.is_none_or(|m| m == own), "{name}: mixed {own}");
            assert!(file.len() as f64 <= theirs.len() as f64 * 1.005 + 200.0, "{name}: {} bytes, OpenJPEG {}", file.len(), theirs.len());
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
    for look in [Look::Photo, Look::Noise] {
        let pixels = picture(look, w, h);
        let crop = view(&pixels, w, h).crop(7, 11, 2101, 1407);
        let alone: Vec<u8> =
            (0..crop.h as usize).flat_map(|y| &crop.data[y * crop.stride..][..crop.w as usize * 3]).copied().collect();
        for quality in [30, 90, 100] {
            let want = to_memory(&Page { quality, ..Page::new(Pixels::Plain(view(&alone, crop.w, crop.h))) });
            for threads in [1, 3, 16] {
                let got = to_memory(&Page { threads, quality, ..Page::new(Pixels::Plain(crop)) });
                assert!(got == want, "{look:?}, quality {quality} on {threads} threads");
            }
        }
    }
}

/// A quality loses what a JPEG of it does, less 2 dB; more quality is never a
/// smaller file. (`check_jp2.py` compares with Python's files.)
#[test]
fn a_quality_is_what_it_says() {
    let path = folder().join("as.jpg");
    for (look, w, h) in [(Look::Photo, 1600, 1100), (Look::Noise, 1500, 1000), (Look::Photo, 300, 211), (Look::Photo, 33, 21), (Look::Flat, 900, 700)] {
        let pixels = picture(look, w, h);
        let name = format!("{w}x{h}-{look:?}").to_lowercase();
        std::fs::write(folder().join(format!("{name}.rgb")), &pixels).unwrap();
        let mut before = 0;
        for quality in [1, 20, 50, 75, 90, 95, 99] {
            let file = to_memory(&Page { quality, threads: 4, ..Page::new(Pixels::Plain(view(&pixels, w, h))) });
            std::fs::write(folder().join(format!("{name}-q{quality}.jp2")), &file).unwrap();
            assert!(file.len() >= before, "{name}: quality {quality} has {} bytes, the one before {before}", file.len());
            before = file.len();
            let (_, read, outcome) = load(&folder().join(format!("{name}-q{quality}.jp2")), PLENTY).unwrap();
            assert_eq!(outcome.warning, None);
            let other = by_openjpeg(&file);
            let most = read.iter().zip(&other).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(most <= 1, "{name}, quality {quality}: {most} levels between the two readers");
            dfv_engine::export::jpeg::write(&path, &view(&pixels, w, h), quality, (1, 1), None, 0.0, 4, &AtomicI32::new(0)).unwrap();
            let jpeg = load(&path, PLENTY).unwrap().1;
            let (got, as_jpeg) = (loss(&pixels, &read), loss(&pixels, &jpeg));
            println!("{name}, quality {quality}: mean squared error {got:.3} in {} bytes, a JPEG's {as_jpeg:.3}", file.len());
            // (The steps of the quantiser lose about half a level on top, as
            // OpenJPEG's own do. What the wavelet makes of hard edges is half
            // as much again as reckoned, as with OpenJPEG.)
            let off = if look == Look::Flat { 1.6 } else { 1.15 };
            assert!(got < (as_jpeg / 1.585 + 0.55) * off, "{name}, quality {quality}: {got}, a JPEG has {as_jpeg}");
        }
    }
}

#[test]
fn the_profile_and_the_resolution_come_back() {
    let (w, h) = (500u32, 300u32);
    let pixels = picture(Look::Photo, w, h);
    let icc = std::fs::read(common::fixture::dir().join("jp2_icc_adobe.jp2")).unwrap();
    let at = icc.windows(4).position(|b| b == b"acsp").unwrap() - 36;
    let len = u32::from_be_bytes(icc[at..at + 4].try_into().unwrap()) as usize;
    let icc = &icc[at..at + len];
    let path = folder().join("facts.jp2");
    for lossless in [true, false] {
        for (icc, ppi) in [(None, 96.0), (Some(icc), 300.0), (None, 72.5), (Some(icc), 1.0), (None, 299.999), (None, 9600.0), (None, 65_000.0)] {
            let page = Page { icc, ppi, lossless, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
            extra::save(&path, "jp2", &page).unwrap();
            let (store, read, _) = load(&path, PLENTY).unwrap();
            assert_eq!(store.header().icc.as_deref(), icc);
            let got = store.header().ppi.unwrap();
            assert!((got / ppi - 1.0).abs() < 1e-4, "{ppi} ppi came back as {got}");
            assert!(!lossless || read == pixels);
        }
        // Without a resolution there is none.
        for ppi in [0.0, f64::NAN, -5.0, 1e9] {
            let page = Page { ppi, lossless, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
            extra::save(&path, "jp2", &page).unwrap();
            assert_eq!(load(&path, PLENTY).unwrap().0.header().ppi, None);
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

fn words(r: Result<(), Refusal>) -> String {
    match r {
        Err(Refusal::Words(e)) => plain_words(&e, Doing::Save),
        other => panic!("no refusal in words: {other:?}"),
    }
}

#[test]
fn what_can_t_be_done_is_said_in_words() {
    let (w, h) = (901u32, 701u32);
    let pixels = picture(Look::Noise, w, h);
    for lossless in [true, false] {
        let page = Page { threads: 4, lossless, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
        for room in [0, 100_000] {
            let said = words(write(&page, &mut Disk { room, held: 0 }));
            assert!(said.contains("The disk is full"), "{said}");
        }
        for (w, h) in [(0, 5), (5, 0), (0, 0)] {
            let page = Page { lossless, ..Page::new(Pixels::Plain(View { data: &[0; 15], stride: 15, w, h })) };
            let Err(Refusal::Words(e)) = write(&page, &mut Cursor::new(Vec::new())) else { panic!("took {w} x {h}") };
            assert!(e.reason.contains("the picture has no pixels"), "{}", e.reason);
        }
    }
}

/// Cancelled when a third of the rows are done: no file, and an answer at once.
/// Uncancelled, the rows are told in even steps, up to the last.
#[test]
fn cancel_and_progress() {
    let (w, h) = (6000u32, 3000u32);
    for (look, quality) in [(Look::Noise, 100), (Look::Photo, 90), (Look::Noise, 30)] {
        let pixels = picture(look, w, h);
        for threads in [1, 8] {
            let part = folder().join(format!("cancel-{quality}-{threads}.part"));
            tries::one_of_five(&format!("{look:?}, quality {quality} on {threads} threads"), || {
                let cancel = AtomicI32::new(0);
                let asked: Mutex<Option<Instant>> = Mutex::new(None);
                let page = Page {
                    threads,
                    quality,
                    cancel: &cancel,
                    rows_done: &|rows| {
                        if rows >= h / 3 && cancel.swap(1, Ordering::AcqRel) == 0 {
                            *asked.lock().unwrap() = Some(Instant::now());
                        }
                    },
                    ..Page::new(Pixels::Plain(view(&pixels, w, h)))
                };
                let slower = tries::slower();
                let r = extra::save(&part, "jp2", &page);
                let took = asked.lock().unwrap().unwrap().elapsed();
                assert!(matches!(r, Err(Refusal::Cancelled)), "{r:?}");
                assert!(!part.exists());
                let said = format!("stopped after {took:?} on a machine {slower:.1} times slower");
                println!("{look:?}, quality {quality} on {threads} threads {said}");
                if took < Duration::from_millis(50).mul_f64(slower) { Ok(()) } else { Err(said) }
            });

            let told = Mutex::new(vec![0]);
            let page = Page {
                threads,
                quality,
                rows_done: &|rows| told.lock().unwrap().push(rows),
                ..Page::new(Pixels::Plain(view(&pixels, w, h)))
            };
            extra::save(&part, "jp2", &page).unwrap();
            std::fs::remove_file(&part).unwrap();
            let told = told.into_inner().unwrap();
            assert_eq!(told.last(), Some(&h));
            assert!(told.windows(2).all(|t| t[0] <= t[1] && t[1] - t[0] <= h / 15), "{told:?}");
        }
    }
}

/// `cargo test --release -p dfv_engine --test export_jp2 -- --ignored --nocapture speed`
/// How long the writer takes, to memory, on the picture named by DFV_PHOTO,
/// else a made one of 18 megapixels.
#[test]
#[ignore = "a measurement"]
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
        for threads in [1, 4, 8, 28] {
            let page = Page { threads, quality, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
            let mut took: Vec<Duration> = (0..7)
                .map(|_| {
                    out.set_position(0);
                    let started = Instant::now();
                    write(&page, &mut out).unwrap();
                    started.elapsed()
                })
                .collect();
            took.sort();
            println!("quality {quality}, {threads} threads: {:?}, at best {:?}; {} bytes", took[3], took[0], out.position());
        }
    }
}
