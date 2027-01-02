//! `Request::own_quality` and `Request::tag` (ENGINE_DESIGN 6.3), on every road a picture
//! takes: the number of another program's setting gives the file that it gives there, and a
//! file without the sRGB profile is the same picture. What neither is asked of stays as ever.

#[allow(dead_code)]
#[path = "common/pictures.rs"]
mod pictures;

use std::ffi::{c_int, c_void};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use dfv_engine::clib::jxl::JxlEncoderDistanceFromQuality;
use dfv_engine::clib::webp::{dfv_webp_reference, dfv_webp_user, Picture as WebPicture};
use dfv_engine::export::anim::{export_many, moving, Source};
use dfv_engine::export::colour_plan::srgb_profile_bytes;
use dfv_engine::export::{self, avif, formats, jxl, webp, Colour, Request, Saved};
use dfv_engine::meta::Meta;
use dfv_engine::rich::Samples;
use dfv_engine::{Budget, How, Store};
use pictures::{soft, tiff};

static NEVER: AtomicI32 = AtomicI32::new(0);
const PLENTY: Budget = Budget { ram: 4 << 30, workers: 4 };

/// A folder that goes again.
struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        let d = std::env::temp_dir().join(format!("dfv-own-quality-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Folder(d)
    }

    fn put(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, data).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures").join(name)
}

fn request(key: &str) -> Request {
    Request { threads: 4, ..Request::new(formats::save(key).or_else(|| export::extra::MORE.iter().find(|f| f.key == key)).unwrap()) }
}

/// `own`: the encoder's own number; else one of DFV's scale.
fn of_quality(key: &str, quality: u8, own: bool) -> Request {
    Request { quality: Some(quality), own_quality: own, ..request(key) }
}

fn save(from: &Path, req: &Request) -> (Saved, Vec<u8>) {
    let out = from.with_extension(format!("out.{}", req.fmt.key));
    let store = Arc::new(Store::open_to_save(from, PLENTY, How::default()).unwrap());
    let saved = export::save(&store, req, &out, &NEVER).unwrap();
    (saved, fs::read(out).unwrap())
}

/// What is read of a file again: its profile and its pixels.
fn again(from: &Path, key: &str) -> (Option<Vec<u8>>, Vec<u8>) {
    let store = Store::open(&from.with_extension(format!("out.{key}")), PLENTY).unwrap();
    let (mut frame, _) = store.load_frame().unwrap();
    (store.header().icc.as_ref().map(|icc| icc.to_vec()), frame.rows().to_vec())
}

/// Plain, with opacity, and of 16 bits: 8-bit RGB goes another road than the others.
fn sources(d: &Folder, icc: Option<&[u8]>) -> [PathBuf; 3] {
    [("plain", false, 8), ("opacity", true, 8), ("deep", false, 16)]
        .map(|(name, alpha, bits)| d.put(&format!("{name}.tif"), &tiff(&soft(333, 222, alpha, bits), icc, &Meta::NONE)))
}

unsafe extern "C" fn collect(data: *const u8, size: usize, picture: *const WebPicture) -> c_int {
    // SAFETY: the Vec handed to dfv_webp_reference.
    unsafe { (*(dfv_webp_user(picture) as *mut Vec<u8>)).extend_from_slice(if size == 0 { &[] } else { std::slice::from_raw_parts(data, size) }) };
    1
}

/// libwebp's own file of 8-bit RGB.
fn libwebps(px: &[u8], w: usize, quality: f32, method: c_int) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let h = (px.len() / 3 / w) as c_int;
    // SAFETY: `w` x `h` pixels, and a Vec that is there.
    let e = unsafe { dfv_webp_reference(px.as_ptr(), w * 3, w as c_int, h, 0, quality, method, collect, &raw mut out as *mut c_void) };
    assert_eq!(e, 0);
    out
}

#[test]
fn the_numbers_are_the_encoders_own() {
    for q in 1..=100 {
        assert_eq!(webp::Settings::asked(q, true, false), webp::Settings { quality: q as f32, ..webp::Settings::new(50, false) });
        // SAFETY: a number.
        let want = unsafe { JxlEncoderDistanceFromQuality(q as f32) };
        match jxl::Settings::asked(q, true, false).distance {
            Some(distance) => assert!((distance - want).abs() < 1e-4, "{q}: {distance}, libjxl's {want}"),
            None => assert_eq!((q, want), (100, 0.0)),
        }
        // (DFV's 90 is libheif's 80, and so on: `formats::NATIVE_QUALITY`.)
        for (key, table) in &formats::NATIVE_QUALITY[..2] {
            let Some(at) = table.iter().position(|own| *own == q as f64) else { continue };
            let ours = formats::Q_KNOTS[at] as i64;
            match *key {
                "webp" => assert_eq!(webp::Settings::asked(q, true, false), webp::Settings::new(ours, false)),
                _ => assert_eq!(avif::Settings::asked(q, true, false), avif::Settings::new(ours, false)),
            }
        }
        // Without loss there is none, and nobody else's is as before.
        assert_eq!(webp::Settings::asked(q, true, true), webp::Settings::new(q, true));
        assert_eq!(avif::Settings::asked(q, true, true), avif::Settings::new(q, true));
        assert_eq!(jxl::Settings::asked(q, true, true), jxl::Settings::new(q, true));
        assert_eq!(webp::Settings::asked(q, false, false), webp::Settings::new(q, false));
        assert_eq!(avif::Settings::asked(q, false, false), avif::Settings::new(q, false));
        assert_eq!(jxl::Settings::asked(q, false, false), jxl::Settings::new(q, false));
    }
}

#[test]
fn a_webp_is_as_large_as_libwebps() {
    let d = Folder::new("size");
    let picture = soft(1200, 800, false, 8);
    let Samples::U8(px) = &picture.samples else { unreachable!() };
    // (A little noise, as a photo has.)
    let mut x = 0x9E37_79B9_u32;
    let px: Vec<u8> = px
        .iter()
        .map(|v| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            v.saturating_add((x % 12) as u8)
        })
        .collect();
    let from = d.put("noisy.tif", &tiff(&dfv_engine::rich::Picture { samples: Samples::U8(px.clone()), ..picture }, None, &Meta::NONE));
    for q in [30, 80, 95] {
        let want = libwebps(&px, 1200, q as f32, 2);
        for tag in [false, true] {
            let (_, got) = save(&from, &Request { tag, ..of_quality("webp", q, true) });
            let off = got.len() as f64 / want.len() as f64 - 1.0;
            println!("WebP at its own {q}, tag {tag}: {} bytes, libwebp's {} ({:+.2}%)", got.len(), want.len(), off * 100.0);
            // (The profile's chunk is the same 596 bytes in a file of any size.)
            let more = if tag { 596 } else { 0 };
            assert!(got.len() - more >= want.len() && (got.len() - more) as f64 <= want.len() as f64 * 1.05);
            // The very frame: behind RIFF, WEBP, its name and size.
            assert!(got.windows(want.len() - 20).any(|w| w == &want[20..]));
        }
    }
    let (_, ours) = save(&from, &of_quality("webp", 80, false));
    let (_, own) = save(&from, &of_quality("webp", 80, true));
    assert!(ours.len() as f64 > own.len() as f64 * 1.1, "{} and {}", ours.len(), own.len());
}

/// Where a number of the encoder's own is one of DFV's too, the files are equal: on the
/// plain road, the rich one and an animation's.
#[test]
fn every_road_takes_it() {
    let d = Folder::new("roads");
    for from in sources(&d, None) {
        for (key, own, ours) in [("webp", 86, 80), ("avif", 66, 80), ("jxr", 62, 80), ("jpeg", 80, 80), ("jp2", 80, 80), ("pdf", 80, 80)] {
            if !export::extra::ready(key) {
                continue;
            }
            let what = format!("{key} of {}", from.display());
            let (got, want) = (save(&from, &of_quality(key, own, true)).1, save(&from, &of_quality(key, ours, false)).1);
            assert!(got == want, "{what}: {} bytes, not {}", got.len(), want.len());
            if own != ours {
                assert!(got != save(&from, &of_quality(key, own, false)).1, "{what}: the number says nothing");
            }
        }
        let [ours, own] = [false, true].map(|own| save(&from, &of_quality("jxl", 50, own)).1.len());
        assert!(own != ours, "JPEG XL of {}: {own} and {ours}", from.display());
        for key in ["webp", "avif", "jxl", "jxr", "jpeg"] {
            let own = Request { own_quality: true, ..request(key) };
            assert!(save(&from, &own).1 == save(&from, &request(key)).1, "{key}: the default is another");
            let exact = |own_quality| Request { own_quality, lossless: true, ..of_quality(key, 40, false) };
            if key != "jpeg" {
                assert!(save(&from, &exact(true)).1 == save(&from, &exact(false)).1, "{key} without loss");
            }
        }
    }
    let film = |req: &Request| {
        let out = d.0.join("film.webp");
        let store = Store::open_to_save(&fixture("gif_animated.gif"), PLENTY, How::default()).unwrap();
        let mut frames = moving(&store, "webp", &out, PLENTY).unwrap().expect("it moves");
        export_many(Source::Frames(&store, &mut *frames), &|_| Ok(req.clone()), &out, &NEVER).unwrap();
        fs::read(out).unwrap()
    };
    let (own, ours, not) = (film(&of_quality("webp", 35, true)), film(&of_quality("webp", 30, false)), film(&of_quality("webp", 35, false)));
    assert!(own == ours && own != not);
}

/// The formats that have a place for a profile with loss or without.
const TAGGED: [&str; 8] = ["jpeg", "png", "tiff", "webp", "avif", "jp2", "jxr", "psd"];

#[test]
fn without_the_tag_it_is_the_same_picture() {
    let d = Folder::new("tag");
    let srgb = srgb_profile_bytes();
    let note = |from: &Path, tag| save(from, &Request { tag, ..request("png") }).0.colour;
    for (icc, notes) in [
        (None, ["no profile in source; tagged as sRGB", "no profile in source"]),
        (Some(srgb), ["kept ", " in source; saved without a profile"]),
        (Some(&[7; 300][..]), ["pixels unchanged, tagged as sRGB", "pixels unchanged"]),
    ] {
        for from in sources(&d, icc) {
            let said = [note(&from, true), note(&from, false)];
            assert!(said[0].contains(notes[0]) && said[1].ends_with(notes[1]), "{said:?}");
            for key in TAGGED.into_iter().filter(|key| export::extra::ready(key)) {
                let what = format!("{key} of {}", from.display());
                let (_, with) = save(&from, &request(key));
                let (profile, pixels) = again(&from, key);
                assert_eq!(profile.as_deref(), Some(srgb), "{what}");
                let (_, without) = save(&from, &Request { tag: false, ..request(key) });
                let (profile, same) = again(&from, key);
                assert_eq!(profile, None, "{what}");
                assert!(pixels == same, "{what}: other pixels");
                // (A PNG's is packed.)
                let less = with.len() - without.len();
                assert!(less >= if key == "png" { 300 } else { 560 }, "{what}: {less} bytes less");
                if key == "jpeg" {
                    assert_eq!(less, 588 + 18, "{what}");
                }
            }
        }
    }
}

/// A profile that isn't sRGB's says what the numbers are: it stays, or the numbers change.
#[test]
fn another_profile_stays() {
    let d = Folder::new("adobe");
    let adobe = fs::read(fixture("colour/adobe.icc")).unwrap();
    for from in sources(&d, Some(&adobe)) {
        for key in TAGGED.into_iter().filter(|key| export::extra::ready(key)) {
            let what = format!("{key} of {}", from.display());
            let (_, with) = save(&from, &request(key));
            let (_, without) = save(&from, &Request { tag: false, ..request(key) });
            assert!(with == without, "{what}");
            assert_eq!(again(&from, key).0.as_deref(), Some(&adobe[..]), "{what}");
            // Brought to sRGB it is like any other.
            let to_srgb = Request { colour: Colour::Srgb, ..request(key) };
            save(&from, &to_srgb);
            let (profile, pixels) = again(&from, key);
            assert_eq!(profile.as_deref(), Some(srgb_profile_bytes()), "{what}");
            save(&from, &Request { tag: false, ..to_srgb });
            assert!(again(&from, key) == (None, pixels), "{what}");
        }
    }
}

/// Floats without a profile would be scaled by their reader.
#[test]
fn the_floats_of_a_tiff_keep_theirs() {
    let d = Folder::new("floats");
    for icc in [None, Some(srgb_profile_bytes())] {
        let from = d.put("floats.tif", &tiff(&soft(120, 90, false, 32), icc, &Meta::NONE));
        let (_, with) = save(&from, &request("tiff"));
        let (_, without) = save(&from, &Request { tag: false, ..request("tiff") });
        assert!(with == without);
        save(&from, &Request { tag: false, eight_bits: true, ..request("tiff") });
        assert_eq!(again(&from, "tiff").0, None);
    }
}
