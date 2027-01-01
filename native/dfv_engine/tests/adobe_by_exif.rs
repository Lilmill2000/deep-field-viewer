//! Photos in Adobe RGB of which only EXIF says so (PHASE6_DESIGN 6.4, C1):
//! `colour::adobe_rgb` as the readers of JPEG, of TIFF and of a camera RAW's
//! preview ask it.
//!
//! - Every combination of ColorSpace, the interoperability index and a profile, in
//!   both byte orders.
//! - The picture is then in every way the one that has the profile in its file:
//!   the pixels, and every saved file, byte for byte. Any other is what it was.
//! - A RAW whose sensor data is damaged: its preview's colours, as it is drawn first.
//! - Damaged directories: 2,000 changed at random, as a JPEG's and a RAW's (every
//!   eighth as a TIFF's), and some made to lead astray.
//!
//! On the screen: `dfv_app`, viewer/colour.rs. The program's own files as other
//! programs read them: tests_native/test_adobe_rgb.py.

#[path = "common/blocks.rs"]
mod blocks;
#[path = "common/raws.rs"]
mod raws;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blocks::{Order, Tag};
use dfv_engine::colour::adobe_rgb::{is_of, PROFILE};
use dfv_engine::colour::plan;
use dfv_engine::export::colour_plan::srgb_profile_bytes;
use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, extra, formats, jpeg, Colour, Request};
use dfv_engine::jpeg::segments::read_header;
use dfv_engine::raw_preview::find_in;
use dfv_engine::{Budget, How, Store};

static NEVER: AtomicI32 = AtomicI32::new(0);
const BUDGET: Budget = Budget { ram: 2 << 30, workers: 4 };
const ORDERS: [Order; 2] = [Order { little: true }, Order { little: false }];
const SPACES: [Option<u16>; 7] = [None, Some(0), Some(1), Some(2), Some(0xFFFD), Some(0xFFFE), Some(0xFFFF)];
const INDEXES: [Option<&str>; 4] = [None, Some("R98"), Some("R03"), Some("THM")];

/// The rule, as the design has it.
fn adobe(space: Option<u16>, index: Option<&str>) -> bool {
    space == Some(2) || (space, index) == (Some(0xFFFF), Some("R03"))
}

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        let d = std::env::temp_dir().join(format!("dfv-adobe-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Folder(d)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `tags` as the first directory of a TIFF structure, the EXIF directory it
/// leads to, and the interoperability one: where the three are, too.
fn structure(o: Order, tags: &[Tag], space: Option<u16>, index: Option<&str>) -> (Vec<u8>, [usize; 3]) {
    let mut out = if o.little { b"II*\0".to_vec() } else { b"MM\0*".to_vec() };
    out.extend(o.n32(8));
    let mut main = tags.to_vec();
    main.push(o.long(0x8769, &[0]));
    main.sort_by_key(|t| t.0);
    let main = o.dir(&mut out, &main, 0);
    let mut exif = vec![o.raw(0x9000, b"0232")];
    exif.extend(space.map(|v| o.short(0xA001, &[v])));
    exif.extend(index.map(|_| o.long(0xA005, &[0])));
    let exif = o.dir(&mut out, &exif, 0);
    o.patch(&mut out, main, 0x8769, exif);
    let mut interop = 0;
    if let Some(index) = index {
        interop = o.dir(&mut out, &[o.text(1, index), o.raw(2, b"0100")], 0);
        o.patch(&mut out, exif, 0xA005, interop);
    }
    (out, [main, exif, interop])
}

fn block(o: Order, space: Option<u16>, index: Option<&str>) -> Vec<u8> {
    structure(o, &[o.short(0x0112, &[1])], space, index).0
}

fn segment(marker: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    [&[0xFF, marker], &(body.len() as u16 + 2).to_be_bytes()[..], &body].concat()
}

/// Just enough of a JPEG for its header: a frame of so many colours, and a scan.
fn head(bands: u8) -> Vec<u8> {
    let each: Vec<u8> = (1..=bands).flat_map(|c| [c, 0x11, 0]).collect();
    let scan: Vec<u8> = (1..=bands).flat_map(|c| [c, 0]).collect();
    [segment(0xC0, &[&[8, 0, 16, 0, 16, bands], &each]), segment(0xDA, &[&[bands], &scan, &[0, 63, 0]])].concat()
}

/// `rest`, a JPEG without its first two bytes, with these before it.
fn with(rest: &[u8], exif: Option<&[u8]>, icc: Option<&[u8]>) -> Vec<u8> {
    let exif = exif.map_or(vec![], |b| segment(0xE1, &[b"Exif\0\0", b]));
    let icc = icc.map_or(vec![], |b| segment(0xE2, &[b"ICC_PROFILE\0\x01\x01", b]));
    [&[0xFF, 0xD8], &exif[..], &icc, rest].concat()
}

/// Colours all over the cube, strong ones among them.
fn picture(w: u32, h: u32) -> Vec<u8> {
    (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x * 3 + y * 5) % 256) as u8])).collect()
}

/// A photo as `with` takes it: with no segment that says anything.
fn photo(d: &Folder, w: u32, h: u32) -> Vec<u8> {
    let (at, px) = (d.0.join("photo"), picture(w, h));
    jpeg::write(&at, &View { data: &px, stride: w as usize * 3, w, h }, 92, (1, 1), None, 300.0, 2, &NEVER).unwrap();
    let file = fs::read(at).unwrap();
    // (The first segment has the resolution.)
    assert_eq!(file[2..4], [0xFF, 0xE1]);
    file[4 + u16::from_be_bytes([file[4], file[5]]) as usize..].to_vec()
}

/// A TIFF of three bytes a pixel.
fn tiff(o: Order, w: u32, h: u32, space: Option<u16>, index: Option<&str>, icc: Option<&[u8]>) -> Vec<u8> {
    let long = |tag, v| o.long(tag, &[v]);
    let mut tags = vec![long(256, w), long(257, h), o.short(258, &[8, 8, 8]), o.short(259, &[1]), o.short(262, &[2])];
    tags.extend([long(273, 0), o.short(277, &[3]), long(278, h), long(279, w * h * 3)]);
    tags.extend(icc.map(|b| o.raw(34675, b)));
    let (mut out, at) = structure(o, &tags, space, index);
    let start = out.len();
    o.patch(&mut out, at[0], 273, start);
    out.extend(picture(w, h));
    out
}

/// A camera RAW as far as its preview goes: `jpeg`, and what else the first
/// directory says.
fn raw(o: Order, jpeg: &[u8], space: Option<u16>, index: Option<&str>, more: &[Tag]) -> Vec<u8> {
    let mut tags = vec![o.short(0x0112, &[1]), o.long(0x0201, &[0]), o.long(0x0202, &[jpeg.len() as u32])];
    tags.extend_from_slice(more);
    let (mut out, at) = structure(o, &tags, space, index);
    let start = out.len();
    o.patch(&mut out, at[0], 0x0201, start);
    out.extend(jpeg);
    out
}

fn icc_of(store: &Store) -> Option<Vec<u8>> {
    store.header().icc.clone()
}

fn opened(path: &Path, bytes: &[u8]) -> Store {
    fs::write(path, bytes).unwrap();
    Store::open(path, BUDGET).unwrap()
}

fn pixels(store: Store) -> Vec<u8> {
    let store = Arc::new(store);
    let frame = store.frame().unwrap();
    store.load(&frame).unwrap();
    assert!(store.status().error().is_none());
    let row = frame.width() as usize * 3;
    // SAFETY: the load has ended.
    let rows = unsafe { frame.rows_shared() };
    rows.chunks(frame.stride()).take(frame.height() as usize).flat_map(|r| &r[..row]).copied().collect()
}

#[test]
fn every_combination() {
    let d = Folder::new("all");
    let photo = photo(&d, 40, 30);
    let profiles = [None, Some(&PROFILE[..]), Some(srgb_profile_bytes()), Some(b"no profile at all".as_slice())];
    let mut tried = 0;
    for icc in profiles {
        let own = icc.map(<[u8]>::to_vec);
        for bands in [1, 3, 4] {
            let facts = read_header(&with(&head(bands), None, icc)).unwrap().facts;
            assert_eq!((facts.icc, facts.colours_given), (own.clone(), own.is_some()), "no EXIF");
        }
        for (o, space, index) in ORDERS.iter().flat_map(|&o| SPACES.iter().flat_map(move |&s| INDEXES.iter().map(move |&i| (o, s, i)))) {
            let of = format!("{space:?} {index:?}, little {}, a profile of {:?}", o.little, icc.map(<[u8]>::len));
            let is = adobe(space, index);
            let want = own.clone().or(is.then(|| PROFILE.to_vec()));
            let block = block(o, space, index);
            for bands in [1, 3, 4] {
                let facts = read_header(&with(&head(bands), Some(&block), icc)).unwrap().facts;
                // (Neither one grey channel nor four inks have Adobe RGB's primaries.)
                assert_eq!(facts.icc, if bands == 3 { want.clone() } else { own.clone() }, "{bands} colours, {of}");
                assert_eq!(facts.colours_given, own.is_some() || bands == 3 && space.is_some(), "{of}");
            }
            let store = opened(&d.0.join("a.jpg"), &with(&photo, Some(&block), icc));
            assert_eq!(icc_of(&store), want, "JPEG, {of}");
            assert_eq!(is_of(store.header()), want.as_deref() == Some(&PROFILE));
            let store = opened(&d.0.join("a.tif"), &tiff(o, 40, 30, space, index, icc));
            assert_eq!(icc_of(&store), want, "TIFF, {of}");

            // A RAW's preview: what it says itself goes first, then a DNG's own tag (sRGB
            // where a DNG has none), then the RAW's EXIF.
            for (own_exif, dng, preview_space) in [
                (None, false, None),
                (Some(1), false, None),
                (Some(2), false, None),
                (Some(2), true, Some(2)),
                (None, false, Some(3)),
                (None, true, None),
                (None, true, Some(0)),
                (None, true, Some(2)),
                (None, true, Some(3)),
            ] {
                let own_block = own_exif.map(|s| self::block(o, Some(s), None));
                let jpeg = with(&photo, own_block.as_deref(), icc);
                let mut more: Vec<Tag> = preview_space.map(|s| o.long(0xC71A, &[s])).into_iter().collect();
                more.extend(dng.then(|| (0xC612, 1, 4, vec![1, 4, 0, 0])));
                let file = raw(o, &jpeg, space, index, &more);
                let found = find_in(&file).unwrap();
                let is = match (own_exif, preview_space) {
                    (Some(own), _) => own == 2,
                    (_, Some(1..)) => preview_space == Some(3),
                    (_, None) if dng => false,
                    _ => is,
                };
                let path = d.0.join("a.nef");
                fs::write(&path, &file).unwrap();
                let store = Store::open_preview(&path, &found, BUDGET).unwrap();
                assert_eq!(icc_of(&store), own.clone().or(is.then(|| PROFILE.to_vec())), "RAW, {own_exif:?} {dng} {preview_space:?}, {of}");
                tried += 1;
            }
        }
    }
    assert_eq!(tried, 4 * 2 * 7 * 4 * 9);

    // A grey picture's numbers mean the same in every kind: no profile.
    let (o, r03) = (ORDERS[0], block(ORDERS[0], Some(0xFFFF), Some("R03")));
    let store = opened(&d.0.join("grey.jpg"), &with(&head(1), Some(&r03), None));
    assert_eq!((store.header().grey, icc_of(&store)), (true, None));
    let (path, file) = (d.0.join("grey.nef"), raw(o, &with(&head(1), None, None), Some(0xFFFF), Some("R03"), &[]));
    let found = find_in(&file).unwrap();
    fs::write(&path, &file).unwrap();
    let store = Store::open_preview(&path, &found, BUDGET).unwrap();
    assert_eq!((found.adobe_rgb, store.header().grey, icc_of(&store)), (Some(true), true, None));
}

/// A profile that is damaged is one, too: EXIF isn't asked.
#[test]
fn a_damaged_profile_counts_as_one() {
    let d = Folder::new("damaged");
    let o = ORDERS[0];
    let r03 = block(o, Some(0xFFFF), Some("R03"));
    // The second part of two, a part numbered 0, one with nothing in it.
    for part in [&b"ICC_PROFILE\0\x02\x02the second part"[..], b"ICC_PROFILE\0\0\x01numbered from 0", b"ICC_PROFILE\0\x01\x01"] {
        let file = with(&[segment(0xE2, &[part]), head(3)].concat(), Some(&r03), None);
        let facts = read_header(&file).unwrap().facts;
        assert_eq!((facts.icc, facts.colours_given), (None, true), "{part:?}");
    }
    // A TIFF's, where none can be.
    let mut file = tiff(o, 40, 30, Some(0xFFFF), Some("R03"), Some(&PROFILE));
    o.patch(&mut file, 8, 34675, 4);
    assert_eq!(icc_of(&opened(&d.0.join("a.tif"), &file)), None);
}

/// A DNG whose sensor data can't be read: `jpeg`, its preview, in the colours
/// `space` (PreviewColorSpace) stands in for it.
fn damaged_dng(jpeg: &[u8], (w, h): (u32, u32), space: u32) -> Vec<u8> {
    let o = ORDERS[0];
    let ratios = |tag, kind, v: &[i32]| (tag, kind, v.len() as u32, v.iter().flat_map(|v| [v.to_le_bytes(), 10000i32.to_le_bytes()].concat()).collect::<Vec<u8>>());
    let sensor = vec![
        o.long(254, &[0]),
        o.long(256, &[w]),
        o.long(257, &[h]),
        o.short(258, &[16]),
        o.short(259, &[7]),
        o.short(262, &[32803]),
        o.long(273, &[0]),
        o.short(277, &[1]),
        o.long(278, &[h]),
        o.long(279, &[5000]),
        o.short(33421, &[2, 2]),
        (33422, 1, 4, vec![0, 1, 1, 2]),
        o.long(50717, &[15000]),
    ];
    let more = [
        o.long(254, &[1]),
        o.text(271, "DFV"),
        o.text(272, "Test"),
        o.long(330, &[0]),
        (50706, 1, 4, vec![1, 4, 0, 0]),
        o.text(50708, "DFV Test"),
        ratios(50721, 10, &[32405, -15371, -4985, -9693, 18760, 416, 556, -2040, 10572]),
        ratios(50728, 5, &[10000; 3]),
        o.short(50778, &[21]),
        o.long(0xC71A, &[space]),
    ];
    let mut out = raw(o, jpeg, Some(1), Some("R98"), &more);
    let (at, junk) = (o.dir(&mut out, &sensor, 0), 0x55);
    let start = out.len();
    o.patch(&mut out, at, 273, start);
    out.resize(start + 5000, junk);
    let main = 8;
    o.patch(&mut out, main, 330, at);
    out
}

/// The camera's preview that stands in for damaged sensor data has the colours
/// it had when it was drawn first; and is saved in them, as sRGB.
#[test]
fn a_raw_whose_sensor_data_is_damaged() {
    let d = Folder::new("rescue");
    let (w, h) = (1200, 800);
    let photo = photo(&d, w, h);
    let how = How { camera_preview: true, ..How::default() };
    let both = |path: &Path| {
        let first = Store::open_how(path, BUDGET, how).unwrap();
        let (icc, grey) = (icc_of(&first), first.header().grey);
        let mut first = pixels(first);
        if let Some(to) = plan(icc.as_deref(), grey).unwrap() {
            to.convert(&mut first).unwrap();
        }
        let store = Arc::new(Store::open(path, BUDGET).unwrap());
        assert_eq!((store.header().kind, icc_of(&store)), (dfv_engine::Kind::Raw, None));
        let frame = store.frame().unwrap();
        let outcome = store.load(&frame).unwrap();
        assert!(outcome.how.starts_with("the camera's preview, "), "{path:?}: {}", outcome.how);
        // SAFETY: the load has ended.
        let then = unsafe { frame.rows_at(0, frame.height()) }.to_vec();
        (icc, first, then)
    };
    let mut seen = vec![];
    // (By the DNG's own tag, and by a profile in the preview.)
    for (name, icc, space, is) in [("tag", None, 3, true), ("profile", Some(&PROFILE[..]), 2, true), ("srgb", None, 2, false)] {
        let path = d.0.join(format!("{name}.dng"));
        fs::write(&path, damaged_dng(&with(&photo, None, icc), (w, h), space)).unwrap();
        let (icc, first, then) = both(&path);
        assert_eq!(icc.as_deref(), is.then_some(&PROFILE[..]), "{name}");
        assert!(first == then, "{name}: drawn first in other colours");
        seen.push(then);
    }
    assert!(seen[0] == seen[1] && seen[0] != seen[2]);

    // A camera's own file, whose EXIF is made to say it.
    let Some(sample) = raws::sample("canon_eos_700d.cr2") else { return };
    let mut file = fs::read(sample).unwrap();
    let index = file.windows(4).position(|w| w == b"R98\0").unwrap();
    file[index..index + 3].copy_from_slice(b"R03");
    let at = file.len() * 6 / 10;
    file[at..at + 200].fill(0x55);
    let path = d.0.join("damaged.cr2");
    fs::write(&path, &file).unwrap();
    let (icc, first, then) = both(&path);
    assert_eq!(icc.as_deref(), Some(&PROFILE[..]));
    assert!(first == then, "drawn first in other colours");
}

/// The same pixels, and the same files in every format, as when the profile is
/// in the file; and with EXIF that says nothing of the kind, as without EXIF.
#[test]
fn as_if_the_profile_were_there() {
    let d = Folder::new("same");
    let photo = photo(&d, 200, 150);
    let o = ORDERS[0];
    let r03 = block(o, Some(0xFFFF), Some("R03"));
    let file = |name: &str, bytes: Vec<u8>| {
        let path = d.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    };
    let by_exif = file("exif.jpg", with(&photo, Some(&r03), None));
    let by_profile = file("profile.jpg", with(&photo, Some(&r03), Some(&PROFILE)));
    let plain = file("plain.jpg", with(&photo, None, None));
    let alone = file("alone.jpg", with(&photo, Some(&block(o, Some(0xFFFF), Some("R98"))), None));
    let open = |path: &Path| Store::open(path, BUDGET).unwrap();
    let seen = pixels(open(&plain));
    for path in [&by_exif, &by_profile, &alone] {
        assert!(pixels(open(path)) == seen, "{path:?}");
    }
    let save = |from: &Path, key: &str, colour| {
        let store = Arc::new(Store::open_to_save(from, BUDGET, How::default()).unwrap());
        let (to, req) = (d.0.join("to"), Request { threads: 2, colour, ..Request::new(formats::save(key).unwrap()) });
        let saved = export::save(&store, &req, &to, &NEVER).unwrap();
        (fs::read(&to).unwrap(), saved.colour)
    };
    let mut keys: Vec<&str> = ["jpeg", "png", "tiff", "jxl", "webp", "avif"].to_vec();
    keys.extend(extra::TABLE.iter().filter(|row| row.ready).map(|row| row.key));
    let mut kept = 0;
    for key in &keys {
        for colour in [Colour::Auto, Colour::Srgb] {
            let (a, note) = save(&by_exif, key, colour);
            let (b, same) = save(&by_profile, key, colour);
            let (c, _) = save(&plain, key, colour);
            let holds = |file: &[u8]| file.windows(PROFILE.len()).any(|w| w == PROFILE);
            // A JPEG goes into a PDF as it is, and its colours are said beside it (a profile
            // in it once more in the picture).
            let as_it_is = note == "as the JPEG has it";
            assert!(note == same && (a == b || as_it_is && holds(&b)), "{key}: {note} / {same}");
            assert!(a != c && (as_it_is || note.contains("Compatible with Adobe RGB (1998)")), "{key}: {note}");
            let holds = holds(&a);
            assert!(if as_it_is { holds } else { !holds || colour == Colour::Auto && note.starts_with("kept") }, "{key}: {note}");
            kept += holds as i32;
            assert!(save(&alone, key, colour).0 == c, "{key}: sRGB as ever");
        }
    }
    assert!(keys.len() >= 10 && kept >= 3, "{keys:?}, {kept}");
}

/// Pointers that lead nowhere, back, or to too much.
#[test]
fn directories_that_lead_astray() {
    for o in ORDERS {
        let (good, [main, exif, interop]) = structure(o, &[], Some(0xFFFF), Some("R03"));
        let scan = head(3);
        let is = |block: &[u8]| read_header(&with(&scan, Some(block), None)).unwrap().facts.icc.is_some();
        assert!(is(&good));
        for to in [0, 1, 7, main, exif, good.len() - 1, good.len(), 0x7FFF_FFFF, 0xFFFF_FFFF] {
            let mut bad = good.clone();
            o.patch(&mut bad, main, 0x8769, to);
            assert_eq!(is(&bad), to == exif, "EXIF at {to}");
            let mut bad = good.clone();
            o.patch(&mut bad, exif, 0xA005, to);
            assert!(!is(&bad), "interoperability at {to}");
        }
        for (at, count) in [(exif, 0), (exif, 1), (exif, 0xFFFF), (interop, 0), (interop, 4097), (interop, 0xFFFF)] {
            let mut bad = good.clone();
            bad[at..at + 2].copy_from_slice(&o.n16(count));
            assert!(!is(&bad), "{count} entries");
        }
        // Cut short anywhere: only what comes after the index may be missing.
        let index = (interop..good.len()).find(|&i| good[i..].starts_with(b"R03")).unwrap();
        for n in 0..index + 3 {
            assert!(!is(&good[..n]), "cut after {n} of {}", good.len());
        }
        // Another kind of number, or several.
        for kind in 0..=20u16 {
            let mut bad = good.clone();
            let entry = (exif..).find(|&i| bad[i..i + 2] == o.n16(0xA001)).unwrap();
            bad[entry + 2..entry + 4].copy_from_slice(&o.n16(kind));
            // (A number of four bytes is as good, where its first two are these.)
            assert_eq!(is(&bad), kind == 3 || o.little && matches!(kind, 4 | 13), "type {kind}");
            bad[entry + 2..entry + 8].copy_from_slice(&[&o.n16(3)[..], &o.n32(2)].concat());
            assert!(!is(&bad), "two of them");
        }
    }
}

struct Dice(u64);

impl Dice {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % below.max(1)
    }
}

#[test]
fn two_thousand_damaged_ones() {
    let d = Folder::new("bad");
    let photo = photo(&d, 24, 16);
    let mut dice = Dice(20261222);
    let (mut ours, mut longest) = ([0; 3], Duration::ZERO);
    for n in 0..2000 {
        let o = ORDERS[n % 2];
        let (space, index) = (SPACES[2 + n % 5], INDEXES[n / 5 % 4]);
        let block = block(o, space, index);
        let files = [with(&photo, Some(&block), None), tiff(o, 24, 16, space, index, None), raw(o, &with(&photo, None, None), space, index, &[])];
        for (kind, mut file) in files.into_iter().enumerate() {
            // The directories only: behind the headers, before the pixels.
            let (from, to) = [(12, 12 + block.len()), (8, file.len() - 24 * 16 * 3), (8, file.len() - photo.len() - 2)][kind];
            for _ in 0..1 + dice.next(4) {
                let at = from + dice.next(to - from);
                file[at] = [0, 0xFF, dice.next(256) as u8, file[at] ^ 1 << dice.next(8)][dice.next(4)];
            }
            if dice.next(8) == 0 {
                file.truncate(from + dice.next(file.len() - from));
            }
            let path = d.0.join(["b.jpg", "b.tif", "b.nef"][kind]);
            let begun = Instant::now();
            let icc = [read_header(&file).ok().and_then(|h| h.facts.icc), None, find_in(&file).filter(|p| p.adobe_rgb == Some(true)).map(|_| PROFILE.to_vec())];
            longest = longest.max(begun.elapsed());
            let mut icc = icc[kind].clone();
            // (Through a file one in eight: what looks for viruses reads each one first.)
            if n / 2 % 8 == 0 {
                fs::write(&path, &file).unwrap();
                let store = if kind == 2 { find_in(&file).and_then(|p| Store::open_preview(&path, &p, BUDGET).ok()) } else { Store::open(&path, BUDGET).ok() };
                let whole = store.as_ref().and_then(icc_of);
                assert!(kind == 1 || store.is_none() || whole == icc, "{n}: {kind}");
                icc = whole;
            }
            if icc.as_deref() == Some(&PROFILE) {
                ours[kind] += 1;
            } else if kind == 0 {
                assert_eq!(icc, None);
            }
        }
    }
    println!("named Adobe RGB still: {ours:?} of 2,000 JPEGs, 250 TIFFs and 2,000 RAWs; the longest header took {longest:?}");
    assert!(ours[0] > 100 && ours[1] > 10 && ours[2] > 100 && longest < Duration::from_secs(2), "{ours:?} {longest:?}");
}

/// What the look adds to the opening of a photo that says sRGB, as most do:
/// 45 entries, and a maker's note before the index.
#[test]
fn the_look_costs_nothing() {
    let o = ORDERS[0];
    let mut with_index = structure(o, &[o.short(0x0112, &[1])], Some(1), Some("R98")).0;
    let many: Vec<Tag> = (0..44).map(|i| o.short(0x9000 + i, &[i])).chain([o.short(0xA001, &[0xFFFF]), o.long(0xA005, &[0])]).collect();
    let exif = o.dir(&mut with_index, &many, 0);
    o.patch(&mut with_index, 8, 0x8769, exif);
    with_index.resize(with_index.len() + 20_000, 1);
    let interop = o.dir(&mut with_index, &[o.text(1, "R98")], 0);
    o.patch(&mut with_index, exif, 0xA005, interop);
    let scan = head(3);
    let mut nowhere = with_index.clone();
    o.patch(&mut nowhere, 8, 0x8769, 0);
    let [a, b] = [&nowhere, &with_index].map(|b| with(&scan, Some(b), None));
    assert!(read_header(&b).unwrap().facts.colours_given && !read_header(&a).unwrap().facts.colours_given);
    let time = |file: &[u8]| {
        let begun = Instant::now();
        (0..1000).for_each(|_| assert!(std::hint::black_box(read_header(file)).unwrap().facts.icc.is_none()));
        begun.elapsed() / 1000
    };
    let mut best = [Duration::MAX; 2];
    for _ in 0..20 {
        best = [best[0].min(time(&a)), best[1].min(time(&b))];
    }
    println!("a header without the look {:?}, with it {:?}", best[0], best[1]);
    assert!(best[1] - best[0].min(best[1]) < Duration::from_micros(20), "{best:?}");
}

/// The most entries that are looked at: still nothing that anyone notices.
#[test]
fn as_many_entries_as_there_can_be() {
    let o = ORDERS[0];
    let mut block = b"II*\0\x08\0\0\0\x01\0".to_vec();
    block.extend([&o.n16(0x8769)[..], &o.n16(4), &o.n32(1), &o.n32(26), &o.n32(0)].concat());
    assert_eq!(block.len(), 26);
    block.extend(o.n16(4096));
    for tag in 0..4096u16 {
        block.extend([&o.n16(tag)[..], &o.n16(3), &o.n32(1), &o.n32(0)].concat());
    }
    let scan = head(3);
    let file = with(&scan, Some(&block), None);
    let begun = Instant::now();
    assert_eq!(read_header(&file).unwrap().facts.icc, None);
    let took = begun.elapsed();
    println!("4,096 entries: {took:?}");
    assert!(took < Duration::from_millis(200), "{took:?}");
}
