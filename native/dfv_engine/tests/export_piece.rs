//! `export::piece`: what is made for the preview of an export has the pixels of
//! the export, whole or cut out of it (PHASE6_DESIGN 4.4, P6-V10).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::Arc;

use dfv_engine::export::extra::{self, TABLE};
use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, formats, jpeg, piece, png, tiff, Colour, Refusal, Request, Road};
use dfv_engine::how::How;
use dfv_engine::meta::Meta;
use dfv_engine::rich::{self, Picture, Samples};
use dfv_engine::{Budget, Frame, Store};

#[path = "common/pictures.rs"]
mod pictures;

static NEVER: AtomicI32 = AtomicI32::new(0);
const PLENTY: Budget = Budget { ram: 8 << 30, workers: 4 };

struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("dfv-export-piece-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&d).unwrap();
        Folder(d)
    }

    fn files(&self) -> usize {
        fs::read_dir(&self.0).unwrap().count()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Slopes, edges and noise, more of it to the right.
fn picture(w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(w as usize * h as usize * 3);
    let mut x = 0x9E37_79B9u32;
    for y in 0..h {
        for c in 0..w {
            x = x.wrapping_mul(0x915F_77F5).wrapping_add(0x2C1B_3C6D);
            let edge = if (c / 97 + y / 61) % 2 == 0 { 40 } else { 0 };
            let n = (x >> 26) * c / w;
            v.extend([(c * 150 / w + edge + n) as u8, (y * 150 / h + edge + n / 2) as u8, ((c + y) % 180 + n) as u8]);
        }
    }
    v
}

/// A profile that isn't sRGB: that with red and green changed over.
fn profile() -> Vec<u8> {
    let mut icc = export::colour_plan::srgb_profile_bytes().to_vec();
    let find = |icc: &[u8], tag: &[u8; 4]| icc[128..300].windows(4).position(|w| w == tag).unwrap() + 128;
    let (red, green) = (find(&icc, b"rXYZ"), find(&icc, b"gXYZ"));
    (icc[red], icc[green]) = (b'g', b'r');
    icc
}

fn request(key: &str) -> Request {
    Request { threads: 4, ..Request::new(formats::save(key).unwrap()) }
}

fn open(path: &Path) -> (Arc<Store>, Arc<Frame>) {
    let store = Arc::new(Store::open(path, PLENTY).unwrap());
    let (frame, _) = store.load_frame().unwrap();
    (store, Arc::new(frame))
}

/// The part x, y, w, h of `all`, which is `width` wide.
fn cut(all: &[u8], width: u32, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<u8> {
    let v = View { data: all, stride: width as usize * 3, w: width, h: (all.len() / (width as usize * 3)) as u32 }.crop(x, y, w, h);
    (0..h as usize).flat_map(|y| v.data[y * v.stride..][..w as usize * 3].iter().copied()).collect()
}

const SIZE: (u32, u32) = (1700, 1300);

/// Ways to make another picture of one of `SIZE`.
fn ways() -> Vec<(&'static str, Request)> {
    let png = || request("png");
    let middle = Some([850.0, 650.0, 901.0, 703.0]);
    vec![
        ("as it is", png()),
        ("cut out", Request { box_: Some([850.3, 650.7, 901.4, 703.2]), ..png() }),
        ("half as large", Request { out_size: Some((850, 650)), ..png() }),
        ("shrunk", Request { out_size: Some((1111, 850)), ..png() }),
        ("shrunk in linear light", Request { out_size: Some((1111, 850)), linear: true, ..png() }),
        ("grown", Request { box_: Some([850.3, 650.7, 500.0, 400.0]), out_size: Some((1301, 1041)), ..png() }),
        ("wider and lower", Request { out_size: Some((2003, 777)), ..png() }),
        ("turned", Request { box_: middle, angle: 13.0, ..png() }),
        ("turned the other way", Request { box_: middle, angle: -88.7, ..png() }),
        ("upside down", Request { box_: middle, angle: 180.0, ..png() }),
        ("turned and shrunk", Request { box_: middle, angle: 41.0, out_size: Some((611, 477)), ..png() }),
        ("turned, shrunk, in linear light", Request { box_: middle, angle: -7.25, out_size: Some((611, 477)), linear: true, ..png() }),
        ("turned and grown", Request { box_: middle, angle: 41.0, out_size: Some((1622, 1266)), ..png() }),
        ("a corner outside", Request { box_: Some([200.0, 200.0, 901.0, 703.0]), angle: 30.0, ..png() }),
    ]
}

/// Every piece has the pixels that the whole has there, be the picture held in
/// memory or read again from its file.
#[test]
fn a_piece_is_cut_out_of_the_whole() {
    let d = Folder::new();
    let (w, h) = SIZE;
    let px = picture(w, h);
    let from = d.0.join("from.png");
    let v = View { data: &px, stride: w as usize * 3, w, h };
    png::write(&from, &v, Some(&profile()), 300.0, 4, &NEVER).unwrap();
    let (store, frame) = open(&from);
    let reduced = Store::open_held(&from, Budget { ram: 4 << 20, workers: 4 }).unwrap();
    assert!(reduced.header().top > 0);
    let none = Frame::new(1, 1).unwrap();
    let (dump, out) = (d.0.join("dump.rgb"), d.0.join("out.png"));
    let (mut pieces, mut uncopied, mut other) = (0, 0, Vec::new());
    for (way, req) in ways() {
        for colour in [Colour::Auto, Colour::Srgb] {
            let req = Request { colour, ..req.clone() };
            let whole = export::export(&store, &frame, &Request { dump_pixels: Some(dump.clone()), ..req.clone() }, &out, &NEVER).unwrap();
            assert_eq!(whole.colour.starts_with("converted"), colour == Colour::Srgb, "{}", whole.colour);
            let all = fs::read(&dump).unwrap();
            let (w, h) = (whole.width, whole.height);
            let (pw, ph) = (w / 3, h / 4);
            let places = [(0, 0), (w - pw, 0), (0, h - ph), (w - pw, h - ph), ((w - pw) / 2, (h - ph) / 2), (w / 5 + 1, h / 7 + 3)];
            for (i, (x, y)) in places.into_iter().enumerate() {
                let part = if i == 5 { (x, y, 1, 77) } else { (x, y, pw, ph) };
                let want = cut(&all, w, part);
                for (road, store, frame) in [("held", &*store, &*frame), ("read", &reduced, &none)] {
                    let made = piece::save(store, frame, &req, Some(part), true, &out, &NEVER).unwrap_or_else(|e| panic!("{way}, {road}: {e:?}"));
                    assert_eq!((made.saved.width, made.saved.height, made.pixels.len()), (part.2, part.3, want.len()), "{way}, {road}");
                    let n = made.pixels.iter().zip(&want).filter(|(a, b)| a != b).count();
                    let most = made.pixels.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                    if n > 0 {
                        other.push(format!("{way}, {road}, {part:?}: {n} of {} values, by {most} at the most", want.len()));
                    }
                    assert!(made.pixels == cut(&read(&out), part.2, (0, 0, part.2, part.3)), "{way}, {road}: the file");
                    pieces += 1;
                    // The picture's own are not copied unless that is wanted.
                    let made = piece::save(store, frame, &req, Some(part), false, &out, &NEVER).unwrap();
                    let v = made.before(frame);
                    let own: Vec<u8> = (0..v.h).flat_map(|y| v.crop(0, y, v.w, 1).data).copied().collect();
                    assert!((v.w, v.h) == (part.2, part.3) && own == want, "{way}, {road}: where they are");
                    uncopied += made.pixels.is_empty() as u32;
                }
            }
        }
    }
    other.iter().for_each(|o| println!("{o}"));
    println!("{pieces} pieces, {} with other pixels; {uncopied} not copied", other.len());
    assert!(other.is_empty() && uncopied > 0);
    fs::remove_file(dump).unwrap();
    assert_eq!(d.files(), 2);
}

/// The samples of the picture in `file`, all that are there.
fn all_of(file: &Path) -> Picture {
    let kind = Store::open(file, PLENTY).unwrap().header().kind;
    rich::read::read(file, kind, How::default(), true, PLENTY, &NEVER).unwrap().unwrap_or_else(|| panic!("{}: nothing rich", file.display()))
}

/// The part x, y, w, h of `p` as numbers, and how far a step of its samples is.
fn numbers(p: &Picture, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<f64> {
    let c = p.channels();
    let at = (y..y + h).flat_map(|y| {
        let from = (y as usize * p.width as usize + x as usize) * c;
        from..from + w as usize * c
    });
    match &p.samples {
        Samples::U8(v) => at.map(|i| v[i] as f64).collect(),
        Samples::U16(v) => at.map(|i| v[i] as f64).collect(),
        Samples::F32(v) => at.map(|i| v[i] as f64).collect(),
    }
}

/// Pictures with more than 8-bit RGB can hold, of `SIZE`.
fn sources(d: &Folder) -> Vec<PathBuf> {
    let (w, h) = SIZE;
    let mut all = Vec::new();
    for (name, alpha, bits) in [("see-through 8", true, 8), ("deep 16", false, 16), ("both 16", true, 16), ("floats 32", false, 32), ("see-through floats 32", true, 32)] {
        let file = d.0.join(format!("{name}.tif"));
        fs::write(&file, pictures::tiff(&pictures::soft(w, h, alpha, bits), Some(&profile()), &Meta::default())).unwrap();
        all.push(file);
    }
    // Heights in metres: no values of a screen.
    let mut heights = pictures::soft(w, h, false, 32);
    if let Samples::F32(v) = &mut heights.samples {
        v.iter_mut().for_each(|v| *v = *v * 1800.0 - 100.0);
    }
    let file = d.0.join("measured 32.tif");
    fs::write(&file, pictures::tiff(&heights, None, &Meta::default())).unwrap();
    all.push(file);
    let file = d.0.join("drawing 8.svg");
    fs::write(&file, format!("<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'><circle cx='800' cy='600' r='500' fill='#c04030' opacity='.6'/><rect x='300' y='500' width='1200' height='90' fill='#2050a0'/></svg>")).unwrap();
    all.push(file);
    all
}

/// What the export keeps beyond 8-bit RGB its preview has too: all of it is the
/// export's own file, cropped, turned, smaller or larger; a piece has the samples that
/// the whole has there; and what is looked at is that as the viewer shows it.
#[test]
fn a_rich_picture_is_previewed_with_all_it_has() {
    let d = Folder::new();
    let from = sources(&d);
    let files = AtomicUsize::new(0);
    let furthest = std::sync::Mutex::new(std::collections::BTreeMap::<String, (f64, u8)>::new());
    std::thread::scope(|threads| {
        for from in &from {
            let (d, files, furthest) = (&d, &files, &furthest);
            threads.spawn(move || {
                let name = from.file_stem().unwrap().to_string_lossy().into_owned();
                let (store, frame) = open(from);
                let measured = name.starts_with("measured");
                for (way, req) in ways() {
                    if matches!(way, "half as large" | "turned the other way" | "upside down" | "wider and lower") {
                        continue;
                    }
                    for key in ["png", "tiff"] {
                        let what = format!("{name}, {way}, {key}");
                        let req = Request { fmt: formats::save(key).unwrap(), threads: 2, ..req.clone() };
                        let (a, b) = (d.0.join(format!("a {what}")), d.0.join(format!("b {what}")));
                        let real = export::export(&store, &frame, &req, &a, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                        assert_eq!(real.phases.road, Road::Rich, "{what}");
                        let whole = piece::save(&store, &frame, &req, None, false, &b, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                        assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{what}");
                        assert_eq!((&whole.saved.lost, whole.whole), (&real.lost, real.bytes as f64), "{what}");
                        assert_eq!(whole.measured, measured && key == "tiff", "{what}");
                        let shown = read(&a);
                        let off = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                        assert_eq!(whole.pixels.len(), shown.len());
                        let mut seen = if whole.measured { 0 } else { off(&whole.pixels, &shown) };
                        // Pieces.
                        let all = all_of(&a);
                        let (w, h) = (real.width, real.height);
                        let step = if all.bits() == 32 { 1.0 / if measured { 1.0 } else { 65535.0 } } else { 1.0 };
                        let mut far = 0f64;
                        for part in [(0, 0, w / 3, h / 4), (w - w / 3, h - h / 4, w / 3, h / 4), (w / 5 + 1, h / 7 + 3, w / 2, h / 2)] {
                            let made = piece::save(&store, &frame, &req, Some(part), true, &b, &NEVER).unwrap();
                            assert_eq!((made.saved.width, made.saved.height, &made.saved.lost), (part.2, part.3, &real.lost), "{what}");
                            let (got, want) = (numbers(&all_of(&b), (0, 0, part.2, part.3)), numbers(&all, part));
                            assert_eq!(got.len(), want.len(), "{what}");
                            far = got.iter().zip(&want).fold(far, |far, (a, b)| far.max((a - b).abs() / step));
                            seen = seen.max(off(&made.pixels, &cut(&whole.pixels, w, part)));
                            assert_eq!(made.before(&frame).data.len(), made.pixels.len());
                        }
                        let own = matches!(way, "as it is" | "cut out");
                        assert!(far <= if own { 0.0 } else { 1.0 } && seen <= 1, "{what}: {far} steps, {seen} levels");
                        let mut furthest = furthest.lock().unwrap();
                        let most = furthest.entry(format!("{name}, {key}")).or_default();
                        *most = (most.0.max(far), most.1.max(seen));
                        files.fetch_add(1, Ordering::Relaxed);
                        fs::remove_file(a).unwrap();
                        fs::remove_file(b).unwrap();
                    }
                }
            });
        }
    });
    furthest.into_inner().unwrap().iter().for_each(|(what, (far, seen))| println!("{what}: a piece's samples at most {far:.3} steps off, what is seen {seen} levels"));
    println!("{} exports, each whole and in three pieces", files.load(Ordering::Relaxed));
    assert_eq!(files.into_inner(), from.len() * 10 * 2);
}

/// A PFM's floats and a JPEG XR's are light: the preview shows them as a reader does.
#[test]
fn light_is_previewed_as_it_is_shown() {
    let d = Folder::new();
    for from in sources(&d).iter().filter(|p| p.file_stem().unwrap().to_string_lossy().contains("floats 32")) {
        let (store, frame) = open(from);
        for (way, req) in ways().into_iter().filter(|w| matches!(w.0, "as it is" | "cut out" | "shrunk")) {
            for key in ["pfm", "jxr", "jxl"] {
                let what = format!("{from:?}, {way}, {key}");
                let fmt = formats::save(key).unwrap();
                let req = Request { fmt, lossless: fmt.lossless, threads: 2, ..req.clone() };
                let out = d.0.join(format!("light.{key}"));
                let whole = piece::save(&store, &frame, &req, None, false, &out, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                let far = whole.pixels.iter().zip(&read(&out)).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                assert!(far <= 1, "{what}: {far} levels");
            }
        }
    }
}

/// The formats with a codec of their own (P6-E6): the preview is the export's own file,
/// says the same of what is lost, and shows what a reader makes of it.
#[test]
fn webp_avif_jpeg_xl_jpeg_2000_and_gif_are_previewed_with_all_they_keep() {
    let d = Folder::new();
    let some = ["see-through 8", "both 16", "see-through floats 32"];
    for from in sources(&d).iter().filter(|p| some.contains(&&*p.file_stem().unwrap().to_string_lossy())) {
        let (store, frame) = open(from);
        for (way, req) in ways().into_iter().filter(|w| matches!(w.0, "as it is" | "cut out" | "shrunk")) {
            for (key, lossless) in [("webp", true), ("webp", false), ("avif", false), ("jxl", true), ("jxl", false), ("jp2", true), ("jp2", false), ("gif", false)] {
                let what = format!("{from:?}, {way}, {key}, lossless: {lossless}");
                let req = Request { fmt: formats::save(key).unwrap(), lossless, threads: 4, ..req.clone() };
                let (a, b) = (d.0.join(format!("a.{key}")), d.0.join(format!("b.{key}")));
                let real = export::export(&store, &frame, &req, &a, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                assert_eq!(real.phases.road, Road::Rich, "{what}");
                let whole = piece::save(&store, &frame, &req, None, false, &b, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{what}");
                assert_eq!((&whole.saved.lost, whole.whole), (&real.lost, real.bytes as f64), "{what}");
                let shown = read(&a);
                let (w, h) = (real.width, real.height);
                let part = (w / 5 + 1, h / 7 + 3, w / 2, h / 2);
                let made = piece::save(&store, &frame, &req, Some(part), true, &b, &NEVER).unwrap();
                assert_eq!((made.saved.width, made.saved.height, &made.saved.lost), (part.2, part.3, &real.lost), "{what}");
                for (given, shown) in [(&whole.pixels, &shown), (&made.pixels, &read(&b))] {
                    assert_eq!(given.len(), shown.len(), "{what}");
                    let far = given.iter().zip(shown.iter()).map(|(a, b)| a.abs_diff(*b));
                    if lossless {
                        let far = far.max().unwrap();
                        assert!(far <= 1, "{what}: {far} levels");
                    } else if key != "gif" {
                        let mean = far.map(|d| d as f64).sum::<f64>() / given.len() as f64;
                        assert!(mean < 3.0, "{what}: {mean} levels");
                    }
                }
            }
        }
    }
}

/// How long the whole file gets is told from a piece of it, of 16 bits and with
/// transparency too.
#[test]
fn how_long_a_rich_file_gets() {
    let d = Folder::new();
    let (w, h) = (3000u32, 2200u32);
    let px = picture(w, h);
    // (Its low bits are noise, as a camera's.)
    let deep = |i: usize, v: u8| v as u16 * 257 ^ (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3] as u16 & 63;
    let samples = Samples::U16(px.chunks(3).enumerate().flat_map(|(i, p)| [deep(i * 3, p[0]), deep(i * 3 + 1, p[1]), deep(i * 3 + 2, p[2]), if i % 3000 < 700 { 30_000 } else { 65_535 }]).collect());
    let from = d.0.join("from.png");
    png::write_rich(&from, &Picture { width: w, height: h, alpha: true, samples }, [0, 0, w, h], None, 300.0, 4, &NEVER).unwrap();
    let (store, frame) = open(&from);
    let out = d.0.join("out");
    let deep = [("png", false), ("tiff", false), ("webp", false), ("webp", true), ("jxl", false), ("jxl", true), ("jp2", false), ("jp2", true), ("avif", false)];
    for (key, eight_bits, lossless) in deep.map(|(key, lossless)| (key, false, lossless)).into_iter().chain([("png", true, false)]) {
        let req = Request { eight_bits, lossless, ..request(key) };
        let real = export::export(&store, &frame, &req, &out, &NEVER).unwrap().bytes as f64;
        for part in [(0, 500, 1500, 1200), (1500, 500, 1500, 1200)] {
            let made = piece::save(&store, &frame, &req, Some(part), false, &out, &NEVER).unwrap();
            let off = made.whole / real - 1.0;
            println!("{key}, 8 bits: {eight_bits}, lossless: {lossless}, from {part:?}: {:+.1} %", off * 100.0);
            assert!(off.abs() < 0.15, "{key}: {real} bytes, told {}", made.whole);
        }
    }
}

/// One that is held reduced is previewed from its file with all it has.
#[test]
fn a_rich_picture_held_reduced() {
    let d = Folder::new();
    let from = d.0.join("from.png");
    png::write_rich(&from, &pictures::soft(1200, 900, true, 16), [0, 0, 1200, 900], None, 300.0, 4, &NEVER).unwrap();
    let reduced = Store::open_held(&from, Budget { ram: 4 << 20, workers: 4 }).unwrap();
    assert!(reduced.header().top > 0);
    let none = Frame::new(1, 1).unwrap();
    let req = Request { box_: Some([600.0, 450.0, 800.0, 600.0]), angle: 9.0, ram: Some(4 << 30), ..request("png") };
    let (a, b) = (d.0.join("a.png"), d.0.join("b.png"));
    export::save(&Arc::new(Store::open_to_save(&from, PLENTY, How::default()).unwrap()), &req, &a, &NEVER).unwrap();
    let made = piece::save(&reduced, &none, &req, None, true, &b, &NEVER).unwrap();
    assert_eq!(made.saved.phases.road, Road::Rich);
    assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap());
}

/// What is said to be lost is what the export loses, and it goes the same road.
#[test]
fn what_is_lost_is_the_exports() {
    let d = Folder::new();
    let samples = Samples::U16((0..300 * 200 * 4u32).map(|i| (i * 40503 % 65536) as u16).collect());
    let from = d.0.join("from.png");
    png::write_rich(&from, &Picture { width: 300, height: 200, alpha: true, samples }, [0, 0, 300, 200], None, 300.0, 4, &NEVER).unwrap();
    let (store, frame) = open(&from);
    let mut rich = Vec::new();
    for row in TABLE.iter().filter(|row| extra::ready(row.key)) {
        for eight_bits in [false, true] {
            let req = Request { eight_bits, ..request(row.key) };
            let made = piece::save(&store, &frame, &req, None, false, &d.0.join("made"), &NEVER).unwrap().saved;
            let real = export::export(&store, &frame, &req, &d.0.join("real"), &NEVER).unwrap();
            assert_eq!((&made.lost, made.phases.road == Road::Rich), (&real.lost, real.phases.road == Road::Rich), "{}", row.key);
            assert!(fs::read(d.0.join("made")).unwrap() == fs::read(d.0.join("real")).unwrap(), "{}", row.key);
            rich.extend((real.phases.road == Road::Rich).then_some((row.key, eight_bits, real.lost.len())));
        }
    }
    assert!(rich.contains(&("png", false, 0)) && rich.contains(&("png", true, 0)) && rich.contains(&("ppm", false, 1)), "{rich:?}");
}

fn read(path: &Path) -> Vec<u8> {
    Store::open(path, PLENTY).unwrap().load_frame().unwrap().0.into_vec()
}

/// Without a piece it is the export's own file, in every format there is.
#[test]
fn all_of_it_is_the_export_itself() {
    let d = Folder::new();
    let (w, h) = SIZE;
    let px = picture(w, h);
    let v = View { data: &px, stride: w as usize * 3, w, h };
    let (tif, jpg) = (d.0.join("from.tif"), d.0.join("from.jpg"));
    tiff::write(&tif, &v, Some(&profile()), 300.0, 4, 1 << 31, &NEVER).unwrap();
    jpeg::write(&jpg, &v, 90, (1, 1), None, 300.0, 4, &NEVER).unwrap();
    let mut files = 0;
    for from in [&tif, &jpg] {
        let (store, frame) = open(from);
        for key in TABLE.iter().map(|r| r.key).filter(|k| extra::ready(k)) {
            for (way, req) in ways().into_iter().filter(|w| matches!(w.0, "as it is" | "shrunk" | "turned and grown")) {
                for (quality, lossless) in [(None, false), (Some(60), false), (None, true)] {
                    let req = Request { fmt: formats::save(key).unwrap(), quality, lossless, ..req.clone() };
                    if lossless && !req.fmt.lossless || quality.is_some() && req.fmt.quality == 0 {
                        continue;
                    }
                    let what = format!("{from:?} {way} {key} {quality:?} {lossless}");
                    let (a, b, dump) = (d.0.join("a"), d.0.join("b"), d.0.join("dump"));
                    export::export(&store, &frame, &req, &a, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                    let made = piece::save(&store, &frame, &req, None, true, &b, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                    assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{what}");
                    assert_eq!(made.whole, made.saved.bytes as f64, "{what}");
                    let req = Request { dump_pixels: Some(dump.clone()), fmt: formats::save("bmp").unwrap(), ..req };
                    // (JPEG XL and some others are always in sRGB.)
                    if made.saved.colour.starts_with("converted") {
                        assert_ne!(made.pixels.len(), 0);
                    } else {
                        export::export(&store, &frame, &req, &a, &NEVER).unwrap();
                        assert!(made.saved.colour == "as the JPEG has it" || made.pixels == fs::read(&dump).unwrap() || req.colour == Colour::Auto, "{what}");
                    }
                    files += 1;
                }
            }
        }
    }
    println!("{files} files the same");
    assert!(files > 80);
}

/// A JPEG that goes into a PDF as it is does so for a piece too: it is the whole
/// export's file, and what is looked at are the picture's own pixels there.
#[test]
fn a_piece_of_a_jpeg_in_a_pdf() {
    let d = Folder::new();
    let (w, h) = SIZE;
    let from = d.0.join("from.jpg");
    jpeg::write(&from, &View { data: &picture(w, h), stride: w as usize * 3, w, h }, 90, (2, 2), Some(&profile()), 300.0, 4, &NEVER).unwrap();
    let (store, frame) = open(&from);
    let shown = read(&from);
    let (a, b, part) = (d.0.join("a.pdf"), d.0.join("b.pdf"), (301, 402, 1000, 700));
    let as_it_is = export::export(&store, &frame, &request("pdf"), &a, &NEVER).unwrap();
    assert_eq!(as_it_is.phases.road, export::Road::AsItIs);
    for (req, same) in [
        (request("pdf"), true),
        (Request { quality: Some(60), ..request("pdf") }, false),
        (Request { colour: Colour::Srgb, ..request("pdf") }, false),
        (Request { out_size: Some((w - 100, h - 77)), ..request("pdf") }, false),
    ] {
        for copy in [false, true] {
            let made = piece::save(&store, &frame, &req, Some(part), copy, &b, &NEVER).unwrap();
            assert_eq!((made.saved.width, made.saved.height), (part.2, part.3));
            assert_eq!(made.saved.phases.road == export::Road::AsItIs, same);
            assert_eq!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), same);
            if same {
                assert!(made.pixels == cut(&shown, w, part) && made.whole == as_it_is.bytes as f64);
            } else {
                assert!(made.whole > 1.2 * made.saved.bytes as f64, "{} of {}", made.saved.bytes, made.whole);
            }
        }
    }
    assert_eq!(d.files(), 3);
}

/// How far off the size told for the whole file of `px` is, from each of the pieces.
fn told((w, h): (u32, u32), px: &[u8], keys: &[&str], pieces: &[(u32, u32, u32, u32)]) -> f64 {
    let d = Folder::new();
    let from = d.0.join("from.tif");
    tiff::write(&from, &View { data: px, stride: w as usize * 3, w, h }, None, 300.0, 4, 1 << 31, &NEVER).unwrap();
    let (store, frame) = open(&from);
    let out = d.0.join("out");
    let mut worst: f64 = 0.0;
    for key in keys {
        let real = export::export(&store, &frame, &request(key), &out, &NEVER).unwrap().bytes as f64;
        for &part in pieces {
            let made = piece::save(&store, &frame, &request(key), Some(part), true, &out, &NEVER).unwrap();
            let plain = made.saved.bytes as f64 * (w as f64 * h as f64) / (part.2 as f64 * part.3 as f64);
            println!("{key} from {part:?}: {:+.1}% ({:+.1}% by its area alone)", 100.0 * (made.whole / real - 1.0), 100.0 * (plain / real - 1.0));
            worst = worst.max((made.whole / real - 1.0).abs());
        }
    }
    assert_eq!(d.files(), 2);
    worst
}

/// The picture's details (EXIF, XMP) are in the file once, however large it is:
/// they are not taken for something that grows with the picture.
#[test]
fn the_details_are_counted_once() {
    let d = Folder::new();
    let (w, h) = (2400u32, 1800u32);
    let px = picture(w, h);
    let plain = d.0.join("plain.jpg");
    let v = View { data: &px, stride: w as usize * 3, w, h };
    jpeg::write(&plain, &v, 95, (1, 1), None, 300.0, 4, &NEVER).unwrap();
    let mut file = fs::read(&plain).unwrap();
    let mut packet = b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" dc:source=\"".to_vec();
    packet.extend((0..60_000u32).map(|i| b'a' + (i.wrapping_mul(2_654_435_761) >> 27) as u8 % 26));
    packet.extend(b"\"/></rdf:RDF></x:xmpmeta>");
    let mut segment = vec![0xFF, 0xE1];
    segment.extend((packet.len() as u16 + 2).to_be_bytes());
    segment.extend(packet);
    file.splice(2..2, segment);
    let from = d.0.join("from.jpg");
    fs::write(&from, file).unwrap();
    let (store, frame) = open(&from);
    for key in ["jpeg", "png", "webp", "jxl"] {
        let (whole, part) = (d.0.join(format!("whole.{key}")), d.0.join(format!("part.{key}")));
        let saved = export::export(&store, &frame, &request(key), &whole, &NEVER).unwrap();
        assert!(fs::read(&whole).unwrap().windows(10).any(|w| w == b"dc:source="), "{key}: the test's details are not in it");
        let told = piece::save(&store, &frame, &request(key), Some((900, 700, 600, 450)), false, &part, &NEVER).unwrap().whole;
        let off = told / saved.bytes as f64 - 1.0;
        println!("{key}: {} bytes, told {told:.0} ({:+.1} %)", saved.bytes, off * 100.0);
        assert!(off.abs() < 0.15, "{key}: {} bytes, told {told:.0}", saved.bytes);
    }
}

/// The size of the whole file, told from a piece that is not like the rest of it:
/// from the quiet half, and the other.
#[test]
fn how_long_the_whole_file_gets() {
    let size = (5200, 3400);
    assert!(told(size, &picture(size.0, size.1), &["jpeg", "png", "jxl", "tiff", "jp2", "webp"], &[(0, 700, 2600, 2000), (2600, 700, 2600, 2000)]) < 0.15);
}

/// The same of a picture that is long and low.
#[test]
fn how_long_that_of_a_panorama_gets() {
    let size = (12000, 700);
    assert!(told(size, &picture(size.0, size.1), &["jpeg", "png", "jxl", "tiff", "jp2", "avif"], &[(0, 0, 3000, 700), (9000, 0, 3000, 700)]) < 0.15);
}

/// And of a drawing: plain discs on a plain ground, most of them to one side.
#[test]
fn how_long_that_of_a_drawing_gets() {
    let (w, h) = (6000, 4500);
    let mut px = [240, 200, 90].repeat((w * h) as usize);
    let mut x = 77u32;
    let mut next = |below: u32| {
        x = x.wrapping_mul(0x915F_77F5).wrapping_add(0x2C1B_3C6D);
        (x >> 8) % below
    };
    for k in 0..90u32 {
        let (cx, cy, r) = (next(if k % 3 == 0 { w } else { w / 2 }) as i64, next(h) as i64, 60 + next(500) as i64);
        let colour = [next(256) as u8, next(256) as u8, next(256) as u8];
        for y in (cy - r).max(0)..(cy + r).min(h as i64) {
            let half = ((r * r - (y - cy) * (y - cy)) as f64).sqrt() as i64;
            for x in (cx - half).max(0)..(cx + half).min(w as i64) {
                px[(y as usize * w as usize + x as usize) * 3..][..3].copy_from_slice(&colour);
            }
        }
    }
    // (By the area alone it is up to 60 % off. What packs rows exactly is told too
    // large, by up to 41 %: more there is where two tiles meet than what is in them.)
    let pieces = [(0, 300, 3000, 3500), (3000, 300, 3000, 3500)];
    assert!(told((w, h), &px, &["jpeg", "png", "jxl", "jp2"], &pieces) < 0.2);
    assert!(told((w, h), &px, &["tiff", "qoi", "gif"], &pieces) < 0.45);
}

/// Refused in words before anything is made; stopped soon; nothing stays.
#[test]
fn no_memory_and_a_cancel() {
    let d = Folder::new();
    let (w, h) = SIZE;
    let px = picture(w, h);
    let from = d.0.join("from.png");
    png::write(&from, &View { data: &px, stride: w as usize * 3, w, h }, None, 300.0, 4, &NEVER).unwrap();
    let (store, frame) = open(&from);
    let out = d.0.join("out");
    for part in [None, Some((100, 100, 900, 800))] {
        let e = piece::save(&store, &frame, &Request { ram: Some(4 << 20), ..request("png") }, part, true, &out, &NEVER).unwrap_err();
        let Refusal::Words(e) = e else { panic!("{e:?}") };
        assert!(e.reason.starts_with("It takes about ") && e.reason.contains(" of memory, but only 2 MB can be spared"), "{}", e.reason);
        let e = piece::save(&store, &frame, &request("png"), part, true, &out, &AtomicI32::new(1)).unwrap_err();
        assert!(matches!(e, Refusal::Cancelled), "{e:?}");
    }
    assert_eq!(d.files(), 1);
}
