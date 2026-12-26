//! `export::save`, from the file on (PHASE6_DESIGN 6.1 and 4.4, note of
//! P6-E1): every writer that is READY, on each of the ways the pixels take.
//!
//! - A picture that is too big for the memory it is given comes out as the file
//!   that it is with plenty: read as it is written (a TIFF, PNG, BMP and FITS
//!   that give bands), or from a scratch file (a JPEG, a picture stored
//!   turned), level, cut out, shrunk, grown, turned and brought to sRGB.
//! - The bar never goes back, takes no step over 5% and is full only at the end.
//! - A cancel in the middle of each ends it soon, and leaves nothing.
//! - A write that fails half way is told of in words; nothing stays of the new
//!   file, and the old one stays as it was. (A full disk: export_extra.rs, and
//!   for the scratch file reduced.rs.)

#[path = "common/tries.rs"]
mod tries;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dfv_engine::error::{plain_words, Doing};
use dfv_engine::export::extra::{self, TABLE};
use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, formats, jpeg, png, tiff, Colour, Progress, Refusal, Request, Road};
use dfv_engine::{messages, Budget, Frame, How, Store};

static NEVER: AtomicI32 = AtomicI32::new(0);

/// The tests here time things and count this process's scratch files.
static ONE: Mutex<()> = Mutex::new(());

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("dfv-export-save-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Folder(d)
    }

    fn names(&self) -> Vec<String> {
        fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// This process's scratch files that are there now.
fn scratch_files() -> usize {
    let ours = format!("dfv-reduced-{}-", std::process::id());
    fs::read_dir(std::env::temp_dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&ours)).count()
}

/// Slopes, edges and noise.
fn picture(w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(w as usize * h as usize * 3);
    let mut x = 0x9E37_79B9u32;
    for y in 0..h {
        for c in 0..w {
            x = x.wrapping_mul(0x915F_77F5).wrapping_add(0x2C1B_3C6D);
            let edge = if (c / 97 + y / 61) % 2 == 0 { 40 } else { 0 };
            let n = (x >> 28) as u32;
            v.extend([(c * 200 / w + edge + n) as u8, (y * 190 / h + edge + n / 2) as u8, ((c + y) % 180 + n) as u8]);
        }
    }
    v
}

/// The files `picture(w, h)` is read from, one for each way of reading.
fn sources(d: &Path, w: u32, h: u32) -> Vec<(&'static str, PathBuf)> {
    let px = picture(w, h);
    let v = View { data: &px, stride: w as usize * 3, w, h };
    let own = |name: &str| d.join(name);
    let mut all = vec![];
    // Strips of 64 rows, an uncompressed one that is shown from its mapping,
    // slabs, rows as they lie, planes.
    tiff::write_with(&own("lzw.tif"), &v, None, 300.0, 4, &tiff::Options { bigtiff: false, rows_per_strip: 64, classic_limit: u32::MAX as u64 }, &NEVER).unwrap();
    all.push(("lzw.tif", own("lzw.tif")));
    png::write(&own("slabs.png"), &v, None, 300.0, 4, &NEVER).unwrap();
    all.push(("slabs.png", own("slabs.png")));
    let page = extra::Page { threads: 4, ..extra::Page::new(extra::Pixels::Plain(v)) };
    for (name, key) in [("rows.bmp", "bmp"), ("planes.fits", "fits"), ("whole.qoi", "qoi")] {
        extra::save(&own(name), key, &page).unwrap();
        all.push((name, own(name)));
    }
    fs::write(own("view.tif"), plain_tiff(&px, w, h, 1)).unwrap();
    all.push(("view.tif", own("view.tif")));
    fs::write(own("turned.tif"), plain_tiff(&px, w, h, 6)).unwrap();
    all.push(("turned.tif", own("turned.tif")));
    dfv_engine::export::jpeg::write(&own("photo.jpg"), &v, 92, (2, 2), None, 300.0, 4, &NEVER).unwrap();
    all.push(("photo.jpg", own("photo.jpg")));
    all
}

/// An uncompressed RGB TIFF in one strip, stored as `turn` says.
fn plain_tiff(px: &[u8], w: u32, h: u32, turn: u32) -> Vec<u8> {
    let mut f = b"II*\0\x08\0\0\0".to_vec();
    let entries: [(u16, u16, u32, u32); 11] = [
        (256, 4, 1, w),
        (257, 4, 1, h),
        (258, 3, 3, 146),
        (259, 3, 1, 1),
        (262, 3, 1, 2),
        (273, 4, 1, 160),
        (274, 3, 1, turn),
        (277, 3, 1, 3),
        (278, 4, 1, h),
        (279, 4, 1, px.len() as u32),
        (284, 3, 1, 1),
    ];
    f.extend((entries.len() as u16).to_le_bytes());
    for (tag, kind, count, value) in entries {
        f.extend(tag.to_le_bytes());
        f.extend(kind.to_le_bytes());
        f.extend(count.to_le_bytes());
        f.extend(value.to_le_bytes());
    }
    f.extend([0; 4]);
    f.extend([8, 0, 8, 0, 8, 0]);
    f.resize(160, 0);
    f.extend(px);
    f
}

fn ready() -> impl Iterator<Item = &'static str> {
    TABLE.iter().map(|r| r.key).filter(|k| extra::ready(k))
}

fn request(key: &str) -> Request {
    Request { threads: 4, ..Request::new(formats::save(key).unwrap()) }
}

fn save(from: &Path, ram: u64, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<export::Saved, Refusal> {
    let store = Arc::new(Store::open_to_save(from, Budget { ram, workers: 4 }, How::default()).unwrap());
    export::save(&store, req, out, cancel)
}

const PLENTY: u64 = 8 << 30;

#[test]
fn short_of_memory_the_files_are_the_same() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("same");
    let (w, h) = (2600, 1900);
    let sources = sources(&d.0, w, h);
    let shapes: [(&str, Request); 8] = [
        ("whole", request("png")),
        ("cut out", Request { box_: Some([900.0, 800.0, 1201.0, 703.0]), ..request("png") }),
        ("shrunk", Request { out_size: Some((700, 511)), ..request("png") }),
        ("cut and grown", Request { box_: Some([900.0, 800.0, 301.0, 203.0]), out_size: Some((1100, 742)), ..request("png") }),
        ("wider, lower", Request { out_size: Some((3000, 900)), ..request("png") }),
        ("turned", Request { box_: Some([1200.0, 900.0, 801.0, 603.0]), angle: 11.0, ..request("png") }),
        ("turned and shrunk", Request { box_: Some([1200.0, 900.0, 801.0, 603.0]), angle: -4.0, out_size: Some((267, 201)), ..request("png") }),
        ("light", Request { out_size: Some((700, 511)), linear: true, ..request("png") }),
    ];
    let mut roads = std::collections::BTreeMap::new();
    let mut files = 0;
    for (name, from) in &sources {
        for (i, (shape, how)) in shapes.iter().enumerate() {
            // (Every writer for the whole; what comes before them is the same for all.)
            for key in ready().filter(|k| i == 0 || i == 1 && *name == "lzw.tif" || matches!(*k, "png" | "bmp")) {
                let what = format!("{name}, {shape}, {key}");
                let fmt = formats::save(key).unwrap();
                let (a, b) = (d.0.join(format!("a{}", fmt.ext)), d.0.join(format!("b{}", fmt.ext)));
                let req = Request { fmt, ..how.clone() };
                save(from, PLENTY, &req, &a, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                // 14.8 MB of pixels don't fit in 60% of 20 MB, so nor do those
                // made of them; the writer goes by what there is.
                let store = Arc::new(Store::open_to_save(from, Budget { ram: 20 << 20, workers: 4 }, How::default()).unwrap());
                assert!(store.on_disk(), "{what}");
                let saved = export::save(&store, &req, &b, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{what}: another file");
                *roads.entry(format!("{:?}", saved.phases.road)).or_insert(0) += 1;
                // The same with the made pixels, and a writer's memory, on the disk.
                if matches!(key, "png" | "jpeg") && i > 0 {
                    let req = Request { ram: Some(3 << 20), ..req };
                    save(from, 20 << 20, &req, &b, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                    assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{what}: another file with the pixels on the disk");
                }
                fs::remove_file(&a).unwrap();
                fs::remove_file(&b).unwrap();
                files += 1;
            }
        }
    }
    // A kind that is decoded to be opened needs the memory for that.
    // (Radiance, stored column by column.)
    let hdr = d.0.join("whole.hdr");
    let mut file = format!("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n+X {w} -Y {h}\n").into_bytes();
    file.extend(picture(w, h).chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 128]));
    fs::write(&hdr, file).unwrap();
    let e = Store::open_to_save(&hdr, Budget { ram: 20 << 20, workers: 4 }, How::default()).err().unwrap();
    fs::remove_file(&hdr).unwrap();
    assert!(e.kind == dfv_engine::ErrorKind::TooBig && e.reason.contains("can't be read piece by piece"), "{e:?}");
    println!("{files} files the same; by road: {roads:?}");
    assert!(roads["Parts"] > 40 && roads["Scratch"] > 40 && roads["AsItIs"] == 1);
    assert_eq!(d.names().len(), sources.len(), "{:?}", d.names());
    assert_eq!(scratch_files(), 0);
}

/// `file`, a JPEG or PNG of ours, saying that it is stored turned (EXIF's way).
fn saying_turned(file: &[u8], turn: u8) -> Vec<u8> {
    if file.starts_with(b"\x89PNG") {
        let chunk = [&b"eXIfMM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0"[..], &[turn, 0, 0, 0, 0, 0, 0]].concat();
        let crc = !chunk.iter().fold(!0u32, |crc, &b| (0..8).fold(crc ^ b as u32, |c, _| if c & 1 == 1 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 }));
        // (In place of the one that says it is ours: what we write is upright, so
        // our own aren't asked.)
        let at = file.windows(4).position(|w| w == b"dfSL").unwrap() - 4;
        let next = at + 12 + u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        return [&file[..at], &(chunk.len() as u32 - 4).to_be_bytes(), &chunk, &crc.to_be_bytes(), &file[next..]].concat();
    }
    // (The JPEG has EXIF that says 1.)
    let entry = b"\x12\x01\x03\0\x01\0\0\0";
    let at = file.windows(entry.len()).position(|w| w == entry).unwrap() + entry.len();
    [&file[..at], &[turn], &file[at + 1..]].concat()
}

/// What the window does with a picture too big for the memory (`open_held`,
/// loaded, then saved): one that is stored turned is held, shown and saved as it
/// is stored. (A JPEG stored taller than it is shown was never finished: the
/// writer waited for rows by a count of bands made of the turned height.)
#[test]
fn what_is_held_reduced_is_saved_as_it_is_shown() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("held");
    let mut saves = 0;
    for (w, h) in [(700u32, 1900u32), (1900, 700)] {
        let px = picture(w, h);
        let v = View { data: &px, stride: w as usize * 3, w, h };
        let mut files = Vec::new();
        let own = d.0.join("upright");
        jpeg::write(&own, &v, 92, (2, 2), None, 300.0, 4, &NEVER).unwrap();
        let jpg = fs::read(&own).unwrap();
        files.push(("jpg", jpg.clone(), (2..=8).map(|turn| (turn, saying_turned(&jpg, turn))).collect::<Vec<_>>()));
        png::write(&own, &v, None, 300.0, 4, &NEVER).unwrap();
        let file = fs::read(&own).unwrap();
        files.push(("png", file.clone(), vec![(6, saying_turned(&file, 6)), (3, saying_turned(&file, 3))]));
        files.push(("tif", plain_tiff(&px, w, h, 1), [6, 3].map(|turn| (turn, plain_tiff(&px, w, h, turn as u32))).to_vec()));
        fs::remove_file(&own).unwrap();
        for (kind, upright, turned) in files {
            let (own, from) = (d.0.join(format!("upright.{kind}")), d.0.join(format!("turned.{kind}")));
            fs::write(&own, upright).unwrap();
            let shapes = [
                ("whole", request("png")),
                ("cut out", Request { box_: Some([300.0, 350.0, 401.0, 503.0]), ..request("png") }),
                ("turned", Request { box_: Some([350.0, 350.0, 401.0, 303.0]), angle: 11.0, out_size: Some((300, 227)), ..request("png") }),
            ];
            for (shape, how) in &shapes {
                for key in ready().filter(|k| *shape == "whole" || matches!(*k, "jpeg" | "png" | "bmp")) {
                    let fmt = formats::save(key).unwrap();
                    let (a, b) = (d.0.join(format!("a{}", fmt.ext)), d.0.join(format!("b{}", fmt.ext)));
                    save(&own, PLENTY, &Request { fmt, ..how.clone() }, &a, &NEVER).unwrap();
                    for (turn, file) in turned.iter().filter(|t| t.0 == 6 || key == "jpeg") {
                        fs::write(&from, file).unwrap();
                        let whole = Store::open_how(&from, Budget { ram: PLENTY, workers: 4 }, How::default()).unwrap();
                        assert_eq!((whole.header().turn, whole.header().stored_size()), (*turn, (w, h)));
                        drop(whole);
                        // With the memory there is by then, and without (which some writers can't do).
                        let little = Some(3 << 20).filter(|_| matches!(key, "jpeg" | "png" | "tiff"));
                        for ram in [None].into_iter().chain(little.map(Some)) {
                            let what = format!("{kind} of {w} x {h}, stored as {turn}, {shape}, {key}, {ram:?}");
                            let store = Arc::new(Store::open_held(&from, Budget { ram: 1 << 20, workers: 4 }).unwrap());
                            let head = store.header();
                            assert!(head.top > 0 && (head.width, head.height, head.turn) == (w, h, 1), "{what}");
                            let held = store.frame().unwrap();
                            store.load(&held).unwrap();
                            // (Cancelled after a minute: then it would never have ended.)
                            let cancel = Arc::new(AtomicI32::new(0));
                            let (ended, end) = std::sync::mpsc::channel::<()>();
                            let c = Arc::clone(&cancel);
                            let watch = std::thread::spawn(move || {
                                if end.recv_timeout(Duration::from_secs(60)).is_err() {
                                    c.store(1, Ordering::Release);
                                }
                            });
                            let saved = export::save(&store, &Request { fmt, ram, ..how.clone() }, &b, &cancel);
                            let _ = ended.send(());
                            watch.join().unwrap();
                            let saved = saved.unwrap_or_else(|e| panic!("{what}: {e:?}"));
                            let size = how.out_size.or(how.box_.map(|b| (b[2] as u32, b[3] as u32))).unwrap_or((w, h));
                            let most = extra::of(key).unwrap().keeps.square;
                            // (An Apple icon has the next of its sizes.)
                            let side = |most| match size.0.max(size.1).min(most) {
                                long if key == "icns" => long.next_power_of_two().max(16),
                                long => long,
                            };
                            let size = most.map_or(size, |most| (side(most), side(most)));
                            assert_eq!((saved.width, saved.height), size, "{what}");
                            assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{what}: another file");
                            fs::remove_file(&b).unwrap();
                            saves += 1;
                        }
                        fs::remove_file(&from).unwrap();
                    }
                    fs::remove_file(&a).unwrap();
                }
            }
            fs::remove_file(&own).unwrap();
        }
    }
    println!("{saves} saves of pictures held reduced");
    assert_eq!((d.names().len(), scratch_files()), (0, 0));
}

/// A picture saved over its own file, whole or a small part of it, with memory
/// for it and without, on each of the ways it may be read: it comes out as it
/// does beside it.
/// The file is another one than when it was opened: what is saved is the picture
/// that is shown, or nothing, and never what lies there now.
#[test]
fn a_file_that_changed_since_it_was_opened() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("changed");
    let (own, out) = (d.0.join("a.jpg"), d.0.join("x"));
    let (w, h) = (700u32, 1900u32);
    let jpeg = |px: &[u8], w: u32, h: u32| {
        jpeg::write(&out, &View { data: px, stride: w as usize * 3, w, h }, 92, (2, 2), None, 300.0, 4, &NEVER).unwrap();
        let file = fs::read(&out).unwrap();
        fs::remove_file(&out).unwrap();
        file
    };
    let shown = jpeg(&picture(w, h), w, h);
    let upside_down: Vec<u8> = picture(w, h).into_iter().rev().collect();
    let others = [jpeg(&upside_down, w, h), jpeg(&picture(300, 200), 300, 200), b"no picture at all".to_vec(), vec![]];
    let open = |held: bool| {
        fs::write(&own, &shown).unwrap();
        let little = Budget { ram: 1 << 20, workers: 4 };
        let store = if held { Store::open_held(&own, little) } else { Store::open(&own, Budget { ram: PLENTY, ..little }) };
        let store = Arc::new(store.unwrap());
        assert_eq!(store.header().top > 0, held);
        let frame = store.frame().unwrap();
        store.load(&frame).unwrap();
        // (So that what is written now is written at another time.)
        std::thread::sleep(Duration::from_millis(40));
        (store, frame)
    };
    // As the viewer does it, which has loaded it.
    let save = |held: &(Arc<Store>, Frame), key: &str| {
        export::export(&held.0, &held.1, &request(key), &out, &NEVER).map(|_| fs::read(&out).unwrap())
    };

    // Held reduced it is read from its file again: that is refused, in words.
    for other in &others {
        let store = open(true);
        fs::write(&own, other).unwrap();
        let Err(Refusal::Load(e)) = save(&store, "png") else { panic!("saved from another file") };
        assert_eq!(plain_words(&e, Doing::Read), messages::CHANGED);
        assert_eq!(d.names(), ["a.jpg"]);
    }
    let store = open(true);
    fs::remove_file(&own).unwrap();
    let Err(Refusal::Load(e)) = save(&store, "png") else { panic!("saved from no file") };
    assert_ne!(plain_words(&e, Doing::Read), messages::CHANGED);
    let store = open(true);
    save(&store, "png").unwrap();
    fs::remove_file(&out).unwrap();

    // Its pixels are held: a PDF is made of them, as when the file is gone. (With the
    // file as it was the JPEG goes in as it is.)
    let holds = |pdf: &[u8], jpeg: &[u8]| pdf.windows(4096).any(|p| p == &jpeg[jpeg.len() - 4096..]);
    let store = open(false);
    assert!(holds(&save(&store, "pdf").unwrap(), &shown));
    fs::remove_file(&own).unwrap();
    let from_pixels = save(&store, "pdf").unwrap();
    assert!(!holds(&from_pixels, &shown));
    for other in &others {
        let store = open(false);
        fs::write(&own, other).unwrap();
        assert!(save(&store, "pdf").unwrap() == from_pixels, "another picture than is shown");
    }
}

/// The same of one that was only opened to be saved, whichever way it is read then: 8-bit
/// RGB, so that nothing but the plain road looks. (Windows lets nobody write to a file
/// that is mapped, as some of them are.)
#[test]
fn a_file_that_changes_before_it_is_read_to_be_saved() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let (d, others) = (Folder::new("before"), Folder::new("before-others"));
    let (all, others) = (sources(&d.0, 1700, 1900), sources(&others.0, 1710, 1890));
    let (there, out) = (all.len(), d.0.join("x"));
    let (mut refused, mut held) = (Vec::new(), Vec::new());
    for ((name, own), (_, other)) in all.iter().zip(&others) {
        let (first, second) = (fs::read(own).unwrap(), fs::read(other).unwrap());
        for ram in [PLENTY, 3 << 20] {
            for (key, box_) in [("png", None), ("jpeg", None), ("bmp", Some([850.0, 950.0, 200.0, 100.0]))] {
                let what = format!("{name} as {key} with {ram}");
                fs::write(own, &first).unwrap();
                let store = Store::open_to_save(own, Budget { ram, workers: 4 }, How::default()).unwrap();
                assert!(!store.changed(), "{what}");
                if fs::write(own, &second).is_err() {
                    assert!(cfg!(windows), "{what}");
                    held.push(what);
                    continue;
                }
                assert!(store.changed(), "{what}");
                let saved = export::save(&Arc::new(store), &Request { box_, ram: Some(ram), ..request(key) }, &out, &NEVER);
                assert!(matches!(&saved, Err(Refusal::Load(e)) if e.reason == messages::CHANGED_MEANWHILE), "{what}: {saved:?}");
                assert_eq!(d.names().len(), there, "{what}");
                refused.push(what);
            }
        }
    }
    println!("refused: {refused:?}; held by their mapping: {}", held.len());
    assert!(refused.len() >= 6, "{refused:?}");
}

/// The same of what is decoded as it is opened and held with all its bits (16 bits, floats):
/// refused for every format, not saved as it was for some and as it is now for others.
#[test]
fn one_held_as_decoded_that_changes_before_it_is_saved() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("held");
    let (own, out) = (d.0.join("a"), d.0.join("x"));
    let deep = |v: u8| [b"P6\n30 20\n65535\n".as_slice(), &vec![v; 30 * 20 * 6]].concat();
    let float = |v: f32| [b"PF\n30 20\n-1.0\n".as_slice(), &v.to_le_bytes().repeat(30 * 20 * 3)].concat();
    for (what, first, second) in [("16 bits", deep(9), deep(200)), ("floats", float(0.25), float(0.5))] {
        for key in ["tiff", "png", "jpeg"] {
            fs::write(&own, &first).unwrap();
            let open = || Arc::new(Store::open_to_save(&own, Budget { ram: PLENTY, workers: 4 }, How::default()).unwrap());
            export::save(&open(), &request(key), &out, &NEVER).unwrap();
            fs::remove_file(&out).unwrap();
            let store = open();
            // (So that what is written now is written at another time.)
            std::thread::sleep(Duration::from_millis(40));
            fs::write(&own, &second).unwrap();
            let saved = export::save(&store, &request(key), &out, &NEVER);
            assert!(matches!(&saved, Err(Refusal::Load(e)) if e.reason == messages::CHANGED_MEANWHILE), "{what} as {key}: {saved:?}");
            assert_eq!(d.names().len(), 1, "{what} as {key}");
        }
    }
}

/// A picture that is shown straight from its file, which is cut short meanwhile (Windows
/// lets nobody do that): what is missing reads as zeros, and that isn't saved.
#[cfg(unix)]
#[test]
fn a_file_cut_short_under_its_picture() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("cut");
    let own = d.0.join("a.tif");
    let (w, h) = (900, 1200);
    let file = plain_tiff(&picture(w, h), w, h, 1);
    // (The follow road, and the other.)
    for key in ["tiff", "jpeg", "png", "bmp", "pdf"] {
        fs::write(&own, &file).unwrap();
        let store = Store::open(&own, Budget { ram: PLENTY, workers: 4 }).unwrap();
        let frame = store.frame().unwrap();
        assert!(frame.is_view());
        store.load(&frame).unwrap();
        fs::OpenOptions::new().write(true).open(&own).unwrap().set_len(file.len() as u64 / 2).unwrap();
        let out = d.0.join("x");
        match export::export(&store, &frame, &request(key), &out, &NEVER) {
            Err(Refusal::Words(e) | Refusal::Load(e)) => assert_eq!(plain_words(&e, Doing::Save), messages::DAMAGED_PART, "{key}"),
            other => panic!("{key}: {other:?}"),
        }
        assert_eq!(d.names(), ["a.tif"], "{key}");
    }
}

#[test]
fn a_picture_is_saved_over_its_own_file() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("over");
    // (Over 64 MB of pixels: a small part of so much is read by itself.)
    let (w, h) = (5200, 4400);
    let sources = sources(&d.0, w, h);
    let (small, whole) = (Request { box_: Some([2000.0, 900.0, 1000.0, 800.0]), ..request("png") }, request("png"));
    let turned = Request { box_: Some([2000.0, 1300.0, 1000.0, 800.0]), angle: 5.0, ..request("png") };
    for (name, from) in sources.iter().filter(|(n, _)| *n != "whole.qoi") {
        let kept = fs::read(from).unwrap();
        let ext = from.extension().unwrap().to_string_lossy();
        let key = formats::SAVE.iter().find(|f| f.ext.ends_with(&*ext)).unwrap().key;
        for (shape, how) in [("small", &small), ("turned", &turned), ("whole", &whole)] {
            for ram in [PLENTY, 100 << 20] {
                let what = format!("{name}, {shape}, {} MB", ram >> 20);
                let req = Request { ram: Some(1 << 30), fmt: formats::save(key).unwrap(), ..how.clone() };
                let beside = d.0.join("beside");
                let road = save(from, ram, &req, &beside, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}")).phases.road;
                let saved = save(from, ram, &req, from, &NEVER).unwrap_or_else(|e| panic!("{what}, over its own file: {e:?}"));
                assert_eq!(saved.phases.road, road, "{what}");
                assert!(fs::read(from).unwrap() == fs::read(&beside).unwrap(), "{what}: another file");
                fs::write(from, &kept).unwrap();
                fs::remove_file(&beside).unwrap();
            }
        }
        // As the window does, which holds it reduced.
        let store = Arc::new(Store::open_held(from, Budget { ram: 30 << 20, workers: 4 }).unwrap());
        assert!(store.header().top > 0, "{name}");
        store.load(&store.frame().unwrap()).unwrap();
        let req = Request { ram: Some(100 << 20), fmt: formats::save("png").unwrap(), ..whole.clone() };
        export::save(&store, &req, from, &NEVER).unwrap_or_else(|e| panic!("{name}, held reduced: {e:?}"));
        fs::write(from, &kept).unwrap();
    }
    assert_eq!((d.names().len(), scratch_files()), (sources.len(), 0));
}

/// Every format that this program opens too, whole and a part of it.
#[test]
fn every_kind_is_saved_over_itself() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("rare-over");
    let photo = sources(&d.0, 1300, 903).into_iter().find(|s| s.0 == "lzw.tif").unwrap().1;
    for key in ready() {
        let f = formats::save(key).unwrap();
        let (from, beside) = (d.0.join(format!("from{}", f.ext)), d.0.join(format!("beside{}", f.ext)));
        save(&photo, PLENTY, &request(key), &from, &NEVER).unwrap();
        // (Not each has a reader yet.)
        let Err(e) = Store::open_to_save(&from, Budget { ram: PLENTY, workers: 4 }, How::default()) else {
            for how in [request(key), Request { box_: Some([90.0, 80.0, 61.0, 47.0]), ..request(key) }] {
                save(&from, PLENTY, &how, &beside, &NEVER).unwrap_or_else(|e| panic!("{key}: {e:?}"));
                save(&from, PLENTY, &how, &from, &NEVER).unwrap_or_else(|e| panic!("{key} over itself: {e:?}"));
                assert!(fs::read(&from).unwrap() == fs::read(&beside).unwrap(), "{key}: another file");
            }
            continue;
        };
        println!("{key}: {}", e.reason);
    }
    assert!(d.names().iter().all(|n| !n.ends_with(".part")));
}

#[test]
fn colours_are_brought_to_srgb_piece_by_piece_too() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("srgb");
    let (w, h) = (2600, 1900);
    let px = picture(w, h);
    let v = View { data: &px, stride: w as usize * 3, w, h };
    let p3 = p3();
    let (a, b, from) = (d.0.join("a.png"), d.0.join("b.png"), d.0.join("p3.png"));
    png::write(&from, &v, Some(&p3), 300.0, 4, &NEVER).unwrap();
    for (box_, size) in [(None, None), (Some([900.0, 800.0, 1201.0, 703.0]), None), (None, Some((700, 511)))] {
        let req = Request { colour: Colour::Srgb, box_, out_size: size, ..request("png") };
        let saved = save(&from, PLENTY, &req, &a, &NEVER).unwrap();
        assert!(saved.colour.starts_with("converted"), "{}", saved.colour);
        let saved = save(&from, 20 << 20, &req, &b, &NEVER).unwrap();
        assert_eq!(saved.phases.road, Road::Parts);
        assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{box_:?} {size:?}");
    }
}

/// Display P3's profile: a matrix and sRGB's curve.
fn p3() -> Vec<u8> {
    let s15 = |v: f64| ((v * 65536.0).round() as i32).to_be_bytes();
    let xyz = |v: [f64; 3]| [b"XYZ \0\0\0\0".to_vec(), v.iter().flat_map(|&x| s15(x)).collect()].concat();
    let para = [&b"para\0\0\0\0\0\x03\0\0"[..], &[2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045].iter().flat_map(|&x| s15(x)).collect::<Vec<u8>>()].concat();
    let tags: [(&[u8; 4], Vec<u8>); 7] = [
        (b"wtpt", xyz([0.9642, 1.0, 0.8249])),
        (b"rXYZ", xyz([0.51512, 0.24120, -0.00105])),
        (b"gXYZ", xyz([0.29198, 0.69225, 0.04189])),
        (b"bXYZ", xyz([0.15710, 0.06657, 0.78407])),
        (b"rTRC", para.clone()),
        (b"gTRC", para.clone()),
        (b"bTRC", para),
    ];
    let mut head = vec![0u8; 128];
    head[8..12].copy_from_slice(&[2, 0x20, 0, 0]);
    head[12..24].copy_from_slice(b"mntrRGB XYZ ");
    head[36..40].copy_from_slice(b"acsp");
    [0.9642, 1.0, 0.8249].iter().enumerate().for_each(|(i, &v)| head[68 + i * 4..72 + i * 4].copy_from_slice(&s15(v)));
    let mut table = (tags.len() as u32).to_be_bytes().to_vec();
    let mut data = Vec::new();
    for (name, bytes) in &tags {
        let at = 128 + 4 + tags.len() * 12 + data.len();
        table.extend(*name);
        table.extend((at as u32).to_be_bytes());
        table.extend((bytes.len() as u32).to_be_bytes());
        data.extend(bytes);
    }
    let mut all = [head, table, data].concat();
    let len = (all.len() as u32).to_be_bytes();
    all[..4].copy_from_slice(&len);
    all
}

/// 18 megapixels, as a camera's.
const CAMERA: (u32, u32) = (5184, 3456);

/// The largest step of a bar, of the whole.
const MOST: f64 = 0.05 + 1e-9;

/// The same where a picture that doesn't fit is read by parts of 2 MB: one of them is 2.9%
/// of the bar for a picture as small as these (54 MB), and two that end in the same moment
/// are told as one, 5.9%. (Four processors that begin together did so in each of four tries
/// on two of GitHub's machines, 2026-12-25. For the pictures that road is for, a part is
/// less than 1%.)
const MOST_BY_PARTS: f64 = 0.06;

/// A save's largest step, 1 for the most it may be, and how it went.
fn bar(from: &Path, ram: u64, key: &str, how: &Request, d: &Path) -> (f64, String) {
    let fmt = formats::save(key).unwrap();
    let store = Arc::new(Store::open_to_save(from, Budget { ram, workers: 4 }, How::default()).unwrap());
    let seen = Arc::new(Mutex::new(vec![(0.0f64, Instant::now())]));
    let s = Arc::clone(&seen);
    let progress = Arc::new(Progress::telling(move |x| s.lock().unwrap().push((x, Instant::now()))));
    // (A PDF of the JPEG as it is has nothing to tell.)
    let quality = (key == "pdf").then_some(90);
    let req = Request { fmt, quality, threads: 8, progress: Some(Arc::clone(&progress)), ..how.clone() };
    let saved = export::save(&store, &req, &d.join(format!("out{}", fmt.ext)), &NEVER).unwrap_or_else(|e| panic!("{key}: {e:?}"));
    let seen = seen.lock().unwrap();
    let ms = |i: usize| (seen[i].1 - seen[0].1).as_secs_f64() * 1000.0;
    let took = ms(seen.len() - 1);
    let half = seen.iter().enumerate().rev().find(|(i, _)| ms(*i) * 2.0 <= took).unwrap().1 .0;
    let mut most = (0.0, 0);
    for (i, s) in seen.windows(2).enumerate() {
        assert!(s[1].0 > s[0].0, "{key}: it goes back");
        if s[1].0 - s[0].0 > most.0 {
            most = (s[1].0 - s[0].0, i);
        }
    }
    assert_eq!((seen.last().unwrap().0, seen.iter().filter(|s| s.0 >= 1.0).count(), progress.get()), (1.0, 1, 1.0), "{key}");
    let at = most.1;
    let how = format!(
        "{:?}: {} steps, the largest {:.1}% at {:.1}%, {:.1} ms of {took:.0}; {:.0}% half way",
        saved.phases.road, seen.len() - 1, most.0 * 100.0, seen[at].0 * 100.0, ms(at + 1) - ms(at), half * 100.0,
    );
    (most.0 / if matches!(saved.phases.road, export::Road::Parts) { MOST_BY_PARTS } else { MOST }, how)
}

#[test]
fn the_bar_rises_evenly_on_every_road() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("bar");
    let sources = sources(&d.0, CAMERA.0, CAMERA.1);
    let shapes: [(&str, Request); 3] = [
        ("whole", request("png")),
        ("shrunk", Request { out_size: Some((3000, 2000)), ..request("png") }),
        ("turned", Request { box_: Some([2500.0, 1700.0, 3001.0, 2003.0]), angle: 11.0, ..request("png") }),
    ];
    let mut worst = Vec::new();
    for (name, from) in sources.iter().filter(|(n, _)| matches!(*n, "lzw.tif" | "photo.jpg" | "turned.tif" | "whole.qoi")) {
        for (shape, how) in &shapes {
            for key in ready() {
                // (The ways to the pixels with two writers, the writers with two.)
                if !(matches!(key, "png" | "bmp") || *shape == "whole" && matches!(*name, "lzw.tif" | "photo.jpg")) {
                    continue;
                }
                for ram in [PLENTY, 60 << 20].into_iter().take(if *name == "whole.qoi" { 1 } else { 2 }) {
                    // (On a busy PC a thread may wait for its turn, and then much is
                    // done at once: the best of a few tries. What is always too coarse
                    // fails the last time as well.)
                    let mut best = (f64::MAX, String::new());
                    for _ in 0..12 {
                        let tried = bar(from, ram, key, how, &d.0);
                        if key == "jxr" {
                            // (Its library can't say how far it is: PHASE6_DESIGN 5.3. So the
                            // bar rises as far as the coding, stands, and ends.)
                            best = (0.0, tried.1);
                            break;
                        }
                        if tried.0 < best.0 {
                            best = tried;
                        }
                        if best.0 <= 1.0 {
                            break;
                        }
                    }
                    worst.push((best.0, format!("{name}, {shape}, {key}, {}", best.1)));
                }
            }
        }
    }
    worst.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!("{} saves; the largest steps:", worst.len());
    worst.iter().for_each(|w| println!("  {}", w.1));
    let over: Vec<&String> = worst.iter().filter(|w| w.0 > 1.0).map(|w| &w.1).collect();
    assert!(over.is_empty(), "{over:#?}");
}

const SOON: Duration = Duration::from_millis(50);

/// The time from a cancel at `share` of the bar until the save has ended; None
/// where it had looked at the flag for the last time (then the file is whole).
fn cancelled_at(share: f64, from: &Path, ram: u64, key: &str, how: &Request, d: &Path) -> Option<Duration> {
    let fmt = formats::save(key).unwrap();
    let cancel = Arc::new(AtomicI32::new(0));
    let when = Arc::new(Mutex::new(None));
    let (c, w) = (Arc::clone(&cancel), Arc::clone(&when));
    let progress = Progress::telling(move |x| {
        if x >= share {
            w.lock().unwrap().get_or_insert_with(Instant::now);
            c.store(1, Ordering::Release);
        }
    });
    let out = d.join(format!("out{}", fmt.ext));
    let quality = (key == "pdf").then_some(90);
    let req = Request { fmt, quality, threads: 8, progress: Some(Arc::new(progress)), ..how.clone() };
    match save(from, ram, &req, &out, &cancel) {
        Err(Refusal::Cancelled) => Some(when.lock().unwrap().unwrap().elapsed()),
        Ok(_) => {
            fs::remove_file(&out).unwrap();
            None
        }
        Err(e) => panic!("{key} at {share}: {e:?}"),
    }
}

#[test]
fn a_cancel_on_every_road_is_quick_and_leaves_nothing() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("cancel");
    let sources = sources(&d.0, CAMERA.0, CAMERA.1);
    let shapes: [(&str, Request); 3] = [
        ("whole", request("png")),
        ("shrunk", Request { out_size: Some((3000, 2000)), ..request("png") }),
        ("turned", Request { box_: Some([2500.0, 1700.0, 3001.0, 2003.0]), angle: 11.0, ..request("png") }),
    ];
    let mut count = 0;
    // (Eight threads on fewer processors would make a machine look slower than it is.)
    let threads = dfv_engine::budget::usable_cpus().unwrap_or(8).min(8);
    // (On Linux the .part file's unlink waits while the kernel writes that file's last pages
    // to the disk, 60 to 300 ms now and then: with a4f666f, before P6-W5b, as well as after.
    // No processor has work then, so the PC looks quiet. A cancel of ours that is slow is so each time.)
    let may = if cfg!(target_os = "linux") { 5 } else { 1 };
    let mut stop = |key, how: &Request, from: &Path, ram, share, what: &str| {
        let mut one = || {
            let after = cancelled_at(share, from, ram, key, how, &d.0);
            assert_eq!(d.names().len(), sources.len(), "{what}: {:?}", d.names());
            assert_eq!(scratch_files(), 0, "{what}");
            count += 1;
            after
        };
        tries::tried(what, threads, || match one() {
            Some(took) if took >= SOON && took >= SOON.mul_f64(tries::allowed(threads)) => Err(tries::missed(may, format!("{took:?} instead of {SOON:?}"))),
            took => Ok(took),
        })
    };
    let mut took = Vec::new();
    for (name, from) in sources.iter().filter(|(n, _)| matches!(*n, "lzw.tif" | "photo.jpg" | "turned.tif")) {
        for (shape, how) in &shapes {
            for key in ready() {
                if !(matches!(key, "png" | "bmp") || *shape == "whole" && matches!(*name, "lzw.tif" | "photo.jpg")) {
                    continue;
                }
                for ram in [PLENTY, 60 << 20] {
                    for share in [0.05, 0.4, 0.8] {
                        let what = format!("{name}, {shape}, {key}, {} MB, at {share}", ram >> 20);
                        took.extend(stop(key, how, from, ram, share, &what).map(|t| (t, what)));
                    }
                }
            }
        }
    }
    took.sort_by(|a, b| b.0.cmp(&a.0));
    println!("{} cancelled in {count} tries; the slowest:", took.len());
    took.iter().take(12).for_each(|t| println!("  {:.0} ms  {}", t.0.as_secs_f64() * 1000.0, t.1));
    assert!(took.len() > 200);
}

/// Another handle takes the file for itself once part of it is there: every
/// write after that fails, as on a disk that was pulled out.
#[cfg(windows)]
#[test]
fn a_write_that_fails_half_way_is_told_of_and_nothing_stays() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("fails");
    let sources = sources(&d.0, CAMERA.0, CAMERA.1);
    let mut tried = 0;
    for (name, from) in sources.iter().filter(|(n, _)| matches!(*n, "lzw.tif" | "photo.jpg")) {
        for key in ready() {
            for ram in [PLENTY, 60 << 20] {
                let what = format!("{name}, {key}, {} MB", ram >> 20);
                let fmt = formats::save(key).unwrap();
                let out = d.0.join(format!("out{}", fmt.ext));
                fs::write(&out, b"the old file").unwrap();
                let taken: Arc<Mutex<Option<fs::File>>> = Arc::default();
                let (t, folder) = (Arc::clone(&taken), d.0.clone());
                let progress = Progress::telling(move |_| {
                    let mut t = t.lock().unwrap();
                    if t.is_none() {
                        let part = fs::read_dir(&folder).unwrap().flatten().find(|e| e.file_name().to_string_lossy().ends_with(".part"));
                        *t = part.and_then(|p| fs::OpenOptions::new().read(true).write(true).open(p.path()).ok()).inspect(|f| f.lock().unwrap());
                    }
                });
                let quality = (key == "pdf").then_some(90);
                let req = Request { quality, threads: 8, progress: Some(Arc::new(progress)), ..request(key) };
                let saved = save(from, ram, &req, &out, &NEVER);
                let locked = taken.lock().unwrap().take().is_some();
                assert!(locked, "{what}: the file was never there");
                match saved {
                    Err(Refusal::Words(e)) => {
                        let said = dfv_engine::plain_words(&e, dfv_engine::Doing::Save);
                        assert!(said.len() > 20 && !said.contains("panic"), "{what}: {said}");
                        tried += 1;
                        if ram == PLENTY && *name == "lzw.tif" {
                            println!("{key}: {said}");
                        }
                    }
                    other => panic!("{what}: {other:?}"),
                }
                assert_eq!(fs::read(&out).unwrap(), b"the old file", "{what}");
                fs::remove_file(&out).unwrap();
                assert_eq!(d.names().len(), sources.len(), "{what}: {:?}", d.names());
                assert_eq!(scratch_files(), 0, "{what}");
            }
        }
    }
    assert!(tried >= 4 * 15, "{tried}");
}

#[test]
fn what_a_format_has_no_such_thing_as_is_told() {
    let of = |key: &str, how: fn(Request) -> Request| how(Request::new(formats::save(key).unwrap())).no_such_thing();
    let lossless = |r: Request| Request { lossless: true, ..r };
    let quality = |r: Request| Request { quality: Some(80), ..r };
    let ppi = |r: Request| Request { ppi: Some(300.0), ..r };
    let half = |r: Request| Request { subsampling: (2, 2), ..r };
    for key in ready() {
        assert_eq!(of(key, |r| r), None, "{key}");
        let f = formats::save(key).unwrap();
        assert_eq!(of(key, quality).is_none(), f.quality != 0, "{key}");
        assert_eq!(of(key, half).is_none(), key == "jpeg", "{key}");
        assert_eq!(of(key, ppi).is_none(), matches!(key, "jpeg" | "png" | "tiff" | "webp" | "avif" | "jp2" | "jxr" | "bmp" | "pdf" | "psd" | "pcx"), "{key}");
        assert_eq!(of(key, lossless).is_none(), !matches!(key, "jpeg" | "gif" | "pgm" | "wbmp" | "xbm" | "xpm"), "{key}");
    }
    assert_eq!(of("gif", lossless).unwrap(), "GIF can't be saved without loss: it has only 256 colours");
    // Both at once is no contradiction: the one says what the other is for.
    assert_eq!(of("jxl", |r| Request { quality: Some(80), lossless: true, ..r }), None);
}
