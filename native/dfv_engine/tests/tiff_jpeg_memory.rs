//! A JPEG-strip TIFF's load stays inside the memory its plan counts. The
//! plan gives `work_fit` a figure for each worker (Python's: one decoded
//! piece), and the workers it allows are what the budget has room for.
//! Each worker once held about three pieces (the decoded piece copied out
//! of a scratch frame, the two stages' coefficients, and their IDCT planes
//! for the whole piece): an 8000 x 114688 file with 4096-row strips and an
//! 8 GiB budget ran 28 workers and peaked at 10.6 GB, where Python, with
//! the same budget, ran 25 and peaked at 5.9 GB.
//!
//! Its own test binary: the allocator counts every live byte and the peak,
//! so nothing else may run beside it. Run `.venv\Scripts\python.exe
//! native\dfv_engine\tests\fixtures\make.py` first.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{sha256, Parser};
use dfv_engine::{Budget, Store};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(n: usize) {
    let now = LIVE.fetch_add(n, Ordering::SeqCst) + n;
    PEAK.fetch_max(now, Ordering::SeqCst);
}

// SAFETY: every call is passed on to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grew(l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            grew(l.size());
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
            // Both blocks are live for a moment.
            grew(new);
            LIVE.fetch_sub(l.size(), Ordering::SeqCst);
        }
        q
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// Small bookkeeping a load may take beside its workers' decoders.
const SLACK: usize = 256 << 10;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

fn read(name: &str) -> Vec<u8> {
    fs::read(fixtures().join(name)).unwrap_or_else(|e| {
        panic!("{name}: {e}: run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py")
    })
}

#[test]
fn a_jpeg_strip_load_stays_inside_what_its_plan_counts() {
    // 1024 x 2000, strips of 1024 rows: Python counts 1024 * 1024 * 3 bytes
    // a worker. 4:2:0 goes through the two stages (its last strip coded
    // taller than its rows), 4:4:4 through zune.
    let piece = 1024 * 1024 * 3;
    for name in ["tif_jpeg_rgb_420_tall.tif", "tif_jpeg_rgb_444_tall.tif"] {
        let data = read(name);
        let e = Parser::parse(&String::from_utf8(read(&format!("{name}.expect.json"))).unwrap());
        assert_eq!(e.at("file_sha256").str(), Some(sha256(&data).as_str()), "{name}: changed since make.py");
        assert_eq!(e.at("how").str(), Some("jpeg TIFF"), "{name}");
        let want = read(&format!("{name}.rgb"));
        for workers in [1, 2] {
            let store = Store::open(&fixtures().join(name), Budget { ram: 64 << 30, workers }).unwrap();
            assert_eq!(store.header().how, "jpeg TIFF", "{name}");
            assert_eq!(store.workers(), workers, "{name}");
            let scratch = store.scratch() as usize;
            // Never more workers than Python's figure allows.
            assert!(scratch >= piece, "{name}: counts {scratch} a worker, under Python's {piece}");
            let before = LIVE.load(Ordering::SeqCst);
            PEAK.store(before, Ordering::SeqCst);
            let (mut frame, outcome) = store.load_frame().unwrap();
            let after = LIVE.load(Ordering::SeqCst);
            let peak = PEAK.load(Ordering::SeqCst);
            assert_eq!((outcome.how.as_str(), outcome.warning.as_deref()), ("jpeg TIFF", None), "{name}");
            assert!(frame.rows() == &want[..], "{name}: not Python's pixels");
            // What the workers held at once, beyond the frame itself.
            let held = peak - after.max(before);
            assert!(
                held <= workers * scratch + SLACK,
                "{name}, {workers} workers: held {held} bytes at once, the plan counts {scratch} a worker"
            );
            if workers == 1 {
                // About Python's piece, not three of them.
                assert!(held <= piece * 3 / 2, "{name}: one worker held {held} bytes, Python's piece is {piece}");
            }
            eprintln!("{name}, {workers} workers: held {held}, counted {scratch} a worker");
        }
    }
}
