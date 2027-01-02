//! Reading no more of a file than a smaller picture needs (`How::enough`, ENGINE_DESIGN 6.2):
//! the scaled JPEG and WebP and a camera's own JPEG, held against the whole picture made smaller the
//! usual way. What doesn't need it, and what is damaged, is read as if nothing were asked.

use std::ffi::{c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use dfv_engine::export::{self, formats, Request};
use dfv_engine::fit::{Mode, Want};
use dfv_engine::How;
use dfv_engine::{Budget, Error, ErrorKind, Header, Look, Store};
use turbojpeg_sys as tj;

#[path = "common/raws.rs"]
mod raws;

const ONE: Budget = Budget { ram: 8 << 30, workers: 1 };
const TWO: Budget = Budget { ram: 8 << 30, workers: 2 };

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let d = std::env::temp_dir().join(format!("dfv-enough-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Folder(d)
    }
    fn put(&self, name: &str, data: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn want(width: u32, height: u32, mode: Mode) -> Want {
    Want { width: (width > 0).then_some(width), height: (height > 0).then_some(height), mode, enlarge: false }
}

/// A photo of sorts: soft shapes, edges, and fine detail everywhere, different in each corner.
fn scene(w: usize, h: usize) -> Vec<u8> {
    let mut px = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f64, y as f64);
            let soft = 128.0 + 60.0 * (fx / 61.0).sin() + 50.0 * (fy / 47.0 + fx / 190.0).cos();
            let edge = if (x / 53 + y / 37) % 3 == 0 { 35.0 } else { -12.0 };
            let fine = 14.0 * ((fx * 0.9).sin() * (fy * 1.1).cos());
            let noise = (((x * 7919) ^ (y * 104_729)) % 17) as f64 - 8.0;
            let v = soft + edge + fine + noise;
            let side = 40.0 * (fx / w as f64 - 0.5);
            px.extend([v + side, v * 0.9 + 12.0, v * 0.8 + 30.0 - 50.0 * (fy / h as f64)].map(|v| v.clamp(0.0, 255.0) as u8));
        }
    }
    px
}

const SAMPLINGS: [(&str, tj::TJSAMP); 7] = [
    ("444", tj::TJSAMP_TJSAMP_444),
    ("422", tj::TJSAMP_TJSAMP_422),
    ("420", tj::TJSAMP_TJSAMP_420),
    ("440", tj::TJSAMP_TJSAMP_440),
    ("411", tj::TJSAMP_TJSAMP_411),
    ("441", tj::TJSAMP_TJSAMP_441),
    ("grey", tj::TJSAMP_TJSAMP_GRAY),
];
const S420: tj::TJSAMP = tj::TJSAMP_TJSAMP_420;

fn jpeg_as(px: &[u8], w: usize, samp: tj::TJSAMP, more: &[(tj::TJPARAM, c_int)]) -> Vec<u8> {
    extern "C" {
        // As turbo.rs says: the crate's own declarations have the wrong size_t on Windows.
        fn tj3Compress8(handle: *mut c_void, from: *const u8, w: c_int, pitch: c_int, h: c_int, format: c_int, to: *mut *mut u8, size: *mut usize) -> c_int;
    }
    // SAFETY: a compressor of its own, rows of `w` pixels, and the buffer TurboJPEG makes, copied and freed.
    unsafe {
        let handle = tj::tj3Init(tj::TJINIT_TJINIT_COMPRESS as c_int);
        for &(name, value) in [(tj::TJPARAM_TJPARAM_QUALITY, 90), (tj::TJPARAM_TJPARAM_SUBSAMP, samp as c_int)].iter().chain(more) {
            assert_eq!(tj::tj3Set(handle, name as c_int, value), 0);
        }
        let (mut out, mut size) = (std::ptr::null_mut(), 0usize);
        assert_eq!(tj3Compress8(handle, px.as_ptr(), w as c_int, 0, (px.len() / 3 / w) as c_int, tj::TJPF_TJPF_RGB as c_int, &mut out, &mut size), 0);
        let file = std::slice::from_raw_parts(out, size).to_vec();
        tj::tj3Free(out.cast());
        tj::tj3Destroy(handle);
        file
    }
}

fn jpeg(w: usize, h: usize, samp: tj::TJSAMP) -> Vec<u8> {
    jpeg_as(&scene(w, h), w, samp, &[])
}

/// `file`, a JPEG, saying that it is stored turned.
fn turned(file: &[u8], turn: u8) -> Vec<u8> {
    let mut f = file[..2].to_vec();
    f.extend(b"\xFF\xE1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
    f.extend([turn, 0, 0, 0, 0, 0, 0, 0]);
    f.extend(&file[2..]);
    f
}

/// The scene as a WebP.
fn webp(d: &Folder, w: usize, h: usize, quality: Option<u8>, threads: usize) -> Vec<u8> {
    let px = scene(w, h);
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    ppm.extend(&px);
    let path = d.put("scene.ppm", &ppm);
    let store = Arc::new(Store::open_to_save(&path, ONE, How::default()).unwrap());
    let req = Request { quality, lossless: quality.is_none(), threads, ..Request::new(formats::save("webp").unwrap()) };
    export::save(&store, &req, &path.with_extension("webp"), &AtomicI32::new(0)).unwrap();
    std::fs::read(path.with_extension("webp")).unwrap()
}

/// The chunks of a WebP: names and contents.
fn chunks(file: &[u8]) -> Vec<(&[u8], &[u8])> {
    let (mut at, mut all) = (12, Vec::new());
    while at + 8 <= file.len() {
        let n = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
        all.push((&file[at..at + 4], &file[at + 8..at + 8 + n]));
        at += 8 + n.next_multiple_of(2);
    }
    all
}

/// The picture of `file`, a WebP of `w` x `h`, in a file that has more: flags, what comes before
/// the picture and what behind it.
fn webp_with(file: &[u8], (w, h): (usize, usize), flags: u8, before: &[(&[u8], &[u8])], behind: &[(&[u8], &[u8])]) -> Vec<u8> {
    let picture: Vec<_> = chunks(file).into_iter().filter(|c| c.0.starts_with(b"VP8") && c.0 != b"VP8X").collect();
    let mut head = vec![flags, 0, 0, 0];
    head.extend(&(w as u32 - 1).to_le_bytes()[..3]);
    head.extend(&(h as u32 - 1).to_le_bytes()[..3]);
    let mut body = b"WEBP".to_vec();
    for (name, data) in [(&b"VP8X"[..], &head[..])].iter().chain(before).chain(&picture).chain(behind) {
        body.extend(*name);
        body.extend((data.len() as u32).to_le_bytes());
        body.extend(*data);
        body.resize(body.len().next_multiple_of(2), 0);
    }
    [b"RIFF", &(body.len() as u32).to_le_bytes()[..], &body].concat()
}

/// `file`, a WebP, saying that it is stored turned.
fn webp_turned(file: &[u8], size: (usize, usize), turn: u8) -> Vec<u8> {
    let exif = [b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0", &[turn, 0, 0, 0, 0, 0, 0, 0][..]].concat();
    webp_with(file, size, 0x08, &[], &[(b"EXIF", &exif)])
}

struct Made {
    px: Vec<u8>,
    size: (u32, u32),
    /// What the picture was read with.
    header: Header,
    warning: Option<String>,
    file: Vec<u8>,
}

impl Made {
    fn scaled(&self) -> bool {
        self.header.how.ends_with(" of its size")
    }
}

/// `want` of `path` as a file `fmt`, as `convert` makes it.
fn made_as(path: &Path, want: Want, how: How, budget: Budget, fmt: &str) -> Result<Made, String> {
    let store = Arc::new(Store::open_to_save(path, budget, how).map_err(|e| format!("open: {:?} {}", e.kind, e.reason))?);
    let header = store.header().clone();
    let (box_, out_size) = header.request(&want);
    let (out, dump) = (path.with_extension(format!("made.{fmt}")), path.with_extension("made.rgb"));
    let req = Request { box_, out_size, threads: budget.workers, ppi: Some(96.0), dump_pixels: Some(dump.clone()), ..Request::new(formats::save(fmt).unwrap()) };
    let saved = export::save(&store, &req, &out, &AtomicI32::new(0)).map_err(|e| format!("save: {e:?}"))?;
    let px = std::fs::read(&dump).unwrap();
    let (size, warning) = ((saved.width, saved.height), store.status().warning());
    assert_eq!(px.len(), size.0 as usize * size.1 as usize * 3);
    Ok(Made { px, size, header, warning, file: std::fs::read(&out).unwrap() })
}

fn made(path: &Path, want: Want, enough: bool, budget: Budget) -> Result<Made, String> {
    made_as(path, want, How { enough: enough.then_some(want), ..How::default() }, budget, "png")
}

/// How near the two are, in dB.
fn near(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: u64 = a.iter().zip(b).map(|(&a, &b)| u64::from(a.abs_diff(b)).pow(2)).sum();
    10.0 * (65025.0 * a.len() as f64 / (sum as f64).max(1e-9)).log10()
}

/// `want` of `path` both ways: read at `eighths` of its size, as large as all of it gives, and near to that.
fn compare(path: &Path, want: Want, eighths: u32, least: f64, what: &str) -> f64 {
    let (all, less) = (made(path, want, false, ONE).unwrap(), made(path, want, true, ONE).unwrap());
    assert!(!all.scaled() && all.header.full.is_none(), "{what}");
    assert!(less.header.how.ends_with(&format!("1/{} of its size", 8 / eighths)), "{what}: {}", less.header.how);
    assert_eq!(less.header.full, Some((all.header.width, all.header.height)), "{what}");
    assert_eq!(less.size, all.size, "{what}");
    assert_eq!((less.size, less.warning.as_deref()), (want.size(less.header.full.unwrap()), None), "{what}");
    let db = near(&all.px, &less.px);
    assert!(db >= least, "{what}: {db:.1} dB");
    db
}

/// G8: 45 dB. The least seen of each is printed.
const NEAR: f64 = 45.0;

/// The pixels that the smaller picture has for one of the result's, at least (`jpeg::scaled`).
const SPARE: f64 = 2.52;

#[test]
fn every_subsampling_at_every_size() {
    let d = Folder::new("samplings");
    for (name, samp) in SAMPLINGS {
        let path = d.put(&format!("{name}.jpg"), &jpeg(1601, 1201, samp));
        if matches!(name, "411" | "441") {
            // (The two-stage decoder doesn't take colours of a quarter of the size.)
            let want = want(100, 100, Mode::Inside);
            let (all, less) = (made(&path, want, false, ONE).unwrap(), made(&path, want, true, ONE).unwrap());
            assert!(!less.scaled() && less.header.full.is_none() && all.file == less.file, "{name}");
            continue;
        }
        for (side, eighths) in [(20, 1), (78, 1), (80, 2), (156, 2), (160, 4), (312, 4)] {
            let db = compare(&path, want(side, side, Mode::Inside), eighths, NEAR, &format!("{name} to {side}"));
            println!("{name} to {side}, {eighths}/8: {db:.1} dB");
        }
    }
}

#[test]
fn all_turns_with_every_fit() {
    let d = Folder::new("turns");
    for (name, samp) in [("420", S420), ("grey", tj::TJSAMP_TJSAMP_GRAY)] {
        // (Of a last column and row that stand for one pixel of eight.)
        let file = jpeg(1201, 809, samp);
        for turn in 1..=8 {
            let path = d.put(&format!("{name}-{turn}.jpg"), &turned(&file, turn));
            let mut least = f64::INFINITY;
            for (w, h) in [(90, 90), (67, 0), (0, 120), (118, 106), (154, 154)] {
                for mode in [Mode::Inside, Mode::Cover, Mode::Stretch] {
                    let want = want(w, h, mode);
                    let full = made(&path, want, false, ONE).unwrap().header;
                    // (A side that is pulled shrinks less than the other.)
                    let eighths = [1, 2, 4].into_iter().find(|&n| want.shrinks((full.width, full.height)) * f64::from(n) / 8.0 >= SPARE);
                    let eighths = eighths.unwrap_or_else(|| panic!("{w} x {h} has nothing to spare"));
                    least = least.min(compare(&path, want, eighths, NEAR, &format!("{name}, turn {turn}, {want:?}")));
                }
            }
            println!("{name}, turn {turn}: {least:.1} dB at the least");
        }
    }
}

#[test]
fn odd_sizes() {
    let d = Folder::new("odd");
    let mut least = f64::INFINITY;
    for (w, h) in [(800, 600), (801, 601), (807, 607), (799, 593), (1031, 77), (61, 900), (97, 97), (24, 24), (23, 31), (13, 12)] {
        for (name, samp) in [("444", tj::TJSAMP_TJSAMP_444), ("420", S420)] {
            let path = d.put(&format!("{w}x{h}-{name}.jpg"), &turned(&jpeg(w, h, samp), 6));
            for n in [1, 2, 4] {
                // As large as it may be at that size.
                let side = (w.max(h) as f64 * f64::from(n) / 8.0 / SPARE).floor() as u32;
                let want = want(side.max(1), side.max(1), Mode::Inside);
                let less = made(&path, want, true, ONE).unwrap();
                let all = made(&path, want, false, ONE).unwrap();
                assert_eq!(less.size, all.size, "{w} x {h} {name} {n}/8");
                if !less.scaled() {
                    continue; // (The short side had nothing to spare.)
                }
                let db = near(&all.px, &less.px);
                println!("{w} x {h} {name} to {:?} from {}: {db:.1} dB", less.size, less.header.how);
                // (Of a few pixels each counts for much.)
                assert!(db >= if w.min(h) < 90 { 38.0 } else { NEAR }, "{w} x {h} {name} {n}/8: {db:.1} dB");
                least = least.min(db);
            }
        }
    }
    println!("{least:.1} dB at the least");
}

/// The size that is read hangs on the result's alone, not on the threads; all is read where half of
/// it would have nothing to spare, or a part is cut out.
#[test]
fn when_all_of_it_is_read() {
    let d = Folder::new("when");
    let path = d.put("a.jpg", &jpeg(1200, 900, S420));
    let less = |path: &Path, want: Want, how: How, budget| {
        let a = made_as(path, want, How { enough: Some(want), ..how }, budget, "png").unwrap();
        let b = made_as(path, want, how, budget, "png").unwrap();
        // (What is read whole is the same to the byte.)
        assert!(a.scaled() || a.file == b.file && a.header.full.is_none() && a.header.how == b.header.how, "{want:?} {how:?}");
        a.scaled()
    };
    let (to, how) = (|side| want(side, side, Mode::Inside), How::default());
    for (side, scaled) in [(40, true), (58, true), (117, true), (200, true), (236, true), (240, false), (404, false), (1200, false), (5000, false)] {
        assert_eq!(less(&path, to(side), how, ONE), scaled, "{side} on one thread");
        assert_eq!(less(&path, to(side), how, TWO), scaled, "{side} on two");
        assert_eq!(less(&path, to(side), How { cpus: 1, ..how }, TWO), scaled, "{side} on a core of its own");
    }
    // Restart markers make no difference.
    let restart = d.put("restart.jpg", &jpeg_as(&scene(1200, 900), 1200, S420, &[(tj::TJPARAM_TJPARAM_RESTARTROWS, 1)]));
    compare(&restart, to(58), 1, NEAR, "with restart markers");
    // Kinds that are left to the other readers.
    let rgb = (tj::TJPARAM_TJPARAM_COLORSPACE, tj::TJCS_TJCS_RGB as c_int);
    for (name, more) in [("rgb", rgb), ("progressive", (tj::TJPARAM_TJPARAM_PROGRESSIVE, 1)), ("arithmetic", (tj::TJPARAM_TJPARAM_ARITHMETIC, 1)), ("lossless", (tj::TJPARAM_TJPARAM_LOSSLESS, 1))] {
        // (Python's readers, whom this follows, take arithmetic coding to about 64 KB.)
        let path = d.put(&format!("{name}.jpg"), &jpeg_as(&scene(300, 200), 300, tj::TJSAMP_TJSAMP_444, &[more]));
        assert!(!less(&path, to(20), how, ONE), "{name}");
    }
}

/// Every way a picture is written: followed, in linear light, by every format.
#[test]
fn written_as_any_format() {
    let d = Folder::new("formats");
    let path = d.put("a.jpg", &turned(&jpeg(1601, 1201, S420), 8));
    for mode in [Mode::Inside, Mode::Cover] {
        let want = want(120, 120, mode);
        let (all, less) = (made(&path, want, false, TWO).unwrap(), made(&path, want, true, TWO).unwrap());
        assert!(less.scaled() && near(&all.px, &less.px) >= NEAR);
        for fmt in ["jpeg", "webp", "tiff", "avif", "jxl", "gif", "bmp"] {
            let made = made_as(&path, want, How { enough: Some(want), ..How::default() }, TWO, fmt).unwrap();
            assert!(made.scaled() && made.px == less.px, "{fmt} {mode:?}");
        }
    }
    // A picture large enough for its writer to follow the load: half of 12 megapixels.
    let path = d.put("large.jpg", &jpeg(4001, 2999, S420));
    for mode in [Mode::Inside, Mode::Cover] {
        let want = want(780, 590, mode);
        let how = How { cpus: 1, enough: Some(want), ..How::default() };
        let save = |overlap: bool| {
            let store = Arc::new(Store::open_to_save(&path, TWO, how).unwrap());
            let (box_, out_size) = store.header().request(&want);
            assert!(store.header().how.ends_with("1/2 of its size"));
            let out = path.with_extension("png");
            let req = Request { box_, out_size, threads: 2, overlap, ..Request::new(formats::save("png").unwrap()) };
            export::save(&store, &req, &out, &AtomicI32::new(0)).unwrap();
            std::fs::read(&out).unwrap()
        };
        assert!(save(true) == save(false), "{mode:?}");
    }
}

/// A file with something wrong in it is read, warned of or refused as if nothing were asked.
#[test]
fn damaged_files_as_ever() {
    let d = Folder::new("damaged");
    let small = want(60, 60, Mode::Inside);
    let sound = jpeg(900, 700, S420);
    let scan = sound.windows(2).position(|m| m == [0xFF, 0xDA]).unwrap() + 14;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for cut in [10, scan / 2, scan, scan + 1, scan + 1000, sound.len() / 2, sound.len() - 300, sound.len() - 2, sound.len() - 1] {
        files.push((format!("cut at {cut}"), sound[..cut].to_vec()));
        files.push((format!("cut at {cut}, ended"), [&sound[..cut], &[0xFF, 0xD9]].concat()));
    }
    let mut zeros = sound.clone();
    zeros[scan + 5000..scan + 9000].fill(0);
    files.push(("zeros".into(), zeros));
    files.push(("junk behind".into(), [&sound[..], &[7; 5000]].concat()));
    let restart = jpeg_as(&scene(900, 700), 900, S420, &[(tj::TJPARAM_TJPARAM_RESTARTROWS, 1)]);
    let mark = restart.windows(2).position(|m| m == [0xFF, 0xD3]).unwrap();
    files.push(("a marker gone".into(), [&restart[..mark], &restart[mark + 2..]].concat()));
    files.push(("a marker out of turn".into(), { let mut f = restart.clone(); f[mark + 1] = 0xD6; f }));
    // And hits anywhere in it, always the same ones.
    let mut seed = 20_270_101u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    let many = std::env::var("DFV_DAMAGED").ok().and_then(|v| v.parse().ok()).unwrap_or(150);
    for n in 0..many {
        let mut f = if n % 3 == 0 { restart.clone() } else { sound.clone() };
        let from = if n % 5 == 0 { 2 } else { scan };
        for _ in 0..1 + next(3) {
            let at = from + next(f.len() - from);
            f[at] = next(256) as u8;
        }
        files.push((format!("hit {n}"), f));
    }
    let (mut taken, mut unheard) = (0, Vec::new());
    for (what, file) in &files {
        let path = d.put("damaged.jpg", file);
        let (all, less) = (made(&path, small, false, ONE), made(&path, small, true, ONE));
        match (all, less) {
            (Ok(all), Ok(less)) if less.scaled() => {
                taken += 1;
                // (A hit may leave a sound file with other pixels.)
                if all.warning.is_some() {
                    unheard.push(format!("{what}: {:?}", all.warning));
                }
                assert!(near(&all.px, &less.px) >= 30.0, "{what}: {:.1} dB", near(&all.px, &less.px));
            }
            (Ok(all), Ok(less)) => assert!(all.file == less.file && all.warning == less.warning && all.header.how == less.header.how, "{what}"),
            (Err(all), Err(less)) => assert_eq!(all, less, "{what}"),
            (all, less) => panic!("{what}: {:?} and {:?}", all.err(), less.err()),
        }
    }
    println!("{} files, {taken} read at less than their size; not heard of: {unheard:?}", files.len());
    assert!(unheard.is_empty(), "{unheard:?}");
}

/// What is made is the same to the byte with any number of threads, of a JPEG large enough for
/// several: of a sound one and, whatever is then made of it, of one that isn't. With and without
/// restart markers, where the one is read in parts and of the other the pixels are spread.
#[test]
fn the_same_on_any_number_of_threads() {
    let d = Folder::new("threads");
    let (w, h) = (2605, 1703);
    let rows = |n| (tj::TJPARAM_TJPARAM_RESTARTROWS, n);
    let blocks = |n| (tj::TJPARAM_TJPARAM_RESTARTBLOCKS, n);
    let mut files = Vec::new();
    for (name, samp) in [("420", S420), ("422", tj::TJSAMP_TJSAMP_422), ("444", tj::TJSAMP_TJSAMP_444), ("grey", tj::TJSAMP_TJSAMP_GRAY)] {
        for (restart, more) in [("none", None), ("each row", Some(rows(1))), ("every third row", Some(rows(3))), ("every seventh MCU", Some(blocks(7)))] {
            files.push((format!("{name}, restart {restart}"), jpeg_as(&scene(w, h), w, samp, more.as_slice())));
        }
    }
    // (Hits in the scan: a wrong turn, a marker gone or in the wrong place, an end too early.)
    let mut seed = 20_270_102u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    let sound = files.len();
    for n in 0..24 {
        let (name, mut file) = files[n % 8].clone();
        let scan = file.windows(2).position(|m| m == [0xFF, 0xDA]).unwrap() + 14;
        let at = scan + next(file.len() - scan - 2);
        match n % 4 {
            0 => file[at] = next(256) as u8,
            1 => file.truncate(at),
            2 => drop(file.splice(at..at, [0xFF, 0xD0 + next(8) as u8])),
            _ => drop(file.drain(at..at + 1 + next(40).min(file.len() - at - 2))),
        }
        files.push((format!("{name}, hit {n}"), file));
    }
    let mut taken = 0;
    for (n, (name, file)) in files.iter().enumerate() {
        let path = d.put("a.jpg", file);
        for side in [120, 510] {
            let of = |workers, cpus| {
                let (want, budget) = (want(side, side, Mode::Inside), Budget { workers, ..ONE });
                let made = made_as(&path, want, How { enough: Some(want), cpus, ..How::default() }, budget, "bmp");
                made.map(|made| (made.scaled(), made.file, made.warning))
            };
            let one = of(1, 0);
            assert!(n >= sound || one.as_ref().is_ok_and(|one| one.0), "{name} to {side}");
            taken += usize::from(one.as_ref().is_ok_and(|one| one.0));
            for (workers, cpus) in [(2, 0), (3, 0), (8, 0), (8, 1), (8, 4)] {
                assert!(of(workers, cpus) == one, "{name} to {side} on {workers} threads, {cpus} CPUs");
            }
        }
    }
    println!("{} files at 2 sizes, {taken} read at less than their size", files.len());
}

/// A look ends before the pixels are read, and says how large the picture is.
#[test]
fn a_look_at_it() {
    let d = Folder::new("look");
    let path = d.put("a.jpg", &turned(&jpeg(1601, 1067, S420), 6));
    let how = How { enough: Some(want(78, 78, Mode::Inside)), ..How::default() };
    let Ok(Look::Decodes(found)) = Store::look_how(&path, TWO, how) else { panic!("it is decoded at the open") };
    assert_eq!((found.width, found.height, found.full, found.spreads), (134, 201, Some((1067, 1601)), false));
    assert!(found.bytes < 1 << 20, "{found:?}");
    assert!(matches!(Store::look_how(&path, TWO, How::default()), Ok(Look::Opened(_))));
    // In less memory than the whole picture takes.
    let little = Budget { ram: 2 << 20, workers: 2 };
    assert!(Store::open_how(&path, little, How::default()).is_err_and(|e: Error| e.kind == ErrorKind::TooBig));
    let store = Store::open_how(&path, little, how).unwrap();
    assert_eq!((store.header().width, store.header().height, store.header().full), (134, 201, Some((1067, 1601))));
    // One that is stopped.
    let stopped = dfv_engine::work::stopping(&AtomicI32::new(1), || Store::open_to_save(&path, TWO, how).err().unwrap());
    assert_eq!(stopped.kind, ErrorKind::Cancelled);
}

/// A DNG with a preview: `preview` put behind it, and a directory that names it.
fn with_preview(mut dng: Vec<u8>, preview: &[u8]) -> Vec<u8> {
    let u16_at = |f: &[u8], at: usize| u16::from_le_bytes([f[at], f[at + 1]]) as usize;
    let link = 8 + 2 + 12 * u16_at(&dng, 8);
    dng.resize(dng.len().next_multiple_of(2), 0);
    let at = dng.len() as u32;
    dng.extend(preview);
    dng.resize(dng.len().next_multiple_of(2), 0);
    let ifd = dng.len() as u32;
    dng[link..link + 4].copy_from_slice(&ifd.to_le_bytes());
    dng.extend(3u16.to_le_bytes());
    for (tag, value) in [(0x103u16, 6u32), (0x201, at), (0x202, preview.len() as u32)] {
        dng.extend(tag.to_le_bytes());
        dng.extend([4, 0, 1, 0, 0, 0]);
        dng.extend(value.to_le_bytes());
    }
    dng.extend([0; 4]);
    dng
}

#[test]
fn a_raw_by_its_own_jpeg() {
    let d = Folder::new("raw");
    let own = |w, h| jpeg(w, h, S420);
    let to = |side| want(side, side, Mode::Inside);
    let how = |path: &Path, side: u32, budget| made(path, to(side), true, budget).unwrap();
    for turn in [1, 6] {
        let path = d.put("a.dng", &with_preview(raws::dng(1200, 800, turn, false), &own(1184, 789)));
        let full = if turn == 1 { (1200, 800) } else { (800, 1200) };
        for (side, scaled) in [(90, true), (190, true), (600, false), (789, false)] {
            let (made, whole) = (how(&path, side, TWO), made(&path, to(side), false, TWO).unwrap());
            assert!(made.header.how.starts_with("the camera's preview, "), "{side}: {}", made.header.how);
            assert_eq!((made.scaled(), made.header.full, made.header.kind), (scaled, Some(full), whole.header.kind), "{side}");
            assert_eq!((made.size, made.warning), (whole.size, None), "{side}");
            // (Its colours are its own: it is the JPEG that it must be near to.)
            let jpeg = d.put("own.jpg", &turned(&own(1184, 789), turn as u8));
            let all = made_as(&jpeg, want(made.size.0, made.size.1, Mode::Stretch), How::default(), TWO, "png").unwrap();
            assert!(near(&all.px, &made.px) >= 42.0, "turn {turn} to {side}: {:.1} dB", near(&all.px, &made.px));
        }
        // Too large for that JPEG: the sensor data.
        assert!(how(&path, 790, TWO).header.how.contains("flashraw"));
        assert!(made(&path, to(90), false, TWO).unwrap().header.how.contains("flashraw"), "unless it is asked for");
    }
    // Another shape, damage at either size, no JPEG at all, and a file that ends early: as ever.
    let sound = own(1184, 789);
    let cut = &sound[..sound.len() / 2];
    let dng = || raws::dng(1200, 800, 1, false);
    let mut short = with_preview(dng(), &sound);
    short.truncate(short.len() - 500_000);
    for (what, file) in [("another shape", with_preview(dng(), &own(1184, 740))), ("a flaw", with_preview(dng(), cut)), ("none", dng()), ("cut", short)] {
        let path = d.put("b.dng", &file);
        for side in [90, 600] {
            let (all, less) = (made(&path, to(side), false, TWO), made(&path, to(side), true, TWO));
            match (all, less) {
                (Ok(all), Ok(less)) => assert!(all.file == less.file && all.header.how == less.header.how && all.warning == less.warning, "{what}: {}", less.header.how),
                (all, less) => assert_eq!(all.err(), less.err(), "{what}"),
            }
        }
    }
    // The camera's JPEG when it is asked for, and no more of it than is needed.
    let path = d.put("a.dng", &with_preview(dng(), &sound));
    let asked = made_as(&path, to(90), How { camera_preview: true, enough: Some(to(90)), ..How::default() }, TWO, "png").unwrap();
    assert!(asked.scaled() && asked.header.full == Some((1184, 789)), "{}", asked.header.how);
    // A look at it, and the size of its picture.
    let Ok(Look::Decodes(found)) = Store::look_how(&path, TWO, How { enough: Some(to(55)), ..How::default() }) else { panic!("it is decoded at the open") };
    assert_eq!((found.width, found.height), (148, 99));
}

/// A camera's file, where there is one.
#[test]
fn a_cameras_raw() {
    let Some(path) = raws::sample("photo.CR2") else { return };
    let d = Folder::new("camera");
    let path = d.put("photo.CR2", &std::fs::read(path).unwrap());
    for side in [256, 2048] {
        let (all, less) = (made(&path, want(side, side, Mode::Inside), false, TWO).unwrap(), made(&path, want(side, side, Mode::Inside), true, TWO).unwrap());
        assert_eq!((all.size, less.scaled()), (less.size, side == 256));
        println!("{side}: {}, {:.1} dB of {}", less.header.how, near(&all.px, &less.px), all.header.how);
        assert!(less.header.how.starts_with("the camera's preview"));
    }
}

/// Every JPEG and WebP of the fixtures, whatever is wrong or rare with it: near to what it gives
/// without `enough`, with the same words.
#[test]
fn the_fixtures() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures");
    let Ok(files) = std::fs::read_dir(&dir) else { return eprintln!("no fixtures in {}: skipped", dir.display()) };
    let d = Folder::new("fixtures");
    let (mut n, mut taken, mut least) = (0, 0, (f64::INFINITY, String::new()));
    let mut names: Vec<PathBuf> = files.map(|f| f.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "jpg" || e == "webp")).collect();
    names.sort();
    for file in names {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let path = d.put(&name, &std::fs::read(&file).unwrap());
        n += 1;
        for (w, h, mode) in [(16, 16, Mode::Inside), (40, 30, Mode::Cover)] {
            let want = want(w, h, mode);
            match (made(&path, want, false, ONE), made(&path, want, true, ONE)) {
                (Ok(all), Ok(less)) if less.scaled() => {
                    taken += 1;
                    assert_eq!((all.size, &all.warning), (less.size, &less.warning), "{name}");
                    let (a, b) = (&all.header, &less.header);
                    assert_eq!((a.turn, &a.icc, a.ppi, a.grey, a.bits), (b.turn, &b.icc, b.ppi, b.grey, b.bits), "{name}");
                    let db = near(&all.px, &less.px);
                    if db < least.0 {
                        least = (db, name.clone());
                    }
                }
                (Ok(all), Ok(less)) => assert!(all.file == less.file && all.warning == less.warning, "{name}"),
                (all, less) => assert_eq!(all.err(), less.err(), "{name}"),
            }
        }
    }
    println!("{n} files, {taken} pictures read at less than their size, {:.1} dB at the least ({})", least.0, least.1);
    // (That one is noise, to 16 pixels.)
    assert!(least.0 >= 36.0, "{least:?}");
}

/// A WebP is read at an eighth, a quarter or half of its size, stored any way up, by any fit.
#[test]
fn a_webp_at_every_size_and_turn() {
    let d = Folder::new("webp");
    let size = (1601, 1201);
    for quality in [40, 75, 95] {
        let path = d.put("a.webp", &webp(&d, size.0, size.1, Some(quality), 1));
        for (side, eighths) in [(20, 1), (78, 1), (80, 2), (156, 2), (160, 4), (312, 4)] {
            let db = compare(&path, want(side, side, Mode::Inside), eighths, NEAR, &format!("quality {quality} to {side}"));
            println!("quality {quality} to {side}, {eighths}/8: {db:.1} dB");
        }
        // Nothing to spare: the same to the byte.
        let want = want(320, 320, Mode::Inside);
        let (all, less) = (made(&path, want, false, TWO).unwrap(), made(&path, want, true, TWO).unwrap());
        assert!(!less.scaled() && less.header.full.is_none() && all.file == less.file);
    }
    let size = (1201, 809);
    let file = webp(&d, size.0, size.1, Some(90), 1);
    for turn in 1..=8 {
        let path = d.put("turned.webp", &webp_turned(&file, size, turn));
        let mut least = f64::INFINITY;
        for (w, h) in [(90, 90), (67, 0), (0, 120), (118, 106), (154, 154)] {
            for mode in [Mode::Inside, Mode::Cover, Mode::Stretch] {
                let want = want(w, h, mode);
                let full = made(&path, want, false, ONE).unwrap().header;
                assert_eq!((full.width, full.height), if turn < 5 { (1201, 809) } else { (809, 1201) });
                let eighths = [1, 2, 4].into_iter().find(|&n| want.shrinks((full.width, full.height)) * f64::from(n) / 8.0 >= SPARE).unwrap();
                least = least.min(compare(&path, want, eighths, NEAR, &format!("turn {turn}, {want:?}")));
            }
        }
        println!("turn {turn}: {least:.1} dB at the least");
    }
}

#[test]
fn a_webp_of_odd_sizes_on_any_threads() {
    let d = Folder::new("webp-odd");
    let mut least = f64::INFINITY;
    for (w, h) in [(800, 600), (801, 601), (807, 607), (799, 593), (1031, 77), (61, 900), (97, 97), (24, 24), (23, 31), (17, 33), (13, 12)] {
        let path = d.put("a.webp", &webp_turned(&webp(&d, w, h, Some(90), 1), (w, h), 6));
        for n in [1, 2, 4] {
            let side = ((w.max(h) as f64 * f64::from(n) / 8.0 / SPARE).floor() as u32).max(1);
            let want = want(side, side, Mode::Inside);
            let (all, less) = (made(&path, want, false, ONE).unwrap(), made(&path, want, true, ONE).unwrap());
            assert_eq!(less.size, all.size, "{w} x {h}, {n}/8");
            for workers in [2, 5] {
                let more = made(&path, want, true, Budget { workers, ..ONE }).unwrap();
                assert!(more.px == less.px && more.header.how == less.header.how, "{w} x {h}, {n}/8 on {workers} threads");
            }
            if !less.scaled() {
                continue; // (The short side had nothing to spare.)
            }
            let db = near(&all.px, &less.px);
            println!("{w} x {h} to {:?} from {}: {db:.1} dB", less.size, less.header.how);
            assert!(db >= if w.min(h) < 90 { 38.0 } else { NEAR }, "{w} x {h}, {n}/8: {db:.1} dB");
            least = least.min(db);
        }
    }
    println!("{least:.1} dB at the least");
}

/// One without loss, one that may be seen through and one that moves are read whole.
#[test]
fn a_webp_that_is_read_whole() {
    let d = Folder::new("webp-whole");
    let size = (640, 480);
    let (lossy, lossless) = (webp(&d, size.0, size.1, Some(80), 1), webp(&d, size.0, size.1, None, 1));
    // (Its opacity as it is, a byte each.)
    let alpha = [&[0u8][..], &vec![200; size.0 * size.1]].concat();
    let vp8 = chunks(&lossy).into_iter().find(|c| c.0 == b"VP8 ").unwrap().1;
    let mut frame = vec![0u8; 6];
    frame.extend(&(size.0 as u32 - 1).to_le_bytes()[..3]);
    frame.extend(&(size.1 as u32 - 1).to_le_bytes()[..3]);
    frame.extend([100, 0, 0, 0]);
    frame.extend(b"VP8 ");
    frame.extend((vp8.len() as u32).to_le_bytes());
    frame.extend(vp8);
    frame.resize(frame.len().next_multiple_of(2), 0);
    let none = webp_with(b"RIFF\0\0\0\0WEBP", size, 0x02, &[(b"ANIM", &[0; 6]), (b"ANMF", &frame), (b"ANMF", &frame)], &[]);
    for (what, file) in [("lossless", lossless), ("alpha", webp_with(&lossy, size, 0x10, &[(b"ALPH", &alpha)], &[])), ("moves", none)] {
        let path = d.put("a.webp", &file);
        let want = want(40, 40, Mode::Inside);
        let (all, less) = (made(&path, want, false, TWO).unwrap(), made(&path, want, true, TWO).unwrap());
        assert!(!less.scaled() && less.header.full.is_none() && all.file == less.file, "{what}");
        assert_eq!((all.header.alpha, all.header.moves), (what == "alpha", what == "moves"));
    }
}

/// A WebP with something wrong in it is refused or read as if nothing were asked.
#[test]
fn damaged_webps_as_ever() {
    let d = Folder::new("webp-damaged");
    let small = want(60, 60, Mode::Inside);
    let sound = webp(&d, 900, 700, Some(85), 1);
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for cut in [11, 19, 25, 31, 200, 3000, sound.len() / 2, sound.len() - 300, sound.len() - 1] {
        files.push((format!("cut at {cut}"), sound[..cut].to_vec()));
        // (The lengths in it put right, so that only the picture's own data are short.)
        if cut > 31 {
            let mut f = sound[..cut & !1].to_vec();
            let n = f.len() as u32;
            f[4..8].copy_from_slice(&(n - 8).to_le_bytes());
            f[16..20].copy_from_slice(&(n - 20).to_le_bytes());
            files.push((format!("short at {cut}"), f));
        }
    }
    files.push(("junk behind".into(), [&sound[..], &[7; 5000]].concat()));
    let mut seed = 20_270_102u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    let many = std::env::var("DFV_DAMAGED").ok().and_then(|v| v.parse().ok()).unwrap_or(150);
    for n in 0..many {
        let mut f = sound.clone();
        let to = if n % 3 == 0 { 60 } else { f.len() };
        for _ in 0..1 + next(3) {
            let at = 12 + next(to - 12);
            f[at] = next(256) as u8;
        }
        files.push((format!("hit {n}"), f));
    }
    let (mut taken, mut refused, mut least) = (0, 0, f64::INFINITY);
    for (what, file) in &files {
        let path = d.put("damaged.webp", file);
        for budget in [ONE, TWO] {
            match (made(&path, small, false, budget), made(&path, small, true, budget)) {
                (Ok(all), Ok(less)) if less.scaled() => {
                    taken += 1;
                    assert_eq!((all.size, &all.warning), (less.size, &less.warning), "{what}");
                    least = least.min(near(&all.px, &less.px));
                }
                (Ok(all), Ok(less)) => assert!(all.file == less.file && all.warning == less.warning, "{what}"),
                (Err(all), Err(less)) => {
                    refused += 1;
                    assert_eq!(all, less, "{what}");
                }
                (all, less) => panic!("{what}: {:?} and {:?}", all.err(), less.err()),
            }
        }
    }
    println!("{} files twice: {taken} read at less than their size, {least:.1} dB at the least; {refused} refused", files.len());
    assert!(taken > 50 && refused > 20 && least >= 30.0, "{taken} {refused} {least:.1} dB");
}

/// A look at a WebP says how large it is in the file, and a small one needs little memory.
#[test]
fn a_look_at_a_webp() {
    let d = Folder::new("webp-look");
    let path = d.put("a.webp", &webp_turned(&webp(&d, 3201, 2133, Some(80), 1), (3201, 2133), 6));
    let how = How { enough: Some(want(155, 155, Mode::Inside)), ..How::default() };
    let little = Budget { ram: 15 << 20, workers: 2 };
    assert!(Store::open_how(&path, little, How::default()).is_err_and(|e: Error| e.kind == ErrorKind::TooBig));
    let store = Store::open_how(&path, little, how).unwrap();
    assert_eq!((store.header().width, store.header().height, store.header().full), (267, 401, Some((2133, 3201))));
}

/// What it takes: `DFV_TIMES` names a folder of pictures (also in folders). The best of many,
/// with and without `enough`, as JPEG files of 256 pixels.
#[test]
#[ignore = "timings"]
fn timings() {
    let Some(dir) = std::env::var_os("DFV_TIMES") else { return };
    let d = Folder::new("times");
    let runs: usize = std::env::var("DFV_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(9);
    let all = || std::fs::read_dir(&dir).unwrap().flat_map(|e| { let p = e.unwrap().path(); if p.is_dir() { std::fs::read_dir(p).unwrap().map(|e| e.unwrap().path()).collect() } else { vec![p] } });
    let cores = dfv_engine::budget::usable_cpus().unwrap_or(1);
    for file in all().filter(|p| p.extension().is_some_and(|e| e == "jpg" || e == "CR2" || e == "webp")) {
        let data = std::fs::read(&file).unwrap();
        let path = d.put(&file.file_name().unwrap().to_string_lossy(), &data);
        let side = std::env::var("DFV_SIDE").ok().and_then(|v| v.parse().ok()).unwrap_or(256);
        let want = want(side, side, Mode::Inside);
        for workers in [1, 2, 8] {
            if workers > cores {
                continue;
            }
            let budget = Budget { ram: 8 << 30, workers };
            let mut best = [f64::INFINITY; 5];
            let mut how = [String::new(), String::new()];
            for _ in 0..runs {
                for (n, enough) in [None, Some(want)].into_iter().enumerate() {
                    let t = std::time::Instant::now();
                    let store = Arc::new(Store::open_to_save(&path, budget, How { enough, ..How::default() }).unwrap());
                    let opened = t.elapsed().as_secs_f64() * 1000.0;
                    let (box_, out_size) = store.header().request(&want);
                    let req = Request { box_, out_size, threads: workers, ..Request::new(formats::save("jpeg").unwrap()) };
                    export::save(&store, &req, &path.with_extension("out.jpg"), &AtomicI32::new(0)).unwrap();
                    best[n] = best[n].min(t.elapsed().as_secs_f64() * 1000.0);
                    if n == 1 {
                        best[2] = best[2].min(opened);
                    }
                    how[n] = store.header().how.clone();
                }
                let t = std::time::Instant::now();
                if path.extension().is_some_and(|e| e == "webp") {
                    std::hint::black_box(dfv_engine::small::webp::stage_one_alone(&data[20..]).unwrap());
                    best[4] = best[4].min(t.elapsed().as_secs_f64() * 1000.0);
                    continue;
                }
                std::hint::black_box(dfv_engine::jpeg::whole::damage_check_only(&data));
                best[3] = best[3].min(t.elapsed().as_secs_f64() * 1000.0);
                let t = std::time::Instant::now();
                std::hint::black_box(dfv_engine::jpeg::two_stage::stage_one_alone(&data, dfv_engine::jpeg::two_stage::Huffman::StageOne));
                best[4] = best[4].min(t.elapsed().as_secs_f64() * 1000.0);
            }
            let db = near(&made(&path, want, false, budget).unwrap().px, &made(&path, want, true, budget).unwrap().px);
            println!("{db:.1} dB, {}, {workers} of {cores}: {:.1} ms ({}), less: {:.1} ms, open {:.1} ({}); the check alone {:.1}, stage one {:.1}", path.file_name().unwrap().to_string_lossy(), best[0], how[0], best[1], best[2], how[1], best[3], best[4]);
        }
    }
}
