//! P5-7: the JPEG kinds the main path leaves to libjpeg-turbo (PHASE5_DESIGN
//! 4.8, row 20 of 6.1): 12- and 16-bit, lossless (SOF3), arithmetic-coded
//! (SOF9 to SOF11), two components, and what libjpeg refuses (hierarchical
//! SOF5-7, SOF13, a damaged header), against the Python engine.
//!
//! Every such fixture `tests/fixtures/make.py` writes (`make_rare_jpeg_p57`,
//! `make_jpeg_damage_p57r`, `jpeg_12bit.jpg`, `garbage.jpg`) opened and loaded through `Store`:
//! Python's pixels and facts (libjpeg-turbo on both sides: exact, though the
//! design's pass mark is 2 levels), its warning, `how` and error text,
//! whichever of its readers had the file (libvips, then Pillow or
//! imagecodecs). And CMYK and YCCK (`make_cmyk_p57`): with a press profile of
//! their own, none, or one libvips does not take, within 1 level (P6-R6b,
//! `fixture::INKS`).
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;

use common::fixture::{self, Want};
use dfv_engine::jpeg::rare::{pillow_starves, pillow_turn};
use dfv_engine::{Kind, Store};

#[test]
fn every_rare_jpeg_fixture_as_python() {
    let mut list = fixture::named(&[
        "jpeg_arith", "jpeg_lossless", "jpeg_12bit", "jpeg_two_components", "jpeg_sof", "jpeg_cmyk", "jpeg_scans_42", "jpeg_scans_440",
        "jpeg_between", "garbage.jpg",
    ]);
    // Profiles that no way leads from: libvips shows the inks as red, green and
    // blue. Here they go by the general profile, and it is said (P5-9). So do
    // those of a table that is no press's: paper black, and all inks white.
    let (_, general, _) = fixture::load(&fixture::dir().join("jpeg_cmyk_junk_icc.jpg"), fixture::PLENTY).unwrap();
    for name in ["jpeg_cmyk_empty_mab_lab.jpg", "jpeg_cmyk_empty_mft2_xyz.jpg", "jpeg_cmyk_gives_1_lab.jpg", "jpeg_cmyk_full_l100_v2_intent0.jpg"] {
        let (_, px, outcome) = fixture::load(&fixture::dir().join(name), fixture::PLENTY).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(px == general && outcome.warning.is_some_and(|w| w.contains("a general one is used")), "{name}");
        list.retain(|(n, _)| n != name);
    }
    let read = fixture::check_all(&list, Kind::Jpeg, |name| {
        // libvips brings the inks to RGB by a profile, Pillow by its own rule.
        let how = list.iter().find(|(n, _)| n == name).and_then(|(_, e)| e.get("how").and_then(|h| h.str()));
        if name.starts_with("jpeg_cmyk") && how == Some("JPEG via libvips") { Want::Inks } else { Want::Python { tolerance: 0 } }
    });
    assert!(read.len() >= 120, "only {} rare JPEG fixtures", read.len());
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
        ("jpeg_cmyk.jpg", Some("JPEG via libvips")),
        ("jpeg_cmyk_ycck_press.jpg", Some("JPEG via libvips")),
        ("jpeg_cmyk_arith.jpg", Some("JPEG via Pillow")),
        ("jpeg_sof5.jpg", None),
        ("garbage.jpg", None),
        // The hundredth warning of libjpeg's is libvips' error.
        ("jpeg_lossless_restart_far.jpg", Some("JPEG via libvips")),
        ("jpeg_lossless_restart_101_bad.jpg", Some("JPEG via Pillow")),
    ] {
        assert_eq!(how(name).as_deref(), road, "{name}: Python's reader");
    }
    // Bytes between two segments of the header lose nothing of the picture, and
    // are said; a segment that says it has no length is no damage (P5-9).
    for from in ["turn8", "dpi240"] {
        let load = |name: String| fixture::load(&fixture::dir().join(name), fixture::PLENTY).unwrap();
        let (_, whole, _) = load(format!("jpeg_{from}.jpg"));
        for key in ["zero", "junk", "dht", "sos", "empty"] {
            let (store, px, outcome) = load(format!("jpeg_between_{key}_{from}.jpg"));
            assert!(px == whole, "{key} {from}");
            assert_eq!(outcome.warning.is_some(), key != "empty", "{key} {from}: {:?}", outcome.warning);
            assert_eq!(store.header().ppi, Some(if from == "dpi240" { 240.0 } else { 72.0 }), "{key} {from}");
        }
    }
    // P5-7 review: what lies past the only scan is not read, and so is no
    // damage; a file that ends inside the scan is.
    let warning = |name: &str| {
        assert!(read.iter().any(|n| n == name), "{name} was not compared");
        let (_, e) = list.iter().find(|(n, _)| n == name).unwrap();
        assert!(e.at("error").is_null(), "{name}");
        e.at("warning").str().map(str::to_string)
    };
    for kind in ["jpeg_lossless", "jpeg_two_components"] {
        for tail in ["tail_dqt", "tail_unknown", "tail_junk", "tail_scan"] {
            assert_eq!(warning(&format!("{kind}_{tail}.jpg")), None);
        }
        assert_eq!(warning(&format!("{kind}_no_eoi.jpg")).as_deref(), Some(dfv_engine::messages::DAMAGED_PART));
    }
}

/// `Turbo::decode8_top` (a last strip of a TIFF coded taller than its rows):
/// the rows as a whole decode gives them, and of what libjpeg says only what
/// it says before the last of them is out.
#[test]
fn the_first_rows_alone_are_the_whole_decodes_and_damage_past_them_is_not_heard() {
    use dfv_engine::jpeg::turbo::{Layout, Turbo};
    let dir = fixture::dir();
    let mut t = Turbo::new().unwrap();
    let mut damaged = 0;
    for name in ["jpeg_grey.jpg", "jpeg_noise_420.jpg", "jpeg_444.jpg"] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let f = t.header(&data).unwrap();
        let (h, pitch) = (f.height as usize, f.width as usize * 3);
        let mut all = vec![0u8; pitch * h];
        assert_eq!(t.decode8(&data, &mut all, pitch, Layout::Rgb), Ok(None), "{name}");
        for rows in [1, 16, h / 2, h] {
            let mut top = vec![0u8; pitch * rows];
            assert_eq!(t.decode8_top(&data, &mut top, pitch, Layout::Rgb, rows), Ok(Some(None)), "{name} {rows}");
            assert!(top == all[..pitch * rows], "{name}: {rows} rows");
        }
        // Not left at a part of the picture for the next call.
        let mut again = vec![0u8; pitch * h];
        assert_eq!(t.decode8(&data, &mut again, pitch, Layout::Rgb), Ok(None));
        assert!(again == all, "{name}");
        // The file cut at 70 %: the first rows are all there, the last not.
        let cut = &data[..data.len() * 7 / 10];
        let mut top = vec![0u8; pitch * 16];
        assert_eq!(t.decode8_top(cut, &mut top, pitch, Layout::Rgb, 16), Ok(Some(None)), "{name} cut");
        assert!(top == all[..pitch * 16], "{name} cut");
        let mut whole = vec![0u8; pitch * h];
        let said = t.decode8(cut, &mut whole, pitch, Layout::Rgb);
        assert_eq!(said, Ok(Some("Premature end of JPEG file".into())), "{name} cut");
        let mut top = vec![0u8; pitch * h];
        assert_eq!(t.decode8_top(cut, &mut top, pitch, Layout::Rgb, h), said.map(Some), "{name} cut");
        assert!(top == whole, "{name} cut");
        damaged += 1;
        assert!(t.decode8_top(&data, &mut top, pitch, Layout::Rgb, h + 1).is_err());
        assert!(t.decode8_top(&data, &mut top, pitch, Layout::Rgb, 0).is_err());
        assert!(t.decode8_top(&data, &mut top[..pitch], pitch, Layout::Rgb, 2).is_err());
    }
    assert_eq!(damaged, 3);
    // TurboJPEG can't leave rows out of a lossless picture.
    let data = std::fs::read(dir.join("jpeg_lossless.jpg")).unwrap();
    let f = t.header(&data).unwrap();
    let pitch = f.width as usize * 3;
    let mut top = vec![0u8; pitch * 4];
    assert_eq!(t.decode8_top(&data, &mut top, pitch, Layout::Rgb, 4), Ok(None));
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
#[ignore = "a measurement"]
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
