//! What a saved file says beside its pixels (PHASE6_DESIGN 6.4, note of P6-M2):
//! `export::save` from sources with a camera's EXIF, XMP and IPTC.
//!
//! - Every format that has a place for them holds them, equal tag by tag, on
//!   each of the ways the pixels take, and over the source itself; without them
//!   its file is the same as ever.
//! - What is to be removed is nowhere in the file.
//! - Damaged ones never stop a save, and what is left out is said.
//! - Blocks as large as they may be cost no more memory and time than `meta` allows.
//!
//! The kinds of sources, the cameras' RAW files among them, and what other
//! programs read of the saved files: tests_native/test_details.py.

#[allow(dead_code)]
#[path = "common/blocks.rs"]
mod blocks;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use blocks::{cameras, found_in, packet, places_in, read, records, Camera};
use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, formats, jpeg, png, Colour, Lost, Refusal, Request, Road, Saved, Why};
use dfv_engine::meta::{exif, wrap, Blocks, Meta, Remove, MAX_BLOCK};
use dfv_engine::sniff::{sniff, Kind};
use dfv_engine::{Budget, How, Store};

/// Counts what the process asks for: the largest request, what it holds, the most it held.
struct Counting;
static LARGEST: AtomicUsize = AtomicUsize::new(0);
static HELD: AtomicIsize = AtomicIsize::new(0);
static MOST: AtomicIsize = AtomicIsize::new(0);

fn count(more: isize) {
    LARGEST.fetch_max(more.max(0) as usize, Ordering::Relaxed);
    let held = HELD.fetch_add(more, Ordering::Relaxed) + more;
    MOST.fetch_max(held, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count(l.size() as isize);
        System.alloc(l)
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        count(l.size() as isize);
        System.alloc_zeroed(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count(-(l.size() as isize));
        System.dealloc(p, l)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

static NEVER: AtomicI32 = AtomicI32::new(0);
const PLENTY: u64 = 4 << 30;
const LOCATION: Remove = Remove { location: true, all: false };
const NOTHING: Remove = Remove { location: false, all: false };
const ALL: Remove = Remove { location: false, all: true };
/// The formats with a place for some of them, and those without.
const KEEPERS: [&str; 8] = ["jpeg", "png", "tiff", "jxl", "jp2", "gif", "webp", "avif"];
const OTHERS: [&str; 4] = ["bmp", "pdf", "ico", "qoi"];

/// One at a time: two of them count memory or time.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|p| p.into_inner())
}

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        let d = std::env::temp_dir().join(format!("dfv-details-{tag}-{}", std::process::id()));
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

fn picture(w: u32, h: u32) -> Vec<u8> {
    (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x * 200 / w) as u8, (y * 190 / h) as u8, ((x ^ y) & 0x7F) as u8])).collect()
}

/// A JPEG of `w` x `h` with `details` behind its start, in place of the segment
/// that says only the resolution; as our own writer leaves it without any.
fn photo(w: u32, h: u32, details: &Meta) -> Vec<u8> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let px = picture(w, h);
    let at = std::env::temp_dir().join(format!("dfv-details-{}-{}.jpg", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    jpeg::write(&at, &View { data: &px, stride: w as usize * 3, w, h }, 90, (1, 1), None, 300.0, 4, &NEVER).unwrap();
    let file = fs::read(&at).unwrap();
    fs::remove_file(&at).unwrap();
    let segments = wrap::jpeg(details);
    let first = if segments.is_empty() { 2 } else { 4 + u16::from_be_bytes([file[4], file[5]]) as usize };
    [&file[..2], &segments, &file[first..]].concat()
}

/// All that a camera and a program after it say, with the place in every form.
fn details(camera: &Camera) -> Meta {
    Meta { exif: Some(camera.block()), xmp: Some(packet().into_bytes()), iptc: Some(records()) }
}

fn request(key: &str, remove: Remove) -> Request {
    Request { threads: 4, remove, ..Request::new(formats::save(key).unwrap()) }
}

fn save(from: &Path, ram: u64, req: &Request, out: &Path) -> Result<Saved, Refusal> {
    let store = Arc::new(Store::open_to_save(from, Budget { ram, workers: 4 }, How::default()).unwrap());
    export::save(&store, req, out, &NEVER)
}

fn of_file(path: &Path) -> Meta {
    let start = fs::read(path).unwrap();
    Meta::of_file(sniff(&start, "").unwrap(), path)
}

fn pixels(path: &Path) -> (u32, u32, Vec<u8>) {
    let store = Arc::new(Store::open(path, Budget { ram: PLENTY, workers: 4 }).unwrap());
    let frame = store.frame().unwrap();
    store.load(&frame).unwrap();
    let (w, h, stride) = (frame.width(), frame.height(), frame.stride());
    // SAFETY: the load has ended.
    let rows = unsafe { frame.rows_shared() };
    (w, h, rows.chunks(stride).take(h as usize).flat_map(|r| &r[..w as usize * 3]).copied().collect())
}

/// What a file of `key` is to say, where the source says `from`.
fn wanted(key: &str, from: &Meta, w: u32, h: u32, remove: Remove, ppi: f64) -> Meta {
    let mut want = from.for_saving(w, h, remove);
    want.exif = exif::for_writer(want.exif.as_deref(), ppi, false);
    match key {
        "jxl" | "webp" | "avif" => want.iptc = None,
        "gif" => want = Meta { xmp: want.xmp, ..Meta::NONE },
        _ => {}
    }
    want
}

/// `got` says what `want` does: the same bytes, but for a TIFF's EXIF, which is
/// in the file's own directories.
fn same(key: &str, got: &Meta, want: &Meta, what: &str) {
    assert_eq!((&got.xmp, &got.iptc), (&want.xmp, &want.iptc), "{what}");
    if key != "tiff" {
        assert_eq!(got.exif, want.exif, "{what}");
        return;
    }
    let little = |block: &[u8]| {
        // (The values are turned to the file's order.)
        let mut all = read(block);
        for (typ, _, v) in all.values_mut().filter(|_| block.starts_with(b"MM")) {
            let unit = match typ {
                3 | 8 => 2,
                4 | 5 | 9 | 10 | 11 => 4,
                12 => 8,
                _ => 1,
            };
            v.chunks_mut(unit).for_each(|c| c.reverse());
        }
        // (The file's own size and resolution are put in as well.)
        all.retain(|k, _| !(k.0 == "main" && matches!(k.1, 0x0100 | 0x0101 | 0x011A | 0x011B | 0x0128 | 0x0213)));
        all
    };
    assert_eq!(little(got.exif.as_deref().unwrap()), little(want.exif.as_deref().unwrap()), "{what}");
}

#[test]
fn they_are_kept_on_every_road() {
    let _one = alone();
    let d = Folder::new("roads");
    let (w, h) = (2600, 1900);
    // (Upright and of the resolution that the one without details has.)
    let mut camera = cameras().remove(1);
    let o = camera.order;
    for t in [o.short(0x0112, &[1]), o.ratio(0x011A, &[(300, 1)]), o.ratio(0x011B, &[(300, 1)])] {
        let at = camera.main.iter().position(|m| m.0 == t.0).unwrap();
        camera.main[at] = t;
    }
    let bare = d.0.join("bare.jpg");
    fs::write(&bare, photo(w, h, &Meta::NONE)).unwrap();
    let first = d.0.join("source.jpg");
    fs::write(&first, photo(w, h, &details(&camera))).unwrap();
    // (The other sources are made by the first saves.)
    let mut sources = vec![first.clone()];
    for key in ["png", "tiff"] {
        let at = d.0.join(format!("source.{key}"));
        save(&first, PLENTY, &request(key, NOTHING), &at).unwrap();
        sources.push(at);
    }
    let shapes: [(&str, Request); 4] = [
        ("whole", request("png", NOTHING)),
        ("cut out", Request { box_: Some([900.0, 800.0, 1200.0, 704.0]), ..request("png", NOTHING) }),
        ("shrunk", Request { out_size: Some((700, 511)), ..request("png", NOTHING) }),
        ("turned", Request { box_: Some([1200.0, 900.0, 800.0, 604.0]), angle: 11.0, ..request("png", NOTHING) }),
    ];
    let mut roads = BTreeMap::new();
    for from in &sources {
        let says = of_file(from);
        // (The shapes' own roads are the same from every source, and these three take long.)
        for (shape, how) in shapes.iter().filter(|s| from == &first || s.0 == "whole") {
            for key in KEEPERS.into_iter().filter(|k| matches!(*k, "jpeg" | "png" | "tiff") || from == &first && matches!(*shape, "whole" | "shrunk")) {
                let fmt = formats::save(key).unwrap();
                let (a, b) = (d.0.join("a"), d.0.join("b"));
                let mut files = Vec::new();
                for remove in [NOTHING, LOCATION, ALL] {
                    let what = format!("{}, {shape}, {key}, {remove:?}", from.display());
                    let req = Request { fmt, remove, ..how.clone() };
                    let saved = save(from, PLENTY, &req, &a).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                    let file = fs::read(&a).unwrap();
                    if remove == ALL {
                        assert_eq!(saved.lost, [], "{what}");
                        assert_eq!(of_file(&a).exif.as_deref().map_or(0, |b| if exif::is_plain(b) { 0 } else { b.len() }), 0, "{what}");
                    } else {
                        same(key, &of_file(&a), &wanted(key, &says, saved.width, saved.height, remove, saved.ppi), &what);
                        let gone = Blocks { exif: key == "gif", ..Blocks::default() };
                        let lost = Lost::Details(gone, Why::NoPlace, "GIF");
                        assert_eq!(saved.lost, Vec::from_iter(gone.any().then_some(lost)), "{what}");
                    }
                    // Not while it loads; with too little memory for the picture; and as the window
                    // holds it then.
                    let mut other = |req: &Request, ram: u64, held: bool| {
                        let budget = Budget { ram, workers: 4 };
                        let store = if held { Store::open_held(from, budget) } else { Store::open_to_save(from, budget, How::default()) };
                        let store = Arc::new(store.unwrap());
                        if held {
                            assert!(store.header().top > 0, "{what}");
                            store.load(&store.frame().unwrap()).unwrap();
                        }
                        let saved = export::save(&store, req, &b, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                        assert!(fs::read(&b).unwrap() == file, "{what}: another file by {:?}", saved.phases.road);
                        *roads.entry(format!("{:?}{}", saved.phases.road, if saved.phases.followed { ", followed" } else { "" })).or_insert(0) += 1;
                    };
                    other(&req, PLENTY, false);
                    other(&Request { overlap: false, ..req.clone() }, PLENTY, false);
                    other(&req, 20 << 20, false);
                    if remove == LOCATION {
                        other(&req, 5 << 20, true);
                    }
                    files.push((file, pixels(&a)));
                }
                assert!(files.iter().all(|f| f.1 == files[0].1), "{key}, {shape}: other pixels");
                // (Three letters of a name are among millions of a picture's bytes by chance, where
                // they are in the file without any details too.)
                assert_eq!(places_in(&files[1].0), places_in(&files[2].0), "{}, {key}, {shape}", from.display());
                assert!(places_in(&files[2].0).iter().all(|p| p.len() < 5), "{key}, {shape}: {:?}", places_in(&files[2].0));
                // From the JPEG without details: as with all of them removed.
                if from == &first {
                    save(&bare, PLENTY, &Request { fmt, ..how.clone() }, &b).unwrap();
                    assert!(fs::read(&b).unwrap() == files[2].0, "{key}, {shape}: something of them is left");
                }
            }
        }
    }
    println!("{roads:?}");
    assert!(roads["Parts"] > 10 && roads["Scratch"] > 5 && roads["Memory"] > 100 && roads["Memory, followed"] > 5);
}

#[test]
fn over_the_source_and_once_more() {
    let _one = alone();
    let d = Folder::new("over");
    for (key, ram) in [("jpeg", PLENTY), ("tiff", PLENTY), ("png", PLENTY), ("tiff", 20 << 20), ("png", 20 << 20)] {
        let from = d.0.join(format!("a{}", formats::save(key).unwrap().ext));
        let source = d.0.join("source.jpg");
        fs::write(&source, photo(2600, 1900, &details(&cameras()[0]))).unwrap();
        save(&source, PLENTY, &request(key, NOTHING), &from).unwrap();
        // (A PNG has pixels a metre, whole ones: 300 an inch are 299.9994 from then on.)
        save(&from, PLENTY, &request(key, NOTHING), &from).unwrap();
        let (says, was) = (of_file(&from), fs::read(&from).unwrap());
        assert!(says.blocks() == Blocks { exif: true, xmp: true, iptc: true }, "{key}");
        let beside = d.0.join("beside");
        save(&from, ram, &request(key, NOTHING), &beside).unwrap();
        save(&from, ram, &request(key, NOTHING), &from).unwrap();
        assert!(fs::read(&from).unwrap() == fs::read(&beside).unwrap());
        assert_eq!(of_file(&from), says, "{key}");
        // (What isn't changed by loss is the same file once more.)
        assert!(key == "jpeg" || fs::read(&from).unwrap() == was, "{key}");
    }
}

/// The notes' own offsets, a note too long for a JPEG, BigTIFF, the place where the page is cut.
#[test]
fn a_note_keeps_its_place_or_it_is_said() {
    let _one = alone();
    let d = Folder::new("notes");
    let (from, to) = (d.0.join("from.jpg"), d.0.join("to"));
    for camera in cameras() {
        fs::write(&from, photo(60, 40, &details(&camera))).unwrap();
        for key in ["jpeg", "png", "jxl", "jp2", "webp", "avif"] {
            save(&from, PLENTY, &request(key, NOTHING), &to).unwrap();
            assert_eq!(blocks::note_at(&of_file(&to).exif.unwrap()), Some(camera.note_at), "{}, {key}", camera.name);
        }
        // In a TIFF too, where the note's offsets count from the file's start.
        for bigtiff_from in [u64::MAX, 0] {
            save(&from, PLENTY, &Request { bigtiff_from, ..request("tiff", NOTHING) }, &to).unwrap();
            let file = fs::read(&to).unwrap();
            assert_eq!(file[2], if bigtiff_from == 0 { 43 } else { 42 });
            let note = camera.note();
            assert!(found_in(&file, &note));
            if camera.note_at >= 16 {
                assert_eq!(file.windows(note.len()).position(|w| w == note), Some(camera.note_at), "{}", camera.name);
            }
            assert!(pixels(&to) == pixels(&from));
        }
    }
    // Longer than a JPEG's segment, as in many a RAW.
    let mut camera = cameras().remove(0);
    camera.exif.push(camera.order.raw(0xEA1C, &vec![7; 90_000]));
    camera.exif.sort_by_key(|t| t.0);
    let png = d.0.join("from.png");
    let block = camera.block();
    let chunks = wrap::png(&Meta { exif: Some(block), ..Meta::NONE });
    save(&from, PLENTY, &request("png", ALL), &png).unwrap();
    let mut file = fs::read(&png).unwrap();
    file.splice(33..33, chunks);
    fs::write(&png, file).unwrap();
    let lost = |key: &str| save(&png, PLENTY, &request(key, NOTHING), &to).unwrap().lost;
    let exif_alone = Blocks { exif: true, ..Blocks::default() };
    assert_eq!(lost("jpeg"), [Lost::Details(exif_alone, Why::NoRoom, "JPEG")]);
    let says = read(&of_file(&to).exif.unwrap());
    assert!(says.contains_key(&("exif", 0x829A)) && says.contains_key(&("main", 0x011A)) && !says.contains_key(&("exif", 0xEA1C)));
    assert_eq!(lost("tiff"), []);
    assert!(read(&of_file(&to).exif.unwrap()).contains_key(&("exif", 0xEA1C)));
    for key in OTHERS {
        let name = formats::save(key).unwrap().name();
        assert_eq!(lost(key), [Lost::Details(exif_alone, Why::NoPlace, name)]);
    }
    assert_eq!(
        Lost::Details(exif_alone, Why::NoRoom, "JPEG").words(),
        "JPEG has no room for all of the picture's EXIF details: some were left out."
    );
}

/// What every program writes for every picture isn't taken along: the file is
/// the one that a source without it makes. And what the pixels are is said.
#[test]
fn what_says_nothing_and_what_the_colours_are() {
    let _one = alone();
    let d = Folder::new("plain");
    let (from, to, bare, other) = (d.0.join("from.jpg"), d.0.join("to"), d.0.join("bare.jpg"), d.0.join("other"));
    let o = blocks::Order { little: false };
    let block = |main: Vec<blocks::Tag>, exif: Vec<blocks::Tag>| {
        let mut out = b"MM\0*\0\0\0\x08".to_vec();
        let mut main = main;
        main.push(o.long(0x8769, &[0]));
        let at = o.dir(&mut out, &main, 0);
        let inner = o.dir(&mut out, &exif, 0);
        o.patch(&mut out, at, 0x8769, inner);
        out
    };
    let plain = || vec![o.short(0x0112, &[1]), o.ratio(0x011A, &[(72, 1)]), o.ratio(0x011B, &[(72, 1)]), o.short(0x0128, &[2]), o.short(0x0213, &[1])];
    let versions = || vec![o.raw(0x9000, b"0232"), o.raw(0x9101, &[1, 2, 3, 0]), o.raw(0xA000, b"0100"), o.short(0xA001, &[1]), o.long(0xA002, &[60]), o.long(0xA003, &[40])];
    let with = |exif| Meta { exif: Some(exif), ..Meta::NONE };
    // (The same resolution as the one it stands in for.)
    let mut same = plain();
    same[1] = o.ratio(0x011A, &[(300, 1)]);
    same[2] = o.ratio(0x011B, &[(300, 1)]);
    fs::write(&bare, photo(60, 40, &Meta::NONE)).unwrap();
    fs::write(&from, photo(60, 40, &with(block(same, versions())))).unwrap();
    for key in KEEPERS.iter().chain(&OTHERS).filter(|k| **k != "pdf") {
        assert_eq!(save(&from, PLENTY, &request(key, NOTHING), &to).unwrap().lost, []);
        save(&bare, PLENTY, &request(key, NOTHING), &other).unwrap();
        assert!(fs::read(&to).unwrap() == fs::read(&other).unwrap(), "{key}");
    }
    // Without a profile the colours are taken for sRGB and said to be, whatever EXIF says.
    let mut adobe = versions();
    adobe[3] = o.short(0xA001, &[0xFFFF]);
    // (With something else in it: what is plain is no block of a TIFF's.)
    adobe.insert(1, o.text(0x9003, "2026:06:01 20:15:31"));
    fs::write(&from, photo(60, 40, &with(block(plain(), adobe)))).unwrap();
    let space = |req: &Request| {
        save(&from, PLENTY, req, &to).unwrap();
        read(&of_file(&to).exif.unwrap()).get(&("exif", 0xA001)).map(|v| v.2.clone())
    };
    for key in ["png", "jpeg", "tiff", "jxl", "jp2", "webp", "avif"] {
        for colour in [Colour::Auto, Colour::Srgb] {
            let want = if key == "tiff" { [1, 0] } else { [0, 1] };
            assert_eq!(space(&Request { colour, ..request(key, NOTHING) }), Some(want.to_vec()), "{key}");
        }
    }
    // The resolution is that of the file.
    let ppi = |req: &Request| {
        save(&from, PLENTY, req, &to).unwrap();
        read(&of_file(&to).exif.unwrap()).get(&("main", 0x011A)).map(|v| v.2.clone())
    };
    let number = |n: u32| Some([(n * 1000).to_be_bytes(), 1000u32.to_be_bytes()].concat());
    for key in ["png", "jpeg", "jxl"] {
        assert_eq!(ppi(&request(key, NOTHING)), number(72));
        assert_eq!(ppi(&Request { ppi: Some(240.0), ..request(key, NOTHING) }), number(240));
    }
}

/// Some kinds of files have no resolution of their own, and their readers give none: the
/// one that EXIF says is the picture's, there and in what is made of them.
#[test]
fn a_resolution_that_only_exif_says() {
    let _one = alone();
    let d = Folder::new("ppi");
    let (first, jxl, to) = (d.0.join("first.jpg"), d.0.join("source.jxl"), d.0.join("to"));
    let mut camera = cameras().remove(0);
    let o = camera.order;
    for (unit, x, want) in [(2, (300, 1), 300.0), (3, (118_110, 1000), 299.9994), (2, (0, 0), 0.0), (1, (4, 3), 0.0)] {
        for t in [o.short(0x0128, &[unit]), o.ratio(0x011A, &[x]), o.ratio(0x011B, &[x])] {
            let at = camera.main.iter().position(|m| m.0 == t.0).unwrap();
            camera.main[at] = t;
        }
        fs::write(&first, photo(60, 40, &Meta::NONE)).unwrap();
        save(&first, PLENTY, &request("jxl", NOTHING), &jxl).unwrap();
        // (The bare codestream in a box, and the camera's own block before it.)
        let bare = fs::read(&jxl).unwrap();
        let boxes = [&b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl "[..], &wrap::jxl(&details(&camera)), &[0, 0, 0, 0], b"jxlc", &bare].concat();
        fs::write(&jxl, boxes).unwrap();
        let from = Store::open(&jxl, Budget { ram: PLENTY, workers: 4 }).unwrap();
        assert_eq!(from.header().ppi, None);
        let known = want > 0.0;
        for key in ["jpeg", "png", "tiff", "bmp", "jxl", "webp", "avif"] {
            for (given, remove, all) in [(None, NOTHING, if known { want } else { 96.0 }), (None, LOCATION, if known { want } else { 96.0 }), (Some(240.0), NOTHING, 240.0), (None, ALL, 96.0)] {
                let what = format!("{unit}, {x:?} into {key}, {given:?}, {remove:?}");
                let saved = save(&jxl, PLENTY, &Request { ppi: given, ..request(key, remove) }, &to).unwrap();
                assert!((saved.ppi - all).abs() < 0.001, "{what}: {}", saved.ppi);
                let read_back = Store::open(&to, Budget { ram: PLENTY, workers: 4 }).unwrap().header().ppi;
                assert!(if matches!(key, "jxl" | "bmp" | "webp" | "avif") { read_back.is_none() } else { (read_back.unwrap() - all).abs() < 0.02 }, "{what}: {read_back:?}");
                if key == "bmp" || remove == ALL {
                    continue;
                }
                let says = exif::resolution(&of_file(&to).exif.unwrap());
                let none = key == "jxl" && !known && given.is_none();
                assert!(if none { says.is_none() } else { (says.unwrap() - all).abs() < 0.001 }, "{what}: {says:?}");
            }
        }
    }
}

/// A picture is held, and its file is another one by the time it is saved: nothing of that one gets
/// into the new file, and it is said.
#[test]
fn another_picture_in_the_file_by_then() {
    let _one = alone();
    let d = Folder::new("another");
    let (from, to, never) = (d.0.join("from.jpg"), d.0.join("to"), d.0.join("never"));
    let first = photo(300, 200, &details(&cameras()[1]));
    let mut other = details(&cameras()[0]);
    let o = cameras()[0].order;
    other.exif = Some(Camera { main: vec![o.text(0x010E, "Brought by another"), o.ratio(0x011A, &[(150, 1)]), o.ratio(0x011B, &[(150, 1)]), o.short(0x0128, &[2])], ..cameras().remove(0) }.block());
    other.xmp = Some(packet().replace("Br&#xFC;cke", "Brought by another").into_bytes());
    assert!(found_in(other.xmp.as_deref().unwrap(), b"Brought by another"));
    let other = photo(310, 190, &other);
    for key in KEEPERS.iter().chain(&OTHERS) {
        for (what, lost) in [("the same", false), ("another", true), ("gone", true)] {
            fs::write(&from, &first).unwrap();
            let store = Arc::new(Store::open(&from, Budget { ram: PLENTY, workers: 4 }).unwrap());
            let frame = store.frame().unwrap();
            store.load(&frame).unwrap();
            match what {
                "another" => fs::write(&from, &other).unwrap(),
                "gone" => fs::remove_file(&from).unwrap(),
                _ => {}
            }
            let saved = export::export(&store, &frame, &request(key, NOTHING), &to, &NEVER).unwrap();
            let file = fs::read(&to).unwrap();
            assert_eq!(saved.lost.contains(&Lost::Source), lost, "{key}, {what}: {:?}", saved.lost);
            assert!(!found_in(&file, b"Brought by another"), "{key}, {what}");
            assert_eq!((store.header().ppi, saved.ppi), (Some(72.0), 72.0), "{key}, {what}");
            // (EXIF turns it a quarter. A PDF isn't read here.)
            assert!(saved.width == 200 || *key == "ico", "{key}, {what}: {} wide", saved.width);
            assert!(*key == "pdf" || pixels(&to).0 == saved.width, "{key}, {what}");
            if lost {
                assert_eq!(saved.lost.len(), 1, "{key}, {what}: {:?}", saved.lost);
                // (With all of them removed nothing is missing. A PDF takes the file's JPEG then.)
                let bare = export::export(&store, &frame, &request(key, ALL), &never, &NEVER).unwrap();
                assert_eq!(bare.lost, [], "{key}, {what}");
                assert!(fs::read(&never).unwrap() == file, "{key}, {what}: something else is in it");
            }
        }
    }
    assert!(Lost::Source.words().contains("changed or removed after it was opened"));
}

/// Past what the format's level 5 holds libjxl makes a file of boxes itself. The details
/// go into that one: by all ways, and over the source, the file opens and has them.
#[test]
fn a_jpeg_xl_past_level_5() {
    let _one = alone();
    let d = Folder::new("level");
    let (from, to) = (d.0.join("from.png"), d.0.join("to.jxl"));
    let boxes_of = |file: &[u8]| {
        let (mut at, mut names) = (0, Vec::new());
        while at < file.len() {
            let n = match u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) {
                1 => u64::from_be_bytes(file[at + 8..at + 16].try_into().unwrap()) as usize,
                n => n as usize,
            };
            assert!(n >= 8 && at + n <= file.len(), "a box of {n} bytes at {at} of {}", file.len());
            names.push(String::from_utf8(file[at + 4..at + 8].to_vec()).unwrap());
            at += n;
        }
        names.join(" ")
    };
    for (w, h, large, both) in [(262_144, 16, false, &[true][..]), (262_200, 16, true, &[false, true])] {
        let px = picture(w, h);
        png::write(&from, &View { data: &px, stride: w as usize * 3, w, h }, None, 300.0, 4, &NEVER).unwrap();
        let mut file = fs::read(&from).unwrap();
        file.splice(33..33, wrap::png(&details(&cameras()[1])));
        fs::write(&from, file).unwrap();
        let says = of_file(&from);
        for &lossless in both {
            let what = format!("{w} x {h}, lossless {lossless}");
            let bare = Request { lossless, ..request("jxl", ALL) };
            save(&from, PLENTY, &bare, &to).unwrap();
            let without = fs::read(&to).unwrap();
            assert_eq!(without.starts_with(b"\xFF\x0A"), !large, "{what}");
            let was = pixels(&to);
            assert!(!lossless || was.2 == px, "{what}");
            for overlap in [true, false] {
                let req = Request { lossless, overlap, ..request("jxl", NOTHING) };
                let saved = save(&from, PLENTY, &req, &to).unwrap();
                let file = fs::read(&to).unwrap();
                let order = if large { "JXL  ftyp jxll jxlc Exif xml " } else { "JXL  ftyp Exif xml  jxlc" };
                assert_eq!(boxes_of(&file), order, "{what}");
                same("jxl", &of_file(&to), &wanted("jxl", &says, w, h, NOTHING, saved.ppi), &what);
                assert!(pixels(&to) == was, "{what}: other pixels");
            }
            if large && lossless {
                let (over, about) = (Request { lossless, ..request("jxl", NOTHING) }, of_file(&to));
                save(&to, PLENTY, &over, &to).unwrap();
                assert!(pixels(&to) == was && of_file(&to) == about, "{what}, over itself");
            }
        }
    }
}

/// Changed at random: every save succeeds, the file opens and has the picture.
#[test]
fn damaged_details_never_stop_a_save() {
    let _one = alone();
    let d = Folder::new("damaged");
    let cameras = cameras();
    let next = AtomicUsize::new(0);
    let counts = Mutex::new(BTreeMap::<String, usize>::new());
    let start = Instant::now();
    const N: usize = 2400;
    std::thread::scope(|s| {
        for t in 0..4 {
            let (next, counts, cameras, d) = (&next, &counts, &cameras, &d.0);
            s.spawn(move || {
                let (from, to) = (d.join(format!("{t}.jpg")), d.join(format!("{t}.out")));
                while let i @ 0..N = next.fetch_add(1, Ordering::Relaxed) {
                    let mut x = 0x9E37_79B9_7F4A_7C15u64.wrapping_mul(i as u64 + 1);
                    let mut random = |n: usize| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        (x >> 11) as usize % n.max(1)
                    };
                    let mut meta = details(&cameras[i % 6]);
                    for block in [&mut meta.exif, &mut meta.xmp, &mut meta.iptc].into_iter().flatten() {
                        match random(4) {
                            0 => block.truncate(random(block.len())),
                            1 => (0..1 + random(40)).for_each(|_| { let at = random(block.len()); block[at] = random(256) as u8; }),
                            2 => { let at = random(block.len().min(400)); block[at] = [0, 0xFF, 0x7F, 0x80][random(4)]; }
                            _ => {}
                        }
                        if block.len() < 8 {
                            block.resize(8, 0);
                        }
                    }
                    fs::write(&from, photo(60, 40, &meta)).unwrap();
                    let key = KEEPERS[(i / 6) % KEEPERS.len()];
                    let remove = [NOTHING, NOTHING, LOCATION][(i / 48) % 3];
                    let saved = save(&from, PLENTY, &request(key, remove), &to).unwrap_or_else(|e| panic!("{i}, {key}: {e:?}"));
                    let (w, h, _) = pixels(&to);
                    assert!((w, h) == (60, 40) || (w, h) == (40, 60), "{i}, {key}");
                    let mut counts = counts.lock().unwrap();
                    for lost in &saved.lost {
                        *counts.entry(format!("{lost:?}")).or_insert(0) += 1;
                    }
                    let says = of_file(&to);
                    assert!(says.exif.is_none_or(|b| exif::is_sound(&b)) && says.xmp.is_none_or(|b| dfv_engine::meta::xmp::is_sound(&b)), "{i}, {key}");
                }
            });
        }
    });
    let counts = counts.into_inner().unwrap();
    println!("{N} saves in {:.1} s: {counts:#?}", start.elapsed().as_secs_f64());
    assert!(counts.iter().filter(|c| c.0.contains("Damaged")).map(|c| c.1).sum::<usize>() > 100);
}

/// Blocks near the most that is taken along: the time and memory of a save.
#[test]
fn the_largest_blocks() {
    let _one = alone();
    let d = Folder::new("largest");
    let (from, to, bare) = (d.0.join("from.tif"), d.0.join("to"), d.0.join("bare.tif"));
    fs::write(d.0.join("a.jpg"), photo(60, 40, &Meta::NONE)).unwrap();
    save(&d.0.join("a.jpg"), PLENTY, &request("tiff", NOTHING), &bare).unwrap();
    let long = |n: usize| {
        let more: String = (0..n / 1_000_000).map(|i| format!("<m:p{i}>{}</m:p{i}>\n   ", "x".repeat(1_000_000))).collect();
        packet().replacen("<tiff:ImageLength>", &format!("{more}<tiff:ImageLength>"), 1).replacen("xmlns:q=", "xmlns:m=\"http://example.com/m/\" xmlns:q=", 1)
    };
    // As a TIFF of its own holds them: entries behind the picture.
    let with = |xmp: Vec<u8>, more: usize| {
        let mut file = fs::read(&bare).unwrap();
        let at = u32::from_le_bytes(file[4..8].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes(file[at..at + 2].try_into().unwrap()) as usize;
        let mut entries: Vec<[u8; 12]> = file[at + 2..at + 2 + 12 * n].chunks(12).map(|c| c.try_into().unwrap()).collect();
        for (tag, kind, block) in [(0x010Eu16, 2u16, vec![b'd'; more]), (0x02BC, 1, xmp)] {
            file.resize(file.len().next_multiple_of(2), 0);
            let mut e = [0; 12];
            e[..2].copy_from_slice(&tag.to_le_bytes());
            e[2..4].copy_from_slice(&kind.to_le_bytes());
            e[4..8].copy_from_slice(&(block.len() as u32).to_le_bytes());
            e[8..].copy_from_slice(&(file.len() as u32).to_le_bytes());
            file.extend(block);
            entries.push(e);
        }
        entries.sort_by_key(|e| u16::from_le_bytes([e[0], e[1]]));
        file.resize(file.len().next_multiple_of(2), 0);
        let ifd = file.len() as u32;
        file.extend((entries.len() as u16).to_le_bytes());
        file.extend(entries.concat());
        file.extend([0; 4]);
        file[4..8].copy_from_slice(&ifd.to_le_bytes());
        file
    };
    for (what, xmp, text) in [("30 MB of XMP", 30, 0), ("20 MB of each", 20, 20 << 20), ("30 MB of each", 30, 30 << 20)] {
        fs::write(&from, with(long(xmp * 1_000_000).into_bytes(), text)).unwrap();
        for key in KEEPERS.iter().chain(&["bmp"]) {
            let store = Arc::new(Store::open_to_save(&from, Budget { ram: PLENTY, workers: 4 }, How::default()).unwrap());
            LARGEST.store(0, Ordering::Relaxed);
            let held = HELD.load(Ordering::Relaxed);
            MOST.store(held, Ordering::Relaxed);
            let start = Instant::now();
            let saved = export::save(&store, &request(key, NOTHING), &to, &NEVER).unwrap();
            let (ms, most) = (start.elapsed().as_secs_f64() * 1e3, (MOST.load(Ordering::Relaxed) - held) as usize >> 20);
            let largest = LARGEST.load(Ordering::Relaxed);
            println!("{what} into {key}: {ms:.0} ms, {most} MB at once, the largest {} MB, {} MB written, {:?}", largest >> 20, saved.bytes >> 20, saved.lost);
            assert!(largest <= MAX_BLOCK + 4096, "{what}, {key}: {largest}");
            assert!(most <= 4 * (MAX_BLOCK >> 20) + 40, "{what}, {key}: {most} MB");
            assert!(ms < 3000.0, "{what}, {key}: {ms} ms");
            assert_eq!(pixels(&to).0, if *key == "ico" { 256 } else { 60 });
        }
    }
}

#[test]
fn a_saved_picture_opens_as_its_kind() {
    // (A JPEG XL in boxes, a JPEG 2000 and a GIF with more of them.)
    let _one = alone();
    let d = Folder::new("kinds");
    let (from, to) = (d.0.join("from.jpg"), d.0.join("to"));
    fs::write(&from, photo(300, 200, &details(&cameras()[2]))).unwrap();
    for (key, kind) in [("jpeg", Kind::Jpeg), ("png", Kind::Png), ("tiff", Kind::Tiff), ("jxl", Kind::JpegXl), ("jp2", Kind::Jpeg2k), ("gif", Kind::Gif), ("webp", Kind::Webp), ("avif", Kind::Avif)] {
        for lossless in [false, true].into_iter().filter(|l| !l || formats::save(key).unwrap().lossless) {
            let saved = save(&from, PLENTY, &Request { lossless, ..request(key, NOTHING) }, &to).unwrap();
            assert_eq!(saved.phases.road, Road::Memory);
            assert_eq!(sniff(&fs::read(&to).unwrap(), ""), Some(kind));
            let store = Store::open(&to, Budget { ram: PLENTY, workers: 4 }).unwrap();
            assert_eq!((store.header().turn, store.header().width, store.header().height), (1, saved.width, saved.height), "{key}");
            // (GIF has none; the others say it in EXIF alone, which their readers leave out.)
            if !matches!(key, "gif" | "jxl" | "webp" | "avif") {
                assert!((store.header().ppi.unwrap() - saved.ppi).abs() < 0.01, "{key}: {:?}", store.header().ppi);
            }
        }
    }
}
