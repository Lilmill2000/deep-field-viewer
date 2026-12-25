//! WebP, JPEG XL, JPEG 2000 and AVIF with transparency and more than 8 bits
//! (PHASE6_DESIGN 6.3, note of P6-E6), beyond what export_rich.rs asks of
//! every format.
//!
//! - Without loss every pixel comes back, what can't be seen too, for sizes on
//!   both sides of the encoders' blocks, tiles and groups, on any number of
//!   threads; of 16 bits AVIF has the nearest 10.
//! - With loss the colours are as near as the plain road's file has them, or
//!   nearer, and the opacity is exact.
//! - A cancel at any moment, and memory that isn't there.
//! - By hand (`--ignored`): `write_all` leaves files for other programs.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::Arc;

use dfv_engine::export::{self, formats, Progress, Refusal, Request, Road, Saved};
use dfv_engine::rich::{Picture, Samples};
use dfv_engine::{Budget, How, Store};

static NEVER: AtomicI32 = AtomicI32::new(0);
const PLENTY: u64 = 8 << 30;

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("dfv-export-codecs-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Folder(d)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(key: &str, lossless: bool) -> Request {
    Request { threads: 4, ram: Some(PLENTY), lossless, ..Request::new(formats::save(key).unwrap()) }
}

fn open(from: &Path) -> Arc<Store> {
    let budget = Budget { ram: PLENTY, workers: 4 };
    Arc::new(Store::open_to_save(from, budget, How::default()).unwrap_or_else(|e| panic!("{}: {e:?}", from.display())))
}

fn rich(from: &Path, req: &Request, out: &Path) -> Saved {
    let saved = export::save(&open(from), req, out, &NEVER).unwrap_or_else(|e| panic!("{}: {e:?}", out.display()));
    assert_eq!(saved.phases.road, Road::Rich, "{}", out.display());
    saved
}

/// The picture in a file, with all that it has.
fn read(path: &Path) -> Picture {
    let got = open(path).rich(false, Budget { ram: PLENTY, workers: 4 }, &NEVER).unwrap();
    got.unwrap_or_else(|| panic!("{} is no more than 8-bit RGB", path.display())).picture
}

fn write(p: &Picture, path: &Path) {
    export::png::write_rich(path, p, [0, 0, p.width, p.height], None, 300.0, 4, &NEVER).unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Look {
    /// Slopes and noise, with every opacity, and any colour under what isn't seen.
    Any,
    /// Few colours, and an edge that is seen through by half.
    Flat,
    /// All slopes: a photo's.
    Soft,
}

fn picture(look: Look, w: u32, h: u32, alpha: bool, bits: u8) -> Picture {
    let c = 3 + alpha as usize;
    let mut r = 0x9E37_79B9_7F4A_7C15u64;
    let v: Vec<u16> = (0..w as usize * h as usize * c)
        .map(|i| {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            let (x, y, k) = (i / c % w as usize, i / c / w as usize, i % c);
            let wave = |a: f64, b: f64| ((0.5 + 0.45 * (a * x as f64 / 90.0 + b * y as f64 / 70.0).sin()) * 65535.0) as u16;
            match look {
                Look::Any if k == 3 => match (x / 9 + y / 7) % 4 {
                    0 => 0,
                    1 => 65535,
                    2 => (r >> 30) as u16,
                    _ => (x * 700 + y * 300) as u16,
                },
                Look::Any => if (x / 40 + y / 40) % 2 == 0 { (r >> 24) as u16 } else { (x * 97 + y * 311 + k * 9000) as u16 },
                Look::Flat if k == 3 => [0, 65535, 32896][(x / 31).min(2)],
                Look::Flat => [0x1111, 0xEEEE, 0x5555][(x / 13 + y / 11 + k) % 3],
                Look::Soft if k == 3 => ((0.5 + 0.7 * (x as f64 / 60.0 - y as f64 / 80.0).cos()).clamp(0.0, 1.0) * 65535.0) as u16,
                Look::Soft => [wave(1.0, 0.3), wave(-0.4, 1.0), wave(0.7, -0.8)][k],
            }
        })
        .collect();
    let samples = if bits == 8 { Samples::U8(v.iter().map(|v| (v >> 8) as u8).collect()) } else { Samples::U16(v) };
    Picture { width: w, height: h, alpha, samples }
}

fn sixteen(p: &Picture) -> Vec<u16> {
    match &p.samples {
        Samples::U8(v) => v.iter().map(|&v| v as u16 * 257).collect(),
        Samples::U16(v) => v.clone(),
        Samples::F32(_) => panic!("floats"),
    }
}

/// The nearest of 10 bits, as 16.
fn ten(v: u16) -> u16 {
    let v = (v as u32 * 1023 + 32767) / 65535;
    ((v * 65535 + 511) / 1023) as u16
}

const FOUR: [(&str, u8); 4] = [("webp", 8), ("jxl", 16), ("jp2", 16), ("avif", 10)];

#[test]
fn without_loss_every_pixel_comes_back() {
    let sizes = [(1, 1), (1, 40), (700, 1), (3, 2), (64, 64), (333, 257), (2100, 130), (70, 1100)];
    let cases: Vec<_> = sizes.into_iter().flat_map(|s| [Look::Any, Look::Flat, Look::Soft].map(|l| (s, l))).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                let d = Folder::new("exact");
                while let Some(&((w, h), look)) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    for (alpha, bits) in [(true, 8), (false, 16), (true, 16)] {
                        let p = picture(look, w, h, alpha, bits);
                        let from = d.file("a.png");
                        write(&p, &from);
                        for (key, most) in FOUR.into_iter().filter(|f| alpha || f.1 > 8) {
                            let what = format!("{key}: {look:?}, {w} x {h}, alpha {alpha}, {bits} bits");
                            let out = d.file(&format!("a.{key}"));
                            let mut first = None;
                            for threads in [1, 7] {
                                rich(&from, &Request { threads, ..request(key, true) }, &out);
                                let file = fs::read(&out).unwrap();
                                // (Its header says whether there is opacity: without that Pillow has none.)
                                if let Some(at) = file.windows(4).position(|c| key == "webp" && c == b"VP8L") {
                                    assert_eq!(file[at + 12] >> 4 & 1, alpha as u8, "{what}: the header");
                                }
                                assert!(first.get_or_insert_with(|| file.clone()) == &file, "{what}: other bytes on {threads} threads");
                            }
                            let got = read(&out);
                            assert_eq!((got.width, got.height, got.alpha, got.bits()), (w, h, alpha, if most > 8 { bits } else { 8 }), "{what}");
                            // (WebP has the nearest of 8 bits.)
                            let want: Vec<u16> = sixteen(&p).into_iter().map(|v| match (most, bits) {
                                (8, 16) => ((v as u32 * 255 + 32767) / 65535) as u16 * 257,
                                (10, 16) => ten(v),
                                _ => v,
                            }).collect();
                            let off = sixteen(&got).iter().zip(&want).position(|(a, b)| a != b);
                            assert_eq!(off, None, "{what}: the first sample that is another");
                        }
                    }
                }
            });
        }
    });
}

/// The mean square of what the samples of the picture on white are off, as decibels.
fn on_white(got: &Picture, want: &Picture) -> f64 {
    let page = |p: &Picture| -> Vec<f64> {
        let v = sixteen(p);
        let on = |px: &[u16]| {
            let a = if p.alpha { px[3] as f64 / 65535.0 } else { 1.0 };
            [0, 1, 2].map(|k| px[k] as f64 / 65535.0 * a + 1.0 - a)
        };
        v.chunks_exact(p.channels()).flat_map(on).collect()
    };
    let (a, b) = (page(got), page(want));
    -10.0 * (a.iter().zip(&b).map(|(a, b)| (a - b).powi(2)).sum::<f64>() / a.len() as f64).log10()
}

#[test]
fn with_loss_it_is_as_near_as_the_plain_file() {
    let d = Folder::new("near");
    let (from, png8) = (d.file("a.png"), d.file("b.png"));
    for quality in [60, 90, 97] {
        for alpha in [false, true] {
            let p = picture(Look::Soft, 600, 420, alpha, 16);
            write(&p, &from);
            // (What the plain road takes: on white, of 8 bits. Read back as 8 bits.)
            for (key, most) in FOUR {
                if !alpha && most == 8 {
                    continue;
                }
                let (out, was) = (d.file(&format!("a.{key}")), d.file(&format!("was.{key}")));
                let req = Request { quality: Some(quality), ..request(key, false) };
                rich(&from, &req, &out);
                let saved = export::save(&open(&png_of_white(&p, &png8)), &req, &was, &NEVER).unwrap();
                assert_eq!(saved.phases.road, Road::Memory);
                let got = read(&out);
                let (_, rgb, _) = common::fixture::load(&was, Budget { ram: PLENTY, workers: 4 }).unwrap();
                let plain = Picture { width: p.width, height: p.height, alpha: false, samples: Samples::U8(rgb) };
                let (new, old) = (on_white(&got, &p), on_white(&plain, &p));
                let covers = |p: &Picture| sixteen(p).chunks_exact(4).map(|p| p[3]).collect::<Vec<_>>();
                let cover = if alpha { covers(&got).iter().zip(covers(&p)).map(|(a, b)| a.abs_diff(b)).max().unwrap() } else { 0 };
                let sizes = [&out, &was].map(|p| fs::metadata(p).unwrap().len());
                println!("{key} at {quality}, alpha {alpha}: {new:.2} dB, {} bytes; the plain file {old:.2} dB, {} bytes; the opacity {cover} off", sizes[0], sizes[1]);
                assert!(new > old - 1.0, "{key} at {quality}, alpha {alpha}: {new:.2} dB, {old:.2} plain");
                assert!(cover <= if most == 16 { 0 } else { 65535 / ((1 << most) - 1) / 2 + 1 }, "{key} at {quality}: the opacity is {cover} off");
            }
        }
    }
}

/// However low the quality is. (libjxl would halve its size at 17 and below.)
#[test]
fn the_opacity_is_exact_at_the_lowest_quality() {
    let d = Folder::new("lowest");
    let from = d.file("a.png");
    for (look, bits) in [(Look::Any, 8), (Look::Flat, 16), (Look::Soft, 16)] {
        let p = picture(look, 420, 300, true, bits);
        write(&p, &from);
        for (key, most) in FOUR {
            for quality in [1, 10, 17, 18] {
                let out = d.file(&format!("a.{key}"));
                rich(&from, &Request { quality: Some(quality), ..request(key, false) }, &out);
                let (got, want) = (sixteen(&read(&out)), sixteen(&p));
                let off = got.chunks_exact(4).zip(want.chunks_exact(4)).map(|(a, b)| a[3].abs_diff(b[3])).max().unwrap();
                let may = if bits == 8 || most == 16 { 0 } else { 65535 / ((1 << most) - 1) / 2 + 1 };
                assert!(off <= may, "{key} at {quality}, {look:?} of {bits} bits: {off} off");
            }
        }
    }
}

/// White shapes, and glaring green where nothing can be seen: no rim of it shows.
#[test]
fn what_cannot_be_seen_does_not_show_beside_it() {
    let d = Folder::new("rim");
    let from = d.file("a.png");
    let (w, h) = (640usize, 480usize);
    let seen = |x: usize, y: usize| {
        let (dx, dy) = (x as f64 - 170.0, y as f64 - 200.0);
        dx * dx + dy * dy < 120.0 * 120.0 || (350..600).contains(&x) && (90..333).contains(&y) || y % 97 < 2 || (x + y) % 151 < 3
    };
    for bits in [8, 16] {
        let v: Vec<u16> = (0..w * h).flat_map(|i| if seen(i % w, i / w) { [65535; 4] } else { [0, 65535, 0, 0] }).collect();
        let samples = if bits == 8 { Samples::U8(v.iter().map(|v| (v >> 8) as u8).collect()) } else { Samples::U16(v) };
        write(&Picture { width: w as u32, height: h as u32, alpha: true, samples }, &from);
        for (key, _) in FOUR {
            for quality in [50, 80] {
                let out = d.file(&format!("a.{key}"));
                rich(&from, &Request { quality: Some(quality), ..request(key, false) }, &out);
                let got = sixteen(&read(&out));
                let off = got.chunks_exact(4).filter(|p| p[3] > 0).flat_map(|p| p[..3].iter().map(|v| (65535 - v) / 257)).max().unwrap();
                println!("{key} of {bits} bits at {quality}: {off} levels off, {} bytes", fs::metadata(&out).unwrap().len());
                assert!(off <= 4, "{key} of {bits} bits at {quality}: {off} levels off");
            }
        }
    }
}

/// `p` on white as an 8-bit PNG.
fn png_of_white(p: &Picture, to: &Path) -> PathBuf {
    let on = |px: &[u16]| {
        let a = if p.alpha { px[3] as f64 / 65535.0 } else { 1.0 };
        [0, 1, 2].map(|k| ((px[k] as f64 / 65535.0 * a + 1.0 - a) * 255.0 + 0.5) as u8)
    };
    let v = sixteen(p).chunks_exact(p.channels()).flat_map(on).collect();
    write(&Picture { alpha: false, samples: Samples::U8(v), ..p.clone() }, to);
    to.into()
}

#[test]
fn a_cancel_at_any_moment_leaves_nothing() {
    let d = Folder::new("cancel");
    let from = d.file("a.png");
    write(&picture(Look::Any, 1500, 1100, true, 16), &from);
    for (key, _) in FOUR {
        for lossless in [false, true] {
            let out = d.file(&format!("out.{key}"));
            let mut stopped = 0;
            for share in [0.05, 0.2, 0.4, 0.6, 0.75, 0.85, 0.95] {
                let cancel = Arc::new(AtomicI32::new(0));
                let c = Arc::clone(&cancel);
                let progress = Progress::telling(move |x| if x >= share { c.store(1, Ordering::Release) });
                let req = Request { progress: Some(Arc::new(progress)), threads: 8, ..request(key, lossless) };
                match export::save(&open(&from), &req, &out, &cancel) {
                    Err(Refusal::Cancelled) => stopped += 1,
                    // (Too late.)
                    Ok(_) => fs::remove_file(&out).unwrap(),
                    Err(e) => panic!("{key}: {e:?}"),
                }
                let left: Vec<_> = fs::read_dir(&d.0).unwrap().map(|e| e.unwrap().file_name()).collect();
                assert_eq!(left, ["a.png"], "{key}");
            }
            assert!(stopped >= 5, "{key}, lossless {lossless}: only {stopped} stopped");
            // And the next is whole.
            rich(&from, &request(key, true), &out);
            assert!(read(&out).alpha);
            fs::remove_file(&out).unwrap();
        }
    }
}

/// Light of any strength is the same in a JPEG XL without loss, bit for bit. (With the
/// settings of whole numbers libjxl refuses black beside what is twice as bright as white.)
#[test]
fn floats_of_any_size_in_a_jpeg_xl() {
    let d = Folder::new("floats");
    let (pfm, jxl) = (d.file("a.pfm"), d.file("a.jxl"));
    let (w, h) = (300usize, 270usize);
    let mut r = 0x9E37_79B9_7F4A_7C15u64;
    let mut any = || {
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        (r >> 24) as u32
    };
    let both = |most: f32| move |r: u32| if r & 256 == 0 { 0.0 } else { most * (r % 251) as f32 / 250.0 };
    let kinds: [(&str, Box<dyn Fn(u32) -> f32>); 8] = [
        ("a screen's", Box::new(both(1.0))),
        ("just under 2", Box::new(both(1.9999999))),
        ("2", Box::new(both(2.0))),
        ("a lamp", Box::new(both(30.0))),
        ("the sun", Box::new(both(1.6e9))),
        ("nearly endless", Box::new(both(3.4e38))),
        ("below nothing", Box::new(|r| (r % 2001) as f32 / 1000.0 - 1.0)),
        ("any bits", Box::new(|r| f32::from_bits(r))),
    ];
    for (what, kind) in kinds {
        let v: Vec<f32> = (0..w * h * 3).map(|_| kind(any())).collect();
        let mut file = format!("PF\n{w} {h}\n-1.0\n").into_bytes();
        v.chunks_exact(w * 3).rev().flatten().for_each(|v| file.extend_from_slice(&v.to_le_bytes()));
        fs::write(&pfm, file).unwrap();
        let store = open(&pfm);
        let saved = export::save(&store, &request("jxl", true), &jxl, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        if saved.phases.road == Road::Rich && saved.lost.is_empty() {
            let budget = Budget { ram: PLENTY, workers: 4 };
            let got = open(&jxl).rich(true, budget, &NEVER).unwrap().unwrap();
            let Samples::F32(now) = &got.picture.samples else { panic!("{what}: no floats") };
            assert!(got.light && now.iter().zip(&v).all(|(a, b)| a.to_bits() == b.to_bits()), "{what}");
        } else {
            // (Shown on a scale, or as they are shown.)
            assert!(["below nothing", "any bits", "the sun", "nearly endless"].contains(&what), "{what}: {saved:?}");
        }
    }
}

/// Files for programs that aren't ours, in the folder `DFV_CODECS_TO`.
#[test]
#[ignore = "writes files for programs that are not ours to read"]
fn write_all() {
    let to = PathBuf::from(std::env::var("DFV_CODECS_TO").unwrap());
    fs::create_dir_all(&to).unwrap();
    for (w, h) in [(333, 257), (64, 48), (2100, 130)] {
        for (alpha, bits) in [(true, 8), (false, 16), (true, 16)] {
            for look in [Look::Any, Look::Flat, Look::Soft] {
                let name = format!("{look:?}_{w}x{h}_{}{bits}", if alpha { "rgba" } else { "rgb" });
                let from = to.join(format!("{name}.png"));
                write(&picture(look, w, h, alpha, bits), &from);
                for (key, _) in FOUR.into_iter().filter(|f| alpha || f.1 > 8) {
                    for lossless in [true, false] {
                        rich(&from, &request(key, lossless), &to.join(format!("{name}_{}.{key}", if lossless { "exact" } else { "lossy" })));
                    }
                }
            }
        }
    }
}
