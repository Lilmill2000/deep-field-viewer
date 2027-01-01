//! T16: the two-stage JPEG decoder (design §5.1 "Two-stage decoder",
//! SPEED_PLAN 1.3 step 3), `dfv_engine::jpeg::two_stage`.
//!
//! - Every baseline JPEG fixture Python read without a warning: within 2
//!   levels of Python's pixels (`.rgb`); exactly zune's own decode where no
//!   colour is subsampled (the IDCT and conversion are zune's vendored
//!   libjpeg ones; only the upsampling is new).
//! - Any band height and ring size give the same pixels (the ring is reused
//!   many times over with small bands).
//! - What it leaves to zune: progressive, CMYK, 12-bit, cut and damaged scans.
//! - Through `Store`: the whole-file path uses it, whatever the workers (with
//!   one, on the loading thread: P6-N3a); a cancel stops it.
//! - It tells the rows at the top as they become final, in order, up to the
//!   height (P2-9: an export follows the load by it).
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicI32;

use common::{sha256, Json, Parser};
use dfv_engine::jpeg::segments::read_header;
use dfv_engine::jpeg::two_stage::{decode_into, decode_into_ended, decode_into_marking, decode_on_this_thread, decode_stored, BAND_H, SLOTS};
use dfv_engine::jpeg::whole::{decode_stored as zune_stored, HOW};
use dfv_engine::sink::upright_at;
use dfv_engine::{Budget, ErrorKind, Store};

const PLENTY: Budget = Budget { ram: 64 << 30, workers: 8 };

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

fn read(name: &str) -> Vec<u8> {
    fs::read(fixtures().join(name)).unwrap_or_else(|e| {
        panic!("{name}: {e}: run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py")
    })
}

/// Damaged fixtures libjpeg reads through without a warning (Python's
/// warning is None), where the engine's Huffman check and stage one find
/// the damage (`jpeg.rs`, `damaged_baseline_noise_is_pythons_above_the_damage`).
const DAMAGED_NO_PY_WARNING: [&str; 2] = ["jpeg_noise_420_zeroed.jpg", "jpeg_noise_420_garbage.jpg"];

/// Whether a fixture is damaged: Python warned, or it is one of those.
fn damaged(name: &str, e: &Json) -> bool {
    !e.at("warning").is_null() || DAMAGED_NO_PY_WARNING.contains(&name)
}

fn expect(name: &str) -> Json {
    Parser::parse(&fs::read_to_string(fixtures().join(format!("{name}.expect.json"))).unwrap())
}

/// Every JPEG fixture, with its expectations (the file's digest checked).
fn jpeg_fixtures() -> Vec<(String, Vec<u8>, Json)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(fixtures()).expect("run make.py first") {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if !fixtures().join(format!("{name}.expect.json")).exists() {
            continue;
        }
        let data = read(&name);
        if !data.starts_with(b"\xff\xd8\xff") {
            continue;
        }
        let e = expect(&name);
        assert_eq!(e.at("file_sha256").str(), Some(sha256(&data).as_str()), "{name}: changed since make.py");
        out.push((name, data, e));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The stored picture against Python's upright `.rgb`: the largest difference.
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

fn subsampling(data: &[u8]) -> String {
    let h = read_header(data).unwrap();
    let f = h.frame.as_ref().unwrap();
    match f.sampling[..] {
        _ if f.bands == 1 => "grey".into(),
        [(1, 1), (1, 1), (1, 1)] => "444".into(),
        [(2, 1), (1, 1), (1, 1)] => "422".into(),
        [(2, 2), (1, 1), (1, 1)] => "420".into(),
        [(1, 2), (1, 1), (1, 1)] => "440".into(),
        ref other => format!("{other:?}"),
    }
}

/// The fixtures the two-stage decoder must take: Python read them with no
/// warning and they are baseline, one scan, grey or YCbCr (with or without
/// restart markers: stage one handles them as zune does).
fn clean_baseline() -> Vec<(String, Vec<u8>, Json)> {
    jpeg_fixtures()
        .into_iter()
        .filter(|(name, data, e)| {
            let sof = read_header(data).ok().and_then(|h| h.frame.map(|f| (f.sof, f.bands, f.precision)));
            e.at("error").is_null()
                && !damaged(name, e)
                && matches!(sof, Some((0xC0 | 0xC1, 1 | 3, 8)))
                && !name.starts_with("hdr_adobe_transform0")
                && !name.starts_with("jpeg_scans_") // a scan for each component
        })
        .collect()
}

#[test]
fn within_2_levels_of_python_and_zune_where_nothing_is_subsampled() {
    let mut worst: BTreeMap<String, u8> = BTreeMap::new();
    let mut names = Vec::new();
    for (name, data, e) in &clean_baseline() {
        let (w, h, px) = decode_stored(data, 128, SLOTS)
            .unwrap_or_else(|err| panic!("{name}: {err}"))
            .unwrap_or_else(|| panic!("{name}: left to zune"));
        let turn = e.at("turn").num().unwrap() as u8;
        let d = diff_turned(&px, &read(&format!("{name}.rgb")), turn, w, h);
        let sub = subsampling(data);
        assert!(d <= 2, "{name} ({sub}): {d} levels from Python's pixels");
        let at = worst.entry(sub.clone()).or_insert(0);
        *at = (*at).max(d);
        let (zw, zh, z) = zune_stored(data).unwrap();
        assert_eq!((zw, zh), (w, h), "{name}");
        if sub == "444" || sub == "grey" {
            assert!(px == z, "{name}: not zune's decode");
        }
        names.push(name.clone());
    }
    println!("two-stage, largest difference from Python by subsampling: {worst:?}");
    println!("decoded: {names:?}");
    for must in ["jpeg_444.jpg", "jpeg_422.jpg", "jpeg_420.jpg", "jpeg_grey.jpg", "jpeg_turn6.jpg", "dri_420_r5.jpg", "dfv_big.jpg"] {
        assert!(names.iter().any(|n| n == must), "{must} was not decoded");
    }
    // libjpeg's IDCT, upsampling and conversion: every fixture comes out
    // exactly as Python (libjpeg-turbo through libvips) has it.
    for sub in ["444", "422", "420", "grey"] {
        assert_eq!(worst.get(sub), Some(&0), "{sub}: {worst:?}");
    }
}

/// Stage one's Huffman decoder (check.rs's, extended) gives exactly the
/// coefficients zune-jpeg's own Huffman decode gives, on every fixture both
/// take; and both refuse the damaged ones.
#[test]
fn stage_one_gives_zunes_coefficients() {
    use dfv_engine::jpeg::two_stage::{coefficients, Huffman};
    let mut compared = Vec::new();
    for (name, data, _) in &jpeg_fixtures() {
        let ours = coefficients(data, Huffman::StageOne);
        let zune = coefficients(data, Huffman::Zune);
        match (&ours, &zune) {
            (Some(a), Some(b)) => {
                assert!(a == b, "{name}: coefficients differ");
                compared.push(name.clone());
            }
            (None, None) => {}
            // Stage one is stricter than zune about damage (zune draws on).
            (None, Some(_)) => assert!(damaged(name, &expect(name)), "{name}: refused, but clean"),
            (Some(_), None) => panic!("{name}: zune refused what stage one took"),
        }
    }
    println!("same coefficients: {compared:?}");
    let clean = clean_baseline();
    assert!(clean.iter().all(|(n, _, _)| compared.contains(n)), "a clean baseline fixture was not compared");
}

#[test]
fn any_band_height_and_ring_size_gives_the_same_pixels() {
    for name in ["jpeg_420.jpg", "jpeg_422.jpg", "jpeg_444.jpg", "jpeg_grey.jpg", "dri_420_r33.jpg", "dfv_big.jpg"] {
        let data = read(name);
        let (_, _, want) = decode_stored(&data, BAND_H, SLOTS).unwrap().unwrap();
        let mcu_h = if subsampling(&data) == "420" { 16 } else { 8 };
        for band_h in [mcu_h, 2 * mcu_h, 3 * mcu_h, 128, 4096] {
            for slots in [3, 4, 6, 64] {
                let (_, _, got) = decode_stored(&data, band_h, slots)
                    .unwrap()
                    .unwrap_or_else(|| panic!("{name}: band_h {band_h} slots {slots} left to zune"));
                assert!(got == want, "{name}: band_h {band_h}, {slots} slots");
            }
        }
        // A band that is not a whole number of MCU rows is refused, not mis-cut.
        if mcu_h == 16 {
            assert!(decode_stored(&data, 8, SLOTS).unwrap().is_none(), "{name}");
        }
        assert!(decode_stored(&data, 128, 2).is_err(), "{name}: 2 slots");
    }
}

#[test]
fn what_it_leaves_to_zune() {
    for name in ["jpeg_progressive.jpg", "jpeg_cmyk.jpg", "jpeg_12bit.jpg", "hdr_adobe_transform0_nodri.jpg"] {
        assert!(decode_stored(&read(name), 128, SLOTS).unwrap().is_none(), "{name}");
    }
    // Cut short: the scan's data runs out (zune draws the rest grey).
    for name in ["jpeg_turn1_cut60.jpg", "jpeg_turn6_cut60.jpg", "dri_cut60.jpg"] {
        assert!(decode_stored(&read(name), 128, SLOTS).unwrap().is_none(), "{name}");
    }
    // Garbage in the middle of the scan: a Huffman error or a stray marker.
    let base = read("jpeg_420.jpg");
    let scan = read_header(&base).unwrap().scan;
    let mut bad = base.clone();
    let mid = scan + (base.len() - scan) / 2;
    bad[mid..mid + 6].copy_from_slice(b"\xff\xc4\x00\x04\xff\xff");
    assert!(decode_stored(&bad, 128, SLOTS).unwrap().is_none());
    // An unreadable header: nothing to decode.
    assert!(decode_stored(b"\xff\xd8\xff\xe0 not a jpeg at all", 128, SLOTS).unwrap().is_none());
}

#[test]
fn store_loads_through_it_with_any_number_of_workers() {
    for name in ["jpeg_420.jpg", "jpeg_422.jpg", "jpeg_turn6.jpg"] {
        let data = read(name);
        let (w, h, two) = decode_stored(&data, BAND_H, SLOTS).unwrap().unwrap();
        let (_, _, zune) = zune_stored(&data).unwrap();
        assert!(two != zune, "{name}: the fixture does not tell the decoders apart");
        let turn = expect(name).at("turn").num().unwrap() as u8;
        for workers in [8, 2, 1] {
            let store = Store::open(&fixtures().join(name), Budget { workers, ..PLENTY }).unwrap();
            assert_eq!(store.header().how, HOW, "{name}");
            let (mut frame, outcome) = store.load_frame().unwrap();
            assert_eq!((outcome.how.as_str(), outcome.warning.as_deref()), (HOW, None), "{name}");
            assert_eq!(diff_turned(&two, frame.rows(), turn, w, h), 0, "{name}, {workers} workers");
        }
    }
}

#[test]
fn a_cancel_stops_it() {
    let data = read("dfv_big.jpg");
    let (w, h, _) = zune_stored(&data).unwrap();
    let mut out = vec![0u8; w as usize * h as usize * 3];
    let cancel = AtomicI32::new(1);
    let e = decode_into(&data, w, h, &mut out, &cancel, 128, SLOTS).err().unwrap();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    // The wrong size is not decoded.
    let never = AtomicI32::new(0);
    assert!(!decode_into(&data, w, h + 1, &mut out, &never, 128, SLOTS).unwrap());
}

#[test]
fn rows_done_comes_in_order_up_to_the_height() {
    let data = read("dfv_big.jpg");
    let (w, h, want) = decode_stored(&data, BAND_H, SLOTS).unwrap().expect("two-stage takes dfv_big.jpg");
    for band_h in [16usize, 64, 128] {
        let told = std::sync::Mutex::new(Vec::new());
        let mut out = vec![0u8; w as usize * h as usize * 3];
        let never = AtomicI32::new(0);
        let done = decode_into_marking(&data, w, h, &mut out, &never, band_h, SLOTS, &|upto| {
            told.lock().unwrap().push(upto);
        })
        .unwrap();
        assert!(done);
        assert!(out == want, "band_h {band_h}: other pixels");
        let told = told.into_inner().unwrap();
        assert!(told.len() >= 2, "band_h {band_h}: {told:?}");
        assert!(told.windows(2).all(|p| p[0] < p[1]), "band_h {band_h}: {told:?}");
        assert!(told[..told.len() - 1].iter().all(|&y| y % band_h == 0), "band_h {band_h}: {told:?}");
        assert_eq!(*told.last().unwrap(), h as usize, "band_h {band_h}");
    }
}

/// Both stages on one thread (P6-N3a): the pixels, the verdict's facts and what
/// is refused are those of the two side by side, for every fixture, damaged or not.
#[test]
fn on_one_thread_all_is_the_same() {
    let (mut taken, mut left) = (0, 0);
    for (name, data, _) in jpeg_fixtures() {
        let Some(f) = read_header(&data).ok().and_then(|h| h.frame) else { continue };
        let (w, h) = (f.width, f.height);
        let mut two = vec![0u8; w as usize * h as usize * 3];
        let mut one = two.clone();
        let never = AtomicI32::new(0);
        let want = decode_into_ended(&data, w, h, &mut two, &never, BAND_H, SLOTS, 4, &|_| {}).unwrap();
        let told = std::cell::RefCell::new(vec![0]);
        let got = decode_on_this_thread(&data, w, h, &mut one, &never, &|upto| told.borrow_mut().push(upto)).unwrap();
        assert_eq!(got, want, "{name}");
        if got.is_none() {
            left += 1;
            continue;
        }
        taken += 1;
        assert!(one == two, "{name}: other pixels");
        let told = told.into_inner();
        assert!(told.windows(2).all(|p| p[0] < p[1]) && *told.last().unwrap() == h as usize, "{name}: {told:?}");
        let e = decode_on_this_thread(&data, w, h, &mut one, &AtomicI32::new(1), &|_| {}).err().unwrap();
        assert_eq!(e.kind, ErrorKind::Cancelled);
    }
    assert!(taken > 20 && left > 10, "{taken} taken, {left} left");
}

/// Timing only (not a check): stage one alone, zune's whole decode and the
/// two stages on `DFV_T16_FILE` (a corpus JPEG), median of 15. Run alone:
/// `cargo test --release --test two_stage -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn time_the_stages() {
    use std::time::Instant;
    let Ok(path) = std::env::var("DFV_T16_FILE") else {
        println!("set DFV_T16_FILE to a JPEG to time");
        return;
    };
    let data = fs::read(&path).unwrap();
    let median = |f: &mut dyn FnMut()| {
        f();
        let mut t: Vec<f64> = (0..15)
            .map(|_| {
                let t0 = Instant::now();
                f();
                t0.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        t[t.len() / 2]
    };
    use dfv_engine::jpeg::two_stage::{stage_one_alone, Huffman};
    let one = median(&mut || assert!(stage_one_alone(&data, Huffman::StageOne)));
    let one_zune = median(&mut || assert!(stage_one_alone(&data, Huffman::Zune)));
    let zune = median(&mut || {
        zune_stored(&data).unwrap();
    });
    let two = median(&mut || {
        decode_stored(&data, BAND_H, SLOTS).unwrap().unwrap();
    });
    println!("{path}: stage one alone {one:.1} ms (with zune's Huffman decoder {one_zune:.1} ms)");
    println!("{path}: zune whole {zune:.1} ms; two stages {two:.1} ms (medians of 15, buffers allocated each run)");
}

/// P4-6 (PHASE4_DESIGN 4.1, MEASURE): the ring's size on a small PC. Run by
/// hand inside the small-PC profile (`bench\smallpc.py small2 -- <this test
/// exe> measure_ring_slots --ignored --nocapture`) with DFV_RING_FILE set to a
/// JPEG: the decode with the engine's workers (`worker_count()`, from the
/// CPUs the job allows) and 4 then 8 slots (or DFV_RING_SLOTS), alternated,
/// 21 times each;
/// prints the median and minimum ms of each, and that the pixels agree.
#[test]
#[ignore = "a measurement"]
fn measure_ring_slots() {
    use dfv_engine::jpeg::two_stage::{decode_into_marking_on, SLOTS_FEW};
    use std::time::Instant;
    let Ok(path) = std::env::var("DFV_RING_FILE") else {
        println!("set DFV_RING_FILE to a JPEG to time");
        return;
    };
    let data = fs::read(&path).unwrap();
    let f = read_header(&data).unwrap().frame.expect("a frame header");
    let (w, hh) = (f.width, f.height);
    let workers = dfv_engine::worker_count();
    let never = AtomicI32::new(0);
    let mut out = vec![0u8; w as usize * hh as usize * 3];
    let mut first: Option<Vec<u8>> = None;
    let mut times: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
    // DFV_RING_SLOTS="4,6,8" times those sizes instead.
    let sizes: Vec<usize> = std::env::var("DFV_RING_SLOTS")
        .ok()
        .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).filter(|&n| n >= 3).collect())
        .filter(|v: &Vec<usize>| !v.is_empty())
        .unwrap_or(vec![SLOTS_FEW, SLOTS]);
    for i in 0..22 * sizes.len() {
        let slots = sizes[i % sizes.len()];
        let t0 = Instant::now();
        assert!(decode_into_marking_on(&data, w, hh, &mut out, &never, BAND_H, slots, workers, &|_| {}).unwrap());
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        if i >= sizes.len() {
            times.entry(slots).or_default().push(ms);
        }
        match &first {
            None => first = Some(out.clone()),
            Some(f) => assert!(f == &out, "the pixels differ with {slots} slots"),
        }
    }
    println!("{path}: {w} x {hh}, {workers} workers, usable CPUs {:?}", dfv_engine::budget::usable_cpus());
    for (slots, mut t) in times {
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("  {slots} slots: median {:.1} ms, min {:.1} ms ({} runs)", t[t.len() / 2], t[0], t.len());
    }
}

/// P4-6: the ring has 4 slots on 2 usable CPUs or fewer, 8 above (and when
/// the CPUs are not known); 4 slots give the same pixels as 8.
#[test]
fn ring_size_by_cpus() {
    use dfv_engine::jpeg::two_stage::{slots_for, SLOTS_FEW};
    assert_eq!((SLOTS_FEW, SLOTS), (4, 8));
    for (cpus, want) in [(Some(1), 4), (Some(2), 4), (Some(3), 8), (Some(4), 8), (Some(32), 8), (None, 8)] {
        assert_eq!(slots_for(cpus), want, "{cpus:?}");
    }
    let data = read("dfv_big.jpg");
    let (_, _, eight) = decode_stored(&data, BAND_H, SLOTS).unwrap().unwrap();
    let (_, _, four) = decode_stored(&data, BAND_H, SLOTS_FEW).unwrap().unwrap();
    assert!(four == eight);
}

/// P4-7 (PHASE4_DESIGN 5.3, MEASURE): stage two's workers on a small PC.
/// Run by hand inside the small-PC profile (`bench\smallpc.py small2 --
/// <this test exe> measure_stage_two_workers --ignored --nocapture`) with
/// DFV_RING_FILE set to a JPEG: the decode with stage two on 1 then 2 pool
/// tasks (or the counts in DFV_STAGE_TWO, "1,2,3"), the ring by the CPUs the
/// job allows, alternated, 21 times each after one warm-up round; prints the
/// median and minimum ms of each, and that the pixels agree.
#[test]
#[ignore = "a measurement"]
fn measure_stage_two_workers() {
    use dfv_engine::jpeg::two_stage::{decode_into_marking_on, slots_for};
    use std::time::Instant;
    let Ok(path) = std::env::var("DFV_RING_FILE") else {
        println!("set DFV_RING_FILE to a JPEG to time");
        return;
    };
    let data = fs::read(&path).unwrap();
    let f = read_header(&data).unwrap().frame.expect("a frame header");
    let (w, hh) = (f.width, f.height);
    let cpus = dfv_engine::budget::usable_cpus();
    let slots = slots_for(cpus);
    let never = AtomicI32::new(0);
    let mut out = vec![0u8; w as usize * hh as usize * 3];
    let mut first: Option<Vec<u8>> = None;
    let mut times: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
    let counts: Vec<usize> = std::env::var("DFV_STAGE_TWO")
        .ok()
        .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).filter(|&n| n >= 1).collect())
        .filter(|v: &Vec<usize>| !v.is_empty())
        .unwrap_or(vec![1, 2]);
    for i in 0..22 * counts.len() {
        let n = counts[i % counts.len()];
        let t0 = Instant::now();
        assert!(decode_into_marking_on(&data, w, hh, &mut out, &never, BAND_H, slots, n, &|_| {}).unwrap());
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        if i >= counts.len() {
            times.entry(n).or_default().push(ms);
        }
        match &first {
            None => first = Some(out.clone()),
            Some(f) => assert!(f == &out, "the pixels differ with stage two on {n}"),
        }
    }
    println!("{path}: {w} x {hh}, {slots} slots, usable CPUs {cpus:?}");
    for (n, mut t) in times {
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("  stage two on {n}: median {:.1} ms, min {:.1} ms ({} runs)", t[t.len() / 2], t[0], t.len());
    }
}
