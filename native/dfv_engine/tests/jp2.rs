//! JPEG 2000 opening (PHASE6_DESIGN W4): make.py's fixtures against Python's
//! pixels, and files of every kind that OpenJPEG writes against its own
//! decoder.
//!
//! Python's pixels exactly, within 2 levels where the file is lossy
//! (`jp2_lossy_`), but for the files where Python has another picture or none
//! (`jp2_icc_`, `jp2_own_`), whose tests say what is shown instead.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;
#[path = "common/jpeg2000.rs"]
mod jpeg2000;
#[path = "common/tries.rs"]
mod tries;

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::fixture::{self, load, Want, PLENTY};
use dfv_engine::export::extra::{self, Page, Pixels};
use dfv_engine::export::geometry::View;
use dfv_engine::store::Look;
use dfv_engine::{colour, messages, Coarse, Error, ErrorKind, Frame, Kind, RowSink, RowsMut, Store};
use jpeg2000::{decode, encode, Plane, Spec};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-jp2-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// The numbers of xorshift, the same at every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn of<T: Clone>(&mut self, list: &[T]) -> T {
        list[self.below(list.len())].clone()
    }
}

/// Smooth shapes, edges, noise and flat parts, in the depth's whole range.
fn samples(dice: &mut Dice, w: usize, h: usize, bits: u32, signed: bool) -> Vec<i32> {
    let most = ((1u64 << bits) - 1) as f64;
    let least = if signed { -(1i64 << (bits - 1)) } else { 0 };
    let (a, b, c) = (dice.below(60) as f64 + 4.0, dice.below(60) as f64 + 4.0, dice.below(100) as f64 / 16.0);
    let noise = [0.0, 0.02, 0.3, 1.0][dice.below(4)];
    let mut data = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let mut v = 0.5 + 0.45 * ((x as f64 / a + c).sin() * (y as f64 / b).cos());
            if (x / 37 + y / 23) % 5 == 0 {
                v = ((x / 37) % 2) as f64;
            }
            v += noise * (dice.below(1 << 16) as f64 / 65536.0 - 0.5);
            data.push(((v.clamp(0.0, 1.0) * most) as i64 + least) as i32);
        }
    }
    data
}

fn plane(dice: &mut Dice, spec: &Spec, dx: u32, dy: u32, bits: u32, signed: bool) -> Plane {
    let w = (spec.x1.div_ceil(dx) - spec.x0.div_ceil(dx)) as usize;
    let h = (spec.y1.div_ceil(dy) - spec.y0.div_ceil(dy)) as usize;
    Plane { dx, dy, w, h, bits, signed, data: samples(dice, w, h, bits, signed) }
}

/// P6-B1's look finds the picture opened, with what its load takes: only a
/// reader that decodes a file to open it ends a look by its check for room.
#[test]
fn a_look_opens_it() {
    let Ok(Look::Opened(store)) = Store::look(&fixture::dir().join("jp2_rgb.jp2"), PLENTY) else { panic!("not opened") };
    let hd = store.header();
    assert!(store.scratch() >= hd.width as u128 * hd.height as u128 * 3 * 2, "{}", store.scratch());
}

/// A sample as a number from 0 on in 8 bits, as the engine is to show it.
fn shown(c: &Plane, v: i32) -> i64 {
    let most = (1i64 << c.bits) - 1;
    let v = (v as i64 + if c.signed { 1 << (c.bits - 1) } else { 0 }).clamp(0, most);
    if c.bits < 8 || c.signed {
        v * 255 / most
    } else {
        v >> (c.bits - 8)
    }
}

/// Whether the second and the third component are coarser than the first:
/// colour differences, as `Look::new` and Python's decoder have it.
fn halved(planes: &[Plane]) -> bool {
    let coarser = |c: &Plane| c.dx >= planes[0].dx && c.dy >= planes[0].dy && (c.dx, c.dy) != (planes[0].dx, planes[0].dy);
    planes.len() >= 3 && planes[1..3].iter().all(coarser)
}

/// sYCC's samples as red, green and blue in 8 bits, by OpenJPEG's color.c, in
/// the depth of the first.
fn from_ycc(of: [(&Plane, i32); 3]) -> [i64; 3] {
    let bits = of[0].0.bits;
    let most = (1i64 << bits) - 1;
    let [y, cb, cr] = of.map(|(c, v)| {
        let own = (1i64 << c.bits) - 1;
        (v as i64 + if c.signed { 1 << (c.bits - 1) } else { 0 }).clamp(0, own) * most / own
    });
    let (cb, cr) = ((cb - (1 << (bits - 1))) as f64, (cr - (1 << (bits - 1))) as f64);
    [y + (1.402 * cr) as i64, y - (0.344 * cb + 0.714 * cr) as i64, y + (1.772 * cb) as i64].map(|v| {
        let v = v.clamp(0, most);
        if bits < 8 { v * 255 / most } else { v >> (bits - 8) }
    })
}

/// The picture these components mean: grey, or red, green and blue, or
/// luminance and colour differences, and perhaps transparency, on white.
fn meant(spec: &Spec, planes: &[Plane], alpha: Option<usize>) -> (usize, usize, Vec<u8>) {
    let colours = if planes.len() >= 3 { 3 } else { 1 };
    let used: Vec<&Plane> = planes[..colours].iter().chain(alpha.map(|a| &planes[a])).collect();
    let (dx, dy) = (used.iter().map(|c| c.dx).min().unwrap(), used.iter().map(|c| c.dy).min().unwrap());
    let (x0, y0) = (spec.x0.div_ceil(dx), spec.y0.div_ceil(dy));
    let (w, h) = ((spec.x1.div_ceil(dx) - x0) as usize, (spec.y1.div_ceil(dy) - y0) as usize);
    let sample = |c: &Plane, x: usize, y: usize| {
        // A row or column of the picture lies on the reference grid; the
        // component's sample at that place or the last before it.
        let along = |i: usize, start: u32, step: u32, own: u32, n: usize| {
            let there = (start.div_ceil(step) as i64 + i as i64) * step as i64;
            (there / own as i64 - start.div_ceil(own) as i64).clamp(0, n as i64 - 1) as usize
        };
        let own_x = along(x, spec.x0, dx, c.dx, c.w);
        let own_y = along(y, spec.y0, dy, c.dy, c.h);
        c.data[own_y * c.w + own_x]
    };
    let at = |c: &Plane, x: usize, y: usize| shown(c, sample(c, x, y));
    let ycc = halved(planes);
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let rgb = if ycc {
                from_ycc([0, 1, 2].map(|i| (&planes[i], sample(&planes[i], x, y))))
            } else {
                [0, 1, 2].map(|i| at(&planes[if colours == 3 { i } else { 0 }], x, y))
            };
            for v in rgb {
                out.push(match alpha {
                    Some(a) => {
                        let a = at(&planes[a], x, y);
                        ((v * a + 255 * (255 - a) + 127) / 255) as u8
                    }
                    None => v as u8,
                });
            }
        }
    }
    (w, h, out)
}

/// One file against OpenJPEG's decoding of it; the largest difference.
fn against_openjpeg(name: &str, file: &[u8], spec: &Spec, alpha: Option<usize>) -> (u8, Vec<Plane>) {
    let theirs = decode(file, spec.boxes).unwrap_or_else(|| panic!("{name}: OpenJPEG refuses its own file: {spec:?}"));
    let (w, h, want) = meant(spec, &theirs, alpha);
    let path = temp(name);
    fs::write(&path, file).unwrap();
    let (store, got, outcome) = load(&path, PLENTY).unwrap_or_else(|e| panic!("{name}: {e}\n{spec:?}"));
    let head = store.header();
    assert_eq!((head.width as usize, head.height as usize), (w, h), "{name}: {spec:?}");
    assert_eq!(outcome.warning, None, "{name}: {spec:?}");
    let off = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    let _ = fs::remove_file(&path);
    (off, theirs)
}

#[test]
fn every_fixture_as_python() {
    let list: Vec<_> = (fixture::named(&["jp2_"]).into_iter())
        .filter(|(n, _)| !["jp2_icc_", "jp2_own_"].iter().any(|p| n.starts_with(p)))
        .collect();
    let read = fixture::check_all(&list, Kind::Jpeg2k, |name| match name {
        "jp2_header_only.jp2" => Want::Headline,
        _ => Want::Python { tolerance: if name.starts_with("jp2_lossy_") { 2 } else { 0 } },
    });
    assert!(read.len() >= 46, "only {} fixtures", read.len());
}

/// A picture with a profile keeps its own colours, and the profile goes with
/// it, as every other kind's does: the window and the export convert. Python's
/// decoder makes sRGB of it, and forgets the profile. Converted, the pixels
/// are the same.
#[test]
fn a_profile_stays_with_the_picture() {
    for (name, without) in [("jp2_icc_adobe.jp2", "jp2_rgb.jp2"), ("jp2_icc_sub420.jp2", "jp2_sub420.j2k")] {
        let (store, mut px, outcome) = load(&fixture::dir().join(name), PLENTY).unwrap();
        assert_eq!(outcome.warning, None);
        let (plain, bare, _) = load(&fixture::dir().join(without), PLENTY).unwrap();
        assert!(px == bare, "{name}: the pixels are the file's");
        assert_eq!(plain.header().icc, None);
        let icc = store.header().icc.clone().expect("a profile");
        let to_srgb = colour::plan(Some(&icc), false).unwrap().expect("Adobe RGB is not sRGB");
        to_srgb.convert(&mut px).unwrap();
        let python = fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        let off = px.iter().zip(&python).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(off <= 2, "{name}: {off} levels from Python's");
    }
}

/// CIELab, in the usual ranges and in the file's own: the picture it was made
/// of, and Python's, whose Little CMS has other roundings. (Python says 16
/// bits of them all: that is what it converts to. Of 12 bits it takes the
/// numbers for 16-bit ones, and shows them nearly black.)
#[test]
fn lab_is_the_picture() {
    let whole = fs::read(fixture::dir().join("jp2_rgb.jp2.rgb")).unwrap();
    let off = |a: &[u8], b: &[u8]| {
        let each = || a.iter().zip(b).map(|(a, b)| a.abs_diff(*b));
        (each().max().unwrap(), each().map(f64::from).sum::<f64>() / a.len() as f64)
    };
    for (name, bits) in [("jp2_own_lab8.jp2", 8), ("jp2_own_lab_ranges.jp2", 8), ("jp2_own_lab12.jp2", 12), ("jp2_own_lab16.jp2", 16)] {
        let (store, px, outcome) = load(&fixture::dir().join(name), PLENTY).unwrap();
        assert_eq!((store.header().bits, outcome.warning, &store.header().icc), (bits, None, &None), "{name}");
        let python = fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        let (from_it, from_python) = (off(&px, &whole), off(&px, &python));
        println!("{name}: {from_it:?} from the picture, {from_python:?} from Python's");
        // (Near black a step of 8 bits is up to 14 levels.)
        assert!(from_it.1 < 1.0 && (bits == 8 || from_it.0 <= 2), "{name}: {from_it:?}");
        assert_eq!(from_python.0 <= 1, bits != 12, "{name}: {from_python:?}");
    }
}

/// Colour differences in every subsampling: the picture they were made of, but
/// for what halving its colour takes. (4:4:0 and 4:1:1 imagecodecs refuses;
/// Python has Pillow read them, whose rounding is another.)
#[test]
fn halved_colour_is_the_picture() {
    let whole = fs::read(fixture::dir().join("jp2_rgb.jp2.rgb")).unwrap();
    let mean = |px: &[u8]| {
        let off = |x: usize, y: usize, c: usize| px[(y * 210 + x) * 3 + c].abs_diff(whole[(y * 211 + x) * 3 + c]) as f64;
        (0..156 * 210 * 3).map(|i| off(i / 3 % 210, i / 630, i % 3)).sum::<f64>() / (156.0 * 210.0 * 3.0)
    };
    for name in ["jp2_sub420.j2k", "jp2_sub422.j2k", "jp2_sycc420.jp2", "jp2_own_sub440.j2k", "jp2_own_sub411.j2k"] {
        let (store, px, outcome) = load(&fixture::dir().join(name), PLENTY).unwrap();
        assert_eq!((store.header().width, store.header().height, outcome.warning), (210, 156, None));
        let python = mean(&fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap());
        println!("{name}: {:.2} levels from the picture, Python {python:.2}", mean(&px));
        assert!(mean(&px) < 6.0 && mean(&px) < python + 0.01, "{name}: {}", mean(&px));
    }
}

/// Tiles that begin between two samples of the halved colour: the pixels there
/// take theirs from the tile before (Python has a seam of one pixel when they
/// don't), and a tile may have none at all. As the picture without tiles.
#[test]
fn tiles_of_any_size_take_their_colour_from_the_whole_picture() {
    let mut dice = Dice(0x1234_5678_9abc_def1);
    for (dx, dy) in [(2, 2), (2, 1), (1, 2), (4, 1), (3, 3)] {
        for (from, tile) in [
            ((0, 0), (65, 65)),
            ((0, 0), (299, 209)),
            ((0, 0), (33, 210)),
            // As a crop without loss leaves it.
            ((255, 0), (256, 256)),
            ((0, 255), (256, 256)),
            ((255, 255), (256, 256)),
            ((511, 3), (512, 512)),
            ((254, 0), (256, 256)),
        ] {
            let mut spec = Spec::new(from.0 + 300, from.1 + 210);
            (spec.x0, spec.y0) = from;
            (spec.tile, spec.resolutions) = (Some(tile), 1);
            let (luma, blue) = (plane(&mut dice, &spec, 1, 1, 8, false), plane(&mut dice, &spec, dx, dy, 8, false));
            let red = plane(&mut dice, &spec, dx, dy, 8, false);
            let file = encode(&spec, &[luma, blue, red]).unwrap();
            let name = format!("astride_{dx}{dy}_{}_{}_{}.j2k", from.0, from.1, tile.0);
            assert_eq!(against_openjpeg(&name, &file, &spec, None).0, 0, "{name}");
        }
    }
}

/// A component of which many tiles have no sample, though they have rows.
#[test]
fn a_tile_may_have_no_sample_of_a_component() {
    let mut dice = Dice(0x7777_1234_9abc_def1);
    let mut spec = Spec::new(211, 157);
    (spec.tile, spec.resolutions) = (Some((64, 48)), 1);
    let steps = [(1, 1), (1, 1), (119, 1), (1, 153)];
    let planes = steps.map(|(dx, dy)| plane(&mut dice, &spec, dx, dy, 8, false));
    for used in [&planes[..3], &[planes[0].clone(), planes[3].clone(), planes[2].clone()]] {
        let file = encode(&spec, used).unwrap();
        assert_eq!(against_openjpeg("few_samples.j2k", &file, &spec, None).0, 0);
    }
}

/// A picture of one colour is a few hundred bytes, whatever its size.
#[test]
fn a_blank_picture_of_any_size_opens() {
    const SIDE: u32 = 14_000;
    let row = vec![128u8; SIDE as usize * 3];
    let path = temp("blank.jp2");
    // (Every row of the view is the same one.)
    let blank = View { data: &row, stride: 0, w: SIDE, h: SIDE };
    extra::save(&path, "jp2", &Page { lossless: true, threads: 8, ..Page::new(Pixels::Plain(blank)) }).unwrap();
    assert!(fs::metadata(&path).unwrap().len() < 400);
    let store = Store::open(&path, PLENTY).unwrap();
    let (mut frame, outcome) = store.load_frame().unwrap();
    assert_eq!(outcome.warning, None);
    assert!(frame.rows().iter().all(|&v| v == 128));
    drop(frame);
    // Without its end it may be anything that was cut short.
    let whole = fs::read(&path).unwrap();
    fs::write(&path, &whole[..whole.len() - 2]).unwrap();
    assert_eq!(Store::open(&path, PLENTY).err().unwrap().kind, ErrorKind::Damaged);
    let _ = fs::remove_file(&path);
}

/// A sink that keeps the look a load gives.
struct Watch<'a> {
    frame: &'a Frame,
    store: &'a Store,
    seen: Mutex<Option<Arc<Coarse>>>,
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
        *self.seen.lock().unwrap() = self.store.status().coarse();
    }
}

fn look_of(name: &str, file: &[u8]) -> Option<Arc<Coarse>> {
    let path = temp(name);
    fs::write(&path, file).unwrap();
    let store = Store::open(&path, PLENTY).unwrap();
    let frame = store.frame().unwrap();
    let sink = Watch { frame: &frame, store: &store, seen: Mutex::new(None) };
    assert_eq!(store.load(&sink).unwrap().warning, None);
    let _ = fs::remove_file(&path);
    sink.seen.into_inner().unwrap()
}

/// The look has a column and a row more than there are samples for it when
/// the picture doesn't begin at an eighth of the grid: they are as those
/// beside them, not white.
#[test]
fn the_look_goes_to_the_edge() {
    for from in [(0, 0), (5, 3), (7, 0), (0, 1)] {
        let mut spec = Spec::new(from.0 + 1700, from.1 + 1300);
        (spec.x0, spec.y0) = from;
        let dark = Plane { dx: 1, dy: 1, w: 1700, h: 1300, bits: 8, signed: false, data: vec![40; 1700 * 1300] };
        let look = look_of(&format!("edge{}_{}.j2k", from.0, from.1), &encode(&spec, &[dark]).unwrap()).expect("a look");
        assert_eq!((look.width, look.height), (213, 163));
        assert!(look.rgb.iter().all(|v| v.abs_diff(40) < 3), "{from:?}");
    }
}

/// What lies between two colours of a palette is any colour: there is no look
/// at such a picture.
#[test]
fn a_palette_has_no_look() {
    const SIDE: u32 = 1600;
    let small = fs::read(fixture::dir().join("jp2_palette.jp2")).unwrap();
    let at = |name: &[u8; 4]| small.windows(4).position(|b| b == name).unwrap() + 4;
    let numbers: Vec<i32> = (0..SIDE * SIDE).map(|i| (i % SIDE / 200 + i / SIDE / 200) as i32).collect();
    let plane = Plane { dx: 1, dy: 1, w: SIDE as usize, h: SIDE as usize, bits: 8, signed: false, data: numbers };
    let stream = encode(&Spec::new(SIDE, SIDE), &[plane]).unwrap();
    assert!(look_of("grey.j2k", &stream).is_some());
    let (size, start) = (at(b"ihdr"), at(b"jp2c"));
    let mut file = small[..start].to_vec();
    file[size..size + 8].copy_from_slice(&[SIDE, SIDE].map(u32::to_be_bytes).concat());
    // (To the end of the file.)
    file[start - 8..start - 4].fill(0);
    assert!(look_of("palette.jp2", &[file, stream].concat()).is_none());
}

/// Python's reader knows nothing of it.
#[test]
fn the_resolution_is_read() {
    let name = "jp2_own_resolution.jp2";
    assert!(fixture::expect(name).at("ppi").is_null());
    let (store, px, _) = load(&fixture::dir().join(name), PLENTY).unwrap();
    // 720 / 254 * 10^2 pixels a metre, for a display; what the camera had comes second.
    assert!((store.header().ppi.unwrap() - 720.0 / 254.0 * 2.54).abs() < 1e-9, "{:?}", store.header().ppi);
    assert!(px == fs::read(fixture::dir().join("jp2_rgb.jp2.rgb")).unwrap());
}

/// What a cut file still holds is shown, with a warning: Python refuses it.
#[test]
fn a_cut_file_shows_what_it_has() {
    for (name, whole) in [("jp2_own_cut.jp2", "jp2_rgb.jp2.rgb"), ("jp2_own_tiles_cut.j2k", "jp2_tiles.jp2.rgb")] {
        let e = fixture::expect(name);
        assert_eq!(e.at("error_type").str(), Some("Unreadable"), "{name}");
        let (store, px, outcome) = load(&fixture::dir().join(name), PLENTY).unwrap();
        assert_eq!(outcome.warning.as_deref(), Some(messages::INCOMPLETE), "{name}");
        let want = fs::read(fixture::dir().join(whole)).unwrap();
        let w = store.header().width as usize * 3;
        let rows: Vec<f64> = (px.chunks_exact(w).zip(want.chunks_exact(w)))
            .map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / w as f64)
            .collect();
        if name.ends_with("j2k") {
            // Tiles of 48 rows: the first two rows of them are whole, the last is missing.
            assert!(rows[..48].iter().all(|r| *r == 0.0), "{name}");
            assert!(px[px.len() - w..].iter().all(|v| *v == 255), "{name}: the page where a tile is missing");
        } else {
            // One tile, resolution after resolution: all of it, less sharp.
            let mean = rows.iter().sum::<f64>() / rows.len() as f64;
            assert!(mean > 0.0 && mean < 20.0, "{name}: {mean}");
        }
    }
}

/// A few hundred bytes that promise a huge picture are refused before any
/// memory is taken for it.
#[test]
fn a_promise_of_a_huge_picture_is_refused() {
    let small = fs::read(fixture::dir().join("jp2_rgb.j2k")).unwrap();
    let with = |w: u32, h: u32, tile_w: u32, tile_h: u32| {
        let mut d = small[..200].to_vec();
        for (at, v) in [(8, w), (12, h), (24, tile_w), (28, tile_h)] {
            d[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        d
    };
    let path = temp("promise.j2k");
    for (w, h, tw, th) in [
        (100_000, 100_000, 100_000, 100_000),
        (100_000, 100_000, 1, 1),
        (100_000, 100_000, 256, 256),
        (i32::MAX as u32, 1, i32::MAX as u32, 1),
        (i32::MAX as u32, i32::MAX as u32, 1 << 20, 1 << 20),
        (u32::MAX, u32::MAX, u32::MAX, u32::MAX),
    ] {
        fs::write(&path, with(w, h, tw, th)).unwrap();
        tries::within(&format!("{w} x {h}, tiles {tw} x {th}"), Duration::from_millis(500), 1, || {
            let started = Instant::now();
            let e = Store::open(&path, PLENTY).err().unwrap_or_else(|| panic!("{w} x {h} opened"));
            let took = started.elapsed();
            assert!(matches!(e.kind, ErrorKind::Damaged | ErrorKind::TooBig | ErrorKind::Unreadable | ErrorKind::Memory), "{e:?}");
            println!("{w} x {h}, tiles {tw} x {th}: {:?} in {took:?}", e.kind);
            Some(took)
        });
    }
    let _ = fs::remove_file(&path);
}

/// Files of every kind, chosen at random: sizes, places on the grid, tiles,
/// depths, signs, subsampling, both wavelets, code block sizes and styles,
/// layers, progressions, precincts, regions of interest.
#[test]
fn every_kind_that_openjpeg_writes() {
    let many = std::env::var("DFV_JP2_KINDS").ok().and_then(|n| n.parse().ok()).unwrap_or(400usize);
    let from = std::env::var("DFV_JP2_FROM").ok().and_then(|n| n.parse().ok()).unwrap_or(0usize);
    let (mut written, mut exact, mut wrong) = (0, 0, 0);
    for i in from..from + many {
        let mut dice = Dice(0x2545_f491_4f6c_dd1d ^ (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let (w, h) = (1 + dice.below(300) as u32, 1 + dice.below(200) as u32);
        let mut spec = Spec::new(w, h);
        // Whether all components have the same grid and depth.
        let alike = dice.one_in(2);
        if dice.one_in(3) {
            // (Subsampled, OpenJPEG's encoder reads past the end of a picture
            // that doesn't begin at a sample of every component.)
            let step = if alike { 1 } else { 6 };
            (spec.x0, spec.y0) = (dice.below(90) as u32 / step * step, dice.below(90) as u32 / step * step);
            (spec.x1, spec.y1) = (spec.x0 + w, spec.y0 + h);
        }
        if dice.one_in(3) {
            // (Most begin at a sample of every component; else a pixel or two
            // belong to one of the tile before.)
            let step = if dice.one_in(3) { 1 } else { 6 };
            let from = |d: &mut Dice, most: u32| d.below((most / step) as usize + 1) as u32 * step;
            spec.tile_from = (from(&mut dice, spec.x0), from(&mut dice, spec.y0));
            let to = |from: u32, own: u32, more: usize| (from - own + 16 + more as u32).div_ceil(step) * step;
            spec.tile = Some((to(spec.x0, spec.tile_from.0, dice.below(200)), to(spec.y0, spec.tile_from.1, dice.below(150))));
        }
        spec.reversible = dice.one_in(2);
        let count = dice.of(&[1usize, 1, 2, 3, 3, 3, 4]);
        spec.mct = alike && count >= 3 && dice.one_in(2);
        // (OpenJPEG's encoder reads past a resolution without rows: as many as
        // the smallest tile has rows and columns for.)
        let least = |from: u32, own: u32, to: u32, step: u32| {
            let edges = (own..to).step_by(step as usize).map(|e| e.max(from)).chain([to]);
            edges.clone().zip(edges.skip(1)).map(|(a, b)| b - a).min().unwrap()
        };
        let (tile_w, tile_h) = spec.tile.unwrap_or((spec.x1, spec.y1));
        let side = least(spec.x0, spec.tile_from.0, spec.x1, tile_w).min(least(spec.y0, spec.tile_from.1, spec.y1, tile_h));
        // (Every third column at most has a sample.)
        let side = if alike { side } else { side / 3 };
        spec.resolutions = 1 + dice.below(8.min(side.max(1).ilog2() as usize + 1)) as u32;
        spec.block = dice.of(&[(64, 64), (64, 64), (32, 32), (4, 4), (16, 64), (1024, 4), (4, 1024), (8, 512)]);
        if dice.one_in(2) {
            // (OpenJPEG's encoder writes past its room for a small block when
            // the passes end one by one: such styles where all blocks are big.)
            spec.style = dice.of(&[0, 2, 8, 10]);
            if alike && dice.one_in(2) {
                spec.resolutions = 1 + dice.below(3) as u32;
                let size = |d: &mut Dice| 128 * (1 + d.below(2) as u32);
                (spec.x0, spec.y0, spec.tile, spec.tile_from) = (0, 0, None, (0, 0));
                (spec.x1, spec.y1) = (size(&mut dice), size(&mut dice));
                spec.block = dice.of(&[(32, 32), (16, 32), (32, 16)]);
                spec.style = dice.below(64) as u32;
            }
        }
        spec.progression = dice.below(5) as i32;
        if dice.one_in(4) && spec.style & !10 == 0 {
            spec.precincts = (0..1 + dice.below(3)).map(|_| (32 << dice.below(4), 32 << dice.below(4))).collect();
        }
        spec.markers = dice.one_in(4);
        if dice.one_in(6) && spec.precincts.is_empty() && spec.progression == 1 {
            spec.parts = Some(b'R');
        }
        match dice.below(if spec.reversible { 5 } else { 3 }) {
            0 => spec.rates = vec![40.0, 10.0, dice.of(&[1.0, 4.0])],
            1 => spec.rates = vec![dice.of(&[2.0, 8.0, 30.0])],
            2 => spec.qualities = vec![dice.of(&[30.0, 40.0, 55.0])],
            _ => {}
        }
        let (bits, signed) = (dice.of(&[8, 8, 8, 1, 4, 7, 10, 12, 16, 16]), dice.one_in(5));
        if dice.one_in(8) {
            spec.roi = Some((0, 1 + dice.below(8) as u32));
        }
        let planes: Vec<Plane> = (0..count)
            .map(|c| {
                let step = |d: &mut Dice| if alike || c == 0 { 1 } else { 1 + d.below(3) as u32 };
                let (dx, dy) = (step(&mut dice), step(&mut dice));
                let bits = if alike { bits } else { dice.of(&[bits, 8, 5]) };
                plane(&mut dice, &spec, dx, dy, bits, signed)
            })
            .collect();
        if planes.iter().any(|p| p.w == 0 || p.h == 0) {
            continue;
        }
        if std::env::var_os("DFV_TEST_OPJ").is_some() {
            eprintln!("file {i}: {spec:?}");
        }
        let Some(file) = encode(&spec, &planes) else { continue };
        // (Some of its own files it can't read back.)
        let Some(theirs) = decode(&file, false) else { continue };
        written += 1;
        // (Of a bare codestream one more than the colours is transparency.)
        let alpha = [2, 4].contains(&count).then_some(count - 1).filter(|&a| theirs[a].data.iter().any(|&v| v as i64 + if theirs[a].signed { 1 << (theirs[a].bits - 1) } else { 0 } != 0));
        let (off, _) = against_openjpeg(&format!("kind{i}.j2k"), &file, &spec, alpha);
        let depths: Vec<_> = planes.iter().map(|p| (p.dx, p.dy, p.bits, p.signed)).collect();
        // (Of a level in a colour difference, up to two are made, and one of the luminance's.)
        let near = if spec.reversible { 0 } else if halved(&planes) { 3 } else { 1 };
        // (One level of a sample of few bits is many of 8.)
        let coarse = planes.iter().map(|p| if p.bits < 8 { 255 / ((1 << p.bits) - 1) + (p.bits > 1) as i32 } else { 1 }).max().unwrap() as u8;
        if off > near * coarse {
            println!("file {i}: {off} levels off\n{spec:?}\n{depths:?}");
            wrong += 1;
        }
        exact += (off == 0) as usize;
    }
    println!("{written} files, {exact} the very same, {wrong} wrong");
    assert_eq!(wrong, 0);
    assert!(written > many * 3 / 4);
}
