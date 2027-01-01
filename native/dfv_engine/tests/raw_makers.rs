//! P6-F10b (PHASE6_DESIGN 5.2): the cameras' JPEGs in the RAW files that aren't a
//! TIFF as other programs read it (Canon's CR3, Fujifilm's RAF, Panasonic's RW2,
//! Olympus' ORF).
//!
//! - Files made here, as far as their directories go: the largest JPEG, its turn,
//!   and whether the camera was set to Adobe RGB, by everything that may say so.
//! - The cameras' own files (`raws::sample`): the JPEG of the size it has; and with
//!   that JPEG made anew in Adobe RGB, and the camera's word for it: the colours are
//!   those of the file as it was, and nearer to the developed picture than without.
//! - A finished picture under a camera RAW's name (`tiff::finished`): what the same
//!   bytes are as a TIFF.
//! - Phase One's IIQ and Leaf's MOS, made here: the sensor's data behind a thumbnail
//!   that nothing marks as one, and a JPEG that only flashraw finds.
//! - Damaged ones of every maker: `DFV_DAMAGED=2000` for many.

#[path = "common/blocks.rs"]
mod blocks;
#[path = "common/raws.rs"]
mod raws;
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blocks::{bmff, segment, Order, Tag};
use common::fixture;
use dfv_engine::colour::adobe_rgb::PROFILE;
use dfv_engine::export::{geometry::View, jpeg};
use dfv_engine::raw_preview::{find, find_in, RawPreview};
use dfv_engine::{messages, Budget, ErrorKind, How, Kind, Store};

static NEVER: AtomicI32 = AtomicI32::new(0);
const BUDGET: Budget = Budget { ram: 8 << 30, workers: 4 };
const II: Order = Order { little: true };
const MM: Order = Order { little: false };

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        let d = std::env::temp_dir().join(format!("dfv-makers-{tag}-{}", std::process::id()));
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

// ---------------------------------------------------------------------------
// Files made here
// ---------------------------------------------------------------------------

/// Just enough of a JPEG for its header, `w` pixels wide, with the EXIF block if any.
fn head(w: u16, exif: Option<&[u8]>) -> Vec<u8> {
    let exif = exif.map_or(vec![], |b| segment(0xE1, &[b"Exif\0\0", b]));
    let size = [&[8, 0, 16][..], &w.to_be_bytes(), &[3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]].concat();
    [&[0xFF, 0xD8], &exif[..], &segment(0xC0, &[&size]), &segment(0xDA, &[&[3, 1, 0, 2, 0, 3, 0, 0, 63, 0]]), &[0x55; 40], &[0xFF, 0xD9]].concat()
}

/// A block of EXIF: `first`, and the colour space, with the index if there is one.
fn exif(o: Order, magic: &[u8], first: &[Tag], more: Vec<Tag>, space: Option<u16>, index: Option<&str>) -> (Vec<u8>, usize) {
    let mut out = [magic, &o.n32(8)].concat();
    let mut main = first.to_vec();
    main.push(o.long(0x8769, &[0]));
    main.sort_by_key(|t| t.0);
    let main = o.dir(&mut out, &main, 0);
    let mut tags = more;
    tags.extend(space.map(|v| o.short(0xA001, &[v])));
    tags.extend(index.map(|_| o.long(0xA005, &[0])));
    let at = o.dir(&mut out, &tags, 0);
    o.patch(&mut out, main, 0x8769, at);
    if let Some(index) = index {
        let to = o.dir(&mut out, &[o.text(1, index)], 0);
        o.patch(&mut out, at, 0xA005, to);
    }
    (out, at)
}

/// (colour space, index, what the maker's note says; what is meant)
type Said = (Option<u16>, Option<&'static str>, Option<u16>, Option<bool>);

fn raf(jpeg: &[u8]) -> Vec<u8> {
    let mut out = b"FUJIFILMCCD-RAW 0201FF000000X-T0".to_vec();
    out.resize(148, 0);
    out[84..88].copy_from_slice(&148u32.to_be_bytes());
    out[88..92].copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
    out.extend(jpeg);
    out
}

fn rw2(small: &[u8], full: Option<&[u8]>, turn: u16) -> Vec<u8> {
    let mut tags = vec![II.raw(0x2E, small), II.short(0x112, &[turn])];
    tags.extend(full.map(|f| II.raw(0x127, f)));
    let mut out = b"IIU\0\x08\0\0\0".to_vec();
    II.dir(&mut out, &tags, 0);
    out
}

fn orf(o: Order, new: bool, jpeg: &[u8], turn: u16, (space, index, note_says, _): Said) -> Vec<u8> {
    let mut note = if new { b"OM SYSTEM\0\0\0II\x04\0".to_vec() } else { [&b"OLYMPUS\0"[..], if o.little { b"II" } else { b"MM" }, b"\x03\0"].concat() };
    let main = o.dir(&mut note, &[o.long(0x2020, &[0])], 0);
    let mut tags = vec![o.long(0x100, &[1]), o.long(0x101, &[0]), o.long(0x102, &[jpeg.len() as u32])];
    tags.extend(note_says.map(|v| o.short(0x507, &[v])));
    let settings = o.dir(&mut note, &tags, 0);
    o.patch(&mut note, main, 0x2020, settings);
    let start = note.len();
    o.patch(&mut note, settings, 0x101, start);
    note.extend(jpeg);
    let magic: &[u8] = if o.little { b"IIRO" } else { b"MMOR" };
    exif(o, magic, &[o.short(0x112, &[turn])], vec![o.raw(0x927C, &note)], space, index).0
}

/// A CR3 of these JPEGs: in the track, and in the box of the smaller one.
fn cr3(wide: bool, full: Option<&[u8]>, small: Option<&[u8]>, turn: u16, (space, index, note_says, _): Said) -> Vec<u8> {
    let head = b"II*\0";
    let cmt1 = exif(II, head, &[II.short(0x112, &[turn])], vec![], None, None).0;
    // (CMT2 starts with the EXIF directory itself.)
    let (mut cmt2, at) = exif(II, head, &[], vec![II.raw(0x9000, b"0232")], space, index);
    cmt2[4..8].copy_from_slice(&(at as u32).to_le_bytes());
    let mut cmt3 = [&head[..], &8u32.to_le_bytes()].concat();
    II.dir(&mut cmt3, &note_says.map(|v| II.short(0xB4, &[v])).into_iter().collect::<Vec<_>>(), 0);
    let canon = [&b"\x85\xC0\xB6\x87\x82\x0F\x11\xE0\x81\x11\xF4\xCE\x46\x2B\x6A\x48"[..], &bmff(b"CMT1", &cmt1), &bmff(b"CMT2", &cmt2), &bmff(b"CMT3", &cmt3)].concat();
    let be = |v: usize| (v as u32).to_be_bytes();
    let track = |kind: &[u8; 4], len: usize, at: usize| {
        let entry = bmff(b"CRAW", &[&[0; 82][..], &bmff(kind, &[0; 4])].concat());
        let place = if wide { bmff(b"co64", &[be(0), be(1), be(0), be(at)].concat()) } else { bmff(b"stco", &[be(0), be(1), be(at)].concat()) };
        let table = [bmff(b"stsd", &[&be(0)[..], &be(1), &entry].concat()), bmff(b"stsz", &[be(0), be(0), be(1), be(len)].concat()), place].concat();
        bmff(b"trak", &[bmff(b"tkhd", &[0; 84]), bmff(b"mdia", &bmff(b"minf", &bmff(b"stbl", &table)))].concat())
    };
    let file = |at: usize| {
        let moov = bmff(b"moov", &[bmff(b"uuid", &canon), track(b"JPEG", full.map_or(9, <[u8]>::len), at), track(b"CMP1", 99, 8)].concat());
        let mut out = [bmff(b"ftyp", b"crx \0\0\0\x01crx isom"), moov].concat();
        if let Some(small) = small {
            let id = b"\xEA\xF4\x2B\x5E\x1C\x98\x4B\x88\xB9\xFB\xB7\xDC\x40\x6E\x4D\x16";
            out.extend(bmff(b"uuid", &[&id[..], &[0; 8], &bmff(b"PRVW", &[&[0; 16], small].concat())].concat()));
        }
        out.extend(bmff(b"mdat", full.unwrap_or(&[0; 9])));
        out
    };
    let len = file(0).len();
    file(len - full.map_or(9, <[u8]>::len))
}

fn want(file: &[u8], jpeg: &[u8], width: u32, turn: u8, adobe_rgb: Option<bool>, what: &str) {
    let got = find_in(file).unwrap_or_else(|| panic!("{what}: none"));
    assert_eq!((got.width, got.height, got.orientation, got.adobe_rgb), (width, 16, turn, adobe_rgb), "{what}");
    assert!(file[got.offset as usize..].starts_with(jpeg) && got.len as usize >= jpeg.len(), "{what}: {got:?}");
}

/// The largest JPEG where each maker keeps it, IFD0's turn, and the camera's setting:
/// Canon and Olympus say Adobe RGB in their note only.
#[test]
fn where_the_makers_keep_theirs() {
    let (small, full) = (head(16, None), head(32, None));
    let by_exif: [Said; 5] = [
        (Some(1), Some("R98"), None, Some(false)),
        (Some(0xFFFF), Some("R03"), None, Some(true)),
        (Some(2), None, None, Some(true)),
        (Some(0xFFFF), Some("R98"), None, Some(false)),
        (None, None, None, None),
    ];
    for said in by_exif {
        let block = exif(II, b"II*\0", &[], vec![], said.0, said.1).0;
        // Fujifilm: all in the JPEG, which is read as one (`adobe_by_exif`).
        let jpeg = head(24, Some(&block));
        want(&raf(&jpeg), &jpeg, 24, 1, None, "RAF");
        // Panasonic: the small one speaks for the large one.
        let first = head(16, Some(&block));
        want(&rw2(&first, None, 6), &first, 16, 6, said.3, &format!("RW2 {said:?}"));
        want(&rw2(&first, Some(&full), 8), &full, 32, 8, said.3, &format!("RW2 with a large one {said:?}"));
    }
    // The maker's note goes first; without a word in it, the EXIF.
    let olympus = [(Some(1), None, Some(0), Some(false)), (Some(1), None, Some(1), Some(true)), (Some(0xFFFF), Some("R03"), None, Some(true)), (Some(1), None, Some(2), Some(false))];
    for said in olympus {
        for (o, new) in [(II, true), (II, false), (MM, false)] {
            want(&orf(o, new, &full, 3, said), &full, 32, 3, said.3, &format!("ORF {new} {said:?}"));
        }
    }
    let canon = [(Some(1), None, Some(1), Some(false)), (Some(0xFFFF), Some("R98"), Some(2), Some(true)), (Some(0xFFFF), Some("R03"), None, Some(true)), (None, None, None, None)];
    for said in canon {
        for wide in [true, false] {
            let what = format!("CR3 {wide} {said:?}");
            want(&cr3(wide, Some(&full), Some(&small), 6, said), &full, 32, 6, said.3, &what);
            want(&cr3(wide, None, Some(&small), 1, said), &small, 16, 1, said.3, &what);
        }
    }
    assert!(find_in(&cr3(true, None, None, 1, canon[0])).is_none());
}

/// Every one of them cut anywhere, and with any byte changed: an answer, and at once.
#[test]
fn heads_that_lead_astray() {
    let said = (Some(1), Some("R98"), Some(1), None);
    let block = exif(II, b"II*\0", &[], vec![], Some(1), Some("R98")).0;
    let (small, full) = (head(16, Some(&block)), head(32, None));
    let begun = Instant::now();
    for file in [raf(&small), rw2(&small, Some(&full), 6), orf(II, true, &full, 3, said), orf(MM, false, &full, 3, said), cr3(true, Some(&full), Some(&small), 6, said)] {
        for n in 0..file.len() {
            find_in(&file[..n]);
            for to in [0, 0xFF, 0x7F, file[n] ^ 1, file[n] ^ 0x80] {
                let mut bad = file.clone();
                bad[n] = to;
                if let Some(p) = find_in(&bad) {
                    assert!(p.offset + p.len <= bad.len() as u64);
                }
            }
        }
    }
    assert!(begun.elapsed() < Duration::from_secs(20), "{:?}", begun.elapsed());
}

// ---------------------------------------------------------------------------
// The cameras' files
// ---------------------------------------------------------------------------

/// The four, and their largest JPEG's size.
const FOUR: [(&str, u32, u32); 4] = [
    ("canon_eos_r6_mark_iii.cr3", 6960, 4640),
    ("fujifilm_x_t4.raf", 4416, 2944),
    ("om_system_om_1.orf", 3200, 2400),
    ("panasonic_dc_s5m2.rw2", 6000, 4000),
];

/// And two whose large JPEG comes behind a small one.
const BEHIND: [(&str, u32, u32); 2] = [("pentax_k_1_mark_ii.pef", 4800, 3200), ("sony_ilce_7m4.arw", 7008, 4672)];

/// The program's own way to the camera's picture finds the same; and none in a file
/// whose previews are HEVC (the R5 Mark II's, set to HDR).
#[test]
fn the_cameras_own_files() {
    for (name, w, h) in FOUR.into_iter().chain(BEHIND) {
        let Some(path) = raws::sample(name) else { continue };
        let p = find(&path, BUDGET.ram).unwrap().unwrap_or_else(|| panic!("{name}: none"));
        assert_eq!((p.width, p.height, p.orientation), (w, h, 1), "{name}");
        assert_ne!(p.adobe_rgb, Some(true), "{name}");
        let store = Store::open_how(&path, BUDGET, How { camera_preview: true, ..How::default() }).unwrap();
        assert_eq!((store.header().width, store.header().height), (w, h), "{name}");
    }
    if let Some(path) = raws::sample("canon_eos_r5_mark_ii.cr3") {
        assert_eq!(find(&path, BUDGET.ram).unwrap(), None);
    }
}

struct Shown {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
    icc: Option<Vec<u8>>,
}

fn load(store: Store) -> Shown {
    let store = Arc::new(store);
    let frame = store.frame().unwrap();
    store.load(&frame).unwrap();
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    // SAFETY: the load has ended.
    let rgb = unsafe { frame.rows_shared() }.chunks(frame.stride()).take(h).flat_map(|r| &r[..w * 3]).copied().collect();
    Shown { w, h, rgb, icc: store.header().icc.clone() }
}

fn linear(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn coded(v: f64) -> f64 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// sRGB's red, green and blue in Adobe RGB (1998), both linear.
const TO_ADOBE: [[f64; 3]; 3] = [[0.71513, 0.28487, 0.0], [0.0, 1.0, 0.0], [0.0, 0.04116, 0.95884]];
const TO_SRGB: [[f64; 3]; 3] = [[1.39836, -0.39836, 0.0], [0.0, 1.0, 0.0], [0.0, -0.04293, 1.04293]];

fn times(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| (0..3).map(|j| m[i][j] * v[j]).sum())
}

/// sRGB pixels as Adobe RGB has them. (By tables: a whole camera's picture.)
fn in_adobe(rgb: &[u8]) -> Vec<u8> {
    const FINE: usize = 1 << 16;
    let lin: Vec<f64> = (0..256).map(|v| linear(v as f64 / 255.0)).collect();
    let code: Vec<u8> = (0..=FINE).map(|v| ((v as f64 / FINE as f64).powf(256.0 / 563.0) * 255.0).round() as u8).collect();
    let one = |p: &[u8]| times(&TO_ADOBE, [0, 1, 2].map(|c| lin[p[c] as usize])).map(|v| code[(v.clamp(0.0, 1.0) * FINE as f64).round() as usize]);
    rgb.chunks_exact(3).flat_map(one).collect()
}

/// The mean colours over a grid of 48 x 32, as sRGB: `icc` says whether by the
/// profile of Adobe RGB (the only one that may be here).
fn cells(s: &Shown) -> Vec<[f64; 3]> {
    const N: (usize, usize) = (48, 32);
    assert!(s.icc.is_none() || s.icc.as_deref() == Some(&PROFILE[..]));
    (0..N.0 * N.1)
        .map(|i| {
            let (x, y) = (i % N.0, i / N.0);
            let (mut sum, mut n) = ([0.0; 3], 0.0);
            for row in (y * s.h / N.1..(y + 1) * s.h / N.1).step_by(17) {
                for col in (x * s.w / N.0..(x + 1) * s.w / N.0).step_by(17) {
                    let v = [0, 1, 2].map(|c| s.rgb[(row * s.w + col) * 3 + c] as f64 / 255.0);
                    let v = if s.icc.is_some() { times(&TO_SRGB, v.map(|v| v.powf(563.0 / 256.0))).map(coded) } else { v };
                    (0..3).for_each(|c| sum[c] += v[c] * 255.0);
                    n += 1.0;
                }
            }
            sum.map(|v| v / n)
        })
        .collect()
}

fn apart(a: &[[f64; 3]], b: &[[f64; 3]]) -> f64 {
    a.iter().zip(b).map(|(a, b)| (0..3).map(|c| (a[c] - b[c]).abs()).sum::<f64>() / 3.0).sum::<f64>() / a.len() as f64
}

/// How much colour there is, as the mean distance between a cell's largest and
/// smallest value.
fn colourful(a: &[[f64; 3]]) -> f64 {
    a.iter().map(|p| p.iter().fold(0.0, |m: f64, &v| m.max(v)) - p.iter().fold(255.0, |m: f64, &v| m.min(v))).sum::<f64>() / a.len() as f64
}

/// The entry `tag` (one short) in `data`: its value made `to`.
fn set_short(data: &mut [u8], o: Order, tag: u16, to: u16) {
    let entry = [&o.n16(tag)[..], &o.n16(3), &o.n32(1)].concat();
    let at = data.windows(8).position(|w| w == entry).expect("no such entry");
    data[at + 8..at + 10].copy_from_slice(&o.n16(to));
}

/// In a JPEG's (or a file's) EXIF: a colour space of its own, and the index of Adobe RGB.
fn say_adobe(data: &mut [u8]) {
    let o = if data[..64].windows(3).any(|w| w == b"MM\0") { MM } else { II };
    set_short(data, o, 0xA001, 0xFFFF);
    let index = [&o.n16(1)[..], &o.n16(2), &o.n32(4), b"R98\0"].concat();
    let at = data.windows(12).position(|w| w == index).expect("no index");
    data[at + 8..at + 12].copy_from_slice(b"R03\0");
}

/// `file` as the camera would have written it, set to Adobe RGB. Also: the same
/// without the camera's word.
fn as_adobe(d: &Folder, name: &str, file: &[u8], preview: &Shown, p: &RawPreview) -> [Vec<u8>; 2] {
    let rgb = in_adobe(&preview.rgb);
    let (start, len) = (p.offset as usize, p.len as usize);
    let at = d.0.join("jpeg");
    let view = View { data: &rgb, stride: preview.w * 3, w: preview.w as u32, h: preview.h as u32 };
    // Without a word of its own: the writer's first segment has the resolution.
    let bare = |quality| {
        jpeg::write(&at, &view, quality, (2, 2), None, 72.0, 4, &NEVER).unwrap();
        let made = fs::read(&at).unwrap();
        assert_eq!(made[2..4], [0xFF, 0xE1]);
        made[4 + u16::from_be_bytes([made[4], made[5]]) as usize..].to_vec()
    };
    let own = &file[start..start + len];
    // (The RAF's own EXIF stays in its JPEG: the first segment.)
    let kept = if name.ends_with("raf") { 2 + 2 + u16::from_be_bytes([own[4], own[5]]) as usize } else { 2 };
    let mut unsaid = file.to_vec();
    unsaid[start + kept..start + len].fill(0);
    if name.ends_with("orf") {
        // (Olympus' is small: the new one goes to the end, and the note says so.)
        let new = [&[0xFF, 0xD8][..], &bare(95)].concat();
        let entry = |tag, v: usize| [&II.n16(tag)[..], &II.n16(4), &II.n32(1), &II.n32(v as u32)].concat();
        let at = file.windows(12).position(|w| w == entry(0x102, len)).unwrap() - 12;
        assert_eq!(file[at..at + 8], entry(0x101, 0)[..8]);
        let note = start - u32::from_le_bytes(file[at + 8..at + 12].try_into().unwrap()) as usize;
        unsaid[at..at + 24].copy_from_slice(&[entry(0x101, file.len() - note), entry(0x102, new.len())].concat());
        unsaid.extend(new);
    } else {
        let new = [95, 90, 85, 75, 60].into_iter().map(bare).find(|j| kept + j.len() <= len).expect("too long");
        unsaid[start + kept..start + kept + new.len()].copy_from_slice(&new);
    }
    let mut said = unsaid.clone();
    match name.rsplit('.').next().unwrap() {
        "raf" => say_adobe(&mut said[start..start + kept]),
        "rw2" => {
            let small = said.windows(3).position(|w| w == [0xFF, 0xD8, 0xFF]).unwrap();
            assert!(small < start);
            say_adobe(&mut said[small..small + 0x10000]);
        }
        "orf" => set_short(&mut said[..start], II, 0x507, 1),
        _ => {
            let note = said.windows(4).position(|w| w == b"CMT3").unwrap();
            set_short(&mut said[note..start], II, 0xB4, 2);
        }
    }
    [said, unsaid]
}

/// The colours are the camera's, and the developed picture's.
#[test]
fn a_camera_set_to_adobe_rgb() {
    let d = Folder::new("adobe");
    let how = How { camera_preview: true, ..How::default() };
    for (name, w, h) in FOUR {
        let Some(path) = raws::sample(name) else { continue };
        let p = find(&path, BUDGET.ram).unwrap().unwrap();
        let srgb = load(Store::open_preview(&path, &p, BUDGET).unwrap());
        assert_eq!((srgb.w, srgb.h, srgb.icc.is_none()), (w as usize, h as usize, true), "{name}");
        let file = fs::read(&path).unwrap();
        let [said, unsaid] = as_adobe(&d, name, &file, &srgb, &p);
        let show = |bytes: &[u8]| {
            let to = d.0.join(name);
            fs::write(&to, bytes).unwrap();
            let shown = load(Store::open_how(&to, BUDGET, how).unwrap());
            fs::remove_file(&to).unwrap();
            shown
        };
        let (good, bad) = (show(&said), show(&unsaid));
        assert_eq!((good.icc.is_some(), bad.icc.is_some()), (true, false), "{name}");
        let developed = cells(&load(Store::open(&path, BUDGET).unwrap()));
        let [camera, good, bad] = [&srgb, &good, &bad].map(cells);
        let (off, without) = (apart(&good, &camera), apart(&bad, &camera));
        let colour = [&developed, &camera, &good, &bad].map(|c| colourful(c));
        println!("{name}: {off:.2} levels from the camera's sRGB picture ({without:.2} without the word); colour, developed {:.1}, camera {:.1}, Adobe RGB {:.1}, unsaid {:.1}; from the developed {:.2} and {:.2}", colour[0], colour[1], colour[2], colour[3], apart(&good, &developed), apart(&bad, &developed));
        assert!(off < 1.0 && without > 2.0 * off, "{name}: {off} {without}");
        assert!((colour[2] - colour[1]).abs() < 1.0 && colour[3] < colour[2], "{name}: {colour:?}");
    }
}

// ---------------------------------------------------------------------------
// Finished pictures
// ---------------------------------------------------------------------------

/// T17's fixtures, which only Windows' codec read (and showed those in inks, and the
/// one cut short, all black): a TIFF, whatever its name says, on every system.
#[test]
fn a_finished_picture_is_the_tiff_it_is() {
    let d = Folder::new("finished");
    let list = fixture::named(&["wic_raw_"]);
    assert_eq!(list.len(), 14);
    for (name, _) in &list {
        let path = fixture::dir().join(name);
        let plain = d.0.join(name).with_extension("tif");
        fs::copy(&path, &plain).unwrap();
        let open = |path: &Path| {
            let store = Store::open(path, BUDGET)?;
            let frame = store.frame()?;
            let outcome = store.load(&frame)?;
            // SAFETY: the load has ended.
            let px = unsafe { frame.rows_at(0, frame.height()) }.to_vec();
            let h = store.header();
            Ok::<_, dfv_engine::Error>(((h.width, h.height, h.bits, h.kind), outcome.how, outcome.warning, px))
        };
        let (raw, tiff) = (open(&path), open(&plain));
        if name == "wic_raw_cut.dng" {
            let (raw, tiff) = (raw.err().expect("opened"), tiff.err().expect("opened"));
            assert_eq!((raw.kind, &raw.reason), (ErrorKind::Damaged, &tiff.reason));
            assert!(raw.reason.contains("incomplete"), "{raw}");
            continue;
        }
        let (raw, tiff) = (raw.unwrap_or_else(|e| panic!("{name}: {e}")), tiff.unwrap());
        assert!(raw == tiff, "{name}: {:?} {} {:?} / {:?} {} {:?}", raw.0, raw.1, raw.2, tiff.0, tiff.1, tiff.2);
        if !name.contains("cmyk") {
            let windows = fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
            let worst = raw.3.iter().zip(&windows).map(|(a, b)| a.abs_diff(*b)).max();
            println!("{name}: {} (Windows' codec: {worst:?} levels)", raw.1);
            assert!(raw.3.len() == windows.len() && worst <= Some(1), "{name}: {worst:?}");
        } else {
            assert!(raw.3.iter().any(|&v| v > 200), "{name}: black");
        }
    }
    // One that a camera's program saved, named for its RAW.
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    let long = |tag, v| II.long(tag, &[v]);
    let mut tags = vec![long(256, 60), long(257, 40), II.short(258, &[8, 8, 8]), II.short(259, &[1]), II.short(262, &[2]), II.text(271, "NIKON CORPORATION")];
    tags.extend([II.text(272, "NIKON D90"), long(273, 0), II.short(277, &[3]), long(278, 40), long(279, 7200)]);
    let at = II.dir(&mut tiff, &tags, 0);
    let start = tiff.len();
    II.patch(&mut tiff, at, 273, start);
    tiff.extend((0..7200).map(|i| (i * 7 % 251) as u8));
    let path = d.0.join("saved.nef");
    fs::write(&path, &tiff).unwrap();
    let shown = load(Store::open(&path, BUDGET).unwrap());
    assert_eq!((shown.w, shown.h), (60, 40));
    assert!(shown.rgb == tiff[start..]);
    // A camera's name in it and sensor data: not one of these.
    for file in [raws::dng(300, 200, 1, false), raws::dng(300, 200, 1, true)] {
        let path = d.0.join("sensor.dng");
        fs::write(&path, &file).unwrap();
        assert_eq!(Store::open(&path, BUDGET).unwrap().header().how, dfv_engine::raw::HOW);
    }
}

// ---------------------------------------------------------------------------
// Phase One and Leaf (no camera's file of theirs was at hand)
// ---------------------------------------------------------------------------

/// Phase One's own directory with `w` x `h` samples of 16 bits.
fn iiq(o: Order, w: u32, h: u32) -> Vec<u8> {
    let mut out = [if o.little { &b"IIIICwaR"[..] } else { b"MMMMRawC" }, &[0; 4]].concat();
    let at = out.len() as u32;
    // (The samples are little-endian in both.)
    out.extend((0..h).flat_map(|y| (0..w).flat_map(move |x| (2000 + x * 40 + y * 20).to_le_bytes()[..2].to_vec())));
    let dir = out.len() as u32;
    out[8..12].copy_from_slice(&o.n32(dir));
    out.extend([o.n32(4), [0; 4]].concat());
    for (tag, len, value) in [(0x108, 4, w), (0x109, 4, h), (0x10E, 4, 0), (0x10F, w * h * 2, at)] {
        out.extend([tag, 4, len, value].map(|v| o.n32(v)).concat());
    }
    out
}

/// `body` at `at` in a TIFF whose one page is an RGB thumbnail of 160 x 120.
fn behind_a_thumbnail(o: Order, body: &[u8], at: usize, make: &str, model: &str, subfile: Option<u32>) -> Vec<u8> {
    let mut out = [if o.little { &b"II*\0"[..] } else { b"MM\0*" }, &[0; 4]].concat();
    out.resize(at, 0);
    out.extend(body);
    let mut tags: Vec<Tag> = subfile.map(|v| o.long(254, &[v])).into_iter().collect();
    tags.extend([o.long(256, &[160]), o.long(257, &[120]), o.short(258, &[8, 8, 8]), o.short(259, &[1]), o.short(262, &[2]), o.text(271, make)]);
    tags.extend([o.text(272, model), o.long(273, &[0]), o.short(277, &[3]), o.long(278, &[120]), o.long(279, &[57600])]);
    let dir = o.dir(&mut out, &tags, 0);
    out[4..8].copy_from_slice(&o.n32(dir as u32));
    let start = out.len();
    o.patch(&mut out, dir, 273, start);
    out.extend((0..57600).map(|i| (i * 3 % 251) as u8));
    out
}

/// A thumbnail is not taken for the picture, whether it is marked as one or not.
#[test]
fn sensor_data_behind_a_thumbnail() {
    let d = Folder::new("behind");
    let made = |name: &str, bytes: &[u8]| {
        let path = d.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    };
    let bare = load(Store::open(&made("bare.iiq", &iiq(II, 1200, 900)), BUDGET).unwrap());
    assert_eq!((bare.w, bare.h), (1200, 900));
    for o in [II, MM] {
        let body = iiq(o, 1200, 900);
        // (At 8 Phase One's mark says it, further on flashraw.)
        for (at, subfile) in [(8, Some(1)), (8, Some(0)), (8, None), (16, None)] {
            let what = format!("{} {at} {subfile:?}", o.little);
            let store = Store::open(&made("wrapped.iiq", &behind_a_thumbnail(o, &body, at, "Phase One A/S", "P 45+", subfile)), BUDGET).unwrap();
            assert_eq!((store.header().kind, &store.header().how[..]), (Kind::Raw, dfv_engine::raw::HOW), "{what}");
            let shown = load(store);
            assert_eq!((shown.w, shown.h), (1200, 900), "{what}");
        }
    }
    // Damaged past reading: refused, and the thumbnail not shown for it.
    let mut bad = iiq(II, 1200, 900);
    bad[8..12].fill(0xFF);
    let bad = behind_a_thumbnail(II, &bad, 8, "Phase One A/S", "P 45+", None);
    let e = Store::open(&made("bad.iiq", &bad), BUDGET).err().expect("opened");
    assert!(e.reason.contains("camera RAW"), "{e}");
    // One page and other data that is no picture's (or that flashraw can't read): a TIFF as ever.
    let other = vec![7; 300_000];
    for (name, make, model) in [("a.nef", "NIKON CORPORATION", "NIKON D90"), ("a.fff", "Hasselblad", "Hasselblad X"), ("a.dcr", "Kodak", "DCS Pro 14N")] {
        let store = Store::open(&made(name, &behind_a_thumbnail(II, &other, 8, make, model, None)), BUDGET).unwrap();
        assert_eq!((store.header().kind, store.header().width), (Kind::Tiff, 160), "{name}");
    }
}

/// A small JPEG in the directory, and the large one in Leaf's packets.
#[test]
fn a_jpeg_that_only_flashraw_finds() {
    let d = Folder::new("packets");
    let packet = |name: &str, data: &[u8]| {
        let mut out = [&b"PKTS"[..], &1u32.to_be_bytes(), name.as_bytes()].concat();
        out.resize(48, 0);
        [&out[..], &(data.len() as u32).to_be_bytes(), data].concat()
    };
    let mos = |small: u16, large: &[u8]| {
        let small = head(small, None);
        let tree = packet("root", &[&packet("ShootObj_back_type", b"12")[..], &packet("JPEG_preview_data", large), b"\0"].concat());
        let mut out = b"MM\0*\0\0\0\x08".to_vec();
        let mut tags = vec![MM.long(256, &[400]), MM.long(257, &[300]), MM.short(258, &[16]), MM.short(259, &[1]), MM.short(262, &[32803])];
        tags.extend([MM.text(271, "Leaf"), MM.text(272, "Aptus"), MM.long(273, &[0]), MM.short(277, &[1]), MM.long(278, &[300]), MM.long(279, &[240_000])]);
        tags.extend([MM.long(0x201, &[0]), MM.long(0x202, &[small.len() as u32]), MM.raw(0x8606, &tree)]);
        let dir = MM.dir(&mut out, &tags, 0);
        for (tag, data) in [(0x201, &small[..]), (273, &[8; 240_000])] {
            let at = out.len();
            MM.patch(&mut out, dir, tag, at);
            out.extend(data);
        }
        let path = d.0.join("made.mos");
        fs::write(&path, &out).unwrap();
        assert_eq!(find_in(&out).unwrap().len, small.len() as u64);
        find(&path, BUDGET.ram).unwrap().unwrap()
    };
    let large = head(1600, None);
    assert_eq!(mos(160, &large).width, 1600);
    // The directory's own is taken when it is a picture, and when the other is none.
    assert_eq!(mos(1200, &large).width, 1200);
    assert_eq!(mos(160, &head(80, None)).width, 160);
    assert_eq!(mos(160, &large[..20]).width, 160);
}

/// Asked for the camera's JPEG where there is none: the sensor's picture, and a word on it.
#[test]
fn no_jpeg_to_give() {
    let d = Folder::new("none");
    let path = d.0.join("none.dng");
    let file = raws::dng(300, 200, 1, false);
    let warning = |file: &[u8], camera_preview| {
        fs::write(&path, file).unwrap();
        let store = Store::open_how(&path, BUDGET, How { camera_preview, ..How::default() }).unwrap();
        let frame = store.frame().unwrap();
        let outcome = store.load(&frame).unwrap();
        assert_eq!(outcome.how, dfv_engine::raw::HOW);
        outcome.warning
    };
    assert_eq!(warning(&file, false), None);
    assert_eq!(warning(&file, true).as_deref(), Some(messages::RAW_WITHOUT_JPEG));
    // What is wrong with the picture goes before it.
    let cut = &file[..file.len() * 3 / 4];
    assert_eq!(warning(cut, true).as_deref(), Some(messages::INCOMPLETE));
}

// ---------------------------------------------------------------------------
// Damaged ones
// ---------------------------------------------------------------------------

struct Dice(u64);

impl Dice {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % below.max(1)
    }
}

/// One of each maker's files (the smaller, where there are several).
const MAKERS: [&str; 12] = [
    "apple_iphone_12_pro.dng",
    "canon_eos_5d_mark_iii_sraw.cr2",
    "canon_eos_m.cr2",
    "canon_eos_r5_mark_ii.cr3",
    "canon_eos_r6_mark_iii.cr3",
    "fujifilm_x_t4.raf",
    "google_pixel_7_pro.dng",
    "nikon_z_6.nef",
    "om_system_om_1.orf",
    "panasonic_dc_s5m2.rw2",
    "pentax_k_1_mark_ii.pef",
    "sony_ilce_7m3.arw",
];

/// Changed in their heads, in their data, or cut: a picture or a refusal in words,
/// and no end of the program; every tenth is cancelled on the way.
#[test]
fn damaged_files_of_every_maker() {
    let many: usize = std::env::var("DFV_DAMAGED").ok().and_then(|v| v.parse().ok()).unwrap_or(44);
    let d = Folder::new("bad");
    let mut dice = Dice(20261225);
    let (mut opened, mut refused, mut cancelled) = (0, 0, 0);
    let (mut longest, mut stop) = ((Duration::ZERO, String::new()), (Duration::ZERO, String::new()));
    for (k, name) in MAKERS.iter().enumerate() {
        let Some(path) = raws::sample(name) else { continue };
        let good = fs::read(&path).unwrap();
        for n in 0..many / MAKERS.len() + usize::from(k < many % MAKERS.len()) {
            let mut bad = good.clone();
            let kind = n % 4;
            // The head: the first kilobytes, where the directories are; also its numbers.
            let within = [4096, 65536, good.len(), good.len()][kind];
            for _ in 0..1 + dice.next(6) {
                let at = dice.next(within);
                bad[at] = [0, 0xFF, dice.next(256) as u8, bad[at] ^ 1 << dice.next(8)][dice.next(4)];
            }
            if kind == 3 {
                bad.truncate(dice.next(good.len()));
            }
            let file = d.0.join(format!("{n}_{name}"));
            fs::write(&file, &bad).unwrap();
            let tag = format!("{name}, {n}");
            let how = How { camera_preview: n % 3 == 0, ..How::default() };
            let begun = Instant::now();
            let result = Store::open_how(&file, BUDGET, how).and_then(|s| {
                let s = Arc::new(s);
                let frame = s.frame()?;
                if n % 10 != 9 {
                    return s.load(&frame).map(|_| ());
                }
                let (got, waited) = std::thread::scope(|scope| {
                    let load = scope.spawn(|| (s.load(&frame), Instant::now()));
                    std::thread::sleep(Duration::from_millis(dice.next(120) as u64));
                    let told = Instant::now();
                    s.status().cancel();
                    let (got, ended) = load.join().unwrap();
                    (got, ended.saturating_duration_since(told))
                });
                stop = stop.clone().max((waited, tag.clone()));
                got.map(|_| ())
            });
            longest = longest.clone().max((begun.elapsed(), tag.clone()));
            match result {
                Ok(()) => opened += 1,
                Err(e) if e.kind == ErrorKind::Cancelled => cancelled += 1,
                Err(e) => {
                    assert!(!e.reason.trim().is_empty() && e.kind != ErrorKind::Internal, "{tag}: {e:?}");
                    refused += 1;
                }
            }
            fs::remove_file(&file).unwrap();
        }
    }
    println!("{opened} opened, {refused} refused, {cancelled} cancelled; the longest {longest:?}; from a cancel to its end at most {stop:?}");
    assert!(longest.0 < Duration::from_secs(60), "{longest:?}");
}

/// The look at a file's head takes no time that anyone notices.
#[test]
fn the_look_is_quick() {
    for (name, ..) in FOUR {
        let Some(path) = raws::sample(name) else { continue };
        // (Read before: how fast the disk is doesn't count.)
        let file = fs::read(&path).unwrap();
        let look = || {
            let begun = Instant::now();
            find_in(&file).unwrap();
            begun.elapsed()
        };
        let best = (0..10).map(|_| look()).min().unwrap();
        println!("{name}: {best:?}");
        assert!(best < Duration::from_millis(10), "{name}: {best:?}");
    }
}
