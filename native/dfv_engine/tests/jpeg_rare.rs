//! P5-7: the JPEG kinds the main path leaves to libjpeg-turbo (PHASE5_DESIGN
//! 4.8, row 20 of 6.1): 12- and 16-bit, lossless (SOF3), arithmetic-coded
//! (SOF9 to SOF11), two components, and what libjpeg refuses (hierarchical
//! SOF5-7, SOF13, a damaged header), against the Python engine.
//!
//! Every such fixture `tests/fixtures/make.py` writes (`make_rare_jpeg_p57`,
//! `jpeg_12bit.jpg`, `garbage.jpg`) opened and loaded through `Store`:
//! Python's pixels and facts (libjpeg-turbo on both sides: exact, though the
//! design's pass mark is 2 levels), its warning, `how` and error text,
//! whichever of its readers had the file (libvips, then Pillow or
//! imagecodecs). CMYK waits for reference D2 (`jpeg_cmyk.jpg`, tests/jpeg.rs).
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;

use common::fixture::{self, Want};
use dfv_engine::jpeg::rare::{pillow_starves, pillow_turn};
use dfv_engine::{Kind, Store};

#[test]
fn every_rare_jpeg_fixture_as_python() {
    let list = fixture::named(&["jpeg_arith", "jpeg_lossless", "jpeg_12bit", "jpeg_two_components", "jpeg_sof", "garbage.jpg"]);
    let read = fixture::check_all(&list, Kind::Jpeg, |_| Want::Python { tolerance: 0 });
    assert!(read.len() >= 48, "only {} rare JPEG fixtures", read.len());
    let how = |name: &str| list.iter().find(|(n, _)| n == name).and_then(|(_, e)| e.get("how").and_then(|h| h.str()).map(str::to_string));
    // Each of Python's roads is taken by some of them.
    for (name, road) in [
        ("jpeg_lossless.jpg", Some("JPEG via libvips")),
        ("jpeg_two_components.jpg", Some("JPEG via libvips")),
        ("jpeg_arith.jpg", Some("JPEG via Pillow")),
        ("jpeg_arith_noise_mid.jpg", Some("JPEG via Pillow")),
        // Over 64 KiB: Pillow starves too, and the load fails (Damaged).
        ("jpeg_arith_noise_big.jpg", Some("JPEG via libvips")),
        ("jpeg_12bit.jpg", Some("JPEG via imagecodecs")),
        ("jpeg_lossless_16bit.jpg", Some("JPEG via imagecodecs")),
        ("jpeg_lossless_10bit.jpg", Some("JPEG via imagecodecs")),
        ("jpeg_arith_12bit.jpg", Some("JPEG via imagecodecs")),
        ("jpeg_arith_turn6.jpg", Some("JPEG via Pillow")),
        ("jpeg_lossless_turn6.jpg", Some("JPEG via libvips")),
        ("jpeg_12bit_turn3.jpg", Some("JPEG via imagecodecs")),
        ("jpeg_sof5.jpg", None),
        ("garbage.jpg", None),
    ] {
        assert_eq!(how(name).as_deref(), road, "{name}: Python's reader");
    }
}

#[test]
fn pillow_reads_the_exif_turn_its_own_way() {
    let dir = fixture::dir();
    let data = |name: &str| std::fs::read(dir.join(name)).unwrap();
    assert_eq!(pillow_turn(&data("jpeg_arith_turn6.jpg")), 6);
    assert_eq!(pillow_turn(&data("jpeg_arith.jpg")), 1);
    // The Exif header written twice: Pillow takes it off twice, libvips
    // (and the header walk) not at all, so the picture Pillow turns is not
    // the size libvips gave the store: Python's damaged-file text.
    assert_eq!(pillow_turn(&data("jpeg_arith_exif_twice.jpg")), 6);
    let store = Store::open(&dir.join("jpeg_arith_exif_twice.jpg"), fixture::PLENTY).unwrap();
    assert_eq!(store.header().turn, 1);
    assert!(store.load_frame().is_err());
}

#[test]
fn pillow_starves_on_arithmetic_scans_past_its_first_64_kib() {
    let dir = fixture::dir();
    let data = |name: &str| std::fs::read(dir.join(name)).unwrap();
    assert!(!pillow_starves(&data("jpeg_arith_noise_small.jpg")));
    assert!(!pillow_starves(&data("jpeg_arith_noise_mid.jpg")));
    for name in ["jpeg_arith_noise_big.jpg", "jpeg_arith_progressive_big.jpg"] {
        assert!(data(name).len() > 65536, "{name}");
        assert!(pillow_starves(&data(name)), "{name}");
    }
}

/// PHASE5_DESIGN 3.4: the small PC's "no AVX2" reaches libjpeg-turbo, shown
/// by an effect only its switch can cause. DFV_MEASURE_JPEG set to an 8-bit
/// JPEG: the TurboJPEG decode alone, each in a fresh thread (libjpeg-turbo
/// reads its switch once per thread), with the engine's SSE2 hold off and on,
/// alternated, 15 times each after a warm-up of each; prints the median and
/// spread of each and checks the pixels are identical. The design named an
/// arithmetic-coded file; there the arithmetic decoding takes most of the
/// time and hides the effect (P5-7 notes, 2026-12-21), so the bench corpus's
/// photo.jpg (Huffman-coded, same IDCT and colour code) shows it best.
#[test]
#[ignore]
fn measure_the_sse2_hold() {
    use dfv_engine::jpeg::turbo::{hold_simd_to_sse2, simd_held_to_sse2, Layout, Turbo};
    use std::time::Instant;
    let Ok(path) = std::env::var("DFV_MEASURE_JPEG") else {
        println!("set DFV_MEASURE_JPEG to an 8-bit JPEG to time");
        return;
    };
    let data = std::sync::Arc::new(std::fs::read(&path).unwrap());
    let decode = |hold: bool| {
        hold_simd_to_sse2(hold);
        assert_eq!(simd_held_to_sse2(), hold);
        let data = data.clone();
        std::thread::spawn(move || {
            let mut t = Turbo::new().unwrap();
            let f = t.header(&data).unwrap();
            let pitch = f.width as usize * 3;
            let mut out = vec![0u8; pitch * f.height as usize];
            let start = Instant::now();
            t.decode8(&data, &mut out, pitch, Layout::Rgb).unwrap();
            (start.elapsed().as_secs_f64() * 1000.0, out)
        })
        .join()
        .unwrap()
    };
    let (_, free) = decode(false);
    let (_, held) = decode(true);
    assert!(free == held, "the pixels differ with the SSE2 hold");
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..15 {
        a.push(decode(false).0);
        b.push(decode(true).0);
    }
    hold_simd_to_sse2(false);
    let show = |name: &str, v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        println!("{name}: median {:.2} ms, spread {:.2}-{:.2} ({} runs)", v[v.len() / 2], v[0], v[v.len() - 1], v.len());
        v[v.len() / 2]
    };
    let (ma, mb) = (show("own choice (AVX2 here)", &mut a), show("held to SSE2", &mut b));
    println!("held - own: {:+.2} ms ({:+.1}%); pixels identical", mb - ma, (mb - ma) / ma * 100.0);
}
