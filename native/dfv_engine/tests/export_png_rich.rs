//! The PNG files of the rich road (`export::png::write_rich`, PHASE6_DESIGN
//! 6.3): RGBA of 8 bit, RGB and RGBA of 16 bit.
//!
//! - Windows' own decoder, which shares nothing with ours, gives back every
//!   sample, of whole pictures and of crops; our reader opens them too.
//! - A write that fails (no such folder, no more room, no memory) or is
//!   stopped gives its error and leaves no file.
//! - By hand (`--ignored`): `rich_png_files` writes samples and files for
//!   other programs to read, `rich_png_times` measures.
//!
//! What the bytes are, and that they are the same on every CPU, is tested in
//! dfv_core (`png/tests.rs`). A test binary of its own, for its allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicUsize, Ordering};
use std::sync::{RwLock, RwLockReadGuard};
use std::time::Instant;

use dfv_engine::export::geometry::View;
use dfv_engine::export::{png, Refusal};
use dfv_engine::png::HOW_ANY;
use dfv_engine::rich::{Picture, Samples};
use dfv_engine::{Budget, ErrorKind, Store};

/// Refuses memory as a PC that has none left does: `MOST` bytes or more, or
/// the one request, of those for `COUNTED` bytes or more, that brings `LEFT`
/// from 1 to 0.
struct Refusing;

static MOST: AtomicUsize = AtomicUsize::new(usize::MAX);
static LEFT: AtomicIsize = AtomicIsize::new(0);

/// (Smaller ones are Rust's own: names, boxes, lists of a few entries.)
const COUNTED: usize = 4 << 10;

fn refused(l: Layout) -> bool {
    l.size() >= MOST.load(Ordering::Relaxed)
        || l.size() >= COUNTED && LEFT.fetch_sub(1, Ordering::Relaxed) == 1
}

unsafe impl GlobalAlloc for Refusing {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if refused(l) { std::ptr::null_mut() } else { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if refused(l) { std::ptr::null_mut() } else { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l)
    }
}

#[global_allocator]
static ALLOCATOR: Refusing = Refusing;

/// Held for reading by every test but the one that refuses memory.
static MEMORY: RwLock<()> = RwLock::new(());

fn with_memory() -> RwLockReadGuard<'static, ()> {
    MEMORY.read().unwrap_or_else(|e| e.into_inner())
}

static GO: AtomicI32 = AtomicI32::new(0);

/// (opacity, bits)
const KINDS: [(bool, u8); 4] = [(false, 8), (true, 8), (false, 16), (true, 16)];

/// Noise, slopes and flat colour.
fn picture(w: u32, h: u32, (alpha, bits): (bool, u8)) -> Picture {
    let mut p = Picture::blank(w, h, alpha, bits).unwrap();
    let c = p.channels();
    let mut r = 0x9E37_79B9_7F4A_7C15u64;
    let mut v = |i: usize| -> u16 {
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        let (x, y) = (i / c % w as usize, i / c / w as usize);
        match (x * 3 / w as usize + y * 3 / h as usize) % 3 {
            0 => (r >> 24) as u16,
            1 => (x * 97 + y * 311 + i % c * 9000) as u16,
            _ => [60_000, 1, 513, 40_000][i % c],
        }
    };
    match &mut p.samples {
        Samples::U8(s) => s.iter_mut().enumerate().for_each(|(i, s)| *s = (v(i) >> 8) as u8),
        Samples::U16(s) => s.iter_mut().enumerate().for_each(|(i, s)| *s = v(i)),
        Samples::F32(_) => unreachable!(),
    }
    p
}

/// `area` of a picture, as bytes in this computer's order.
fn bytes_of(p: &Picture, [x, y, w, h]: [u32; 4]) -> Vec<u8> {
    let (c, row) = (p.channels(), p.width as usize * p.channels());
    let at = (y..y + h).flat_map(|y| (0..w as usize * c).map(move |i| y as usize * row + x as usize * c + i));
    match &p.samples {
        Samples::U8(s) => at.map(|i| s[i]).collect(),
        Samples::U16(s) => at.flat_map(|i| s[i].to_ne_bytes()).collect(),
        Samples::F32(_) => unreachable!(),
    }
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dfv-png-rich-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn left_in(d: &Path) -> usize {
    fs::read_dir(d).unwrap().count()
}

#[cfg(windows)]
#[test]
fn windows_reads_back_every_sample() {
    let _m = with_memory();
    let d = scratch("wic");
    let cases: [((u32, u32), [u32; 4]); 9] = [
        ((1, 1), [0, 0, 1, 1]),
        ((1, 700), [0, 0, 1, 700]),
        ((700, 1), [0, 0, 700, 1]),
        ((3, 5), [0, 0, 3, 5]),
        ((333, 257), [0, 0, 333, 257]),
        ((333, 257), [7, 11, 129, 201]),
        ((20_011, 9), [0, 0, 20_011, 9]),
        ((9, 20_011), [2, 1, 5, 20_000]),
        ((1601, 1203), [0, 0, 1601, 1203]), // several slabs of the app's own height
    ];
    for kind in KINDS {
        for ((w, h), area) in cases {
            let what = format!("{kind:?} {area:?} of {w} x {h}");
            let p = picture(w, h, kind);
            let file = d.join("p.png");
            let size = png::write_rich(&file, &p, area, None, 300.0, 4, &GO).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            let data = fs::read(&file).unwrap();
            assert_eq!(data.len() as u64, size, "{what}");
            let got = dfv_engine::small::wic::decode(&data, |_, _, _, _| Ok(())).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!((got.width, got.height), (area[2] as usize, area[3] as usize), "{what}");
            assert_eq!((got.channels, got.bits), (p.channels(), kind.1 as usize), "{what}: {}", got.layout);
            assert!(got.samples == bytes_of(&p, area), "{what}: other samples");
        }
    }
    fs::remove_dir_all(&d).unwrap();
}

/// An opaque picture whose 16-bit samples are 8-bit ones exactly is shown as those.
#[test]
fn our_reader_shows_them() {
    let _m = with_memory();
    let d = scratch("own");
    let (w, h) = (701u32, 900u32);
    let plain = picture(w, h, (false, 8));
    let Samples::U8(rgb) = &plain.samples else { unreachable!() };
    let icc = vec![7u8; 500];
    for (alpha, bits) in KINDS {
        let mut p = Picture::blank(w, h, alpha, bits).unwrap();
        let c = p.channels();
        let v = |i: usize| if i % c == 3 { 255 } else { rgb[i / c * 3 + i % c] };
        match &mut p.samples {
            Samples::U8(s) => s.iter_mut().enumerate().for_each(|(i, s)| *s = v(i)),
            Samples::U16(s) => s.iter_mut().enumerate().for_each(|(i, s)| *s = v(i) as u16 * 257),
            Samples::F32(_) => unreachable!(),
        }
        let file = d.join(format!("{alpha}{bits}.png"));
        png::write_rich(&file, &p, p.whole(), Some(&icc), 254.0, 4, &GO).unwrap();
        let store = Store::open(&file, Budget { ram: 8 << 30, workers: 4 }).unwrap();
        let head = store.header();
        assert_eq!((head.width, head.height, head.bits as u8), (w, h, bits));
        assert_eq!(head.ppi, Some(254.0));
        if (alpha, bits) != (false, 8) {
            assert_eq!(head.how, HOW_ANY, "the slab reader is for 8-bit RGB");
        }
        let (mut frame, outcome) = store.load_frame().unwrap();
        assert_eq!(outcome.warning, None);
        assert!(frame.rows() == &rgb[..], "{alpha} {bits}: other pixels");
    }
    // 8-bit RGB is the plain road's file, byte for byte.
    let file = d.join("plain.png");
    png::write(&file, &View { data: rgb, stride: w as usize * 3, w, h }, Some(&icc), 254.0, 4, &GO).unwrap();
    assert!(fs::read(&file).unwrap() == fs::read(d.join("false8.png")).unwrap());
    fs::remove_dir_all(&d).unwrap();
}

/// What was refused, in its words.
fn words(r: Result<u64, Refusal>) -> String {
    match r {
        Err(Refusal::Words(e)) => e.to_string(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_write_that_fails_leaves_no_file() {
    let _m = with_memory();
    let d = scratch("fails");
    for kind in KINDS {
        let p = picture(900, 1300, kind);
        let part = d.join("p.png.part");
        // No such folder.
        let e = words(png::write_rich(&d.join("none").join("p.part"), &p, p.whole(), None, 300.0, 4, &GO));
        assert!(e.starts_with("The PNG file could not be written: "), "{e}");
        // The system takes no more bytes, as on a full disk: here because
        // another handle has locked the file's whole length.
        #[cfg(windows)]
        {
            let lock = fs::File::create(&part).unwrap();
            lock.lock().unwrap();
            let e = words(png::write_rich(&part, &p, p.whole(), None, 300.0, 4, &GO));
            assert!(e.starts_with("The PNG file could not be written: ") && e.contains("os error 33"), "{e}");
            drop(lock);
            assert!(!part.exists());
        }
        // Not a part of the picture; and what a PNG can't hold.
        words(png::write_rich(&part, &p, [1, 0, 900, 1300], None, 300.0, 4, &GO));
        let float = Picture::blank(4, 4, kind.0, 32).unwrap();
        words(png::write_rich(&part, &float, float.whole(), None, 300.0, 4, &GO));
        // Stopped before the start.
        let r = png::write_rich(&part, &p, p.whole(), None, 300.0, 4, &AtomicI32::new(1));
        assert!(matches!(r, Err(Refusal::Cancelled)), "{r:?}");
        assert_eq!(left_in(&d), 0, "{kind:?}");
    }
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn memory_that_is_refused_is_an_error_and_leaves_no_file() {
    let _all = MEMORY.write().unwrap_or_else(|e| e.into_inner());
    let d = scratch("memory");
    let (part, whole) = (d.join("p.png.part"), d.join("whole.png"));
    let mut rng = 1u32;
    let icc: Vec<u8> = std::iter::repeat_with(|| {
        rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (rng >> 24) as u8
    })
    .take(200_000)
    .collect();
    for kind in KINDS {
        let p = picture(1601, 1203, kind);
        let write = |to: &Path| png::write_rich(to, &p, p.whole(), Some(&icc), 300.0, 4, &GO);
        write(&whole).unwrap(); // (the pool's threads are there from now on)
        let is_refused = |r: Result<u64, Refusal>, what: &str| {
            match r {
                Err(Refusal::Words(e)) => assert!(e.kind == ErrorKind::Memory && e.reason.contains("enough free memory"), "{e:?}"),
                other => panic!("{kind:?}, {what}: {other:?}"),
            }
            assert!(!part.exists(), "{kind:?}, {what}");
        };
        // Everything big: a slab's rows (over 3 MB), then also the pieces of
        // what they compress to (2 MB), then nearly everything.
        for most in [3 << 20, 1 << 20, 32 << 10] {
            MOST.store(most, Ordering::SeqCst);
            let r = write(&part);
            MOST.store(usize::MAX, Ordering::SeqCst);
            is_refused(r, &format!("{most} bytes or more"));
        }
        // Each request once, the others granted.
        let mut n = 0;
        loop {
            n += 1;
            LEFT.store(n, Ordering::SeqCst);
            let r = write(&part);
            if LEFT.swap(0, Ordering::SeqCst) > 0 {
                r.unwrap(); // It doesn't ask that often.
                break;
            }
            is_refused(r, &format!("request {n}"));
        }
        println!("{kind:?}: {} requests refused in turn", n - 1);
        assert!(n > 10);
        assert!(fs::read(&part).unwrap() == fs::read(&whole).unwrap(), "{kind:?}: another file afterwards");
        fs::remove_file(&part).unwrap();
    }
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_write_that_is_stopped_leaves_no_file() {
    let _m = with_memory();
    let d = scratch("stop");
    for kind in [(true, 8), (false, 16), (true, 16)] {
        let p = picture(4000, 4000, kind);
        let part = d.join("p.png.part");
        let caught = (0..6).any(|_| {
            let (stop, done) = (AtomicI32::new(0), AtomicBool::new(false));
            std::thread::scope(|s| {
                s.spawn(|| {
                    while !done.load(Ordering::Acquire) {
                        if fs::metadata(&part).is_ok_and(|m| m.len() > 1 << 20) {
                            stop.store(1, Ordering::Release);
                            break;
                        }
                        std::hint::spin_loop();
                    }
                });
                let r = png::write_rich(&part, &p, p.whole(), None, 300.0, 2, &stop);
                done.store(true, Ordering::Release);
                match r {
                    Err(Refusal::Cancelled) => true,
                    Ok(_) => {
                        fs::remove_file(&part).unwrap();
                        false
                    }
                    Err(other) => panic!("{other:?}"),
                }
            })
        });
        assert!(caught, "{kind:?}: always finished before the stop");
        assert_eq!(left_in(&d), 0, "{kind:?}");
    }
    fs::remove_dir_all(&d).unwrap();
}

// -- By hand -------------------------------------------------------------------------

/// Files and their samples (`NAME.raw`, rows packed, little-endian) in the
/// folder `DFV_PNG_RICH_OUT`, for a check with other programs' readers.
#[test]
#[ignore = "writes files for other readers"]
fn rich_png_files() {
    let d = PathBuf::from(std::env::var("DFV_PNG_RICH_OUT").expect("DFV_PNG_RICH_OUT"));
    fs::create_dir_all(&d).unwrap();
    for kind in KINDS {
        for (w, h) in [(1, 1), (1, 700), (700, 1), (333, 257), (20_011, 9), (9, 20_011), (1601, 1203), (4001, 3001)] {
            let p = picture(w, h, kind);
            let name = format!("{}{}_{w}x{h}", if kind.0 { "rgba" } else { "rgb" }, kind.1);
            png::write_rich(&d.join(format!("{name}.png")), &p, p.whole(), None, 300.0, 8, &GO).unwrap();
            fs::write(d.join(format!("{name}.raw")), bytes_of(&p, p.whole())).unwrap();
        }
    }
}

/// The picture `DFV_PNG_RICH_SOURCE` as every kind, written 7 times each in
/// turn; the samples go to the folder `DFV_PNG_RICH_OUT` when that is set.
#[test]
#[ignore = "a timing run"]
fn rich_png_times() {
    let source = PathBuf::from(std::env::var("DFV_PNG_RICH_SOURCE").expect("DFV_PNG_RICH_SOURCE"));
    let threads: usize = std::env::var("DFV_RICH_THREADS").map_or(16, |v| v.parse().unwrap());
    let store = Store::open(&source, Budget { ram: 16 << 30, workers: 16 }).unwrap();
    let (mut frame, _) = store.load_frame().unwrap();
    let (w, h) = (store.header().width, store.header().height);
    let eight = Picture { width: w, height: h, alpha: false, samples: Samples::U8(frame.rows().to_vec()) };
    // Real light of 16 bits, its low bytes too: the resizer's, a tenth smaller.
    let (sw, sh) = (w * 9 / 10, h * 9 / 10);
    let mut wide = Picture::blank(w, h, false, 16).unwrap();
    if let (Samples::U16(to), Samples::U8(from)) = (&mut wide.samples, &eight.samples) {
        to.iter_mut().zip(from).for_each(|(t, f)| *t = *f as u16 * 257);
    }
    let whole = [0.0, 0.0, w as f64, h as f64];
    let small = |p: &Picture| dfv_engine::rich::resize::resize(p, p.whole(), whole, sw, sh, false, 16, &GO).unwrap();
    let (eight, sixteen) = (small(&eight), small(&wide));
    // Opaque in the middle, going out towards the edges.
    let with_opacity = |p: &Picture| {
        let mut q = Picture::blank(sw, sh, true, p.bits()).unwrap();
        let opacity = |i: usize| {
            let (x, y) = ((i as u32 % sw) as f32 / sw as f32 - 0.5, (i as u32 / sw) as f32 / sh as f32 - 0.5);
            ((0.6 - (x * x + y * y).sqrt()) * 5.0).clamp(0.0, 1.0)
        };
        match (&mut q.samples, &p.samples) {
            (Samples::U8(to), Samples::U8(from)) => to.chunks_exact_mut(4).zip(from.chunks_exact(3)).enumerate().for_each(|(i, (t, f))| {
                t[..3].copy_from_slice(f);
                t[3] = (opacity(i) * 255.0) as u8;
            }),
            (Samples::U16(to), Samples::U16(from)) => to.chunks_exact_mut(4).zip(from.chunks_exact(3)).enumerate().for_each(|(i, (t, f))| {
                t[..3].copy_from_slice(f);
                t[3] = (opacity(i) * 65535.0) as u16;
            }),
            _ => unreachable!(),
        }
        q
    };
    let all = [("rgb8", &eight), ("rgba8", &with_opacity(&eight)), ("rgb16", &sixteen), ("rgba16", &with_opacity(&sixteen))];
    if let Ok(out) = std::env::var("DFV_PNG_RICH_OUT") {
        fs::create_dir_all(&out).unwrap();
        for (name, p) in all {
            fs::write(Path::new(&out).join(format!("{name}_{sw}x{sh}.raw")), bytes_of(p, p.whole())).unwrap();
        }
    }
    let d = scratch("times");
    let mut took = [const { Vec::new() }; 4];
    let mut sizes = [0; 4];
    for _ in 0..7 {
        for (k, (name, p)) in all.iter().enumerate() {
            let file = d.join(format!("{name}.png"));
            let start = Instant::now();
            sizes[k] = png::write_rich(&file, p, p.whole(), None, 300.0, threads, &GO).unwrap();
            took[k].push(start.elapsed().as_secs_f64());
        }
    }
    println!("{sw} x {sh}, {threads} threads, medians of 7");
    for (k, (name, p)) in all.iter().enumerate() {
        took[k].sort_by(f64::total_cmp);
        let raw = (p.samples.len() * p.bits() as usize / 8) as f64 / 1e6;
        println!("{name:<7} {raw:7.1} MB -> {:7.1} MB in {:7.1} ms (best {:7.1}): {:5.0} MB/s", sizes[k] as f64 / 1e6, took[k][3] * 1e3, took[k][0] * 1e3, raw / took[k][3]);
    }
    fs::remove_dir_all(&d).unwrap();
}
