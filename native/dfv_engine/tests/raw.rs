//! P6-F10: camera RAW developed by flashraw (`dfv_engine::raw`).
//!
//! Two kinds of files. Small DNGs built here (uncompressed Bayer samples of
//! a picture whose corners differ) run everywhere: turned, cut short, with
//! samples that are not square. The camera files of dfv-bench-data (22 CC0
//! files of 11 makers in `raw`, and the corpus' photo.CR2) run where they
//! are: size, turn, 16 bits, cut and damaged data, highlights.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::time::{Duration, Instant};

use dfv_engine::{raw, Budget, ErrorKind, How, Kind, Outcome, Store};

#[path = "common/raws.rs"]
mod raws;
#[path = "common/tries.rs"]
mod tries;
use raws::{dng, sample};

const PLENTY: Budget = Budget { ram: 16 << 30, workers: 4 };

/// A picture as the tests look at it: rows packed, RGB8.
struct Shown {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    outcome: Outcome,
}

fn load(store: &Store) -> Shown {
    let frame = store.frame().unwrap();
    let outcome = store.load(&frame).unwrap_or_else(|e| panic!("{:?}: {e:?}", store.header().path));
    let (width, height) = (frame.width(), frame.height());
    // SAFETY: the load has ended; nothing writes the frame.
    let rgb = unsafe { frame.rows_at(0, height) }.to_vec();
    Shown { width, height, rgb, outcome }
}

fn show(path: &Path) -> Shown {
    load(&Store::open(path, PLENTY).unwrap_or_else(|e| panic!("{path:?}: {e:?}")))
}

impl Shown {
    /// The mean of (r, g, b) in cell (x, y) of an n x n grid.
    fn cell(&self, n: usize, x: usize, y: usize) -> [f64; 3] {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut sum = [0f64; 3];
        let mut count = 0f64;
        for row in (y * h / n..(y + 1) * h / n).step_by((h / n / 8).max(1)) {
            for col in (x * w / n..(x + 1) * w / n).step_by((w / n / 8).max(1)) {
                let at = (row * w + col) * 3;
                (0..3).for_each(|c| sum[c] += self.rgb[at + c] as f64);
                count += 1.0;
            }
        }
        sum.map(|s| s / count)
    }

    /// How alike two pictures of one shape are, as the correlation of their
    /// brightness over a 24 x 24 grid; `half`: the other turned by 180 degrees.
    fn like(&self, other: &Shown, half: bool) -> f64 {
        const N: usize = 24;
        let grid = |s: &Shown, turned: bool| -> Vec<f64> {
            (0..N * N)
                .map(|i| if turned { N * N - 1 - i } else { i })
                .map(|i| s.cell(N, i % N, i / N).iter().sum::<f64>())
                .collect()
        };
        let (a, b) = (grid(self, false), grid(other, half));
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let (ma, mb) = (mean(&a), mean(&b));
        let dot = |f: &dyn Fn(usize) -> f64| (0..N * N).map(f).sum::<f64>();
        dot(&|i| (a[i] - ma) * (b[i] - mb)) / (dot(&|i| (a[i] - ma).powi(2)) * dot(&|i| (b[i] - mb).powi(2))).sqrt()
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv_raw_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// `show` for a file of these bytes that isn't kept (a camera's is large).
fn show_once(name: &str, bytes: &[u8]) -> Shown {
    let path = written(name, bytes);
    let shown = show(&path);
    fs::remove_file(&path).unwrap();
    shown
}

fn written(name: &str, bytes: &[u8]) -> PathBuf {
    let path = scratch(name);
    fs::write(&path, bytes).unwrap();
    path
}

// ---------------------------------------------------------------------------
// Small DNGs
// ---------------------------------------------------------------------------

/// Which of (r, g, b) leads in the quarters: top left, top right, bottom
/// left, bottom right ('w': none).
fn quarters(s: &Shown) -> String {
    [(0, 0), (1, 0), (0, 1), (1, 1)]
        .iter()
        .map(|&(x, y)| {
            // (The quarter's middle: a cell of a 6 x 6 grid.)
            let c = s.cell(6, 1 + 3 * x, 1 + 3 * y);
            let max = c.iter().cloned().fold(0.0, f64::max);
            assert!(max > 60.0, "dark: {c:?}");
            if c.iter().all(|v| max - v < 6.0) {
                'w'
            } else {
                assert_eq!(c.iter().filter(|&&v| max - v < 40.0).count(), 1, "{c:?}");
                "rgb".as_bytes()[c.iter().position(|&v| v == max).unwrap()] as char
            }
        })
        .collect()
}

#[test]
fn a_dng_comes_upright_in_8_and_16_bits() {
    for (orientation, want) in [(1, "rgbw"), (2, "grwb"), (3, "wbgr"), (4, "bwrg"), (5, "rbgw"), (6, "brwg"), (7, "wgbr"), (8, "gwrb")] {
        let path = written(&format!("turn{orientation}.dng"), &dng(300, 200, orientation, false));
        let store = Store::open(&path, PLENTY).unwrap();
        let size = if orientation >= 5 { (200, 300) } else { (300, 200) };
        let h = store.header();
        assert_eq!((h.kind, h.width, h.height, h.turn, h.how.as_str()), (Kind::Raw, size.0, size.1, 1, raw::HOW), "{orientation}");
        let shown = load(&store);
        assert_eq!((shown.outcome.how.as_str(), &shown.outcome.warning), (raw::HOW, &None));
        assert_eq!(quarters(&shown), want, "{orientation}");
        let deep = raw::develop16(&path, PLENTY, &AtomicI32::new(0)).unwrap();
        assert_eq!((deep.width, deep.height), size);
        assert!(deep.samples.iter().zip(&shown.rgb).all(|(&d, &s)| (d as f64 / 257.0 - s as f64).abs() <= 1.0), "{orientation}");
    }
}

/// Samples that lie askew: the size is known once developed.
#[test]
fn a_dng_of_a_staggered_sensor_is_stretched() {
    let shown = show(&written("askew.dng", &dng(300, 100, 6, true)));
    assert_eq!(quarters(&shown), "brwg");
    let shape = shown.height as f64 / shown.width as f64;
    assert!((shape - 1.5).abs() < 0.03 && shown.outcome.how == raw::HOW, "{} x {}", shown.width, shown.height);
}

/// Cut short, with no preview: what is there is shown, and said to be a part.
#[test]
fn a_cut_dng_without_a_preview_shows_what_it_has() {
    let whole = dng(300, 200, 1, false);
    let shown = show(&written("cut.dng", &whole[..whole.len() - 300 * 80 * 2]));
    assert_eq!((shown.width, shown.height), (300, 200));
    assert!(shown.outcome.warning.as_deref().is_some_and(|w| w.starts_with("This file is incomplete")), "{:?}", shown.outcome.warning);
    assert!(shown.cell(6, 1, 1)[0] > 60.0 && shown.cell(6, 1, 5).iter().all(|&v| v < 3.0));
}

#[test]
fn too_little_memory_is_a_refusal() {
    let path = written("memory.dng", &dng(300, 200, 1, false));
    let e = Store::open(&path, Budget { ram: 9 << 20, workers: 4 }).err().expect("opened in 9 MB");
    assert_eq!((e.kind, e.final_), (ErrorKind::TooBig, true), "{e:?}");
    assert!(e.reason.contains("300 x 200 px"), "{e:?}");
}

#[test]
fn a_cancelled_load_ends_as_cancelled() {
    let store = Store::open(&written("cancel.dng", &dng(300, 200, 1, false)), PLENTY).unwrap();
    store.status().cancel();
    let e = store.load(&store.frame().unwrap()).expect_err("loaded");
    assert_eq!(e.kind, ErrorKind::Cancelled);
}

#[test]
fn junk_under_a_raw_name_is_refused_in_words() {
    let mut junk = dng(300, 200, 1, false);
    junk.truncate(200);
    for (name, bytes) in [("junk.cr2", junk), ("short.nef", b"II*\0".to_vec()), ("box.cr3", b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom".to_vec())] {
        let e = Store::open(&written(name, &bytes), PLENTY).err().unwrap_or_else(|| panic!("{name} opened"));
        assert_eq!(e.kind, ErrorKind::Unreadable, "{name}: {e:?}");
    }
}

// ---------------------------------------------------------------------------
// The cameras' files
// ---------------------------------------------------------------------------

/// (file, size upright)
const SAMPLES: [(&str, u32, u32); 22] = [
    ("apple_iphone_12_pro.dng", 3024, 4032),
    ("canon_eos_2000d.cr2", 6000, 4000),
    ("canon_eos_4000d.cr2", 5184, 3456),
    ("canon_eos_5d_mark_iii.cr2", 5760, 3840),
    ("canon_eos_5d_mark_iii_mraw.cr2", 3960, 2640),
    ("canon_eos_5d_mark_iii_sraw.cr2", 2880, 1920),
    ("canon_eos_700d.cr2", 5184, 3456),
    ("canon_eos_7d_mark_ii.cr2", 5472, 3648),
    ("canon_eos_7d_mark_ii_sraw.cr2", 2736, 1824),
    ("canon_eos_m.cr2", 5184, 3456),
    ("canon_eos_m3.cr2", 6000, 4000),
    ("canon_eos_r5_mark_ii.cr3", 8192, 5464),
    ("canon_eos_r6_mark_iii.cr3", 6960, 4640),
    ("fujifilm_x_t4.raf", 6240, 4160),
    ("google_pixel_7_pro.dng", 3866, 2908),
    ("nikon_z_6.nef", 6048, 4024),
    ("nikon_z_8.nef", 8256, 5504),
    ("om_system_om_1.orf", 5184, 3888),
    ("panasonic_dc_s5m2.rw2", 6000, 4000),
    ("pentax_k_1_mark_ii.pef", 4800, 3200),
    ("sony_ilce_7m3.arw", 6000, 4000),
    ("sony_ilce_7m4.arw", 7008, 4672),
];

/// Every camera's file, from flashraw, in the camera's size, without a word;
/// and like the camera's own preview, which `How::camera_preview` gives:
/// both upright. (The Pixel's file is stored upside down, the iPhone's lies
/// on its side; only the second's preview says so itself.)
#[test]
fn every_sample_opens_in_the_cameras_size_and_upright() {
    let t6 = ("photo.CR2", 5184, 3456);
    for (name, w, h) in SAMPLES.into_iter().chain([t6]) {
        let Some(path) = sample(name) else { continue };
        let store = Store::open(&path, PLENTY).unwrap();
        assert_eq!((store.header().width, store.header().height), (w, h), "{name}");
        let shown = load(&store);
        assert_eq!((shown.outcome.how.as_str(), &shown.outcome.warning), (raw::HOW, &None), "{name}");
        let how = How { camera_preview: true, ..How::default() };
        let preview = load(&Store::open_how(&path, PLENTY, how).unwrap());
        if preview.outcome.how == raw::HOW || preview.width.max(preview.height) < 1000 {
            continue; // (no TIFF inside: the sensor data again; or a thumbnail with bars)
        }
        assert_eq!(preview.width > preview.height, w > h, "{name}");
        let (same, half) = (shown.like(&preview, false), shown.like(&preview, true));
        assert!(same > 0.9 && same > half + 0.1, "{name}: like the preview {same:.3}, turned by half {half:.3}");
    }
}

/// 16 bits: the same picture, turned the same way.
#[test]
fn sixteen_bits_are_the_same_picture() {
    for name in ["apple_iphone_12_pro.dng", "canon_eos_5d_mark_iii_sraw.cr2", "google_pixel_7_pro.dng"] {
        let Some(path) = sample(name) else { continue };
        let shown = show(&path);
        let deep = raw::develop16(&path, PLENTY, &AtomicI32::new(0)).unwrap();
        assert_eq!((deep.width, deep.height, &deep.warning), (shown.width, shown.height, &None), "{name}");
        let worst = deep.samples.iter().zip(&shown.rgb).map(|(&d, &s)| (d as f64 / 257.0 - s as f64).abs()).fold(0.0, f64::max);
        assert!(worst <= 1.5, "{name}: {worst}");
    }
}

/// Blown parts are neutral, also a stop darker, where the published crate's
/// white level (16383) left the M3's 21 and the sRAW's 11 levels apart.
#[test]
fn blown_highlights_have_no_tint() {
    for name in ["photo.CR2", "canon_eos_m3.cr2", "canon_eos_5d_mark_iii_sraw.cr2", "canon_eos_5d_mark_iii_mraw.cr2"] {
        let Some(path) = sample(name) else { continue };
        let shown = show(&path);
        let blown = shown.rgb.chunks_exact(3).filter(|p| p.iter().all(|&v| v >= 254)).count();
        assert!(blown > 100, "{name}: only {blown} blown pixels");
        // A blown area is blown in all three: its inside, two pixels in, has no colour.
        let w = shown.width as usize;
        let at = |i: usize| &shown.rgb[i * 3..i * 3 + 3];
        let inside = (2 * w + 2..(shown.height as usize - 2) * w - 2)
            .filter(|&i| [i - 2, i + 2, i - 2 * w, i + 2 * w].iter().all(|&j| at(j).iter().all(|&v| v >= 254)));
        let worst = inside.map(|i| at(i).iter().max().unwrap() - at(i).iter().min().unwrap()).max();
        assert!(worst.is_none_or(|d| d <= 12), "{name}: {worst:?}");
    }
}

/// With less and less memory: the whole development, the same some rows at a time, and then
/// the camera's preview, which says why it is one (P6-F20b).
#[test]
fn a_file_too_big_for_the_memory_comes_by_rows_or_as_its_preview() {
    for name in ["photo.CR2", "google_pixel_7_pro.dng"] {
        let Some(path) = sample(name) else { continue };
        let whole = show(&path);
        let (mut same, mut reduced, mut previews) = (0, 0, 0);
        for mb in [30, 60, 90, 130, 180, 250, 350, 500, 700, 1000] {
            let budget = Budget { ram: mb << 20, workers: 2 };
            let store = Store::open_held(&path, budget).unwrap_or_else(|e| panic!("{name} in {mb} MB: {e:?}"));
            if store.header().how != raw::HOW {
                assert_eq!(store.header().note.as_deref(), Some(dfv_engine::messages::RAW_TOO_BIG), "{name} in {mb} MB");
                assert!(store.header().how.starts_with("the camera's preview, "), "{name}: {}", store.header().how);
                previews += 1;
                continue;
            }
            let mut frame = store.frame().unwrap();
            let outcome = store.load(&frame).unwrap_or_else(|e| panic!("{name} in {mb} MB: {e:?}"));
            assert_eq!(outcome.warning, None, "{name} in {mb} MB");
            if store.header().top == 0 {
                assert!(frame.rows() == whole.rgb, "{name} in {mb} MB: other pixels");
                same += 1;
            } else {
                reduced += 1;
            }
        }
        println!("{name}: whole {same}, reduced {reduced}, previews {previews}");
        assert!(same > 1 && previews > 1, "{name}: {same} {reduced} {previews}");
    }
}

/// Cut short, and damaged half-way: the camera's own preview, marked.
#[test]
fn a_cut_or_damaged_file_shows_the_cameras_preview() {
    for (name, w, h) in [
        ("photo.CR2", 5184, 3456),
        ("canon_eos_r6_mark_iii.cr3", 6960, 4640),
        ("fujifilm_x_t4.raf", 4416, 2944),
        ("om_system_om_1.orf", 3200, 2400),
        ("panasonic_dc_s5m2.rw2", 6000, 4000),
        ("sony_ilce_7m3.arw", 1616, 1080),
        ("google_pixel_7_pro.dng", 1280, 964),
    ] {
        let Some(path) = sample(name) else { continue };
        let bytes = fs::read(&path).unwrap();
        let shown = show_once(&format!("cut_{name}"), &bytes[..bytes.len() * 9 / 10]);
        assert_eq!((shown.width, shown.height), (w, h), "{name}");
        let warning = shown.outcome.warning.unwrap_or_default();
        assert!(warning.contains("incomplete") && warning.contains("the camera's own preview"), "{name}: {warning:?}");
        assert!(shown.outcome.how.starts_with("the camera's preview, "), "{name}: {}", shown.outcome.how);
    }
    if let Some(path) = sample("photo.CR2") {
        let mut bytes = fs::read(&path).unwrap();
        let at = bytes.len() * 6 / 10;
        bytes[at..at + 200].fill(0x55);
        let shown = show_once("damaged.cr2", &bytes);
        assert_eq!((shown.width, shown.height), (5184, 3456));
        let warning = shown.outcome.warning.unwrap_or_default();
        assert!(warning.contains("can't be read") && warning.contains("the camera's own preview"), "{warning:?}");
        assert!(shown.outcome.how.starts_with("the camera's preview, "), "{}", shown.outcome.how);
    }
}

/// A cancel in the middle of a development ends it within a moment.
#[test]
fn a_cancel_stops_a_big_file() {
    let Some(path) = sample("nikon_z_8.nef") else { return };
    tries::tried("a cancel after 60 ms", 2, || {
        let store = Store::open(&path, Budget { workers: 2, ..PLENTY }).unwrap();
        let frame = store.frame().unwrap();
        let (got, told, ended) = std::thread::scope(|s| {
            let load = s.spawn(|| (store.load(&frame), Instant::now()));
            std::thread::sleep(Duration::from_millis(60));
            let told = Instant::now();
            store.status().cancel();
            let (got, ended) = load.join().unwrap();
            (got, told, ended)
        });
        let Err(e) = got else { return Err("loaded all the same".into()) };
        assert_eq!(e.kind, ErrorKind::Cancelled);
        let took = ended.saturating_duration_since(told);
        if took < Duration::from_millis(1000) { Ok(()) } else { Err(format!("{took:?}")) }
    });
}
