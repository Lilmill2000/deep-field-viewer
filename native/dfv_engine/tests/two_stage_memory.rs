//! The two-stage JPEG decoder gives its working memory back: after a
//! decode (alone on the calling thread, as a TIFF's strips and tiles are,
//! or through `Store` on the pool) the heap is where it was before. Its
//! IDCT planes were once kept on every pool thread for good, each thread
//! holding the largest piece it had seen (about 100 MB for a 4096-row
//! strip 8000 wide; 2.7 GB after one 28-strip TIFF), where Python's
//! `ImageStore` goes back to where it started.
//!
//! Its own test binary: the allocator counts every live byte, so nothing
//! else may run beside it. Run `.venv\Scripts\python.exe
//! native\dfv_engine\tests\fixtures\make.py` first.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{sha256, Json, Parser};
use dfv_engine::jpeg::segments::read_header;
use dfv_engine::jpeg::two_stage::{decode_alone, decode_stored, BAND_H, SLOTS};
use dfv_engine::jpeg::whole::HOW;
use dfv_engine::sink::upright_at;
use dfv_engine::{Budget, Store};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is passed on to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            LIVE.fetch_add(l.size(), Ordering::SeqCst);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            LIVE.fetch_add(l.size(), Ordering::SeqCst);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Ordering::SeqCst);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            LIVE.fetch_sub(l.size(), Ordering::SeqCst);
            LIVE.fetch_add(new, Ordering::SeqCst);
        }
        q
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn live() -> usize {
    LIVE.load(Ordering::SeqCst)
}

/// What may stay behind after a decode: small bookkeeping, far below the
/// planes of the pictures used here (several MB each).
const SLACK: usize = 64 << 10;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

fn read(name: &str) -> Vec<u8> {
    fs::read(fixtures().join(name)).unwrap_or_else(|e| {
        panic!("{name}: {e}: run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py")
    })
}

fn expect(name: &str) -> Json {
    Parser::parse(&fs::read_to_string(fixtures().join(format!("{name}.expect.json"))).unwrap())
}

/// The largest difference of the stored picture from Python's upright `.rgb`.
fn diff_turned(stored: &[u8], upright: &[u8], turn: u8, sw: u32, sh: u32) -> u8 {
    assert_eq!(stored.len(), upright.len());
    let uw = if turn >= 5 { sh } else { sw };
    let mut worst = 0;
    for y in 0..sh {
        for x in 0..sw {
            let (uy, ux) = upright_at(turn, y, x, sw, sh);
            let u = (uy as usize * uw as usize + ux as usize) * 3;
            let s = (y as usize * sw as usize + x as usize) * 3;
            for k in 0..3 {
                worst = worst.max(stored[s + k].abs_diff(upright[u + k]));
            }
        }
    }
    worst
}

struct Fixture {
    name: &'static str,
    data: Vec<u8>,
    w: u32,
    h: u32,
    turn: u8,
    want: Vec<u8>,
}

fn fixture(name: &'static str, sampling: [(u8, u8); 3]) -> Fixture {
    let data = read(name);
    let e = expect(name);
    assert_eq!(e.at("file_sha256").str(), Some(sha256(&data).as_str()), "{name}: changed since make.py");
    assert!(e.at("warning").is_null() && e.at("error").is_null(), "{name}");
    let f = read_header(&data).unwrap().frame.unwrap();
    assert_eq!(f.sampling[..], sampling, "{name}");
    let want = read(&format!("{name}.rgb"));
    let turn = e.at("turn").num().unwrap() as u8;
    let (uw, uh) = (e.at("width").num().unwrap() as u32, e.at("height").num().unwrap() as u32);
    let (w, h) = if turn >= 5 { (uh, uw) } else { (uw, uh) };
    Fixture { name, data, w, h, turn, want }
}

/// Run `f` three times; each time the heap must be back where it was.
fn gives_back(what: &str, mut f: impl FnMut()) {
    for run in 0..3 {
        let before = live();
        f();
        let after = live();
        assert!(after <= before + SLACK, "{what}, run {run}: {} bytes kept", after - before);
    }
}

const S420: [(u8, u8); 3] = [(2, 2), (1, 1), (1, 1)];
const S444: [(u8, u8); 3] = [(1, 1), (1, 1), (1, 1)];

#[test]
fn a_decode_gives_its_planes_back() {
    // Set up the pool and the engine's statics on small pictures.
    let warm = read("colour_adobe.jpg");
    let ws = read_header(&warm).unwrap().frame.unwrap();
    let mut out = vec![0u8; ws.width as usize * ws.height as usize * 3];
    let _ = decode_alone(&warm, None, &mut out);
    drop(out);
    let _ = decode_stored(&warm, BAND_H, SLOTS);
    let budget = Budget { ram: 64 << 30, workers: 8 };
    let load = |name: &str| {
        let store = Store::open(&fixtures().join(name), budget).unwrap();
        assert_eq!(store.header().how, HOW, "{name}");
        let (frame, outcome) = store.load_frame().unwrap();
        assert_eq!((outcome.how.as_str(), outcome.warning.as_deref()), (HOW, None), "{name}");
        (store, frame)
    };
    drop(load("jpeg_grey.jpg"));

    // The larger pictures (4:2:0 as in the report, and 4:4:4), alone on
    // this thread (a TIFF strip's or tile's path) and with the ring on the
    // pool: Python's pixels, and nothing kept once the output is dropped.
    for fx in [fixture("dfv_420.jpg", S420), fixture("dfv_big.jpg", S444)] {
        let Fixture { name, ref data, w, h, turn, ref want } = fx;
        gives_back(&format!("{name}, decode_alone"), || {
            let mut out = vec![0u8; w as usize * h as usize * 3];
            assert!(decode_alone(data, None, &mut out).unwrap(), "{name}: left to zune");
            assert_eq!(diff_turned(&out, want, turn, w, h), 0, "{name}: not Python's pixels");
        });
        gives_back(&format!("{name}, the ring"), || {
            let (sw, sh, px) = decode_stored(data, BAND_H, SLOTS).unwrap().expect("left to zune");
            assert_eq!((sw, sh), (w, h), "{name}");
            assert_eq!(diff_turned(&px, want, turn, w, h), 0, "{name}: not Python's pixels");
        });
    }

    // Through Store with workers: after the frame and store are dropped,
    // the pool threads hold nothing of it.
    for fx in [fixture("jpeg_420.jpg", S420), fixture("jpeg_444.jpg", S444)] {
        let Fixture { name, w, h, turn, ref want, .. } = fx;
        gives_back(&format!("{name}, Store"), || {
            let (store, mut frame) = load(name);
            assert_eq!(diff_turned(frame.rows(), want, turn, w, h), 0, "{name}: not Python's pixels");
            drop(frame);
            drop(store);
        });
    }
}
