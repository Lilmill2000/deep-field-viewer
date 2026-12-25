//! AVIF and JPEG XL that say their colours by numbers, not by a profile
//! (PHASE6_DESIGN 5.1, P6-F23):
//!
//! - greys of PQ and HLG are shown as a HEIC's are, with loss or without, with
//!   opacity, multiplied by it, and as a film;
//! - an AVIF in other primaries is one with a profile; television's curve is
//!   taken for sRGB's;
//! - a JPEG XL in Display P3 whose colours are multiplied by their opacity, and
//!   one of light in other primaries;
//! - a JPEG XL film in HDR or Display P3, with opacity, is coloured as its still;
//! - saved in another kind and opened again, each looks the same.
//!
//! The curves themselves are checked in `src/colour/nclx.rs`.

mod common;
#[allow(dead_code)]
#[path = "common/pictures.rs"]
mod pictures;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use common::fixture::{self, load, PLENTY};
use dfv_engine::clib::jxl::*;
use dfv_engine::colour;
use dfv_engine::export::{self, formats, Request};
use dfv_engine::meta::Meta;
use dfv_engine::rich::{Picture, Samples};
use dfv_engine::{anim, How, Kind, Store};

const PQ: u16 = 16;
const HLG: u16 = 18;
/// Greys of so many nits, and what F11's HEIC shows (PHASE6_DESIGN 5.1).
const NITS: [f64; 6] = [1.0, 10.0, 26.0, 100.0, 203.0, 1000.0];
const SHOWN: [(u16, [u8; 6]); 2] = [(PQ, [15, 63, 100, 174, 208, 250]), (HLG, [15, 63, 100, 186, 229, 255])];
/// A patch's side.
const SIDE: u32 = 32;

fn value(curve: u16, nits: f64) -> f64 {
    if curve == PQ {
        let y = (nits / 10_000.0).powf(2610.0 / 16384.0);
        return ((3424.0 / 4096.0 + 2413.0 / 128.0 * y) / (1.0 + 2392.0 / 128.0 * y)).powf(2523.0 / 32.0);
    }
    let e = (nits / 1000.0).powf(1.0 / 1.2);
    if e <= 1.0 / 12.0 { (3.0 * e).sqrt() } else { 0.178_832_77 * (12.0 * e - 0.284_668_92).ln() + 0.559_910_73 }
}

/// A row of patches of these colours, `cover` below each: 1.0 above, and half in the lower half.
fn patches(colours: &[[f64; 3]], alpha: bool) -> (u32, u32, Vec<f64>) {
    let (w, h) = (SIDE * colours.len() as u32, 2 * SIDE);
    let px = (0..w * h).flat_map(|i| {
        let [r, g, b] = colours[(i % w / SIDE) as usize];
        [r, g, b, if i / w < SIDE { 1.0 } else { 0.5 }].into_iter().take(if alpha { 4 } else { 3 })
    });
    (w, h, px.collect())
}

fn temp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("named");
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// The numbers in an AVIF, wherever it has them, made these.
fn saying(mut file: Vec<u8>, primaries: u8, curve: u16) -> Vec<u8> {
    let found: Vec<usize> = file.windows(8).enumerate().filter(|(_, w)| w == b"colrnclx").map(|(i, _)| i + 8).collect();
    assert!(!found.is_empty(), "an nclx");
    for at in found {
        (file[at + 1], file[at + 3]) = (primaries, curve as u8);
    }
    file
}

/// An AVIF that this program wrote with numbers in the place of the profile it may have.
fn numbered(mut file: Vec<u8>, lossless: bool) -> Vec<u8> {
    let Some(at) = file.windows(8).position(|w| w == b"colrrICC").map(|at| at + 4) else { return file };
    file[at..at + 11].copy_from_slice(&[b'n', b'c', b'l', b'x', 0, 1, 0, 13, 0, if lossless { 0 } else { 6 }, 0x80]);
    file
}

fn save(from: &Path, to: &Path, key: &str, change: impl Fn(&mut Request)) {
    let mut request = Request { threads: 4, ram: Some(8 << 30), ..Request::new(formats::save(key).unwrap()) };
    change(&mut request);
    let store = Arc::new(Store::open_to_save(from, PLENTY, How::default()).unwrap());
    export::save(&store, &request, to, &AtomicI32::new(0)).unwrap_or_else(|e| panic!("{} as {key}: {e:?}", from.display()));
}

/// An AVIF of 10 bits.
fn avif((w, h, px): &(u32, u32, Vec<f64>), lossless: bool, name: &str) -> Vec<u8> {
    let alpha = px.len() == (w * h * 4) as usize;
    let p = Picture { width: *w, height: *h, alpha, samples: Samples::U16(px.iter().map(|v| (v * 65535.0).round() as u16).collect()) };
    let (tif, to) = (temp(&format!("{name}.tif")), temp(name));
    fs::write(&tif, pictures::tiff(&p, None, &Meta::default())).unwrap();
    save(&tif, &to, "avif", |r| (r.lossless, r.quality) = (lossless, Some(100)));
    numbered(fs::read(to).unwrap(), lossless)
}

/// What light is brought to where a JPEG XL names a power (`TRANSFER_GAMMA`).
const GAMMA: f64 = 1.0 / 2.2;

/// How a JPEG XL is made.
#[derive(Clone, Copy, Debug)]
struct Jxl {
    /// Distance; 0 without loss.
    loss: f32,
    /// Bits, and those of the exponent.
    bits: (u32, u32),
    /// libjxl's names.
    primaries: i32,
    curve: i32,
    /// The colours are multiplied by the opacity.
    multiplied: bool,
}

fn jxl((w, h, px): &(u32, u32, Vec<f64>), how: Jxl) -> Vec<u8> {
    let channels = px.len() / (w * h) as usize;
    let px: Vec<f32> = px.chunks(channels).flat_map(|p| {
        let a = if how.multiplied { p[3] } else { 1.0 };
        // (Without loss libjxl takes what fits the file's floats alone: ten bits here.)
        let fits = move |v: f32| if how.bits.0 == 16 { f32::from_bits(v.to_bits() & !0x1FFF) } else { v };
        (0..channels).map(move |k| fits((if k < 3 { p[k] * a } else { p[k] }) as f32))
    }).collect();
    let mut out = vec![0u8; 1 << 20];
    // SAFETY: the calls in the order encode.h gives; the pixels and the room outlive them.
    unsafe {
        let enc = JxlEncoderCreate(std::ptr::null());
        let ok = |status| assert_eq!(status, ENC_SUCCESS, "{how:?}: {}", JxlEncoderGetError(enc));
        let mut info: BasicInfo = std::mem::zeroed();
        JxlEncoderInitBasicInfo(&mut info);
        (info.xsize, info.ysize, info.bits_per_sample, info.exponent_bits_per_sample) = (*w, *h, how.bits.0, how.bits.1);
        info.uses_original_profile = (how.loss == 0.0) as i32;
        if channels == 4 {
            (info.num_extra_channels, info.alpha_bits, info.alpha_exponent_bits, info.alpha_premultiplied) = (1, how.bits.0, how.bits.1, how.multiplied as i32);
        }
        ok(JxlEncoderSetBasicInfo(enc, &info));
        let mut color: ColorEncoding = std::mem::zeroed();
        JxlColorEncodingSetToSRGB(&mut color, 0);
        (color.primaries, color.transfer_function, color.gamma) = (how.primaries, how.curve, GAMMA);
        ok(JxlEncoderSetColorEncoding(enc, &color));
        let frame = JxlEncoderFrameSettingsCreate(enc, std::ptr::null());
        if how.loss == 0.0 {
            ok(JxlEncoderSetFrameLossless(frame, 1));
        } else {
            ok(JxlEncoderSetFrameDistance(frame, how.loss));
        }
        let format = PixelFormat { num_channels: channels as u32, data_type: TYPE_FLOAT, endianness: 0, align: 0 };
        ok(JxlEncoderAddImageFrame(frame, &format, px.as_ptr().cast(), size_of_val(&px[..])));
        JxlEncoderCloseInput(enc);
        let (mut next, mut left) = (out.as_mut_ptr(), out.len());
        ok(JxlEncoderProcessOutput(enc, &mut next, &mut left));
        out.truncate(out.len() - left);
        JxlEncoderDestroy(enc);
    }
    out
}

/// The middles of the patches, of the upper row and the lower, as they are on the
/// screen: through the picture's profile.
fn middles(path: &Path) -> [Vec<[u8; 3]>; 2] {
    let (store, mut px, _) = load(path, PLENTY).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let h = store.header();
    if let Some(to) = colour::plan(h.icc.as_deref(), h.grey).unwrap() {
        to.convert(&mut px).unwrap();
    }
    [SIDE / 2, SIDE + SIDE / 2].map(|y| {
        (0..h.width / SIDE).map(|k| {
            let at = ((y * h.width + k * SIDE + SIDE / 2) * 3) as usize;
            [px[at], px[at + 1], px[at + 2]]
        }).collect()
    })
}

fn file(name: &str, data: Vec<u8>) -> PathBuf {
    let path = temp(name);
    fs::write(&path, data).unwrap();
    path
}

fn near(got: [u8; 3], want: [f64; 3], most: f64) -> bool {
    got.iter().zip(want).all(|(&a, b)| (f64::from(a) - b).abs() <= most)
}

fn half_on_white(v: f64) -> f64 {
    v * 0.5 + 255.0 * 0.5
}

/// The patches of `NITS` as they should be, with what is half seen through below.
fn greys_are_right(path: &Path, want: [u8; 6], alpha: bool, what: &str) {
    let [above, below] = middles(path);
    for (k, want) in want.map(f64::from).into_iter().enumerate() {
        assert!(near(above[k], [want; 3], 2.0), "{what}: {} nits are {:?}, not {want}", NITS[k], above[k]);
        let want = if alpha { half_on_white(want) } else { want };
        assert!(near(below[k], [want; 3], 2.0), "{what}, below: {} nits are {:?}, not {want}", NITS[k], below[k]);
    }
}

#[test]
fn hdr_greys_are_a_heic_s() {
    for (curve, want) in SHOWN {
        for alpha in [false, true] {
            let greys = patches(&NITS.map(|n| [value(curve, n); 3]), alpha);
            for lossless in [true, false] {
                let name = format!("grey-{curve}-{alpha}-{lossless}.avif");
                let path = file(&name, saying(avif(&greys, lossless, &name), 9, curve));
                greys_are_right(&path, want, alpha, &name);
                // Saved, with all bits and with 8, it looks the same and isn't HDR any more.
                for (key, eight) in [("png", false), ("tiff", false), ("jxl", false), ("avif", false), ("jpeg", false), ("png", true)] {
                    let to = temp(&format!("{name}.{key}"));
                    save(&path, &to, key, |r| (r.quality, r.eight_bits) = (Some(100), eight));
                    greys_are_right(&to, want, alpha, &format!("{name} as {key}, 8 bits: {eight}"));
                }
            }
            for loss in [0.0, 0.5] {
                for bits in [(8, 0), (10, 0), (16, 0), (16, 5), (32, 8)] {
                    for multiplied in [false, true] {
                        if multiplied && !alpha {
                            continue;
                        }
                        let how = Jxl { loss, bits, primaries: 9, curve: curve.into(), multiplied };
                        let path = file("grey.jxl", jxl(&greys, how));
                        // (8 bits of PQ or HLG are steps of up to a level and a half themselves.)
                        if bits.0 == 8 {
                            assert_eq!(load(&path, PLENTY).unwrap().0.header().bits, 8);
                            continue;
                        }
                        greys_are_right(&path, want, alpha, &format!("{curve} {how:?}"));
                        let to = temp("grey-back.png");
                        save(&path, &to, "png", |_| {});
                        greys_are_right(&to, want, alpha, &format!("{curve} {how:?} as PNG"));
                    }
                }
            }
        }
    }
}

/// An AVIF in other primaries is the picture as it was, and a profile.
#[test]
fn other_primaries_are_a_profile() {
    for name in ["avif_709.avif", "avif_10_444.avif", "avif_10_420.avif", "avif_12_422.avif", "avif_alpha.avif", "avif_alpha_10.avif", "avif_grid_10.avif", "moving_444.avif", "moving_alpha.avif"] {
        let plain = fs::read(fixture::dir().join(name)).unwrap();
        let (own, was, _) = load(&fixture::dir().join(name), PLENTY).unwrap();
        assert_eq!(own.header().icc, None, "{name}");
        for (primaries, called) in [(12, "Display P3"), (9, "BT.2020"), (5, "BT.601 (625 lines)")] {
            for curve in [13, 1, 2, 6, 14, 15] {
                let said = saying(plain.clone(), primaries, curve);
                let (store, px, _) = load(&file("wide.avif", said.clone()), PLENTY).unwrap();
                let icc = store.header().icc.clone();
                assert!(px == was, "{name} {primaries} {curve}: other pixels");
                assert_eq!(colour::profile_name(icc.as_deref()).unwrap().as_deref(), Some(called), "{name} {primaries} {curve}");
                assert!(colour::plan(icc.as_deref(), false).unwrap().is_some());
                if name.starts_with("moving") {
                    let film = anim::open_bytes(said, Kind::Avif, PLENTY).unwrap().unwrap();
                    assert_eq!(film.info().icc, icc, "{name}");
                }
            }
        }
        // Television's curve and its primaries, or none, in an ordinary picture: as it is.
        for (primaries, curve) in [(1, 1), (1, 2), (2, 2), (1, 6), (1, 14), (1, 15), (2, 13), (0, 0)] {
            let (store, px, _) = load(&file("tv.avif", saying(plain.clone(), primaries, curve)), PLENTY).unwrap();
            assert!(px == was && store.header().icc.is_none(), "{name} {primaries} {curve}");
        }
    }
    for name in ["avif_grey_12.avif", "avif_grey_alpha.avif"] {
        let (_, was, _) = load(&fixture::dir().join(name), PLENTY).unwrap();
        let grey = saying(fs::read(fixture::dir().join(name)).unwrap(), 12, 13);
        let (store, px, _) = load(&file("grey.avif", grey), PLENTY).unwrap();
        assert!(px == was && store.header().icc.is_none(), "{name}");
    }
    // With a profile of its own that one counts, whatever the numbers beside it say.
    let (own, _, _) = load(&fixture::dir().join("avif_icc.avif"), PLENTY).unwrap();
    assert_eq!(colour::profile_name(own.header().icc.as_deref()).unwrap().as_deref(), Some("Adobe RGB (1998)"));
}

/// The fixtures that Python shows as if their numbers were sRGB's.
#[test]
fn fixtures_that_python_shows_otherwise() {
    let px = |name: &str| load(&fixture::dir().join(name), PLENTY).unwrap();
    for (name, called) in [("avif_p3.avif", "Display P3"), ("avif_derived.avif", "Display P3"), ("avif_2020.avif", "BT.2020")] {
        let (store, got, _) = px(name);
        let want = fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        assert!(got.len() == want.len() && got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 2), "{name}");
        assert_eq!(colour::profile_name(store.header().icc.as_deref()).unwrap().as_deref(), Some(called), "{name}");
    }
    // The numbers Python gives, in their curve in a JPEG XL without loss, look the same.
    // (Those have 8 bits: a level and a half of what is shown, and more in the dark.)
    for (name, numbers, curve, mean) in [
        ("avif_pq.avif", "avif_pq.avif", PQ, 1.0),
        ("avif_hlg.avif", "avif_hlg.avif", HLG, 1.0),
        ("jxl_lossless_pq.jxl", "jxl_lossless_pq.jxl", PQ, 1.0),
        ("jxl_lossy_pq.jxl", "jxl_lossless_pq.jxl", PQ, 8.0),
        ("jxl_lossy_hlg.jxl", "jxl_lossless_pq.jxl", HLG, 8.0),
    ] {
        let (store, got, _) = px(name);
        let numbers = fs::read(fixture::dir().join(format!("{numbers}.rgb"))).unwrap();
        let picture = (store.header().width, store.header().height, numbers.iter().map(|&v| f64::from(v) / 255.0).collect());
        let how = Jxl { loss: 0.0, bits: (32, 8), primaries: 9, curve: curve.into(), multiplied: false };
        let (_, want, _) = load(&file("numbers.jxl", jxl(&picture, how)), PLENTY).unwrap();
        assert_eq!((store.header().icc.as_ref(), store.header().bits, got.len()), (None, 10, want.len()), "{name}");
        let off = got.iter().zip(&want).map(|(a, b)| f64::from(a.abs_diff(*b))).sum::<f64>() / got.len() as f64;
        println!("{name}: {off:.2} levels from its numbers in the mean");
        assert!(off < mean, "{name}: {off} levels from its numbers in the mean");
    }
}

/// The frames of an HDR film are coloured as its still picture.
#[test]
fn a_film_in_hdr() {
    let laid = |film: &[u8], still: &[u8], what: &str| {
        for (i, (px, want)) in film.chunks_exact(4).zip(still.chunks_exact(3)).enumerate() {
            let a = u32::from(px[3]);
            let laid = [px[0], px[1], px[2]].map(|c| ((u32::from(c) * a + 255 * (255 - a) + 127) / 255) as u8);
            assert_eq!(laid, want, "{what}: pixel {i}");
        }
    };
    for name in ["moving_444.avif", "moving_alpha.avif", "moving_big.avif"] {
        for curve in [PQ, HLG] {
            let said = saying(fs::read(fixture::dir().join(name)).unwrap(), 9, curve);
            let (_, still, _) = load(&file("film.avif", said.clone()), PLENTY).unwrap();
            let mut film = anim::open_bytes(said, Kind::Avif, PLENTY).unwrap().unwrap();
            film.next(&AtomicI32::new(0)).unwrap().unwrap();
            laid(film.canvas(), &still, &format!("{name} {curve}"));
        }
    }
    let picture = patches(&COLOURS, true);
    // (The films were made as `jxl` makes the stills, each picture three times: the program
    // itself has no call of libjxl's that gives a frame its time.)
    macro_rules! films {
        ($kind:literal) => {
            [
                (0.0, false, &include_bytes!(concat!("named_colours/", $kind, "_lossless.jxl"))[..]),
                (0.3, false, &include_bytes!(concat!("named_colours/", $kind, "_lossy.jxl"))[..]),
                (0.3, true, &include_bytes!(concat!("named_colours/", $kind, "_multiplied.jxl"))[..]),
            ]
        };
    }
    for (primaries, curve, films) in [(9, TRANSFER_PQ, films!("pq")), (11, TRANSFER_SRGB, films!("p3"))] {
        for (loss, multiplied, film) in films {
            let how = Jxl { loss, bits: (10, 0), primaries, curve, multiplied };
            let (store, still, _) = load(&file("still.jxl", jxl(&picture, how)), PLENTY).unwrap();
            let mut film = anim::open_bytes(film.to_vec(), Kind::JpegXl, PLENTY).unwrap().unwrap();
            assert_eq!((film.info().frames, &film.info().icc), (Some(3), &store.header().icc), "{how:?}");
            for _ in 0..3 {
                film.next(&AtomicI32::new(0)).unwrap().unwrap();
                laid(film.canvas(), &still, &format!("{how:?}"));
            }
        }
    }
}

/// sRGB's number for a colour in Display P3 (libjxl's 11) or BT.2020 (9) by this
/// curve, held to what sRGB has: worked out apart from the program.
fn in_srgb(colour: [f64; 3], primaries: i32, curve: i32) -> [f64; 3] {
    const P3: [[f64; 3]; 3] = [[1.224_94, -0.224_94, 0.0], [-0.042_057, 1.042_057, 0.0], [-0.019_638, -0.078_636, 1.098_274]];
    const BT2020: [[f64; 3]; 3] = [[1.660_491, -0.587_641, -0.072_85], [-0.124_55, 1.132_9, -0.008_349], [-0.018_151, -0.100_579, 1.118_73]];
    let l = colour.map(|v| match curve {
        TRANSFER_709 => if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) },
        TRANSFER_DCI => v.powf(2.6),
        TRANSFER_GAMMA => v.powf(1.0 / GAMMA),
        _ => if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) },
    });
    (if primaries == 9 { BT2020 } else { P3 }).map(|m| {
        let l = (m[0] * l[0] + m[1] * l[1] + m[2] * l[2]).clamp(0.0, 1.0);
        255.0 * if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
    })
}

fn p3_in_srgb(p3: [f64; 3]) -> [f64; 3] {
    in_srgb(p3, 11, TRANSFER_SRGB)
}

const COLOURS: [[f64; 3]; 5] = [[0.8, 0.4, 0.2], [0.3, 0.6, 0.4], [0.25, 0.3, 0.7], [0.5, 0.5, 0.5], [0.9, 0.85, 0.6]];

/// Display P3 and BT.2020 with loss, multiplied by the opacity: divided by it in
/// their own numbers, not in sRGB's (which made Display P3's (0.3, 0.6, 0.4) 6 levels
/// off at half opacity), and laid on the page in sRGB's, as when not multiplied.
#[test]
fn other_primaries_multiplied_by_their_opacity() {
    let curves = [(11, TRANSFER_SRGB), (9, TRANSFER_SRGB), (9, TRANSFER_709), (11, TRANSFER_DCI), (11, TRANSFER_GAMMA)];
    for (primaries, curve) in curves {
        for bits in [(8, 0), (10, 0), (16, 0), (16, 5), (32, 8)] {
            // (Multiplied by a half, 8 bits have steps of two levels.)
            let most = if bits.0 == 8 { 3.0 } else { 2.0 };
            for (loss, multiplied) in [(0.1, true), (0.1, false), (0.0, true), (0.0, false)] {
                // (Without loss it is a picture with a profile, whatever the curve: one will do.)
                if loss == 0.0 && curve != TRANSFER_SRGB {
                    continue;
                }
                let how = Jxl { loss, bits, primaries, curve, multiplied };
                let path = file("wide.jxl", jxl(&patches(&COLOURS, true), how));
                assert_eq!(load(&path, PLENTY).unwrap().0.header().icc.is_some(), loss == 0.0, "{how:?}");
                let back = temp("wide-back.png");
                save(&path, &back, "png", |_| {});
                for path in [&path, &back] {
                    // (And 8 bits in BT.2020, as any profile's picture has them on the page, are up to 3 in sRGB.)
                    let most = if path != &back && loss == 0.0 && primaries == 9 { 3.0 } else { most };
                    let [above, below] = middles(path);
                    for (k, c) in COLOURS.into_iter().enumerate() {
                        let want = in_srgb(c, primaries, curve);
                        // (With a profile the page is laid under it in the picture's own numbers.)
                        let half = if path == &back || loss > 0.0 { want.map(half_on_white) } else { in_srgb(c.map(|v| v * 0.5 + 0.5), primaries, curve) };
                        assert!(near(above[k], want, most), "{how:?} {}: {c:?} is {:?}, not {want:?}", path.display(), above[k]);
                        assert!(near(below[k], half, most), "{how:?} {}, half: {c:?} is {:?}, not {half:?}", path.display(), below[k]);
                    }
                }
            }
        }
    }
}

/// Floats with loss that go below 0 and above 1, colours sRGB hasn't: a TIFF has
/// them as they are, says that they are sRGB's, and looks the same.
#[test]
fn floats_beyond_srgb_are_the_same_in_a_tiff() {
    let strong = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.1], [0.1, 0.0, 1.0], [0.5, 0.5, 0.5], [1.0, 1.0, 0.0], [0.2, 0.7, 0.3]];
    for (primaries, curve) in [(11, TRANSFER_SRGB), (11, TRANSFER_LINEAR), (9, TRANSFER_709), (11, TRANSFER_DCI), (1, TRANSFER_LINEAR)] {
        for bits in [(16, 5), (32, 8)] {
            for alpha in [false, true] {
                let how = Jxl { loss: 0.1, bits, primaries, curve, multiplied: false };
                let path = file("strong.jxl", jxl(&patches(&strong, alpha), how));
                let to = temp("strong.tif");
                save(&path, &to, "tiff", |_| {});
                let (store, _, _) = load(&to, PLENTY).unwrap();
                assert_eq!((store.header().bits, store.header().icc.as_deref()), (32, Some(export::colour_plan::srgb_profile_bytes())), "{how:?}");
                for (was, is) in middles(&path).into_iter().flatten().zip(middles(&to).into_iter().flatten()) {
                    assert!(near(is, was.map(f64::from), 1.0), "{how:?}, opacity {alpha}: {was:?} is {is:?} in the TIFF");
                }
            }
        }
    }
}

/// Light in other primaries without loss: brought to sRGB's as well, on both roads
/// and as floats.
#[test]
fn light_in_display_p3() {
    let light = COLOURS.map(|c| c.map(|v| if v <= 0.04045 { v / 12.92 } else { f64::powf((v + 0.055) / 1.055, 2.4) }));
    for bits in [(16, 0), (16, 5), (32, 8)] {
        for alpha in [false, true] {
            let how = Jxl { loss: 0.0, bits, primaries: 11, curve: TRANSFER_LINEAR, multiplied: false };
            let path = file("light.jxl", jxl(&patches(&light, alpha), how));
            assert_eq!(load(&path, PLENTY).unwrap().0.header().icc, None);
            let mut files = vec![path.clone()];
            for key in ["png", "tiff", "jxl"] {
                files.push(temp(&format!("light-back.{key}")));
                save(&path, files.last().unwrap(), key, |r| r.lossless = key == "jxl");
            }
            for path in &files {
                for (k, c) in COLOURS.into_iter().enumerate() {
                    let (got, want) = (middles(path)[0][k], p3_in_srgb(c));
                    assert!(near(got, want, 2.0), "{how:?} {}: {c:?} is {got:?}, not {want:?}", path.display());
                }
            }
        }
    }
}
