//! P4-7 (PHASE4_DESIGN 6.7): a progressive JPEG's DC look, shown first.
//!
//! - Through `Store`: a progressive file with subsampled colour gives one
//!   coarse look while it loads (an eighth of its size, `Coarse::SCALE`),
//!   before any band is done, to the sink's `coarse_shown`; the look is gone
//!   when the load ends; the picture's pixels are those of the decode without
//!   a look. A baseline file gives none.
//! - The look is the picture: within a few levels of the full decode shrunk
//!   by 8 (block means), as a DC look is.
//! - It comes from the DC scan alone: a copy of the file cut after its
//!   first scan (every component's DC) gives the same look.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py` first.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dfv_engine::jpeg::two_stage::{decode_progressive, decode_progressive_looking};
use dfv_engine::{Budget, Coarse, Error, Frame, RowSink, RowsMut, Store};

const PLENTY: Budget = Budget { ram: 64 << 30, workers: 8 };

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

fn read(name: &str) -> Vec<u8> {
    fs::read(fixtures().join(name)).unwrap_or_else(|e| {
        panic!("{name}: {e}: run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py")
    })
}

/// A Frame that keeps the store's coarse look when told one is in, and
/// whether any band was done by then.
struct Watch<'a> {
    frame: &'a Frame,
    store: &'a Store,
    looks: Mutex<Vec<(Arc<Coarse>, usize)>>,
    told: AtomicUsize,
}

impl RowSink for Watch<'_> {
    fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), Error> {
        self.frame.put(y0, rows, stride)
    }
    fn direct(&self, y0: u32, y1: u32) -> Option<RowsMut<'_>> {
        self.frame.direct(y0, y1)
    }
    fn as_frame(&self) -> Option<&Frame> {
        Some(self.frame)
    }
    fn coarse_shown(&self) {
        self.told.fetch_add(1, Ordering::SeqCst);
        let st = self.store.status();
        let done = (0..st.bands()).filter(|&b| st.band_done(b)).count();
        if let Some(look) = st.coarse() {
            self.looks.lock().unwrap().push((look, done));
        }
    }
}

/// The store's load of `name` through `Watch`: the pixels, the looks seen.
fn load(name: &str) -> (Store, Vec<u8>, Vec<(Arc<Coarse>, usize)>, usize) {
    let store = Store::open(&fixtures().join(name), PLENTY).unwrap_or_else(|e| panic!("{name}: {e}"));
    let h = store.header().clone();
    let frame = Frame::new(h.width, h.height).unwrap();
    let w = Watch { frame: &frame, store: &store, looks: Mutex::new(Vec::new()), told: AtomicUsize::new(0) };
    store.load(&w).unwrap_or_else(|e| panic!("{name}: {e}"));
    let told = w.told.load(Ordering::SeqCst);
    let looks = w.looks.into_inner().unwrap();
    let px = frame.ready_rows(store.status(), 0, h.height).expect("every row in").to_vec();
    (store, px, looks, told)
}

/// The mean of each 8 x 8 block (the last ones cut short) of a `w` x `h` RGB picture.
fn shrunk(px: &[u8], w: u32, h: u32) -> Vec<u8> {
    let (ew, eh) = (w.div_ceil(8), h.div_ceil(8));
    let mut out = vec![0u8; (ew * eh * 3) as usize];
    for by in 0..eh {
        for bx in 0..ew {
            for c in 0..3 {
                let (mut sum, mut n) = (0u32, 0u32);
                for y in by * 8..(by * 8 + 8).min(h) {
                    for x in bx * 8..(bx * 8 + 8).min(w) {
                        sum += px[((y * w + x) * 3 + c) as usize] as u32;
                        n += 1;
                    }
                }
                out[((by * ew + bx) * 3 + c) as usize] = ((sum + n / 2) / n) as u8;
            }
        }
    }
    out
}

fn mean_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / a.len() as f64
}

#[test]
fn a_progressive_file_shows_its_dc_look_first() {
    // (The "even" fixtures' colour changes within a chroma block, on purpose:
    // their look keeps the shapes, not the block means; only the photo's is
    // held to them.)
    for name in ["jpeg_progressive.jpg", "jpeg_progressive_422_even.jpg", "jpeg_progressive_420_even.jpg"] {
        let (store, px, looks, told) = load(name);
        let h = store.header();
        let (w, hh) = (h.width, h.height);
        assert_eq!((told, looks.len()), (1, 1), "{name}: one look, told once");
        let (look, done) = &looks[0];
        assert_eq!(*done, 0, "{name}: the look comes before any band");
        assert_eq!((look.width, look.height), (w.div_ceil(Coarse::SCALE), hh.div_ceil(Coarse::SCALE)), "{name}");
        assert_eq!(look.rgb.len(), (look.width * look.height * 3) as usize);
        assert!(store.status().coarse().is_none(), "{name}: the look goes with the load");
        // The pixels are the decode's without a look.
        let data = read(name);
        let never = AtomicI32::new(0);
        let mut plain = vec![0u8; (w * hh * 3) as usize];
        assert!(decode_progressive(&data, w, hh, &mut plain, &never, 8).unwrap(), "{name}");
        assert!(px == plain, "{name}: the picture changed with the look");
        // The look is the picture, coarsely: near the 8 x 8 block means.
        let d = mean_diff(&look.rgb, &shrunk(&px, w, hh));
        println!("{name}: {w} x {hh}, look {} x {}, mean difference from the block means {d:.2}", look.width, look.height);
        if name == "jpeg_progressive.jpg" {
            assert!(d < 4.0, "{name}: the look is {d:.2} levels from the block means");
        }
        // Its brightness is the picture's wherever the colour is (luma is not subsampled).
        let luma = |p: &[u8]| -> Vec<u8> {
            p.chunks_exact(3).map(|c| ((299 * c[0] as u32 + 587 * c[1] as u32 + 114 * c[2] as u32 + 500) / 1000) as u8).collect()
        };
        let dl = mean_diff(&luma(&look.rgb), &luma(&shrunk(&px, w, hh)));
        assert!(dl < 12.0, "{name}: the look's brightness is {dl:.2} levels from the block means'");
        // The DC scan alone gives it: the file cut after its first scan.
        let first = dfv_engine::jpeg::segments::read_header(&data).unwrap().scan;
        let next_sos = (first..data.len() - 1)
            .find(|&i| data[i] == 0xFF && !matches!(data[i + 1], 0x00 | 0xD0..=0xD7 | 0xFF))
            .expect("a marker after the first scan");
        let mut cut = data[..next_sos].to_vec();
        cut.extend_from_slice(&[0xFF, 0xD9]);
        let seen: Mutex<Option<Coarse>> = Mutex::new(None);
        let mut out = vec![0u8; (w * hh * 3) as usize];
        let _ = decode_progressive_looking(&cut, w, hh, &mut out, &never, 1, &|c| *seen.lock().unwrap() = Some(c));
        assert_eq!(seen.into_inner().unwrap().as_ref(), Some(&**look), "{name}: the look from the DC scan alone");
    }
}

#[test]
fn no_look_for_a_baseline_file_or_when_cancelled() {
    for name in ["jpeg_420.jpg", "dfv_420.jpg", "jpeg_grey.jpg"] {
        let (_, _, looks, told) = load(name);
        assert_eq!((told, looks.len()), (0, 0), "{name}");
    }
    let data = read("jpeg_progressive.jpg");
    let f = dfv_engine::jpeg::segments::read_header(&data).unwrap().frame.unwrap();
    let mut out = vec![0u8; (f.width * f.height * 3) as usize];
    let cancel = AtomicI32::new(1);
    let seen = AtomicUsize::new(0);
    let r = decode_progressive_looking(&data, f.width, f.height, &mut out, &cancel, 8, &|_| {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    assert!(r.is_err() && seen.load(Ordering::SeqCst) == 0, "a cancelled load shows no look");
}
