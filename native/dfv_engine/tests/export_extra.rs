//! P6-W1: the uncompressed writers (BMP, TGA, QOI, the PPM family, FITS), and
//! what holds for every writer, PDF (export_pdf.rs) too.
//!
//! - Every picture read back by the engine's own readers, exactly: from 1 x 1
//!   up, odd sizes, one row, one column, 65,535 and 65,536 wide, and a crop
//!   that is read in place.
//! - QOI against its specification: a plain encoder that follows it word for
//!   word gives the same bytes, on any number of threads.
//! - What a format can't hold is refused in words; a full disk is an error in
//!   words; a cancel in the middle leaves no file and is quick.
//!
//! The files are kept in native/target/extra-writers with the pixels beside
//! them: `fixtures/check_extra.py` has Python's readers read them, and
//! compares them with the files Python writes.

mod common;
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
use dfv_engine::export::{formats, Refusal};
use dfv_engine::rare::{pam, pfm, Values};
use dfv_engine::rich::{Picture, Samples};
use dfv_engine::{plain_words, small, Doing};

/// The formats that keep every pixel of an 8-bit picture.
const EXACT: [&str; 7] = ["bmp", "tga", "qoi", "ppm", "pam", "pfm", "fits"];
const ALL: [&str; 8] = ["bmp", "tga", "qoi", "ppm", "pgm", "pam", "pfm", "fits"];

/// All of them, and a PDF's two kinds of pages (`Page::lossless`).
fn all() -> impl Iterator<Item = (&'static str, bool)> {
    ALL.into_iter().chain(["pdf"]).map(|key| (key, false)).chain([("pdf", true)])
}

fn folder() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("extra-writers");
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

/// Pictures that try every way of writing a pixel.
#[derive(Clone, Copy, Debug)]
enum Look {
    Noise,
    /// Slow changes with a little grain: a photo.
    Photo,
    /// Long runs, few colours, black at the start.
    Flat,
    /// One colour.
    Black,
}

const LOOKS: [Look; 4] = [Look::Noise, Look::Photo, Look::Flat, Look::Black];

fn picture(look: Look, w: u32, h: u32, channels: usize) -> Vec<u8> {
    let mut dice = Dice(w as u64 * 65537 + h as u64 + 1);
    let mut v = Vec::with_capacity(w as usize * h as usize * channels);
    let mut colour = [0u8, 0, 0, 255];
    let mut left = 100;
    for y in 0..h {
        for x in 0..w {
            match look {
                Look::Noise => colour = (dice.roll() as u32).to_le_bytes(),
                Look::Photo => {
                    let grain = dice.roll();
                    for (c, k) in colour.iter_mut().zip([3u32, 2, 5, 1]) {
                        *c = ((x * k + y * 2) / 16 + (grain >> (k * 2)) as u32 % 3) as u8;
                    }
                }
                Look::Flat => {
                    if left == 0 {
                        left = 1 + dice.roll() % 200;
                        colour = [[0, 0, 0, 255], [255; 4], [200, 30, 30, 255], [200, 30, 31, 128]][dice.roll() as usize % 4];
                    }
                    left -= 1;
                }
                Look::Black => {}
            }
            v.extend_from_slice(&colour[..channels]);
        }
    }
    v
}

fn view(data: &[u8], w: u32, h: u32) -> View<'_> {
    View { data, stride: w as usize * 3, w, h }
}

fn to_memory(key: &str, page: &Page) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    (extra::of(key).unwrap().write.unwrap())(page, &mut out).unwrap_or_else(|e| panic!("{key}: {e:?}"));
    out.into_inner()
}

/// The words of a refusal, as the window says them.
fn words(r: Result<(), Refusal>) -> String {
    match r {
        Err(Refusal::Words(e)) => plain_words(&e, Doing::Save),
        other => panic!("no refusal in words: {other:?}"),
    }
}

/// Save, and read back what a reader of the engine's makes of it.
fn there_and_back(key: &'static str, name: &str, page: &Page) -> (u32, u32, Vec<u8>) {
    let path = folder().join(format!("{name}{}", formats::save(key).unwrap().ext));
    extra::save(&path, key, page).unwrap_or_else(|e| panic!("{key} {name}: {e:?}"));
    let (store, pixels, outcome) = load(&path, PLENTY).unwrap_or_else(|e| panic!("{key} {name}: {e:?}"));
    assert!(outcome.warning.is_none(), "{key} {name}: {:?}", outcome.warning);
    (store.header().width, store.header().height, pixels)
}

#[test]
fn every_format_reads_back() {
    let sizes = [(1, 1), (2, 3), (3, 2), (5, 7), (333, 211), (1, 999), (999, 1), (4099, 601), (65_535, 3), (65_536, 2)];
    for (n, (w, h)) in sizes.into_iter().enumerate() {
        for look in LOOKS {
            // (Each look at every size, but the big ones once.)
            if w as u64 * h as u64 > 100_000 && !matches!((look, n % 2), (Look::Photo, 0) | (Look::Flat, 1)) {
                continue;
            }
            let pixels = picture(look, w, h, 3);
            let name = format!("{w}x{h}-{look:?}").to_lowercase();
            std::fs::write(folder().join(format!("{name}.rgb")), &pixels).unwrap();
            let page = Page { threads: 1 + n % 4, ppi: 300.0, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
            for key in EXACT {
                if key == "tga" && w > 65_535 {
                    let path = folder().join(format!("{name}.tga"));
                    let said = words(extra::save(&path, key, &page));
                    assert!(said.contains("65,535 px on a side"), "{said}");
                    assert!(!path.exists());
                    continue;
                }
                let (rw, rh, read) = there_and_back(key, &name, &page);
                assert_eq!((rw, rh), (w, h), "{key} {name}");
                assert!(read == pixels, "{key} {name}: other pixels");
            }
            // Grey: brightness as Pillow's "L" counts it.
            let (rw, rh, read) = there_and_back("pgm", &name, &page);
            assert_eq!((rw, rh), (w, h), "pgm {name}");
            for (p, g) in pixels.chunks_exact(3).zip(read.chunks_exact(3)) {
                let want = (p[0] as u32 * 19595 + p[1] as u32 * 38470 + p[2] as u32 * 7471 + 0x8000) >> 16;
                assert_eq!(g, [want as u8; 3], "pgm {name}");
            }
        }
    }
}

/// A crop is read from the bigger picture's rows: the file is the one its own
/// pixels alone make, on any number of threads.
#[test]
fn a_crop_is_read_in_place() {
    let (w, h) = (1501u32, 1203u32);
    let pixels = picture(Look::Photo, w, h, 3);
    let crop = view(&pixels, w, h).crop(7, 11, 1101, 1007);
    let alone: Vec<u8> =
        (0..crop.h as usize).flat_map(|y| &crop.data[y * crop.stride..][..crop.w as usize * 3]).copied().collect();
    for (key, lossless) in all() {
        let want = to_memory(key, &Page { lossless, ..Page::new(Pixels::Plain(view(&alone, crop.w, crop.h))) });
        for threads in [1, 3, 16] {
            let got = to_memory(key, &Page { threads, lossless, ..Page::new(Pixels::Plain(crop)) });
            assert!(got == want, "{key} on {threads} threads");
        }
    }
}

/// The specification's encoder, word for word.
fn plain_qoi(pixels: &[u8], w: u32, h: u32, channels: usize) -> Vec<u8> {
    let mut out = b"qoif".to_vec();
    out.extend(w.to_be_bytes());
    out.extend(h.to_be_bytes());
    out.extend([channels as u8, 0]);
    let mut index = [[0u8; 4]; 64];
    let mut prev = [0u8, 0, 0, 255];
    let mut run = 0u8;
    let last = pixels.len() / channels - 1;
    for (i, p) in pixels.chunks_exact(channels).enumerate() {
        let px = [p[0], p[1], p[2], if channels == 4 { p[3] } else { 255 }];
        if px == prev {
            run += 1;
            if run == 62 || i == last {
                out.push(0xC0 | (run - 1));
                run = 0;
            }
            continue;
        }
        if run > 0 {
            out.push(0xC0 | (run - 1));
            run = 0;
        }
        let at = (px[0] as usize * 3 + px[1] as usize * 5 + px[2] as usize * 7 + px[3] as usize * 11) % 64;
        if index[at] == px {
            out.push(at as u8);
        } else {
            index[at] = px;
            let d = |c: usize| px[c].wrapping_sub(prev[c]) as i8;
            let (r, g, b) = (d(0), d(1), d(2));
            let (rg, bg) = (r.wrapping_sub(g), b.wrapping_sub(g));
            if px[3] != prev[3] {
                out.push(0xFF);
                out.extend(px);
            } else if [r, g, b].iter().all(|v| (-2..2).contains(v)) {
                out.push(0x40 | ((r + 2) as u8) << 4 | ((g + 2) as u8) << 2 | (b + 2) as u8);
            } else if (-32..32).contains(&g) && (-8..8).contains(&rg) && (-8..8).contains(&bg) {
                out.push(0x80 | (g + 32) as u8);
                out.push(((rg + 8) as u8) << 4 | (bg + 8) as u8);
            } else {
                out.push(0xFE);
                out.extend(&px[..3]);
            }
        }
        prev = px;
    }
    out.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    out
}

#[test]
fn qoi_is_the_specification_s_file() {
    // (1,000 x 4,000 is cut in bands; the flat ones carry runs over them.)
    for (w, h) in [(1, 1), (62, 1), (63, 1), (7, 125), (1000, 4000), (400_000, 9)] {
        for look in LOOKS {
            for channels in [3, 4] {
                let pixels = picture(look, w, h, channels);
                let want = plain_qoi(&pixels, w, h, channels);
                let rich;
                let page = if channels == 4 {
                    rich = Picture { width: w, height: h, alpha: true, samples: Samples::U8(pixels.clone()) };
                    Page::new(Pixels::Rich(&rich))
                } else {
                    Page::new(Pixels::Plain(view(&pixels, w, h)))
                };
                for threads in [1, 8] {
                    let got = to_memory("qoi", &Page { threads, ..page });
                    assert!(got == want, "{w} x {h} x {channels} {look:?} on {threads} threads");
                }
                let (rw, rh, rc, read) = small::qoi::decode(&want).unwrap();
                assert_eq!((rw, rh, rc as usize), (w, h, channels));
                assert!(read == pixels, "{w} x {h} x {channels} {look:?}");
            }
        }
    }
}

/// What the rich road hands over: opacity in TGA, QOI and PAM, 16 bits in the
/// PPM family, float in PFM.
#[test]
fn rich_pictures_keep_what_the_format_can() {
    let (w, h) = (301u32, 703u32);
    let rgba = picture(Look::Noise, w, h, 4);
    let rich = |alpha, samples| Picture { width: w, height: h, alpha, samples };
    let save = |key: &'static str, name: &str, p: &Picture| {
        let path = folder().join(format!("{name}{}", formats::save(key).unwrap().ext));
        extra::save(&path, key, &Page { threads: 4, ..Page::new(Pixels::Rich(p)) }).unwrap();
        std::fs::read(path).unwrap()
    };
    // For the Python script: the samples as they lie in memory.
    let keep = |name: &str, bytes: &[u8]| std::fs::write(folder().join(name), bytes).unwrap();
    let transparent = rich(true, Samples::U8(rgba.clone()));
    keep("rich.rgba8", &rgba);
    let file = save("tga", "rich", &transparent);
    let read = small::tga::read(&file, PLENTY).unwrap();
    assert!(matches!(&read.samples, small::Samples::U8(v) if *v == rgba) && read.channels == 4);
    let file = save("qoi", "rich", &transparent);
    assert!(small::qoi::decode(&file).unwrap().3 == rgba);
    let pam8 = pam::read(&save("pam", "rich8", &transparent), PLENTY).unwrap().array;
    assert!(matches!(&pam8.values, Values::U8(v) if *v == rgba) && pam8.channels == 4);

    let mut dice = Dice(5);
    let wide: Vec<u16> = (0..w as usize * h as usize * 4).map(|_| dice.roll() as u16).collect();
    keep("rich.rgba16", &wide.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
    let pam16 = pam::read(&save("pam", "rich16", &rich(true, Samples::U16(wide.clone()))), PLENTY).unwrap().array;
    assert!(matches!(&pam16.values, Values::U16(v) if *v == wide) && pam16.channels == 4);
    let wide: Vec<u16> = wide[..w as usize * h as usize * 3].to_vec();
    keep("rich.rgb16", &wide.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
    let deep = rich(false, Samples::U16(wide.clone()));
    let big = |bytes: &[u8]| bytes.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect::<Vec<_>>();
    let head = format!("P6\n{w} {h}\n65535\n");
    let file = save("ppm", "rich16", &deep);
    assert!(file.starts_with(head.as_bytes()) && big(&file[head.len()..]) == wide);
    let file = save("pgm", "rich16", &deep);
    let grey: Vec<u16> = wide
        .chunks_exact(3)
        .map(|p| ((p[0] as u64 * 19595 + p[1] as u64 * 38470 + p[2] as u64 * 7471 + 0x8000) >> 16) as u16)
        .collect();
    assert!(big(&file[head.len()..]) == grey);

    // Float: bit for bit, whatever the numbers are.
    let float: Vec<f32> = wide.iter().map(|&v| v as f32 / 9000.0 - 0.5).collect();
    let file = save("pfm", "rich", &rich(false, Samples::F32(float.clone())));
    let read = pfm::read(&file, PLENTY).unwrap().array;
    assert!(matches!(&read.values, Values::F32(v) if *v == float));
    // 16 bits to light: back within a hundredth of a step.
    let file = save("pfm", "rich16", &deep);
    let Values::F32(read) = pfm::read(&file, PLENTY).unwrap().array.values else { panic!() };
    for (&v, &l) in wide.iter().zip(&read) {
        let shown = dfv_engine::rare::tone::srgb_curve(l as f64) * 65535.0;
        assert!((shown - v as f64).abs() < 0.01, "{v}: {shown}");
    }

    // What `Row::keeps` rules out is refused, not written wrongly.
    for (key, p) in [("bmp", &deep), ("tga", &deep), ("fits", &deep), ("ppm", &transparent), ("pfm", &transparent)] {
        let path = folder().join("refused.part");
        assert!(!words(extra::save(&path, key, &Page::new(Pixels::Rich(p)))).is_empty());
        assert!(!path.exists());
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
fn a_full_disk_is_said_in_words() {
    let (w, h) = (2001u32, 1501u32);
    let pixels = picture(Look::Noise, w, h, 3);
    for (key, lossless) in all() {
        let page = Page { threads: 4, lossless, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
        let write = extra::of(key).unwrap().write.unwrap();
        for room in [0, 2_000_000] {
            let said = words(write(&page, &mut Disk { room, held: 0 } as &mut dyn Out));
            assert!(said.contains("The disk is full"), "{key}: {said}");
        }
    }
}

/// Pictures past 4 GB, from one row that stands for all: sizes come out right,
/// and what can't hold them says so before anything is written.
#[test]
fn pictures_over_4_gb() {
    let (w, h) = (40_000u32, 40_000u32);
    let row = vec![7u8; w as usize * 3];
    let page = Page { threads: 8, ..Page::new(Pixels::Plain(View { data: &row, stride: 0, w, h })) };
    let mut disk = Disk { room: u64::MAX, held: 0 };
    let write = |key: &str, disk: &mut Disk| (extra::of(key).unwrap().write.unwrap())(&page, disk);
    let said = words(write("bmp", &mut disk));
    assert!(said.starts_with("BMP can't hold more than 4 GB of pixels (this is 40,000 x 40,000)"), "{said}");
    let said = words(write("qoi", &mut disk));
    assert!(said.starts_with("QOI can't hold 400 million pixels or more (this is 40,000 x 40,000)"), "{said}");
    assert_eq!(disk.held, 0);
    write("fits", &mut disk).unwrap();
    assert_eq!(disk.held, 2880 + 4_800_000_000u64.next_multiple_of(2880));
}

/// Cancelled when a third of the rows are done: no file, and an answer at once.
/// Uncancelled, the rows are told in even steps, up to the last.
#[test]
fn cancel_and_progress() {
    let (w, h) = (6000u32, 3000u32);
    let pixels = picture(Look::Noise, w, h, 3);
    for (key, lossless) in all() {
        for threads in [1, 8] {
            let part = folder().join(format!("cancel-{key}-{threads}.part"));
            let what = format!("{key} (lossless: {lossless}) on {threads} threads");
            tries::one_of_five(&what, || {
                let cancel = AtomicI32::new(0);
                let asked: Mutex<Option<Instant>> = Mutex::new(None);
                let page = Page {
                    threads,
                    lossless,
                    cancel: &cancel,
                    rows_done: &|rows| {
                        if rows >= h / 3 && cancel.swap(1, Ordering::AcqRel) == 0 {
                            *asked.lock().unwrap() = Some(Instant::now());
                        }
                    },
                    ..Page::new(Pixels::Plain(view(&pixels, w, h)))
                };
                let r = extra::save(&part, key, &page);
                let took = asked.lock().unwrap().unwrap().elapsed();
                assert!(matches!(r, Err(Refusal::Cancelled)), "{key}: {r:?}");
                assert!(!part.exists(), "{key}");
                println!("{what} stopped after {took:?}");
                if took < Duration::from_millis(50) { Ok(()) } else { Err(format!("{took:?}")) }
            });

            let told = Mutex::new(vec![0]);
            let page = Page {
                threads,
                lossless,
                rows_done: &|rows| told.lock().unwrap().push(rows),
                ..Page::new(Pixels::Plain(view(&pixels, w, h)))
            };
            extra::save(&part, key, &page).unwrap();
            std::fs::remove_file(&part).unwrap();
            let told = told.into_inner().unwrap();
            assert_eq!(told.last(), Some(&h), "{key}");
            assert!(told.windows(2).all(|t| t[0] <= t[1] && t[1] - t[0] <= h / 15), "{key}: {told:?}");
        }
    }
}

/// A picture of one colour is one run in a QOI, which a single thread follows
/// from the first band to the last row. That stops as soon as the rest.
#[test]
fn cancel_in_a_long_run() {
    let (w, h) = (11_000u32, 11_000u32);
    let row = vec![0u8; w as usize * 3];
    let write = extra::of("qoi").unwrap().write.unwrap();
    for threads in [1, 2, 8] {
        let cancel = AtomicI32::new(0);
        // (One row that stands for all.)
        let pixels = Pixels::Plain(View { data: &row, stride: 0, w, h });
        let page = Page { threads, cancel: &cancel, ..Page::new(pixels) };
        // (The quickest of three: after a slow one most cancels come too late.)
        let whole = (0..3)
            .map(|_| {
                let mut disk = Disk { room: u64::MAX, held: 0 };
                let started = Instant::now();
                write(&page, &mut disk).unwrap();
                assert_eq!(disk.held, 14 + (w as u64 * h as u64).div_ceil(62) + 8);
                started.elapsed()
            })
            .min()
            .unwrap();

        // How long it goes on after a cancel at `when` (None: done before).
        let stop = |when: Duration| {
            cancel.store(0, Ordering::Release);
            std::thread::scope(|s| {
                let asked = s.spawn(|| {
                    std::thread::sleep(when);
                    let now = Instant::now();
                    cancel.store(1, Ordering::Release);
                    now
                });
                match write(&page, &mut Disk { room: u64::MAX, held: 0 }) {
                    Err(Refusal::Cancelled) => Some(asked.join().unwrap().elapsed()),
                    r => r.map(|()| None).unwrap(),
                }
            })
        };
        // (Twice for one that was slow: other programs may have had the cores.
        // A loop that doesn't look is slow each time.)
        let limit = Duration::from_millis(50);
        let stopped: Vec<Duration> = (1..8)
            .map(|part| whole * part / 8)
            .filter_map(|when| stop(when).and_then(|t| if t < limit { Some(t) } else { stop(when) }))
            .collect();
        println!("one colour on {threads} threads: {whole:?}, stopped after {stopped:?}");
        assert!(stopped.len() > 2, "{stopped:?}");
        assert!(stopped.iter().all(|t| *t < limit), "{threads} threads: {stopped:?}");
    }
}

#[test]
fn a_picture_without_pixels_is_refused() {
    let part = folder().join("nothing.part");
    for (key, lossless) in all() {
        for (w, h) in [(0, 5), (5, 0), (0, 0)] {
            let page = Page { lossless, ..Page::new(Pixels::Plain(View { data: &[0; 15], stride: 15, w, h })) };
            let Err(Refusal::Words(e)) = extra::save(&part, key, &page) else { panic!("{key} took {w} x {h}") };
            assert!(e.reason.contains("the picture has no pixels"), "{key}: {}", e.reason);
            assert!(!part.exists(), "{key}");
        }
    }
}

/// `cargo test --release -p dfv_engine --test export_extra -- --ignored --nocapture speed`
/// How long each writer takes, to memory and to a file, on the raw RGB pixels
/// named by DFV_RAW ("path;width;height"), else a made picture of 18 megapixels.
#[test]
#[ignore = "a measurement"]
fn speed() {
    let (pixels, w, h) = match std::env::var("DFV_RAW") {
        Ok(v) => {
            let mut v = v.split(';');
            let pixels = std::fs::read(v.next().unwrap()).unwrap();
            (pixels, v.next().unwrap().parse().unwrap(), v.next().unwrap().parse().unwrap())
        }
        Err(_) => (picture(Look::Photo, 5202, 3464, 3), 5202, 3464),
    };
    let median = |mut f: Box<dyn FnMut() + '_>| {
        let mut t: Vec<f64> = (0..11)
            .map(|_| {
                let t = Instant::now();
                f();
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        t.sort_by(f64::total_cmp);
        t[t.len() / 2]
    };
    println!("{w} x {h}; medians of 11, ms");
    println!("{:<5} {:>8} {:>10} {:>10} {:>10} {:>10}", "", "threads", "memory", "new memory", "file", "MB");
    for key in ALL {
        let write = extra::of(key).unwrap().write.unwrap();
        for threads in [1, 2, 16] {
            let page = Page { threads, ..Page::new(Pixels::Plain(view(&pixels, w, h))) };
            let size = to_memory(key, &page).len();
            let mut held = Cursor::new(vec![0u8; size]);
            let memory = median(Box::new(|| {
                held.set_position(0);
                write(&page, &mut held).unwrap();
            }));
            let fresh = median(Box::new(|| drop(write(&page, &mut Cursor::new(Vec::with_capacity(size))))));
            let part = folder().join(format!("speed.{key}.part"));
            let file = median(Box::new(|| extra::save(&part, key, &page).unwrap()));
            let _ = std::fs::remove_file(&part);
            println!("{key:<5} {threads:>8} {memory:>10.1} {fresh:>10.1} {file:>10.1} {:>10.1}", size as f64 / 1e6);
        }
    }
}
