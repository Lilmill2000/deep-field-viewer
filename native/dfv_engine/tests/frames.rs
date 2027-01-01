//! The frames of animated GIF, WebP, PNG, AVIF and JPEG XL through `anim`'s contract (P6-F8, F8b):
//! what `changed` says is true, `rewind` starts again, the memory is the
//! canvas's and one frame's however many there are, damaged files end in
//! words, and a canvas that has no room is refused before anything is taken.
//! That the pixels are right: tests_native/test_frames.py.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py` first.

#[path = "common/tries.rs"]
mod tries;

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use dfv_engine::anim::{open, open_bytes, Frames, Info, Rect, Shown};
use dfv_engine::{Budget, ErrorKind, Kind, Store};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(p: *mut u8, n: usize) -> *mut u8 {
    if !p.is_null() {
        let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
        PEAK.fetch_max(now, Ordering::Relaxed);
    }
    p
}

// SAFETY: every call is passed on to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        grew(unsafe { System.alloc(l) }, l.size())
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        grew(unsafe { System.alloc_zeroed(l) }, l.size())
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// One test at a time: they share the counts.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let guard = ONE.lock().unwrap_or_else(|p| p.into_inner());
    PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
    guard
}

/// The most bytes held at once while `f` ran, beside those held before.
fn held<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let r = f();
    (r, PEAK.load(Ordering::Relaxed).saturating_sub(before))
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

fn read(name: &str) -> Vec<u8> {
    fs::read(fixtures().join(name)).unwrap_or_else(|e| {
        panic!("{name}: {e}: run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py")
    })
}

fn kind_of(name: &str) -> Kind {
    match name.rsplit('.').next().unwrap() {
        "gif" => Kind::Gif,
        "webp" => Kind::Webp,
        "png" => Kind::Png,
        "apng" => Kind::Apng,
        "avif" => Kind::Avif,
        "jxl" => Kind::JpegXl,
        _ => Kind::Jpeg,
    }
}

const ROOMY: Budget = Budget { ram: 8 << 30, workers: 8 };

fn moving(name: &str, budget: Budget) -> Box<dyn Frames> {
    open(&fixtures().join(name), kind_of(name), budget).unwrap_or_else(|e| panic!("{name}: {e}")).unwrap_or_else(|| panic!("{name}: one picture"))
}

/// A file of its own for each test, gone with it.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        Temp(std::env::temp_dir().join(format!("dfv-frames-{}-{name}", std::process::id())))
    }
    fn with(&self, data: &[u8]) -> &PathBuf {
        fs::write(&self.0, data).unwrap();
        &self.0
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        _ = fs::remove_file(&self.0);
    }
}

/// Every frame to the end or the error: what was shown, and the canvases.
fn all(f: &mut dyn Frames) -> (Vec<Shown>, Vec<Vec<u8>>, Option<ErrorKind>) {
    let (mut shown, mut canvases) = (Vec::new(), Vec::new());
    loop {
        match f.next(&AtomicI32::new(0)) {
            Ok(Some(s)) => {
                shown.push(s);
                canvases.push(f.canvas().to_vec());
            }
            Ok(None) => return (shown, canvases, None),
            Err(e) => return (shown, canvases, Some(e.kind)),
        }
    }
}

/// (Not those of one frame, nor the one that opens as its still picture.)
fn moving_fixtures() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(fixtures())
        .expect("run make.py first")
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("moving_") && !n.starts_with("moving_1.") && n != "moving_beside.avif" && kind_of(n) != Kind::Jpeg)
        .collect();
    names.sort();
    assert!(names.len() > 60, "{names:?}");
    names
}

#[test]
fn the_contract_holds_for_every_animation() {
    let _alone = alone();
    for name in moving_fixtures() {
        let mut f = moving(&name, ROOMY);
        assert!(f.canvas().is_empty(), "{name}: a canvas before the first frame");
        let info = f.info().clone();
        let (w, h) = (info.width as usize, info.height as usize);
        let (shown, canvases, error) = all(&mut *f);
        // (A JPEG XL's last frame counts though it is cut short; the others' break off where they are counted.)
        let counted = error.is_none() || name.starts_with("moving_too_far") || name.starts_with("moving_cut") && !name.ends_with(".jxl");
        assert_eq!(info.frames.is_some_and(|n| n as usize == shown.len()), counted, "{name}: {:?}, {}, {error:?}", info.frames, shown.len());
        assert_eq!(shown[0].changed, Rect { x: 0, y: 0, w: info.width, h: info.height }, "{name}");
        let mut smaller = 0;
        for (i, s) in shown.iter().enumerate() {
            let c = &canvases[i];
            assert_eq!(c.len(), w * h * 4, "{name}");
            assert!(info.alpha || c.chunks_exact(4).all(|p| p[3] == 255), "{name}, frame {i}: see-through");
            if i > 0 {
                let r = s.changed;
                assert!(r.x + r.w <= info.width && r.y + r.h <= info.height, "{name}, frame {i}: {r:?}");
                for (k, (a, b)) in c.chunks_exact(4).zip(canvases[i - 1].chunks_exact(4)).enumerate() {
                    let (x, y) = ((k % w) as u32, (k / w) as u32);
                    let inside = (r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y);
                    assert!(inside || a == b, "{name}, frame {i}: ({x}, {y}) changed outside {r:?}");
                }
                smaller += usize::from(((r.w * r.h) as usize) < w * h);
            }
        }
        assert!(smaller > shown.len() / 2 || !["moving_parts.gif", "moving_mixed.webp", "moving_200.gif", "moving_200.webp", "moving_200.png"].contains(&&name[..]), "{name}: {smaller}");
        // At the end it stays, and the canvas with it; an error stays too.
        for _ in 0..2 {
            let again = f.next(&AtomicI32::new(0));
            match error {
                None => assert_eq!((again.unwrap(), f.canvas()), (None, &canvases[canvases.len() - 1][..]), "{name}"),
                Some(kind) => assert_eq!(again.unwrap_err().kind, kind, "{name}"),
            }
        }
        // Again from the start, and once more from the middle; on one thread; and on another.
        f.rewind();
        assert!((shown.clone(), canvases.clone(), error) == all(&mut *f), "{name}: not the same after rewind");
        f.rewind();
        f.next(&AtomicI32::new(0)).unwrap();
        f.rewind();
        let there = std::thread::spawn(move || all(&mut *f)).join().unwrap();
        assert!((shown.clone(), canvases.clone(), error) == there, "{name}: not the same after a frame and rewind");
        let mut one = moving(&name, Budget { workers: 1, ..ROOMY });
        assert_eq!(*one.info(), info);
        assert!((shown, canvases, error) == all(&mut *one), "{name}: not the same on one thread");
    }
}

#[test]
fn a_cancel_stops_it_until_rewind() {
    let _alone = alone();
    for name in ["moving_parts.gif", "moving_big.webp", "moving_big.apng", "moving_big.avif", "moving_big.jxl"] {
        let mut f = moving(name, ROOMY);
        let (stop, go) = (AtomicI32::new(1), AtomicI32::new(0));
        f.next(&go).unwrap().unwrap();
        let first = f.canvas().to_vec();
        assert_eq!(f.next(&stop).unwrap_err().kind, ErrorKind::Cancelled, "{name}");
        assert_eq!(f.next(&go).unwrap_err().kind, ErrorKind::Cancelled, "{name}: goes on over half a frame");
        f.rewind();
        f.next(&go).unwrap().unwrap();
        assert!(f.canvas() == first, "{name}");
        // Told in the middle of a frame it doesn't finish it.
        let stop = AtomicI32::new(0);
        let (took, end) = std::thread::scope(|s| {
            let ended = s.spawn(|| loop {
                match f.next(&stop) {
                    Ok(Some(_)) => {}
                    Ok(None) => f.rewind(),
                    Err(e) => return (Instant::now(), e.kind),
                }
            });
            std::thread::sleep(std::time::Duration::from_millis(30));
            let told = Instant::now();
            stop.store(1, Ordering::Release);
            let (at, end) = ended.join().unwrap();
            (at.saturating_duration_since(told), end)
        });
        println!("{name}: ended {took:?} after it was told");
        assert!(end == ErrorKind::Cancelled && took.as_millis() < 500, "{name}: {end:?}, {took:?}");
        f.rewind();
        f.next(&go).unwrap().unwrap();
        assert!(f.canvas() == first, "{name}");
    }
}

/// A GIF of `w` x `h` with `n` frames of `fw` x `fh` that show one index: one code each.
fn small_gif(w: u16, h: u16, n: usize, fw: u16, fh: u16, dispose: u8) -> Vec<u8> {
    let mut g = b"GIF89a".to_vec();
    g.extend([w.to_le_bytes(), h.to_le_bytes()].concat());
    g.extend([0x80, 0, 0, 9, 9, 9, 200, 100, 50]);
    for _ in 0..n {
        g.extend([0x21, 0xF9, 4, dispose << 2, 4, 0, 0, 0, 0x2C, 0, 0, 0, 0]);
        g.extend([fw.to_le_bytes(), fh.to_le_bytes()].concat());
        g.extend([0, 2, 2, 0x4C, 0x01, 0]);
    }
    g.push(0x3B);
    g
}

/// A WebP that says it moves, of `n` frames as `moving_mixed.webp`'s first, on a canvas of `w` x `h`.
fn small_webp(w: u32, h: u32, n: usize) -> Vec<u8> {
    let src = read("moving_1.webp");
    let at = src.windows(4).position(|t| t == b"ANMF").unwrap();
    let size = u32::from_le_bytes(src[at + 4..at + 8].try_into().unwrap()) as usize;
    let mut body = src[8..at].to_vec();
    body[16..19].copy_from_slice(&(w - 1).to_le_bytes()[..3]);
    body[19..22].copy_from_slice(&(h - 1).to_le_bytes()[..3]);
    for _ in 0..n {
        body.extend(&src[at..at + 8 + size + (size & 1)]);
    }
    [b"RIFF".as_slice(), &(body.len() as u32).to_le_bytes(), &body].concat()
}

#[test]
fn ten_thousand_frames_take_the_memory_of_one() {
    let _alone = alone();
    // (What is held beside the canvas and a frame: tables, a row, the reader itself.)
    const BESIDE: usize = 64 << 10;
    let t = Temp::new("many");
    let (w, h) = (300usize, 200usize);
    for dispose in [1, 3] {
        let path = t.with(&small_gif(w as u16, h as u16, 10_000, w as u16, h as u16, dispose)).clone();
        let ((info, n), most) = held(|| {
            let mut f = open(&path, Kind::Gif, ROOMY).unwrap().unwrap();
            let mut n = 0;
            while f.next(&AtomicI32::new(0)).unwrap().is_some() {
                n += 1;
            }
            (f.info().clone(), n)
        });
        assert_eq!((info.frames, n), (Some(10_000), 10_000));
        let one = w * h * if dispose == 3 { 4 } else { 1 };
        println!("GIF of 10,000 frames, disposal {dispose}: {most} bytes, the canvas being {}", w * h * 4);
        // (Elsewhere than on Windows a file as small as this is read, not mapped: `mapped.rs`.)
        let file = if cfg!(windows) { 0 } else { fs::metadata(&path).unwrap().len() as usize };
        assert!(most <= w * h * 4 + one + file + BESIDE, "{most}");
    }
    let path = t.with(&small_webp(61, 45, 10_000)).clone();
    let start = Instant::now();
    let (n, most) = held(|| {
        let mut f = open(&path, Kind::Webp, ROOMY).unwrap().unwrap();
        assert_eq!(f.info().frames, Some(10_000));
        (0..1000).filter(|_| f.next(&AtomicI32::new(0)).unwrap().is_some()).count()
    });
    println!("WebP of 10,000 frames: {most} bytes at most, 1,000 of them in {:?}", start.elapsed());
    // (The room asked for before each frame is seen to be there and given back: 4 MB and the rows' of 61 pixels.)
    assert!(n == 1000 && most < 61 * 45 * 8 + (4 << 20) + 4 * 1280 * 16 + BESIDE, "{most}");
}

#[test]
fn a_canvas_without_room_is_refused_before_anything_is_taken() {
    let _alone = alone();
    let t = Temp::new("vast");
    for (data, kind, said) in [
        (small_gif(65535, 65535, 2, 1, 1, 1), Kind::Gif, "65,535 x 65,535"),
        (small_gif(1, 1, 2, 65535, 65535, 3), Kind::Gif, "65,535 x 65,535"),
        (small_webp(16384, 16384, 2), Kind::Webp, "16,384 x 16,384"),
        (small_webp(1 << 24, 1 << 24, 2), Kind::Webp, "16,777,216 x 16,777,216"),
    ] {
        let path = t.with(&data);
        let (r, most) = held(|| open(path, kind, Budget { ram: 1 << 30, workers: 8 }));
        let e = r.err().expect("refused");
        assert_eq!(e.kind, ErrorKind::TooBig, "{e}");
        assert!(e.to_string().contains(said) && e.to_string().contains("memory"), "{e}");
        assert!(most < 1 << 16, "{said}: {most} bytes were taken");
    }
}

/// A megabyte of frames that take 12 bytes each and say that they are 65,535 rows high, in four passes,
/// on a canvas of one or two pixels. (Each row was looked at: 5 s to open, and `open` has no cancel.)
#[test]
fn frames_far_higher_than_the_canvas_open_at_once() {
    let _alone = alone();
    let t = Temp::new("high");
    for h in [1u16, 2] {
        let mut data = small_gif(1, h, 1, 1, h, 1);
        data.pop();
        for _ in 0..83_000 {
            data.extend([0x2C, 0, 0, 0, 0, 1, 0, 0xFF, 0xFF, 0x40, 2, 0]);
        }
        data.push(0x3B);
        let path = t.with(&data);
        let start = Instant::now();
        let mut f = open(path, Kind::Gif, ROOMY).unwrap().unwrap();
        let opened = start.elapsed();
        assert_eq!(f.info().frames, Some(83_001));
        let start = Instant::now();
        let n = (0..1000).filter(|_| f.next(&AtomicI32::new(0)).unwrap().is_some()).count();
        println!("{} KB, a canvas of 1 x {h}: opened in {opened:?}, 1,000 frames in {:?}", data.len() >> 10, start.elapsed());
        assert_eq!(n, 1000);
        assert!(opened.as_secs_f64() < 0.5 && start.elapsed().as_secs_f64() < 2.0, "{opened:?}, {:?}", start.elapsed());
    }
}

/// xorshift: the same files in every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// `count` files of the bases' cut short or changed; each is read to its end twice.
fn damaged(kind: Kind, bases: &[&str], count: usize) {
    // Small, so that a size that was changed is refused, or takes little.
    let budget = Budget { ram: 64 << 20, workers: 4 };
    let t = Temp::new(&format!("damaged-{kind:?}"));
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut slowest, mut largest) = (0.0f64, 0);
    // (A GIF's or a WebP's frame that is cut short is shown as far as it goes.)
    let whole = |name: &&str| (!matches!(kind, Kind::Gif | Kind::Webp)).then(|| all(&mut *moving(name, ROOMY)).1);
    let whole: Vec<_> = bases.iter().map(whole).collect();
    let mut ends = [0usize; 5];
    for i in 0..count {
        let name = bases[i % bases.len()];
        let mut data = read(name);
        match i % 5 {
            0 => data.truncate(rng.below(data.len())),
            1 | 2 => {
                for _ in 0..1 + rng.below(6) {
                    let at = rng.below(data.len());
                    data[at] = rng.below(256) as u8;
                }
            }
            3 => {
                // Where the sizes and flags are: near the start of a block or chunk.
                let marks: Vec<usize> = (0..data.len() - 24)
                    .filter(|&k| k < 48 && kind == Kind::JpegXl || matches!(&data[k..k + 4], b"acTL" | b"fcTL" | b"fdAT" | b"IDAT" | b"stsz" | b"stco" | b"stsc" | b"stts" | b"elst" | b"av01" | b"mdhd" | b"tkhd") || matches!(&data[k..k + 4], b"ANMF" | b"VP8 " | b"VP8L" | b"ALPH" | b"VP8X" | b"ANIM") || kind == Kind::Gif && matches!(data[k..k + 3], [0x21, 0xF9, 4] | [0, 0x2C, _]))
                    .collect();
                let at = marks[rng.below(marks.len())] + rng.below(24);
                data[at] = [0, 1, 0x7F, 0x80, 0xFF, rng.below(256) as u8][rng.below(6)];
            }
            _ => {
                let (from, n) = (rng.below(data.len()), rng.below(200));
                let to = (from + n).min(data.len());
                if rng.below(2) == 0 {
                    data.drain(from..to);
                } else {
                    data[from..to].fill([0, 0xFF][rng.below(2)]);
                }
            }
        }
        let path = t.with(&data);
        let read = || held(|| {
            let mut f = match open(path, kind, budget) {
                Ok(Some(f)) => f,
                Ok(None) => return 0,
                Err(e) => {
                    assert_ne!(e.kind, ErrorKind::Internal, "{name}, change {i}: {e}");
                    assert!(!e.to_string().is_empty());
                    return 1;
                }
            };
            let mut seen = [0usize; 2];
            let mut end = 2;
            for round in &mut seen {
                loop {
                    match f.next(&AtomicI32::new(0)) {
                        Ok(Some(s)) => {
                            if let (0, Some(sound)) = (i % 5, &whole[i % bases.len()]) {
                                assert!(f.canvas() == sound[*round], "{name}, cut {i}: frame {round} is another");
                            }
                            let Info { width, height, .. } = *f.info();
                            assert_eq!(f.canvas().len(), width as usize * height as usize * 4);
                            assert!(s.changed.x + s.changed.w <= width && s.changed.y + s.changed.h <= height);
                            *round += 1;
                        }
                        Ok(None) => break,
                        Err(e) => {
                            assert_eq!(e.kind, ErrorKind::Damaged, "{name}, change {i}: {e}");
                            end = if *round == 0 { 3 } else { 4 };
                            break;
                        }
                    }
                }
                f.rewind();
            }
            assert_eq!(seen[0], seen[1], "{name}, change {i}");
            end
        });
        let (end, most, took) = tries::tried(&format!("{name}, change {i}"), 1, || {
            let start = Instant::now();
            let (end, most) = read();
            let took = start.elapsed().as_secs_f64();
            if took < 1.0 { Ok((end, most, took)) } else { Err(format!("{took} s")) }
        });
        ends[end] += 1;
        // The canvas and a frame are at most 0.6 of the budget's; a lossless frame's tables are the file's size's.
        assert!(most < 48 << 20, "{name}, change {i}: {most} bytes");
        slowest = slowest.max(took);
        largest = largest.max(most);
    }
    println!(
        "{count} damaged {kind:?} files: {} hold one picture or none, {} refused, {} read to the end, {} without a whole frame, {} with some, then an error; the slowest {:.0} ms, the most memory {:.1} MB",
        ends[0], ends[1], ends[2], ends[3], ends[4], slowest * 1000.0, largest as f64 / 1e6
    );
    // (What was changed in a JPEG XL's data nearly always shows: its codes end with a sum.)
    assert!(ends[2] > count / if kind == Kind::JpegXl { 40 } else { 20 } && ends[4] > count / 20, "{ends:?}: the changes test little");
}

#[test]
fn damaged_apngs_end_in_words() {
    let _alone = alone();
    damaged(Kind::Apng, &["moving_parts.apng", "moving_opaque.apng", "moving_grey_alpha.apng", "moving_16.apng", "moving_table.apng", "moving_first_back.apng"], 1000);
    damaged(Kind::Png, &["moving_parts.png", "moving_200.png", "moving_table.png", "moving_passes.png", "moving_default.png", "moving_turned.png"], 1000);
}

#[test]
fn damaged_avifs_end_in_words() {
    let _alone = alone();
    damaged(Kind::Avif, &["moving_lossy.avif", "moving_alpha.avif", "moving_444.avif", "moving_turned.avif", "moving_thrice.avif"], 2000);
}

#[test]
fn damaged_jxls_end_in_words() {
    let _alone = alone();
    damaged(Kind::JpegXl, &["moving_parts.jxl", "moving_plain.jxl", "moving_lossy.jxl", "moving_alpha.jxl", "moving_16.jxl", "moving_box.jxl", "moving_rate.jxl"], 2000);
}

#[test]
fn damaged_gifs_end_in_words() {
    let _alone = alone();
    damaged(Kind::Gif, &["moving_parts.gif", "moving_noise.gif", "moving_200.gif", "moving_first_outside.gif", "moving_dispose_5.gif", "moving_code_size_1.gif"], 3000);
}

#[test]
fn damaged_webps_end_in_words() {
    let _alone = alone();
    damaged(Kind::Webp, &["moving_mixed.webp", "moving_lossy.webp", "moving_lossless.webp", "moving_200.webp", "moving_turned.webp", "moving_plain_alpha.webp"], 3000);
}

/// Of the kinds of F8b: one picture, or a film of one.
const ONE: [&str; 7] = ["moving_1.png", "moving_1.apng", "moving_1.jxl", "png_rgb8.png", "png_rgba8.png", "avif_420.avif", "jxl_lossless_rgb.jxl"];

#[test]
fn one_picture_does_not_move() {
    let _alone = alone();
    for name in ["moving_1.gif", "moving_1.webp", "gif_photo.gif", "webp_lossy.webp", "webp_lossless_alpha.webp"].into_iter().chain(ONE) {
        assert!(open(&fixtures().join(name), kind_of(name), ROOMY).unwrap().is_none(), "{name}");
    }
    assert!(open(&fixtures().join("jpeg_420.jpg"), Kind::Jpeg, ROOMY).unwrap().is_none());
    assert!(open(&fixtures().join("no such.gif"), Kind::Gif, ROOMY).is_err());
}

/// An AVIF one of whose tracks has a time scale of 0: no film, and a still picture yet.
#[test]
fn an_avif_without_a_time_scale_does_not_move() {
    let _alone = alone();
    let t = Temp::new("no-scale.avif");
    for (name, which) in [("moving_lossy.avif", 0), ("moving_alpha.avif", 0), ("moving_alpha.avif", 1)] {
        let mut data = read(name);
        let at = (0..data.len() - 40).filter(|&k| &data[k..k + 4] == b"mdhd").nth(which).unwrap();
        // (After the version and the two dates, of 4 bytes each or of 8.)
        let scale = at + if data[at + 4] == 1 { 24 } else { 16 };
        assert_ne!(data[scale..scale + 4], [0; 4], "{name}");
        data[scale..scale + 4].fill(0);
        let path = t.with(&data);
        assert!(!Store::open(path, ROOMY).unwrap().header().moves, "{name}, track {which}");
        assert!(open(path, Kind::Avif, ROOMY).unwrap().is_none(), "{name}, track {which}");
    }
}

/// P6-V14: the open of the still picture says whether there is a film to be
/// played (`Header::moves`), so the player asks for no other; and one held in
/// memory is the same film.
#[test]
fn the_open_says_whether_it_moves() {
    let _alone = alone();
    let still = ["moving_1.gif", "moving_1.webp", "gif_photo.gif", "gif_transparent.gif", "webp_lossy.webp", "webp_lossless_alpha.webp", "webp_exif.webp", "jpeg_420.jpg"];
    for name in still.into_iter().chain(ONE) {
        assert!(!Store::open(&fixtures().join(name), ROOMY).unwrap().header().moves, "{name}");
    }
    for name in moving_fixtures() {
        let Some(mut mapped) = open(&fixtures().join(&name), kind_of(&name), ROOMY).unwrap() else { continue };
        // (A few of the damaged ones have no first picture.)
        if let Ok(store) = Store::open(&fixtures().join(&name), ROOMY) {
            assert!(store.header().moves, "{name}");
        }
        let mut f = open_bytes(read(&name), kind_of(&name), ROOMY).unwrap().unwrap();
        assert_eq!(f.info(), mapped.info(), "{name}");
        assert!(all(&mut *f) == all(&mut *mapped), "{name}");
    }
}
