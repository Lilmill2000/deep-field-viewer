//! A cancel leaves nothing behind (PHASE2_DESIGN §8.4, `export_cancel`; the
//! port of the cancel part of `tests/test_save_encoders.py`, which the
//! command line, having no progress bar, can't reach):
//! - set before the start: for every writer here, through `export` (with
//!   and without following the load), no file, no `.part`, and an old
//!   target as it was;
//! - set during JPEG's counting, during JPEG's encoding of the strips,
//!   during the TIFF strips, the PNG write and JPEG XL's: the writer says
//!   Cancelled, and no `.part` stays. Where the stop came is checked, not
//!   assumed: the counting's time is None only when it was stopped, and a
//!   writer that is stopped part-way answers Cancelled instead of a size;
//! - the same, end to end through `export`, with an old target in place:
//!   Cancelled, no `.part`, the old bytes intact.
//!
//! A watcher thread sets the flag when the `.part` shows the phase has
//! begun (made: the JPEG count begins; past 1 MiB: strips are being
//! written). A run where the writer finished first is tried again with the
//! same picture (at most `TRIES` times); every run, finished or not, must
//! leave nothing but what it reported.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, avif, formats, jpeg, jxl, png, tiff, webp, Refusal, Request};
use dfv_engine::meta::Meta;
use dfv_engine::{Budget, Frame, Store};

/// 31 JPEG strips of 112 rows at this width: every strip is counted (32 or
/// more would be sampled, every 8th), so the counting takes a while.
const W: u32 = 6000;
const H: u32 = 3400;
/// Few threads, so that each phase lasts long enough to be caught.
const THREADS: usize = 2;
const TRIES: usize = 6;
const MIB: u64 = 1 << 20;

/// Noise: big files, slow to compress, so each phase lasts.
fn pixels() -> &'static [u8] {
    static PX: OnceLock<Vec<u8>> = OnceLock::new();
    PX.get_or_init(|| {
        let mut v = vec![0u8; W as usize * H as usize * 3];
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for b in v.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x >> 24) as u8;
        }
        v
    })
}

fn view() -> View<'static> {
    View { data: pixels(), stride: W as usize * 3, w: W, h: H }
}

fn scratch(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dfv-export-cancel-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// The `.part` in `d`, whatever its name.
fn part_in(d: &Path) -> Option<PathBuf> {
    fs::read_dir(d).unwrap().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "part"))
}

/// When to stop: once the `.part` is there (`None`), or past this many bytes.
type When = Option<u64>;

/// Run `work` while a watcher sets `cancel` as soon as the `.part` in `d` shows `when`.
/// Returns what `work` gave, and the `.part`'s size when the flag was set
/// (None: the work ended first).
fn with_watcher<T>(d: &Path, when: When, cancel: &AtomicI32, work: impl FnOnce() -> T) -> (T, Option<u64>) {
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let watcher = s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if let Some(m) = part_in(d).and_then(|part| fs::metadata(part).ok()) {
                    if when.is_none_or(|at| m.len() >= at) {
                        cancel.store(1, Ordering::Release);
                        return Some(m.len());
                    }
                }
                std::hint::spin_loop();
            }
            None
        });
        let r = work();
        done.store(true, Ordering::Release);
        (r, watcher.join().unwrap())
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    JpegCounting,
    JpegEncoding,
    TiffStrips,
    PngWrite,
    JxlWrite,
    WebpWrite,
    AvifWrite,
}

/// One writer run with a watcher: whether the stop came in `phase` (false:
/// the writer finished first, so try again). Panics on anything else.
fn writer_once(phase: Phase, d: &Path) -> bool {
    let part = d.join(format!("{phase:?}.part"));
    let cancel = AtomicI32::new(0);
    let v = view();
    let mut times = jpeg::Times::default();
    let when = match phase {
        Phase::JpegCounting => None,
        // (Its bytes come at the end, all at once.)
        Phase::AvifWrite => None,
        // (BufWriter's 1 MiB: the file grows only once strips are written.)
        _ => Some(MIB),
    };
    let (r, seen) = with_watcher(d, when, &cancel, || match phase {
        Phase::JpegCounting | Phase::JpegEncoding => {
            jpeg::write_timed(&part, &v, 95, (1, 1), None, 300.0, THREADS, &cancel, &mut times)
        }
        Phase::TiffStrips => tiff::write(&part, &v, None, 300.0, THREADS, formats::TIFF_CLASSIC_MAX, &cancel),
        Phase::PngWrite => png::write(&part, &v, None, 300.0, THREADS, &cancel),
        Phase::WebpWrite => webp::write(&part, &v, webp::Settings::new(90, false), webp::Tags { icc: None, ppi: 300.0, meta: &Meta::NONE }, THREADS, &cancel).map(|()| fs::metadata(&part).unwrap().len()),
        Phase::AvifWrite => avif::write(&part, &v, avif::Settings::new(90, false), webp::Tags { icc: None, ppi: 300.0, meta: &Meta::NONE }, THREADS, &cancel).map(|()| fs::metadata(&part).unwrap().len()),
        Phase::JxlWrite => jxl::write(&part, &v, jxl::Settings::new(90, false), THREADS, 64 << 30, &cancel).map(|()| fs::metadata(&part).unwrap().len()),
    });
    match r {
        Ok(bytes) => {
            // Finished before the watcher acted: a whole file, as reported.
            assert_eq!(fs::metadata(&part).unwrap().len(), bytes, "{phase:?}");
            fs::remove_file(&part).unwrap();
            assert!(names(d).is_empty(), "{phase:?}: {:?}", names(d));
            false
        }
        Err(Refusal::Cancelled) => {
            assert!(seen.is_some(), "{phase:?}: cancelled with no flag set");
            assert!(names(d).is_empty(), "{phase:?}: left {:?}", names(d));
            match phase {
                // Stopped while counting: no tables were made.
                Phase::JpegCounting => times.count_ms.is_none(),
                // Counted, and stopped with strips written.
                Phase::JpegEncoding => {
                    assert!(times.count_ms.is_some(), "the counting ended before strips were written");
                    seen.unwrap() >= MIB
                }
                Phase::TiffStrips | Phase::PngWrite | Phase::JxlWrite | Phase::WebpWrite => seen.unwrap() >= MIB,
                Phase::AvifWrite => true,
            }
        }
        Err(other) => panic!("{phase:?}: {other:?}"),
    }
}

fn writer_phase(phase: Phase) {
    let d = scratch(&format!("{phase:?}"));
    let caught = (0..TRIES).any(|_| writer_once(phase, &d));
    assert!(caught, "{phase:?}: in {TRIES} tries the writer always finished before the cancel");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn cancelled_during_the_jpeg_counting() {
    writer_phase(Phase::JpegCounting);
}

#[test]
fn cancelled_during_the_jpeg_strips() {
    writer_phase(Phase::JpegEncoding);
}

#[test]
fn cancelled_during_the_tiff_strips() {
    writer_phase(Phase::TiffStrips);
}

#[test]
fn cancelled_during_the_png_write() {
    writer_phase(Phase::PngWrite);
}

#[test]
fn cancelled_during_the_jpeg_xl_write() {
    writer_phase(Phase::JxlWrite);
}

#[test]
fn cancelled_during_the_webp_write() {
    writer_phase(Phase::WebpWrite);
}

#[test]
fn cancelled_during_the_avif_write() {
    writer_phase(Phase::AvifWrite);
}

// -- end to end, through export ---------------------------------------------------

/// The noise as a PNG to open (written once).
fn source() -> &'static Path {
    static SRC: OnceLock<PathBuf> = OnceLock::new();
    SRC.get_or_init(|| {
        let d = scratch("source");
        let p = d.join("noise.png");
        png::write(&p, &view(), None, 300.0, 8, &AtomicI32::new(0)).unwrap();
        p
    })
}

/// The tests that open `source()`. The last of them to finish removes it,
/// so a run leaves no 60 MB PNG in the temp folder.
static SOURCE_USERS: AtomicUsize = AtomicUsize::new(2);

fn done_with_source() {
    if SOURCE_USERS.fetch_sub(1, Ordering::AcqRel) == 1 {
        if let Some(d) = source().parent() {
            let _ = fs::remove_dir_all(d);
        }
    }
}

fn request(key: &str, overlap: bool) -> Request {
    Request { threads: THREADS, overlap, ..Request::new(formats::save(key).unwrap()) }
}

/// `dfv_app convert`'s way: open, load on a thread, export.
fn convert(req: &Request, out: &Path, cancel: &AtomicI32) -> Result<export::Saved, Refusal> {
    let store = Arc::new(Store::open(source(), Budget::now()).unwrap());
    let h = store.header().clone();
    assert_eq!((h.width, h.height), (W, H));
    let frame = Arc::new(Frame::new(h.width, h.height).unwrap());
    let loading = Arc::clone(&store).start(Arc::clone(&frame));
    let r = export::export(&store, &frame, req, out, cancel);
    loading.join().unwrap();
    r
}

const OLD: &[u8] = b"the old file, which a cancel must leave as it was";

fn ext(key: &str) -> &'static str {
    formats::save(key).unwrap().ext
}

#[test]
fn cancelled_before_the_start() {
    let d = scratch("before");
    for key in ["jpeg", "png", "tiff", "jxl", "webp", "avif"] {
        for overlap in [false, true] {
            // A new file, and one over an old file.
            for old in [false, true] {
                let out = d.join(format!("out-{overlap}-{old}{}", ext(key)));
                if old {
                    fs::write(&out, OLD).unwrap();
                }
                let stop = AtomicI32::new(1);
                let r = convert(&request(key, overlap), &out, &stop);
                assert!(matches!(r, Err(Refusal::Cancelled)), "{key} overlap {overlap}: {r:?}");
                if old {
                    assert_eq!(fs::read(&out).unwrap(), OLD, "{key}: the old file changed");
                    fs::remove_file(&out).unwrap();
                }
                assert!(names(&d).is_empty(), "{key} overlap {overlap}: {:?}", names(&d));
            }
        }
    }
    let _ = fs::remove_dir_all(&d);
    done_with_source();
}

#[test]
fn cancelled_part_way_through_export() {
    let d = scratch("export");
    // The picture held whole (no following): count, then strips; the TIFF
    // strips; the PNG and JPEG XL writes. Then those that follow the load.
    let cases: [(&str, bool, When); 12] = [
        ("jpeg", false, None),
        ("jpeg", false, Some(MIB)),
        ("tiff", false, Some(MIB)),
        ("png", false, Some(MIB)),
        ("jpeg", true, Some(MIB)),
        ("tiff", true, Some(MIB)),
        ("jxl", false, Some(MIB)),
        ("jxl", true, Some(MIB)),
        ("webp", false, Some(MIB)),
        ("webp", true, Some(MIB)),
        ("avif", false, None),
        ("avif", true, None),
    ];
    for (key, overlap, when) in cases {
        let out = d.join(format!("out{}", ext(key)));
        let mut caught = false;
        for _ in 0..TRIES {
            fs::write(&out, OLD).unwrap();
            let cancel = AtomicI32::new(0);
            let (r, seen) = with_watcher(&d, when, &cancel, || convert(&request(key, overlap), &out, &cancel));
            match r {
                Err(Refusal::Cancelled) => {
                    assert!(seen.is_some(), "{key}: cancelled with no flag set");
                    assert_eq!(part_in(&d), None, "{key}: the .part stayed");
                    assert_eq!(fs::read(&out).unwrap(), OLD, "{key} {overlap} {when:?}: the old file changed");
                    // Past 1 MiB: stopped with strips written. Just made:
                    // the target's own check makes and removes it too, so
                    // the stop may come before the count.
                    caught = when.is_none() || seen.unwrap() >= MIB;
                }
                Ok(saved) => {
                    // The watcher came too late (at most after the last
                    // look at the flag): a whole file in place.
                    assert_eq!(fs::metadata(&out).unwrap().len(), saved.bytes);
                    assert_eq!(part_in(&d), None);
                }
                Err(other) => panic!("{key}: {other:?}"),
            }
            fs::remove_file(&out).unwrap();
            assert!(names(&d).is_empty(), "{key}: {:?}", names(&d));
            if caught {
                break;
            }
        }
        assert!(caught, "{key} overlap {overlap} {when:?}: never caught part-way in {TRIES} tries");
    }
    let _ = fs::remove_dir_all(&d);
    done_with_source();
}
