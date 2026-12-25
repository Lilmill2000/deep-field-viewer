//! The rich road of `export::save` (PHASE6_DESIGN 6.3, note of P6-E5): what a
//! picture has beyond 8-bit RGB is in the file, wherever the format keeps it.
//!
//! - Every file of fixtures/make_rich.py goes through PNG, TIFF, PAM, PPM and
//!   PFM, and without loss through WebP, JPEG XL and JPEG 2000, and comes back
//!   sample for sample, or as exactly what its numbers make in the format's;
//!   floats keep their bits.
//! - On the page (white) each such file is the plain road's picture, to a level;
//!   so is one that is cut out, made smaller or bigger, or turned.
//! - Corners that a turn leaves can be seen through.
//! - What is said to be lost, before and after, is what isn't there: for every
//!   kind of file and every format.
//! - Over its own file; a cancel; the bar; too little memory; damaged files; a
//!   picture that is loaded already.

mod common;
#[path = "common/tries.rs"]
mod tries;
#[path = "common/pictures.rs"]
mod pictures;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::fixture;
use dfv_engine::export::extra::{self, TABLE};
use dfv_engine::export::geometry::{box_extent, cos_sin};
use dfv_engine::export::{self, formats, Colour, Lost, Progress, Refusal, Request, Road, Saved};
use dfv_engine::meta::Meta;
use dfv_engine::rich::{read::read, Picture, Samples};
use dfv_engine::{Budget, ErrorKind, Frame, How, Kind, Store};
use pictures::{soft, tiff};

static NEVER: AtomicI32 = AtomicI32::new(0);
const PLENTY: u64 = 8 << 30;

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("dfv-export-rich-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Folder(d)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn names(&self) -> Vec<String> {
        fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(key: &str) -> Request {
    Request { threads: 4, ram: Some(PLENTY), ..Request::new(formats::save(key).unwrap()) }
}

/// Without loss, where the format has a choice.
fn exact(key: &str) -> Request {
    Request { lossless: matches!(key, "webp" | "jxl" | "jp2" | "avif"), ..request(key) }
}

fn open(from: &Path) -> Arc<Store> {
    let budget = Budget { ram: PLENTY, workers: 4 };
    Arc::new(Store::open_to_save(from, budget, How::default()).unwrap_or_else(|e| panic!("{}: {e:?}", from.display())))
}

fn save(from: &Path, req: &Request, out: &Path) -> Saved {
    export::save(&open(from), req, out, &NEVER).unwrap_or_else(|e| panic!("{} as {}: {e:?}", from.display(), out.display()))
}

/// `save` on the rich road.
fn rich(from: &Path, req: &Request, out: &Path) -> Saved {
    let saved = save(from, req, out);
    assert_eq!(saved.phases.road, Road::Rich, "{} as {}", from.display(), out.display());
    assert!(saved.from_ram);
    saved
}

/// The 8-bit RGB that `save` has written of the picture on the plain road.
fn plain(from: &Path, req: &Request, d: &Folder) -> Vec<u8> {
    let (dump, out) = (d.file("plain.raw"), d.file("plain.out"));
    let req = Request { dump_pixels: Some(dump.clone()), ..req.clone() };
    let saved = save(from, &req, &out);
    assert_eq!(saved.phases.road, Road::Memory);
    let px = fs::read(dump).unwrap();
    assert_eq!(px.len(), saved.width as usize * saved.height as usize * 3);
    px
}

/// The picture in a PNG or TIFF, or a file of another kind (by way of a TIFF).
fn picture_of(path: &Path, d: &Folder) -> Picture {
    let kind = match path.extension().and_then(|e| e.to_str()) {
        Some("png") => Kind::Png,
        Some("tif") => Kind::Tiff,
        Some("pfm") => return pfm(path),
        _ => {
            let to = d.file("back.tif");
            rich(path, &request("tiff"), &to);
            return picture_of(&to, d);
        }
    };
    let budget = Budget { ram: PLENTY, workers: 4 };
    let got = read(path, kind, How::default(), true, budget, &NEVER).unwrap();
    got.unwrap_or_else(|| panic!("{} is no more than 8-bit RGB", path.display()))
}

/// The numbers of a PFM that was written here: "PF", the size, -1.0 for the low
/// byte first, and the rows from the bottom up.
fn pfm(path: &Path) -> Picture {
    let file = fs::read(path).unwrap();
    let mut at = 0;
    let mut line = || {
        let n = file[at..].iter().position(|&b| b == b'\n').unwrap();
        at += n + 1;
        String::from_utf8(file[at - n - 1..at - 1].to_vec()).unwrap()
    };
    assert_eq!(line(), "PF");
    let size: Vec<u32> = line().split(' ').map(|v| v.parse().unwrap()).collect();
    assert_eq!(line().parse::<f64>().unwrap(), -1.0);
    let v: Vec<f32> = file[at..].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
    let row = size[0] as usize * 3;
    assert_eq!(v.len(), row * size[1] as usize);
    let samples = Samples::F32(v.chunks_exact(row).rev().flatten().copied().collect());
    Picture { width: size[0], height: size[1], alpha: false, samples }
}

fn write(p: &Picture, path: &Path) {
    let whole = [0, 0, p.width, p.height];
    export::png::write_rich(path, p, whole, None, 300.0, 4, &NEVER).unwrap();
}

/// The samples of a 16-bit picture; of 8 bits as 16.
fn sixteen(p: &Picture) -> Vec<u16> {
    match &p.samples {
        Samples::U8(v) => v.iter().map(|&v| v as u16 * 257).collect(),
        Samples::U16(v) => v.clone(),
        Samples::F32(v) => v.iter().map(|v| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect(),
    }
}

fn bits_of(p: &Picture) -> Vec<u32> {
    match &p.samples {
        Samples::F32(v) => v.iter().map(|v| v.to_bits()).collect(),
        _ => panic!("no floats"),
    }
}

/// The picture on the page (white), in levels of 8 bits.
fn on_the_page(p: &Picture) -> Vec<f64> {
    let (v, c) = (sixteen(p), p.channels());
    let mut out = Vec::with_capacity(v.len() / c * 3);
    for px in v.chunks_exact(c) {
        let a = if c == 4 { px[3] as f64 / 65535.0 } else { 1.0 };
        out.extend(px[..3].iter().map(|&v| (v as f64 / 65535.0 * a + 1.0 - a) * 255.0));
    }
    out
}

/// Every PNG and TIFF of make_rich.py and make.py that opens without a warning,
/// and what `rich::read` (rich_read.rs) gives of it to a target of whole numbers.
struct Source {
    name: String,
    path: PathBuf,
    whole: Option<Picture>,
}

impl Source {
    fn read(&self, floats: bool) -> Option<Picture> {
        let kind = if self.name.ends_with(".tif") { Kind::Tiff } else { Kind::Png };
        read(&self.path, kind, How::default(), floats, Budget { ram: PLENTY, workers: 4 }, &NEVER).ok().flatten()
    }
}

fn sources() -> Vec<Source> {
    let dir = fixture::dir();
    let mut all = Vec::new();
    for dir in [dir.join("rich"), dir] {
        for e in fs::read_dir(&dir).unwrap_or_else(|e| panic!("{} ({e}): run make.py and make_export.py", dir.display())) {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if ["png", "apng", "tif"].iter().any(|x| name.ends_with(&format!(".{x}"))) {
                let mut source = Source { name, path, whole: None };
                source.whole = source.read(false);
                let store = Store::open_to_save(&source.path, Budget { ram: PLENTY, workers: 4 }, How::default());
                // (Grey with opacity whose 0 is white is one the plain road, and so
                // `Store`, doesn't read.)
                let Ok(store) = store else { continue };
                if source.whole.is_some() || store.load_frame().is_ok() && store.status().warning().is_none() {
                    all.push(source);
                }
            }
        }
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    assert!(all.iter().filter(|s| s.whole.is_some()).count() > 500);
    all
}

/// Run `check` on every item, on five threads.
fn each<T: Sync>(all: &[T], check: impl Fn(&T, &Folder) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..5 {
            s.spawn(|| {
                let d = Folder::new("each");
                while let Some(one) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    check(one, &d);
                }
            });
        }
    });
}

/// The numbers of `p` as a format of `alpha` and `bits` (8 or 16) has them.
fn numbers(p: &Picture, alpha: bool, bits: u8) -> Vec<u16> {
    let wide = |v: f64| if bits == 8 { (v * 255.0 + 0.5) as u16 * 257 } else { (v * 65535.0 + 0.5) as u16 };
    let v: Vec<f64> = match &p.samples {
        Samples::U8(v) => v.iter().map(|&v| v as f64 / 255.0).collect(),
        Samples::U16(v) => v.iter().map(|&v| v as f64 / 65535.0).collect(),
        Samples::F32(v) => v.iter().map(|&v| (v as f64).max(0.0).min(1.0)).collect(),
    };
    if !p.alpha || alpha {
        return v.into_iter().map(wide).collect();
    }
    v.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]].map(|v| wide(v * p[3] + 1.0 - p[3]))).collect()
}

fn furthest(a: &[u16], b: &[u16]) -> u16 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0)
}

#[test]
fn every_file_keeps_what_the_format_has_a_place_for() {
    let all = sources();
    let counts = [const { AtomicUsize::new(0) }; 3];
    each(&all, |s, d| {
        let store = open(&s.path);
        let h = store.header().clone();
        drop(store);
        let formats = [("png", true, 16), ("tiff", true, 32), ("pam", true, 16), ("ppm", false, 16), ("webp", true, 8), ("jxl", true, 32), ("jp2", true, 16)];
        for (key, alpha, bits) in formats {
            let out = d.file(&format!("a.{}", if key == "tiff" { "tif" } else { key }));
            // (JPEG XL's floats are light: below.)
            let want = s.read(key == "tiff");
            let saved = save(&s.path, &exact(key), &out);
            let Some(want) = want.filter(|p| p.bits() > 8 && bits > 8 || p.alpha && alpha) else {
                assert_ne!(saved.phases.road, Road::Rich, "{} as {key}", s.name);
                counts[0].fetch_add(1, Ordering::Relaxed);
                continue;
            };
            assert_eq!(saved.phases.road, Road::Rich, "{} as {key}", s.name);
            let got = picture_of(&out, d);
            assert_eq!((got.width, got.height, got.alpha), (want.width, want.height, want.alpha && alpha), "{} as {key}", s.name);
            if key == "jxl" && want.bits() == 32 {
                // (Those that are scaled to be shown are saved as they are shown.)
                assert_eq!(got.bits(), if saved.lost.iter().any(|l| matches!(l, Lost::Scaled(_))) { 16 } else { 32 }, "{}: {:?}", s.name, saved.lost);
                continue;
            }
            assert_eq!(got.bits(), want.bits().min(bits), "{} as {key}", s.name);
            // (Brought to sRGB: a grey picture's profile is none for RGB, and a
            // PAM and a PPM have none.)
            if h.icc.is_some() && (h.grey || !matches!(key, "png" | "tiff")) {
                continue;
            }
            if got.bits() == 32 {
                assert!(bits_of(&got) == bits_of(&want), "{} as {key}: other floats", s.name);
                counts[1].fetch_add(1, Ordering::Relaxed);
            } else {
                // (Worked out in 32-bit floats: half a step may fall either way.)
                let near = key == "ppm" || key == "webp" || want.bits() == 32;
                let off = furthest(&sixteen(&got), &numbers(&want, alpha, got.bits()));
                assert!(off <= u16::from(near), "{} as {key}: {off} of 65,535 off", s.name);
                counts[2].fetch_add(1, Ordering::Relaxed);
            }
        }
    });
    let counts = counts.map(|c| c.into_inner());
    eprintln!("on the plain road {}, floats {}, whole numbers {}", counts[0], counts[1], counts[2]);
    assert!(counts.iter().all(|&n| n > 60), "{counts:?}");
}

type Shape = (&'static str, Option<[f64; 4]>, f64, Option<(u32, u32)>, bool);

/// As a crop box asks for them: cut out, smaller, bigger, turned.
const SHAPES: [Shape; 12] = [
    ("whole", None, 0.0, None, false),
    ("cut", Some([150.0, 100.0, 120.0, 90.0]), 0.0, None, false),
    ("cut between pixels", Some([150.3, 100.7, 121.4, 90.2]), 0.0, None, false),
    ("cut past the edge", Some([20.0, 200.0, 120.0, 90.0]), 0.0, None, false),
    ("smaller", None, 0.0, Some((131, 97)), false),
    ("smaller in light", None, 0.0, Some((131, 97)), true),
    ("bigger", Some([150.0, 100.0, 80.0, 60.0]), 0.0, Some((320, 240)), false),
    ("wider", None, 0.0, Some((410, 100)), false),
    ("turned", Some([150.0, 110.0, 120.0, 80.0]), 17.0, None, false),
    ("turned, smaller", Some([150.0, 110.0, 180.0, 120.0]), -8.5, Some((60, 40)), false),
    ("turned, bigger", Some([150.0, 110.0, 60.0, 40.0]), 45.0, Some((240, 160)), false),
    ("turned about", Some([150.0, 110.0, 200.0, 150.0]), 180.0, None, false),
];

fn shaped(key: &str, (_, box_, angle, out_size, linear): Shape) -> Request {
    Request { box_, angle, out_size, linear, ..request(key) }
}

#[test]
fn shaped_it_is_the_plain_road_s_picture() {
    let d = Folder::new("shapes");
    let mut worst = (0.0, String::new());
    let (mut all, mut further) = (0, 0);
    for (alpha, bits) in [(true, 8), (false, 16), (true, 16)] {
        let from = d.file("soft.png");
        // (The plain road cuts 16 bits to 8, up to a level for the colour and one
        // for the opacity. So that this isn't what is measured: 256 values.)
        let mut soft = soft(300, 220, alpha, bits);
        if let Samples::U16(v) = &mut soft.samples {
            v.iter_mut().for_each(|v| *v = (*v >> 8) * 257);
        }
        write(&soft, &from);
        for shape in SHAPES {
            for (key, ext) in [("png", "png"), ("tiff", "tif"), ("ppm", "ppm"), ("tga", "tga"), ("webp", "webp"), ("jxl", "jxl"), ("avif", "avif"), ("jp2", "jp2")] {
                // (What the format has no more place for than a plain picture.)
                let (keeps_alpha, keeps_bits) = (!matches!(key, "ppm"), if matches!(key, "tga" | "webp") { 8 } else { 16 });
                if !(alpha && keeps_alpha || bits > 8 && keeps_bits > 8) {
                    continue;
                }
                let (req, out) = (Request { lossless: exact(key).lossless, ..shaped(key, shape) }, d.file(&format!("out.{ext}")));
                let was = plain(&from, &req, &d);
                let saved = rich(&from, &req, &out);
                let got = picture_of(&out, &d);
                assert_eq!((got.width, got.height), (saved.width, saved.height));
                assert_eq!(got.alpha, alpha && keeps_alpha);
                let page = on_the_page(&got);
                assert_eq!(page.len(), was.len(), "{key} {}", shape.0);
                for (a, &b) in page.iter().zip(&was) {
                    let off = (a - b as f64).abs();
                    all += 1;
                    // As levels of the file on the page.
                    further += usize::from((a.round() - b as f64).abs() > 1.0);
                    if off > worst.0 {
                        worst = (off, format!("{bits} bits, alpha {alpha}, {key}, {}", shape.0));
                    }
                }
            }
        }
    }
    eprintln!("{all} samples, {further} of them two levels off; the furthest {:.2}: {}", worst.0, worst.1);
    // (Either road rounds twice, colour and opacity.)
    assert!(worst.0 < 2.0 && further * 1000 < all, "{further} of {all}, {:.2}: {}", worst.0, worst.1);
}

/// How much of an output pixel's middle lies in the picture, in output pixels.
fn inside(x: u32, y: u32, (w, h): (u32, u32), b: [f64; 4], angle: f64, (sw, sh): (f64, f64)) -> f64 {
    let ((cos, sin), scale) = (cos_sin(angle), w as f64 / b[2]);
    let (x, y) = ((x as f64 + 0.5 - w as f64 / 2.0) / scale, (y as f64 + 0.5 - h as f64 / 2.0) / scale);
    let (x, y) = (b[0] + x * cos - y * sin, b[1] + x * sin + y * cos);
    x.min(sw - x).min(y).min(sh - y) * scale
}

#[test]
fn corners_that_a_turn_leaves_are_see_through() {
    let d = Folder::new("corners");
    let from = d.file("whole.png");
    // The picture turned whole: its corners' box is around it.
    let (w, h) = (300u32, 220u32);
    let angle = 20.0;
    let (ex, ey) = box_extent(w as f64, h as f64, angle);
    let b = [150.0, 110.0, (ex * 2.0).floor(), (ey * 2.0).floor()];
    for (alpha, bits, size) in [(true, 8, None), (false, 16, None), (true, 16, Some((201, 170))), (false, 16, Some((620, 526)))] {
        write(&soft(w, h, alpha, bits), &from);
        for (key, ext, holds) in [("png", "png", true), ("tiff", "tif", true), ("pam", "pam", true), ("ppm", "ppm", false)] {
            if bits == 8 && !holds {
                continue;
            }
            let out = d.file(&format!("out.{ext}"));
            let saved = rich(&from, &Request { box_: Some(b), angle, out_size: size, ..request(key) }, &out);
            let got = picture_of(&out, &d);
            assert_eq!(got.alpha, holds, "{key}");
            let v = sixteen(&got);
            if !holds {
                // As the plain road has it: the edge's colour goes on.
                assert!(v.chunks_exact(3).take(4).all(|p| p != [65535; 3]), "{key}");
                continue;
            }
            let (mut clear, mut opaque) = (0, 0);
            for (i, p) in v.chunks_exact(4).enumerate() {
                let (x, y) = (i as u32 % saved.width, i as u32 / saved.width);
                let far = inside(x, y, (saved.width, saved.height), b, angle, (w as f64, h as f64));
                if far < -0.51 {
                    assert_eq!(p[3], 0, "{key}: {x}, {y}");
                    clear += 1;
                } else if far > 0.51 && !alpha {
                    assert_eq!(p[3], 65535, "{key}: {x}, {y}");
                    opaque += 1;
                }
            }
            assert!(clear > 5000 && (alpha || opaque > 5000), "{key}: {clear}, {opaque}");
        }
    }
    // A box inside the picture leaves none, and a picture without opacity stays so.
    write(&soft(w, h, false, 16), &from);
    let out = d.file("out.png");
    rich(&from, &Request { box_: Some([150.0, 110.0, 80.0, 60.0]), angle, ..request("png") }, &out);
    assert!(!picture_of(&out, &d).alpha);
}

#[test]
fn eight_bits_when_that_is_asked_for() {
    let d = Folder::new("eight");
    let (from, out, was) = (d.file("a.png"), d.file("out.png"), d.file("was.png"));
    let eight = |key| Request { eight_bits: true, ..request(key) };
    // The plain road, and nobody is told what they asked for.
    write(&soft(90, 70, false, 16), &from);
    let saved = save(&from, &eight("png"), &out);
    assert_eq!((saved.phases.road, saved.lost), (Road::Memory, vec![]));
    assert_eq!(export::loses(open(&from).header(), formats::save("png").unwrap(), true), []);
    // Transparency isn't bits.
    write(&soft(90, 70, true, 16), &from);
    for (key, out) in [("png", &out), ("tiff", &was.with_extension("tif"))] {
        let saved = rich(&from, &eight(key), out);
        assert_eq!(saved.lost, []);
        let got = picture_of(out, &d);
        assert_eq!((got.alpha, got.bits()), (true, 8));
        assert_eq!(furthest(&sixteen(&got), &numbers(&soft(90, 70, true, 16), true, 8)), 0);
    }
}

/// A float TIFF of `p` with `icc`.
fn float_tiff(p: &Picture, icc: Option<&[u8]>, to: &Path) {
    fs::write(to, tiff(p, icc, &Meta::NONE)).unwrap();
}

/// Darker than black, brighter than white, and hardly there.
fn wild(w: u32, h: u32, alpha: bool) -> Picture {
    let mut p = soft(w, h, alpha, 32);
    let Samples::F32(v) = &mut p.samples else { panic!() };
    let c = 3 + alpha as usize;
    for (i, v) in v.iter_mut().enumerate().filter(|(i, _)| i % c != 3) {
        match i % 11 {
            0 => *v *= 700.0,
            1 => *v = -*v,
            2 => *v *= 1e-9,
            _ => {}
        }
    }
    p
}

#[test]
fn floats_stay_the_numbers_they_are() {
    let d = Folder::new("floats");
    let (tif, pfm, back) = (d.file("a.tif"), d.file("a.pfm"), d.file("b.tif"));
    for alpha in [false, true] {
        let p = wild(83, 61, alpha);
        float_tiff(&p, None, &tif);
        assert!(bits_of(&picture_of(&tif, &d)) == bits_of(&p));
        // TIFF to TIFF: the same bits.
        assert_eq!(rich(&tif, &request("tiff"), &back).lost, []);
        assert!(bits_of(&picture_of(&back, &d)) == bits_of(&p), "alpha {alpha}");
        // To PFM, which has no opacity. These are no display values (they are
        // brightened to be seen): the numbers stay.
        let saved = rich(&tif, &request("pfm"), &pfm);
        assert_eq!(saved.lost, if alpha { vec![Lost::Transparency] } else { vec![] });
        if !alpha {
            assert!(bits_of(&picture_of(&pfm, &d)) == bits_of(&p));
            rich(&pfm, &request("pfm"), &d.file("b.pfm"));
            assert!(fs::read(&pfm).unwrap() == fs::read(d.file("b.pfm")).unwrap());
        }
        // Display values become light there, and come back to a float's last digits.
        let q = soft(83, 61, false, 32);
        float_tiff(&q, None, &tif);
        assert_eq!(rich(&tif, &request("pfm"), &pfm).lost, []);
        assert_eq!(rich(&pfm, &request("tiff"), &back).lost, []);
        let floats = |p: &Picture| match &p.samples {
            Samples::F32(v) => v.clone(),
            _ => panic!("not floats"),
        };
        let (was, light, came) = (floats(&q), floats(&picture_of(&pfm, &d)), floats(&picture_of(&back, &d)));
        let to_light = |v: f64| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        assert!(was.iter().zip(&light).all(|(w, l)| (to_light(*w as f64) - *l as f64).abs() < 1e-7));
        let off = was.iter().zip(&came).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        let same = was.iter().zip(&came).filter(|(a, b)| a == b).count();
        eprintln!("TIFF, PFM, TIFF: {same} of {} floats the same bits, the others within {off:e}", was.len());
        assert!(off <= 1.2e-7);
        // To whole numbers: nothing is brighter than white.
        let out = d.file("a.png");
        let mut lost = vec![Lost::Floats(32)];
        // (What is as wild as that is brightened, to be seen, and saved as shown.)
        let p = soft(83, 61, alpha, 32);
        float_tiff(&p, None, &tif);
        assert_eq!(rich(&tif, &request("png"), &out).lost, lost);
        let got = picture_of(&out, &d);
        assert!(furthest(&sixteen(&got), &numbers(&p, true, 16)) <= 1);
        lost = vec![Lost::Bits(32)];
        lost.extend(alpha.then_some(Lost::Transparency));
        assert_eq!(save(&tif, &request("jpeg"), &d.file("a.jpg")).lost, lost);
    }
}

/// JPEG XL's floats are light, as a PFM's: a render keeps every bit of it, a screen's
/// values come back to their last digits. What is only measured is saved as it is shown.
#[test]
fn floats_in_a_jpeg_xl_are_light() {
    let d = Folder::new("jxl");
    let (tif, pfm, jxl, back) = (d.file("a.tif"), d.file("a.pfm"), d.file("a.jxl"), d.file("b.pfm"));
    let floats = |p: &Picture| match &p.samples {
        Samples::F32(v) => v.clone(),
        _ => panic!("not floats"),
    };
    // From light: brighter than white, darker than black, as they are.
    float_tiff(&soft(83, 61, false, 32), None, &tif);
    rich(&tif, &request("pfm"), &pfm);
    let mut file = fs::read(&pfm).unwrap();
    let at = file.len() - 83 * 61 * 12;
    for (i, v) in file[at..].chunks_exact_mut(4).enumerate() {
        let was = f32::from_le_bytes((&*v).try_into().unwrap());
        v.copy_from_slice(&match i % 11 { 0 => was * 700.0, 1 => -was, 2 => was * 1e-9, _ => was }.to_le_bytes());
    }
    fs::write(&pfm, &file).unwrap();
    assert_eq!(rich(&pfm, &exact("jxl"), &jxl).lost, []);
    assert_eq!(rich(&jxl, &request("pfm"), &back).lost, []);
    assert!(fs::read(&back).unwrap() == file);
    // With loss, too, white isn't the brightest there is.
    rich(&pfm, &request("jxl"), &jxl);
    rich(&jxl, &request("pfm"), &back);
    assert!(floats(&picture_of(&back, &d)).into_iter().fold(0.0, f32::max) > 100.0);
    // Nor does an opacity below nothing stop it, or what is no number.
    let mut q = soft(83, 61, true, 32);
    let Samples::F32(v) = &mut q.samples else { panic!() };
    (v[7], v[11], v[400], v[401], v[402]) = (-0.01, 1.3, f32::NAN, f32::INFINITY, f32::NEG_INFINITY);
    float_tiff(&q, None, &tif);
    for req in [request("jxl"), exact("jxl")] {
        save(&tif, &req, &jxl);
        assert!(plain(&jxl, &request("png"), &d).len() == 83 * 61 * 3);
    }
    for alpha in [false, true] {
        // A screen's values become light there.
        let q = soft(83, 61, alpha, 32);
        float_tiff(&q, None, &tif);
        assert_eq!(rich(&tif, &exact("jxl"), &jxl).lost, []);
        assert_eq!(rich(&jxl, &request("tiff"), &d.file("b.tif")).lost, []);
        let off = floats(&q).iter().zip(&floats(&picture_of(&jxl, &d))).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(off <= 1.2e-7, "{off:e}");
        // Numbers that are scaled to be shown: as a PNG has them.
        float_tiff(&wild(83, 61, alpha), None, &tif);
        let png = save(&tif, &request("png"), &d.file("a.png"));
        let saved = save(&tif, &exact("jxl"), &jxl);
        assert_eq!((saved.phases.road, saved.lost), (png.phases.road, png.lost), "{alpha}");
        // (What needs a curve to be seen at all is saved as it is shown, by either.)
        let was = plain(&tif, &request("png"), &d);
        if saved.phases.road != Road::Rich {
            let now = plain(&jxl, &request("png"), &d);
            let off = now.iter().zip(&was).map(|(a, b)| a.abs_diff(*b)).max();
            assert_eq!((now.len(), off), (was.len(), Some(0)));
            continue;
        }
        let now = picture_of(&jxl, &d);
        assert_eq!((now.bits(), now.alpha), (16, alpha));
        let off = on_the_page(&now).iter().zip(&was).map(|(a, &b)| (a - b as f64).abs()).fold(0.0, f64::max);
        assert!(off < 2.0, "{off}");
    }
}

#[test]
fn light_is_shown_as_the_plain_road_shows_it() {
    let d = Folder::new("light");
    // A PFM's picture, on the plain road and on this one, is the same.
    let (tif, pfm, out) = (d.file("a.tif"), d.file("a.pfm"), d.file("a.png"));
    float_tiff(&soft(90, 70, false, 32), None, &tif);
    rich(&tif, &request("pfm"), &pfm);
    for shape in SHAPES.iter().filter(|s| s.1.is_none()) {
        let was = plain(&pfm, &shaped("png", *shape), &d);
        rich(&pfm, &shaped("png", *shape), &out);
        let off = on_the_page(&picture_of(&out, &d)).iter().zip(&was).map(|(a, &b)| (a - b as f64).abs()).fold(0.0, f64::max);
        assert!(off < 1.5, "{}: {off}", shape.0);
    }
    // Brighter than white in places, or dark all over: as a TIFF it looks the
    // same, and has all of its light.
    for (name, times) in [("bright", 6.0), ("dark", 0.05)] {
        let mut p = soft(90, 70, false, 32);
        let Samples::F32(v) = &mut p.samples else { panic!() };
        v.iter_mut().for_each(|v| *v = *v * *v * times);
        let mut file = b"PF\n90 70\n-1.0\n".to_vec();
        v.chunks_exact(270).rev().flatten().for_each(|v| file.extend(v.to_le_bytes()));
        fs::write(&pfm, file).unwrap();
        assert_eq!(rich(&pfm, &request("tiff"), &tif).lost, []);
        let (was, now) = (plain(&pfm, &request("png"), &d), plain(&tif, &request("png"), &d));
        assert!(was.iter().zip(&now).all(|(a, b)| a.abs_diff(*b) <= 1), "{name}");
        let back = d.file("back.pfm");
        rich(&tif, &request("pfm"), &back);
        let (Samples::F32(a), Samples::F32(b)) = (&p.samples, &picture_of(&back, &d).samples) else { panic!() };
        let off = a.iter().zip(b).map(|(a, b)| (a - b).abs() / a.abs().max(1e-9)).fold(0.0, f32::max);
        eprintln!("PFM, TIFF, PFM, {name}: within {off:e} of each number");
        assert!(off < 4e-7, "{name}: {off:e}");
    }
    // A whole-number picture as PFM holds its light, and comes back.
    let from = d.file("b.png");
    write(&soft(90, 70, false, 16), &from);
    rich(&from, &request("pfm"), &pfm);
    rich(&pfm, &request("png"), &out);
    assert!(furthest(&sixteen(&picture_of(&out, &d)), &sixteen(&soft(90, 70, false, 16))) <= 1);
}

/// Renders and photos of light with soft opacity (OpenEXR, JPEG XR): what lies
/// under them shows through in light, and so it does on white in a format without
/// transparency, as on the plain road. Straight opacity is mixed as it is shown.
#[test]
fn light_that_is_half_seen_through_is_on_white_as_the_plain_road_puts_it() {
    let d = Folder::new("half");
    let mut names: Vec<PathBuf> = fs::read_dir(fixture::dir()).unwrap().map(|e| e.unwrap().path()).collect();
    names.retain(|p| {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        (name.starts_with("exr_") || name.starts_with("jxr_")) && (name.ends_with(".exr") || name.ends_with(".jxr"))
    });
    names.sort();
    let (mut seen, mut soft_ones, mut worst) = (0, [0, 0], [(0.0f64, String::new()), (0.0, String::new())]);
    for from in &names {
        let Ok(store) = Store::open_to_save(from, Budget { ram: PLENTY, workers: 4 }, How::default()) else { continue };
        let h = store.header().clone();
        if !h.alpha || !h.more.is_some_and(|m| m.alpha && m.bits > 8) || store.load_frame().is_err() || store.status().warning().is_some() {
            continue;
        }
        drop(store);
        let tif = d.file("there.tif");
        rich(from, &request("tiff"), &tif);
        let there = picture_of(&tif, &d);
        let soft = sixteen(&there).chunks_exact(4).filter(|p| (6000..60000).contains(&p[3])).count();
        let floats = h.more.is_some_and(|m| m.bits == 32);
        soft_ones[usize::from(h.kind != Kind::Exr)] += usize::from(floats && soft > 50);
        let (w, high) = (h.width as f64, h.height as f64);
        let shapes = [SHAPES[0], ("cut", Some([w / 2.0, high / 2.0, (w / 2.0).ceil(), (high / 2.0).ceil()]), 0.0, None, false)];
        for shape in shapes {
            let was = plain(from, &shaped("ppm", shape), &d);
            for (key, ext) in [("ppm", "ppm"), ("pfm", "pfm")] {
                let out = d.file(&format!("out.{ext}"));
                rich(from, &shaped(key, shape), &out);
                let now = match key {
                    "ppm" => on_the_page(&picture_of(&out, &d)),
                    // (As the plain road shows it: light.)
                    _ => plain(&out, &request("ppm"), &d).into_iter().map(f64::from).collect(),
                };
                let off = now.iter().zip(&was).map(|(a, &b)| (a - b as f64).abs()).fold(0.0, f64::max);
                if off > worst[usize::from(floats)].0 {
                    worst[usize::from(floats)] = (off, format!("{} as {key}, {}", from.file_name().unwrap().to_string_lossy(), shape.0));
                }
                seen += 1;
            }
        }
    }
    eprintln!("{seen} saves, with soft opacity {soft_ones:?}; the furthest of 16 bits and of floats: {worst:?}");
    assert!(soft_ones.iter().all(|&n| n > 0), "{soft_ones:?}");
    // (Of 16 bits the plain road takes 8 before it mixes, and a PFM is seen in 8.)
    assert!(worst[0].0 <= 2.0 && worst[1].0 <= 1.5, "{worst:?}");
}

/// "Convert to sRGB" of a float TIFF without a profile: numbers that are scaled to
/// be shown are none of sRGB's, and are not said to be. The new file looks like the
/// old one.
#[test]
fn floats_that_are_scaled_to_be_shown_look_the_same_after_convert_to_srgb() {
    let d = Folder::new("scaled");
    let (tif, out) = (d.file("a.tif"), d.file("b.tif"));
    let srgb = |key| Request { colour: Colour::Srgb, ..request(key) };
    let of = |alpha: bool, make: &dyn Fn(usize, f32) -> f32| {
        let mut p = soft(83, 61, alpha, 32);
        let Samples::F32(v) = &mut p.samples else { panic!() };
        let c = 3 + alpha as usize;
        v.iter_mut().enumerate().filter(|(i, _)| i % c != 3).for_each(|(i, v)| *v = make(i / c, *v));
        p
    };
    let kinds: [(&str, bool, &dyn Fn(usize, f32) -> f32); 6] = [
        ("0 to 5", true, &|i, v| if i % 83 == 82 { 5.0 } else { v * 5.0 }),
        ("one below 0", true, &|i, v| if i == 900 { -0.25 } else { v }),
        ("-1 to 1", true, &|_, v| v * 2.0 - 1.0),
        ("dim", true, &|_, v| v * 0.02),
        ("a few very bright", true, &|i, v| if i % 997 == 0 { v * 900.0 } else { v }),
        ("a screen's", false, &|_, v| v),
    ];
    for (name, scaled, make) in kinds {
        for alpha in [false, true] {
            let p = of(alpha, make);
            float_tiff(&p, None, &tif);
            let saved = rich(&tif, &srgb("tiff"), &out);
            assert!(bits_of(&picture_of(&out, &d)) == bits_of(&p), "{name}, {alpha}");
            let icc = open(&out).header().icc.is_some();
            assert_eq!((icc, saved.colour.contains("scaled to be shown")), (!scaled, scaled), "{name}, {alpha}: {}", saved.colour);
            let (was, now) = (plain(&tif, &request("png"), &d), plain(&out, &request("png"), &d));
            let off = was.iter().zip(&now).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert_eq!(off, 0, "{name}, {alpha}: {off} levels");
        }
    }
    // And every float TIFF of the fixtures.
    let mut seen = [0, 0];
    for s in sources().iter().filter(|s| s.name.ends_with(".tif")) {
        let h = open(&s.path).header().clone();
        if !h.more.is_some_and(|m| m.bits == 32) {
            continue;
        }
        let saved = save(&s.path, &srgb("tiff"), &out);
        if saved.phases.road != Road::Rich {
            continue;
        }
        let (was, now) = (plain(&s.path, &srgb("png"), &d), plain(&out, &srgb("png"), &d));
        let off = was.iter().zip(&now).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(off <= 1, "{}: {off} levels ({})", s.name, saved.colour);
        seen[usize::from(saved.colour.contains("scaled to be shown"))] += 1;
    }
    eprintln!("float TIFFs of the fixtures: {} of a screen's values, {} scaled", seen[0], seen[1]);
    assert!(seen[0] > 5 && seen[1] > 5, "{seen:?}");
}

/// An index of plants (-1 to 1), heights below the sea: numbers, in PFM too.
#[test]
fn numbers_below_nothing_are_the_same_in_a_pfm() {
    let d = Folder::new("below");
    let (tif, pfm) = (d.file("a.tif"), d.file("a.pfm"));
    let mut p = soft(83, 61, false, 32);
    let Samples::F32(v) = &mut p.samples else { panic!() };
    v.iter_mut().for_each(|v| *v = *v * 2.0 - 1.0);
    float_tiff(&p, None, &tif);
    for colour in [Colour::Auto, Colour::Srgb] {
        assert_eq!(rich(&tif, &Request { colour, ..request("pfm") }, &pfm).lost, []);
        assert!(bits_of(&picture_of(&pfm, &d)) == bits_of(&p));
    }
    // As whole numbers they are on the scale that they are shown on: nothing is cut.
    let png = d.file("a.png");
    assert_eq!(rich(&tif, &request("png"), &png).lost, [Lost::Scaled(32)]);
    let off = on_the_page(&picture_of(&png, &d)).iter().zip(plain(&tif, &request("png"), &d)).map(|(a, b)| (a - b as f64).abs()).fold(0.0, f64::max);
    assert!(off <= 1.0, "{off}");
}

/// A cut-out render, most of it nothing, as a TIFF: what is there is seen in it, as
/// before. (Not blank white, as a TIFF that is black almost everywhere.)
#[test]
fn a_cut_out_of_light_is_seen_in_its_tiff() {
    let d = Folder::new("cut-out");
    let (from, tif, out) = (d.file("a.exr"), d.file("a.tif"), d.file("b.tif"));
    let there = |x: usize, y: usize| (140..160).contains(&x) && (90..110).contains(&y);
    exr::prelude::write_rgba_file(&from, 300, 200, |x, y| match there(x, y) {
        true => (0.5f32, 0.1f32, x as f32 / 8000.0, 1.0f32),
        false => (0.0, 0.0, 0.0, 0.0),
    })
    .unwrap();
    rich(&from, &request("tiff"), &tif);
    let (was, now) = (plain(&from, &request("png"), &d), plain(&tif, &request("png"), &d));
    let at = (100 * 300 + 150) * 3;
    assert_eq!(was[at..at + 2], [188, 89]);
    let off = was.iter().zip(&now).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(off <= 1, "{off} levels: {:?}, not {:?}", &now[at..at + 3], &was[at..at + 3]);
    rich(&tif, &request("tiff"), &out);
    assert!(bits_of(&picture_of(&tif, &d)) == bits_of(&picture_of(&out, &d)));
}

/// Every profile of the fixtures, on a picture that both roads see alike: of 256
/// values a channel, all of it opaque.
#[test]
fn colours_are_brought_to_srgb_as_on_the_plain_road() {
    let d = Folder::new("colour");
    let (from, out) = (d.file("a.png"), d.file("out.png"));
    let mut p = soft(300, 220, false, 16);
    let Samples::U16(v) = &mut p.samples else { panic!() };
    v.iter_mut().for_each(|v| *v = (*v >> 8) * 257);
    // (With what is dark: there the conversions are steepest.)
    v[..60_000].iter_mut().for_each(|v| *v = *v / 257 / 6 * 257);
    let mut seen = std::collections::BTreeMap::new();
    for e in fs::read_dir(fixture::dir()).unwrap() {
        let path = e.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with("colour_") || name.ends_with(".json") || name.ends_with(".rgb") {
            continue;
        }
        let Ok(store) = Store::open(&path, Budget { ram: PLENTY, workers: 4 }) else { continue };
        let Some(icc) = store.header().icc.clone().filter(|_| !store.header().grey) else { continue };
        let whole = [0, 0, p.width, p.height];
        export::png::write_rich(&from, &p, whole, Some(&icc), 300.0, 4, &NEVER).unwrap();
        let req = Request { colour: Colour::Srgb, ..request("png") };
        let (dump, was_out) = (d.file("plain.raw"), d.file("plain.png"));
        let was = export::save(&open(&from), &Request { dump_pixels: Some(dump.clone()), ..req.clone() }, &was_out, &NEVER);
        let now = export::save(&open(&from), &req, &out, &NEVER);
        let Ok(was) = was else {
            assert!(now.is_err(), "{name}: only the plain road refuses it");
            continue;
        };
        let now = now.unwrap();
        assert_eq!((now.phases.road, &now.colour), (Road::Rich, &was.colour), "{name}");
        let page = on_the_page(&picture_of(&out, &d));
        let plain = fs::read(&dump).unwrap();
        let off = page.iter().zip(&plain).map(|(a, &b)| (a - b as f64).abs()).fold(0.0, f64::max);
        seen.insert(name, (off, now.colour));
    }
    seen.iter().for_each(|(name, (off, said))| eprintln!("  {off:.2}  {name} ({said})"));
    assert!(seen.len() > 5 && seen.values().all(|s| s.0 <= 1.5), "{seen:?}");
}

/// One file of each variety the fixtures have: its kind, its bits, its opacity
/// and what there is to be had of it.
fn varieties() -> Vec<PathBuf> {
    let mut seen = std::collections::BTreeMap::new();
    let dir = fixture::dir();
    for dir in [dir.join("rich"), dir] {
        let mut paths: Vec<PathBuf> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect();
        paths.sort();
        for path in paths {
            let ext = path.extension().map_or(String::new(), |e| e.to_string_lossy().into_owned());
            // (A file with a piece left out: below.)
            if ["json", "rgb", "rich", "icc", "txt"].contains(&&*ext) || path.to_string_lossy().ends_with("_hole.tif") {
                continue;
            }
            let Ok(store) = Store::open_to_save(&path, Budget { ram: PLENTY, workers: 4 }, How::default()) else { continue };
            if store.load_frame().is_ok() && store.status().warning().is_none() {
                let h = store.header();
                seen.entry((h.kind.as_str(), h.bits, h.alpha, h.grey, format!("{:?}", h.more))).or_insert(path);
            }
        }
    }
    seen.into_values().collect()
}

/// A JPEG XR has a place for the opacity, 16 bits and floats. Its floats are light, as every
/// reader takes them, so a TIFF's, which are the values of a screen, are made that.
#[test]
fn a_jpeg_xr_has_all_of_it_and_its_floats_are_light() {
    let d = Folder::new("jxr");
    let jxr = Request { lossless: true, ..request("jxr") };
    let (png, tif, out, back) = (d.file("a.png"), d.file("a.tif"), d.file("a.jxr"), d.file("b.png"));
    for (alpha, bits) in [(true, 8), (false, 16), (true, 16)] {
        let p = soft(83, 61, alpha, bits);
        write(&p, &png);
        assert_eq!(rich(&png, &jxr, &out).lost, [], "alpha {alpha}, {bits} bits");
        rich(&out, &request("png"), &back);
        let got = picture_of(&back, &d);
        assert_eq!((got.alpha, got.bits()), (alpha, bits));
        assert!(sixteen(&got) == sixteen(&p), "alpha {alpha}, {bits} bits");
    }
    for alpha in [false, true] {
        let p = soft(83, 61, alpha, 32);
        float_tiff(&p, None, &tif);
        let saved = rich(&tif, &jxr, &out);
        assert_eq!(saved.lost, []);
        assert!(!saved.colour.contains("grey") && open(&out).header().icc.is_none(), "{}", saved.colour);
        rich(&out, &request("png"), &back);
        let got = picture_of(&back, &d);
        // (Halves: 11 bits of light, most of them where it is dark.)
        let off = furthest(&sixteen(&got), &numbers(&p, true, 16));
        eprintln!("floats, alpha {alpha}: {off} of 65,535 off; {}", saved.colour);
        assert!(got.alpha == alpha && off <= 48, "alpha {alpha}: {off}");
        // Asked for in 8 bits, they are the values of a screen again, with a profile.
        let eight = Request { eight_bits: true, ..jxr.clone() };
        let saved = save(&tif, &eight, &out);
        let (was, now) = (plain(&tif, &request("bmp"), &d), plain(&out, &request("bmp"), &d));
        let far = was.iter().zip(&now).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(far <= 1, "8 bits, alpha {alpha}: {far}; {}", saved.colour);
    }
    // Light stays the numbers it is, as near as a half has them.
    let (pfm, again) = (d.file("a.pfm"), d.file("b.pfm"));
    float_tiff(&soft(83, 61, false, 32), None, &tif);
    rich(&tif, &request("pfm"), &pfm);
    rich(&pfm, &jxr, &out);
    rich(&out, &request("pfm"), &again);
    let (Samples::F32(was), Samples::F32(now)) = (picture_of(&pfm, &d).samples, picture_of(&again, &d).samples) else { panic!("no floats") };
    assert!(was.iter().zip(&now).all(|(a, b)| (a - b).abs() <= (a.abs() / 2048.0).max(6e-8)));
}

/// 16 bits go into a JPEG-LS and come out of it as they are.
#[test]
fn a_jpeg_ls_has_all_16_bits() {
    let d = Folder::new("jls");
    let (png, out, back) = (d.file("a.png"), d.file("a.jls"), d.file("b.png"));
    let p = soft(83, 61, false, 16);
    write(&p, &png);
    assert_eq!(rich(&png, &request("jls"), &out).lost, []);
    rich(&out, &request("png"), &back);
    let got = picture_of(&back, &d);
    assert_eq!((got.alpha, got.bits()), (false, 16));
    assert!(sixteen(&got) == sixteen(&p));
}

#[test]
fn what_is_lost_is_said_for_every_kind_and_format() {
    let all = varieties();
    let lines = Mutex::new(std::collections::BTreeMap::new());
    let (pairs, turned_out) = (AtomicUsize::new(0), AtomicUsize::new(0));
    each(&all, |path, d| {
        let h = open(path).header().clone();
        // Whether it is known afterwards that nothing of it can be seen through.
        let there = d.file("there.tif");
        let there = (h.alpha && h.more.is_some_and(|m| m.alpha)).then(|| rich(path, &request("tiff"), &there)).map(|_| {
            // (A drawing that covers all of it is given without an opacity.)
            open(&there).header().alpha.then(|| picture_of(&there, d))
        });
        let opacity = there.map(|p| p.map_or(vec![65535], |p| sixteen(&p).chunks_exact(4).map(|p| p[3]).collect::<Vec<_>>())).unwrap_or_default();
        // (Of numbers in one packed piece only a load tells what their white is. Then either is
        // said before: so many bits, or the scale they are shown on.)
        let unknown = h.kind == Kind::Tiff && h.bits >= 32 && h.more.is_some_and(|m| m.measured.is_none());
        let settled = |l: Lost| match l {
            Lost::Depth(..) | Lost::Floats(_) | Lost::Scaled(_) | Lost::Shared(_) if unknown => Lost::Bits(h.bits),
            l => l,
        };
        let (opaque, on_off) = (opacity.iter().all(|a| *a == 65535), opacity.iter().all(|a| [0, 65535].contains(a)));
        let looked = |rich: bool| !opacity.is_empty() && (rich || h.kind != Kind::Tiff);
        for row in TABLE.iter().filter(|r| extra::ready(r.key)) {
            let fmt = formats::save(row.key).unwrap();
            let what = format!("{} ({} bits, alpha {}, {:?}) as {}", path.file_name().unwrap().to_string_lossy(), h.bits, h.alpha, h.more, row.key);
            let out = d.file(&format!("out{}", fmt.ext));
            let saved = match export::save(&open(path), &request(row.key), &out, &NEVER) {
                Ok(saved) => saved,
                // (A side the format can't have.)
                Err(Refusal::Words(e)) if e.kind == ErrorKind::Value => continue,
                Err(e) => panic!("{what}: {e:?}"),
            };
            let before = export::loses(&h, fmt, false);
            // Said before is what is said after, but for the format's colours, and
            // for transparency where the picture turned out to have none.
            let (colours, before): (Vec<_>, Vec<_>) = before.into_iter().partition(|l| matches!(l, Lost::Colours(_)));
            let looked = looked(saved.phases.road == Road::Rich);
            let has = |l: &Lost| !looked || !(*l == Lost::Transparency && opaque || *l == Lost::Half && on_off);
            // (What a photo says besides, of which nothing is known before, comes last: export_details.rs.)
            let (lost, details): (Vec<_>, Vec<_>) = saved.lost.iter().partition(|l| !matches!(l, Lost::Details(..)));
            assert_eq!([&lost[..], &details[..]].concat(), saved.lost, "{what}");
            // (Nor is it known then whether a JPEG XL, whose floats are light, gets them as 16 bits.)
            let settled = |lost: &[Lost]| lost.iter().copied().map(settled).filter(|l| !(unknown && row.key == "jxl" && matches!(l, Lost::Bits(_)))).collect::<Vec<_>>();
            assert_eq!(settled(&before.iter().copied().filter(has).collect::<Vec<_>>()), settled(&lost), "{what}");
            turned_out.fetch_add(before.len() - lost.len(), Ordering::Relaxed);
            assert_eq!(colours.is_empty(), row.keeps.colours == extra::Colours::All || row.key == "pgm" && h.grey, "{what}");
            // And it is so: what the file has, read again.
            if !matches!(row.key, "heic" | "pfm") {
                let new = open(&out).header().clone();
                let none = |kind: fn(&Lost) -> bool| !saved.lost.iter().any(kind);
                let deep = none(|l| matches!(l, Lost::Bits(_)));
                // (An OpenEXR and an HDR have more bits whatever is put in them.)
                if h.bits > 8 && (deep || !matches!(row.key, "exr" | "hdr")) {
                    assert_eq!(deep, new.bits > 8, "{what}: {} bits", new.bits);
                }
                // (An OpenEXR has half floats where they hold the same numbers: export_extra.rs.)
                if h.more.is_some_and(|m| m.bits == 32) && deep && row.key != "exr" {
                    assert_eq!(none(|l| matches!(l, Lost::Floats(_) | Lost::Scaled(_) | Lost::Depth(_, ..=16))), new.bits == 32 || row.key == "jxr" && new.more.is_some_and(|m| m.bits == 32), "{what}: {} bits", new.bits);
                }
                // (An icon always has its mask, and of a PSD our reader takes the picture
                // on white that stands beside the layer; it doesn't look at an SGI's opacity. Whether anything can be seen
                // through a GIF is in its frame. libjxl leaves an opacity out that is whole everywhere, but
                // where nothing may be lost. And a drawing that is covered is saved without.)
                let others = ["ico", "cur", "icns", "gif", "xpm", "psd", "sgi"];
                if h.alpha && !others.contains(&row.key) && !((row.key == "jxl" || h.kind == Kind::Svg) && opaque) {
                    assert_eq!(!before.contains(&Lost::Transparency), new.alpha, "{what}");
                }
            }
            // Three colours with one exponent: said, but not of what was so already.
            if row.key == "hdr" {
                let shared = saved.lost.iter().any(|l| matches!(l, Lost::Shared(_) | Lost::Bits(_)));
                assert_eq!(shared, h.bits > 8 && h.kind != Kind::Rgbe, "{what}: {:?}", saved.lost);
            }
            let line = export::keeps_line(&h, fmt, false);
            assert_eq!(line.is_none(), before.is_empty() && colours.is_empty(), "{what}");
            lines.lock().unwrap().entry(line).or_insert(what);
            pairs.fetch_add(1, Ordering::Relaxed);
        }
    });
    let turned_out = turned_out.into_inner();
    eprintln!("{} varieties, {} pairs, {turned_out} of them without the loss that had seemed to be", all.len(), pairs.into_inner());
    assert!(turned_out > 10);
    let lines = lines.into_inner().unwrap();
    lines.iter().for_each(|(line, what)| eprintln!("  {}  <- {what}", line.as_deref().unwrap_or("(nothing)")));
    for line in ["JPEG keeps 8 of the 16 bits, and no transparency.", "PNG keeps 16-bit whole numbers, not the 32-bit floats.", "GIF keeps 256 colours.", "PNG is saved with 8 of the 16 bits.", "Radiance HDR keeps about 8 of the 16 bits."] {
        assert!(lines.contains_key(&Some(line.into())), "{line}");
    }
}

/// A strip that the file has lost (a place, no length) is shown black, which `rich::read` can't say of a
/// picture with opacity: the file is saved as it is shown, and that is said.
#[test]
fn a_tiff_with_a_lost_strip_is_saved_as_it_is_shown() {
    let d = Folder::new("hole");
    let from = fixture::dir().join("tif_lzma_strips300_f32_rgba_hole.tif");
    for (key, name) in [("tiff", "a.tif"), ("png", "a.png")] {
        let saved = save(&from, &request(key), &d.file(name));
        assert_eq!((saved.phases.road, saved.lost), (Road::Memory, vec![Lost::Bits(32), Lost::Transparency]), "{key}");
        assert!(plain(&d.file(name), &request("png"), &d) == plain(&from, &request("png"), &d), "{key}");
    }
}

/// Another picture has the name by the time the shown one is saved: the shown one is
/// saved, as it is shown, and what it lost is said.
#[test]
fn a_file_that_was_replaced_is_not_taken_for_the_picture() {
    let d = Folder::new("replaced");
    let (png, pam, tif, out) = (d.file("a.png"), d.file("a.pam"), d.file("a.tif"), d.file("out.png"));
    let mut other = soft(120, 90, true, 16);
    let Samples::U16(v) = &mut other.samples else { panic!() };
    v.iter_mut().for_each(|v| *v ^= 0x5555);
    let mut seen = Vec::new();
    for (path, key) in [(&png, "png"), (&pam, "pam"), (&tif, "tiff")] {
        let (one, two) = (d.file("one.png"), d.file("two.png"));
        write(&soft(120, 90, true, 16), &one);
        write(&other, &two);
        rich(&one, &request(key), path);
        let shown = plain(path, &request("png"), &d);
        let store = Arc::new(Store::open(path, Budget { ram: PLENTY, workers: 4 }).unwrap());
        let frame: Arc<Frame> = Arc::new(store.frame().unwrap());
        Arc::clone(&store).start(Arc::clone(&frame)).join().unwrap();
        // (A file of the same size as before, written in the same moment, can't be told.)
        std::thread::sleep(Duration::from_millis(30));
        rich(&two, &request(key), &d.file("new"));
        let new = fs::rename(d.file("new"), path);
        if new.is_err() {
            // (Windows lets nobody put a file in the place of one that is held.)
            assert!(cfg!(windows), "{key}: {new:?}");
            continue;
        }
        let saved = export::export(&store, &frame, &request("png"), &out, &NEVER).unwrap();
        if saved.phases.road == Road::Rich {
            // It was decoded when it was opened, and is still held. (But no details can be had.)
            assert_eq!((key, &saved.lost[..]), ("pam", &[Lost::Source][..]));
            assert!(sixteen(&picture_of(&out, &d)) == sixteen(&soft(120, 90, true, 16)));
            seen.push("held");
            continue;
        }
        assert_eq!(saved.lost, [Lost::Bits(16), Lost::Transparency, Lost::Source], "{key}");
        assert!(plain(&out, &request("png"), &d) == shown, "{key}");
        seen.push("told");
    }
    eprintln!("{seen:?}");
    assert!(seen.contains(&"told"), "{seen:?}");
}

/// Many a picture of a screen has an opacity for each pixel and all of it whole:
/// nothing is lost when it goes, so nothing is said.
#[test]
fn of_transparency_that_is_not_there_nothing_is_said() {
    let d = Folder::new("opaque");
    let whites = ["jpeg", "bmp", "ppm", "pfm", "pdf"];
    let mut checked = 0;
    for bits in [8, 16] {
        for (name, opacity) in [("opaque", vec![1.0]), ("almost", vec![1.0, 1.0, 254.0 / 255.0]), ("cut out", vec![1.0, 0.0])] {
            let mut p = soft(97, 61, true, bits);
            // (The last pixel only, where one isn't whole: past what goes 4 or 8 at a time.)
            let n = p.width as usize * p.height as usize;
            let of = |i: usize| opacity[if i + 1 == n { opacity.len() - 1 } else { i % 2 * (opacity.len() - 1) / 2 }];
            match &mut p.samples {
                Samples::U8(v) => v.chunks_exact_mut(4).enumerate().for_each(|(i, p)| p[3] = (of(i) * 255.0 + 0.5) as u8),
                Samples::U16(v) => v.chunks_exact_mut(4).enumerate().for_each(|(i, p)| p[3] = (of(i) * 65535.0 + 0.5) as u16),
                Samples::F32(_) => {}
            }
            let png = d.file("a.png");
            write(&p, &png);
            let mut froms = vec![png.clone()];
            for (key, ext) in [("pam", "pam"), ("tga", "tga"), ("qoi", "qoi")] {
                let to = d.file(&format!("a.{ext}"));
                assert!(!save(&png, &request(key), &to).lost.contains(&Lost::Transparency));
                froms.push(to);
            }
            for from in &froms {
                let what = format!("{name}, {bits} bits, {}", from.extension().unwrap().to_string_lossy());
                let store = open(from);
                assert!(store.header().alpha, "{what}");
                for key in whites {
                    let saved = save(from, &request(key), &d.file("out"));
                    assert_eq!(saved.lost.contains(&Lost::Transparency), name != "opaque", "{what} as {key}: {:?}", saved.lost);
                    checked += 1;
                }
                let half = save(from, &request("gif"), &d.file("out")).lost.contains(&Lost::Half);
                assert_eq!(half, name == "almost", "{what} as gif");
                // Asked once it is loaded: the same.
                let jpeg = formats::save("jpeg").unwrap();
                assert!(export::loses(store.header(), jpeg, false).contains(&Lost::Transparency), "{what}: before");
                store.load_frame().unwrap();
                assert_eq!(export::loses(store.header(), jpeg, false).contains(&Lost::Transparency), name != "opaque", "{what}: loaded");
                assert_eq!(export::keeps_line(store.header(), jpeg, true).is_some(), name != "opaque", "{what}: loaded");
            }
        }
    }
    assert_eq!(checked, 2 * 3 * 4 * 5);
}

/// The same of a GIF that names a see-through colour, as many programs do for every one:
/// lost it is only where the first frame has a pixel of it, or doesn't cover the page.
#[test]
fn of_a_see_through_colour_that_is_not_used_nothing_is_said() {
    let d = Folder::new("gif-opaque");
    let (w, h) = (300u16, 200u16);
    let n = w as usize * h as usize;
    let table: Vec<u8> = (0..8).flat_map(|i| [i * 36, 255 - i * 30, i * 20]).collect();
    let frame = |at: (u16, u16, u16, u16), clear: Option<u8>, last: u8, interlaced| {
        let mut buffer: Vec<u8> = (0..at.2 as usize * at.3 as usize).map(|i| (i / 7 % 7) as u8).collect();
        *buffer.last_mut().unwrap() = last;
        gif::Frame { left: at.0, top: at.1, width: at.2, height: at.3, transparent: clear, buffer: buffer.into(), interlaced, ..gif::Frame::default() }
    };
    let whole = (0, 0, w, h);
    let small = (0, 0, w, h - 1);
    // (The encoder writes a frame's indices as they are, interlaced or not.)
    for (name, first, second, through) in [
        ("none named", frame(whole, None, 3, false), None, false),
        ("not used", frame(whole, Some(7), 3, false), None, false),
        ("not used, interlaced", frame(whole, Some(7), 3, true), None, false),
        ("used once", frame(whole, Some(7), 7, false), None, true),
        ("used once, interlaced", frame(whole, Some(7), 7, true), None, true),
        ("used by a later one", frame(whole, Some(7), 3, false), Some(frame(whole, Some(7), 7, false)), false),
        ("a small one", frame(small, Some(7), 3, false), None, true),
        ("a small one, none named", frame(small, None, 3, false), None, true),
    ] {
        let from = d.file("a.gif");
        let mut file = Vec::new();
        let mut e = gif::Encoder::new(&mut file, w, h, &table).unwrap();
        e.write_frame(&first).unwrap();
        second.iter().for_each(|f| e.write_frame(f).unwrap());
        drop(e);
        fs::write(&from, file).unwrap();
        for workers in [1, 4] {
            for key in ["jpeg", "png", "tiff", "pdf"] {
                let store = Arc::new(Store::open_to_save(&from, Budget { ram: PLENTY, workers }, How::default()).unwrap());
                assert_eq!((store.header().width as usize * store.header().height as usize, store.header().alpha), (n, through || name.starts_with("not") || name.ends_with("later one")), "{name}");
                let saved = export::save(&store, &request(key), &d.file("out"), &NEVER).unwrap();
                let goes = through && !matches!(key, "png" | "tiff");
                assert_eq!(saved.lost, if goes { vec![Lost::Transparency] } else { vec![] }, "{name} as {key}");
            }
        }
    }
}

/// The tests that time something take turns.
static ONE: Mutex<()> = Mutex::new(());

const CAMERA: (u32, u32) = (4000, 3000);

/// A camera's picture of 16 bits with opacity: with noise, as PNG and TIFF.
fn camera(d: &Folder) -> [PathBuf; 2] {
    let mut p = soft(CAMERA.0, CAMERA.1, true, 16);
    let Samples::U16(v) = &mut p.samples else { panic!() };
    let mut x = 0x9E37_79B9u32;
    for v in v.iter_mut() {
        x = x.wrapping_mul(0x915F_77F5).wrapping_add(0x2C1B_3C6D);
        *v = v.saturating_add((x >> 22) as u16);
    }
    let (png, tif) = (d.file("a.png"), d.file("a.tif"));
    write(&p, &png);
    rich(&png, &request("tiff"), &tif);
    [png, tif]
}

const ROADS: [Shape; 4] = [
    ("whole", None, 0.0, None, false),
    ("cut", Some([1900.0, 1500.0, 2600.0, 2300.0]), 0.0, None, false),
    ("shrunk", None, 0.0, Some((2800, 2100)), true),
    ("turned", Some([2000.0, 1500.0, 2801.0, 2003.0]), 11.0, None, false),
];

#[test]
fn the_bar_rises_and_a_cancel_is_quick() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("bar");
    let sources = camera(&d);
    let (mut slowest, mut halves) = (Vec::new(), Vec::new());
    for from in &sources {
        for shape in ROADS {
            for (key, ext) in [("png", "png"), ("tiff", "tif"), ("pam", "pam")] {
                let out = d.file(&format!("out.{ext}"));
                let what = format!("{} {} as {key}", from.extension().unwrap().to_string_lossy(), shape.0);
                // The bar: it rises, has moved before half the time is over, and ends full.
                tries::tried(&what, 8, || {
                    let seen = Arc::new(Mutex::new(vec![(0.0f64, Instant::now())]));
                    let s = Arc::clone(&seen);
                    let progress = Arc::new(Progress::telling(move |x| s.lock().unwrap().push((x, Instant::now()))));
                    rich(from, &Request { progress: Some(progress), ..shaped(key, shape) }, &out);
                    let seen = std::mem::take(&mut *seen.lock().unwrap());
                    assert!(seen.windows(2).all(|s| s[1].0 > s[0].0), "{what}: it goes back");
                    assert_eq!(seen.last().unwrap().0, 1.0, "{what}");
                    let took = seen.last().unwrap().1 - seen[0].1;
                    let half = seen.iter().rev().find(|s| (s.1 - seen[0].1) * 2 <= took).unwrap().0;
                    if seen.len() <= 15 || half <= 0.05 {
                        return Err(tries::raced(format!("{} steps, at {half:.2} half way", seen.len())));
                    }
                    halves.push((half, what.clone()));
                    Ok(())
                });
                fs::remove_file(&out).unwrap();
                for share in [0.01, 0.1, 0.25, 0.4, 0.55, 0.7, 0.85, 0.95] {
                    let took = tries::within(&format!("{what} at {share}"), SOON, 8, || {
                        let took = cancelled_at(share, from, &shaped(key, shape), &out);
                        assert_eq!(d.names().len(), 2, "{}: {:?}", out.display(), d.names());
                        took
                    });
                    slowest.extend(took.map(|t| (t, from, key, shape, share)));
                }
            }
        }
    }
    halves.sort_by(|a, b| a.0.total_cmp(&b.0));
    halves.iter().for_each(|h| eprintln!("  the bar at {:.2} half way  {}", h.0, h.1));
    slowest.sort_by(|a, b| b.0.cmp(&a.0));
    let (all, middle) = (slowest.len(), slowest[slowest.len() / 2].0);
    eprintln!("{all} cancelled, {middle:?} in the median; the slowest:");
    for (t, from, key, shape, share) in slowest.iter().take(8) {
        eprintln!("  {:.0} ms  {} {} as {key} at {share}", t.as_secs_f64() * 1000.0, from.display(), shape.0);
    }
    assert!(slowest.len() > 100);
}

const SOON: Duration = Duration::from_millis(50);

/// The time from a cancel at `share` of the bar to the end of the save; None: it
/// was over already.
fn cancelled_at(share: f64, from: &Path, req: &Request, out: &Path) -> Option<Duration> {
    let cancel = Arc::new(AtomicI32::new(0));
    let when = Arc::new(Mutex::new(None));
    let (c, w) = (Arc::clone(&cancel), Arc::clone(&when));
    let progress = Progress::telling(move |x| {
        if x >= share {
            w.lock().unwrap().get_or_insert_with(Instant::now);
            c.store(1, Ordering::Release);
        }
    });
    let req = Request { progress: Some(Arc::new(progress)), threads: 8, ..req.clone() };
    match export::save(&open(from), &req, out, &cancel) {
        Err(Refusal::Cancelled) => Some(when.lock().unwrap().unwrap().elapsed()),
        Ok(_) => {
            fs::remove_file(out).unwrap();
            None
        }
        Err(e) => panic!("{e:?}"),
    }
}

#[test]
fn what_does_not_fit_the_memory_is_saved_without_and_said() {
    let d = Folder::new("memory");
    let (from, out) = (d.file("a.png"), d.file("out.png"));
    write(&soft(1500, 1000, true, 16), &from);
    // 12 MB of picture, and its reader's: 24 MB. A frame of the plain road: 4.5.
    let little = |ram, all_or_none| Request { ram: Some(ram), all_or_none, ..request("png") };
    let memory = export::memory(open(&from).header().more, (1500, 1000), (1500, 1000), None, formats::save("png").unwrap(), false).unwrap();
    assert_eq!((memory.written, memory.making), (12_000_000, 24_000_000));
    let saved = save(&from, &little(30 << 20, false), &out);
    assert_eq!((saved.phases.road, saved.lost), (Road::Memory, vec![Lost::Bits(16), Lost::Transparency, Lost::Memory(true)]));
    fs::remove_file(&out).unwrap();
    // A format that has none of it anyway lost nothing for want of memory.
    let saved = save(&from, &Request { ram: Some(30 << 20), ..request("jpeg") }, &out);
    assert_eq!(saved.lost, [Lost::Bits(16), Lost::Transparency]);
    fs::remove_file(&out).unwrap();
    // One of many is told apart from it, for another try with all there is.
    let refused = export::save(&open(&from), &little(30 << 20, true), &out, &NEVER);
    assert!(matches!(&refused, Err(Refusal::Words(e)) if e.kind == ErrorKind::Memory), "{refused:?}");
    assert!(!out.exists());
    assert_eq!(save(&from, &little(80 << 20, true), &out).lost, []);
}

/// However much too little it is, and whoever finds it: floats of a kind that is held as
/// it was decoded, from its file and from the window.
#[test]
fn floats_that_become_8_bits_for_want_of_memory_say_so() {
    let d = Folder::new("floats");
    let (from, out) = (d.file("a.pfm"), d.file("out.tif"));
    let size = (1500u32, 1000u32);
    let mut file = b"PF\n1500 1000\n-1.0\n".to_vec();
    file.extend((0..size.0 * size.1 * 3).flat_map(|i| ((i % 4096) as f32 / 4096.0).to_le_bytes()));
    fs::write(&from, file).unwrap();
    let (mut kept, mut short) = ([0; 2], [0; 2]);
    let mut check = |saved: Saved, window: usize, ram: u64| {
        match saved.phases.road {
            Road::Rich => assert_eq!(saved.lost, [], "{ram}"),
            road => assert_eq!(saved.lost, [Lost::Bits(32), Lost::Memory(false)], "{ram}, {road:?}, from the window: {window}"),
        }
        [&mut kept, &mut short][(saved.phases.road != Road::Rich) as usize][window] += 1;
        fs::remove_file(&out).unwrap();
    };
    // (The picture is 18 MB, 4.5 as 8-bit RGB.)
    for ram in (10..100).step_by(3).map(|mb| mb << 20) {
        let (budget, req) = (Budget { ram, workers: 4 }, Request { ram: Some(ram), ..request("tiff") });
        if let Ok(store) = Store::open_to_save(&from, budget, How::default()) {
            if let Ok(saved) = export::save(&Arc::new(store), &req, &out, &NEVER) {
                check(saved, 0, ram);
            }
        }
        // Loaded when there was enough.
        let store = open(&from);
        let (frame, _) = store.load_frame().unwrap();
        if let Ok(saved) = export::export(&store, &frame, &req, &out, &NEVER) {
            check(saved, 1, ram);
        }
    }
    assert!(kept.iter().chain(&short).all(|n| *n > 0), "{kept:?} {short:?}");
    // One of many is tried again with more first, also when it was read by rows.
    let tried = |ram| {
        let store = Store::open_to_save(&from, Budget { ram, workers: 4 }, How::default())?;
        let refused = export::save(&Arc::new(store), &Request { ram: Some(ram), all_or_none: true, ..request("tiff") }, &out, &NEVER);
        assert!(matches!(&refused, Err(Refusal::Words(e)) if e.kind == ErrorKind::Memory), "{ram}: {refused:?}");
        Ok::<_, dfv_engine::Error>(())
    };
    assert!((10..30).step_by(5).filter(|mb| tried(mb << 20).is_ok()).count() > 0);
}

/// Where there is room for the transparency with 8 bits, that is kept.
#[test]
fn with_too_little_memory_the_bits_go_before_the_transparency() {
    let d = Folder::new("little");
    let from = d.file("a.png");
    write(&soft(1500, 1000, true, 16), &from);
    let size = (1500, 1000);
    for key in ["avif", "jxl", "jp2"] {
        let (fmt, out) = (formats::save(key).unwrap(), d.file(&format!("a.{key}")));
        let needs = |eight: bool| export::memory(open(&from).header().more, size, size, None, fmt, eight).unwrap().peak(fmt, false, 1) as f64;
        let (all, less) = (needs(false), needs(true));
        assert!(less < all, "{key}: {less} and {all}");
        let req = Request { ram: Some(((all + less) / 2.0 / dfv_engine::RAM_SHARE) as u64), ..request(key) };
        let saved = save(&from, &req, &out);
        assert_eq!((saved.phases.road, saved.lost), (Road::Rich, vec![Lost::Bits(16), Lost::Memory(false)]), "{key}");
        let got = picture_of(&out, &d);
        assert_eq!((got.alpha, got.bits()), (true, 8), "{key}");
        // One of many is tried again with more, before it gives up any of that.
        let refused = export::save(&open(&from), &Request { all_or_none: true, ..req }, &out, &NEVER);
        assert!(matches!(&refused, Err(Refusal::Words(e)) if e.kind == ErrorKind::Memory), "{key}: {refused:?}");
    }
}

#[test]
fn a_picture_is_saved_over_its_own_file() {
    let d = Folder::new("over");
    let p = soft(400, 300, true, 16);
    let (png, tif, pam, jxl, jp2) = (d.file("a.png"), d.file("a.tif"), d.file("a.pam"), d.file("a.jxl"), d.file("a.jp2"));
    write(&p, &png);
    for (key, path) in [("tiff", &tif), ("pam", &pam), ("jxl", &jxl), ("jp2", &jp2)] {
        rich(&png, &exact(key), path);
    }
    for (key, path) in [("png", &png), ("tiff", &tif), ("pam", &pam), ("jxl", &jxl), ("jp2", &jp2)] {
        for _ in 0..2 {
            rich(path, &exact(key), path);
            assert!(sixteen(&picture_of(path, &d)) == sixteen(&p), "{key}");
        }
        let half = Request { out_size: Some((200, 150)), ..exact(key) };
        rich(path, &half, path);
        assert_eq!(picture_of(path, &d).width, 200);
    }
    // One that fails leaves the old one as it was.
    let was = fs::read(&png).unwrap();
    let cancel = AtomicI32::new(1);
    assert!(matches!(export::save(&open(&png), &request("png"), &png, &cancel), Err(Refusal::Cancelled)));
    assert!(fs::read(&png).unwrap() == was);
}

#[test]
fn a_damaged_file_is_saved_as_it_is_shown_with_its_warning() {
    let d = Folder::new("damaged");
    let (from, out) = (d.file("a.png"), d.file("out.tif"));
    write(&soft(900, 700, true, 16), &from);
    let whole = fs::read(&from).unwrap();
    fs::write(&from, &whole[..whole.len() * 2 / 3]).unwrap();
    let store = open(&from);
    let saved = export::save(&store, &request("tiff"), &out, &NEVER).unwrap();
    assert!(store.status().warning().is_some());
    assert_eq!((saved.phases.road, saved.lost), (Road::Memory, vec![Lost::Bits(16), Lost::Transparency]));
    write(&soft(900, 700, true, 16), &from);
    for (key, bits) in [("jxl", 16), ("jp2", 16), ("avif", 10), ("webp", 8), ("gif", 8)] {
        let path = d.file(&format!("a.{key}"));
        rich(&from, &exact(key), &path);
        let whole = fs::read(&path).unwrap();
        // (An AVIF has its opacity last, and no picture without it.)
        fs::write(&path, &whole[..whole.len() * if key == "avif" { 98 } else { 60 } / 100]).unwrap();
        let budget = Budget { ram: PLENTY, workers: 4 };
        let store = match Store::open_to_save(&path, budget, How::default()) {
            Ok(store) => Arc::new(store),
            Err(e) => {
                assert!(matches!(key, "avif" | "webp") && matches!(e.kind, ErrorKind::Damaged | ErrorKind::Unreadable), "{key}: {e:?}");
                continue;
            }
        };
        match export::save(&store, &request("tiff"), &out, &NEVER) {
            Ok(saved) => {
                assert!(store.status().warning().is_some(), "{key}");
                let mut lost = if bits > 8 { vec![Lost::Bits(bits)] } else { vec![] };
                lost.push(Lost::Transparency);
                assert_eq!((saved.phases.road, saved.lost), (Road::Memory, lost), "{key}");
            }
            // (Or the plain road says that it can't be read.)
            Err(e) => assert!(matches!(&e, Refusal::Load(e) if matches!(e.kind, ErrorKind::Damaged | ErrorKind::Unreadable)) && matches!(key, "avif" | "webp" | "jxl"), "{key}: {e:?}"),
        }
    }
}

/// The window's own way: the picture is loaded and shown, and then saved.
#[test]
fn a_picture_that_is_shown_is_saved_with_all_it_has() {
    let d = Folder::new("shown");
    let png = d.file("a.png");
    write(&soft(400, 300, true, 16), &png);
    let mut sources = vec![png.clone()];
    for key in ["pam", "webp", "jxl", "avif", "jp2", "gif"] {
        sources.push(d.file(&format!("a.{key}")));
        rich(&png, &request(key), sources.last().unwrap());
    }
    for from in &sources {
        for shape in [SHAPES[0], SHAPES[4], SHAPES[8]] {
            let (one, two) = (d.file("one.tif"), d.file("two.tif"));
            rich(from, &shaped("tiff", shape), &one);
            let store = Arc::new(Store::open(from, Budget { ram: PLENTY, workers: 4 }).unwrap());
            let frame: Arc<Frame> = Arc::new(store.frame().unwrap());
            // (Also when the save is asked for while it still loads.)
            let loading = Arc::clone(&store).start(Arc::clone(&frame));
            let saved = export::export(&store, &frame, &shaped("tiff", shape), &two, &NEVER).unwrap();
            loading.join().unwrap();
            assert_eq!(saved.phases.road, Road::Rich);
            assert!(fs::read(&one).unwrap() == fs::read(&two).unwrap(), "{} {}", from.display(), shape.0);
        }
    }
}
