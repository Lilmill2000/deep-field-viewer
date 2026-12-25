//! P6-M1: the metadata module. Blocks and files are made here (common/blocks.rs)
//! and read back by a reader of the test's own; real files are those of
//! dfv-bench-data, where that is.
//!
//! Two scripts in tests/fixtures belong to it. `make_meta.py` has other
//! programs' libraries (Pillow, tifffile, libvips, imagecodecs) write files into
//! native/target/meta-made, which `other_writers` reads; without them it says so
//! and passes. `check_meta.py` reads with those libraries what the tests here
//! leave in native/target/meta.

#[path = "common/blocks.rs"]
mod blocks;
#[path = "common/tries.rs"]
mod tries;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use blocks::{cameras, files, follow, found_in, note_at, packet, places_in, read, records, Camera, Order, Read};
use dfv_engine::meta::{exif, iptc, wrap, xmp, Blocks, Meta, Remove, MAX_BLOCK};
use dfv_engine::sniff::{sniff, Kind};

/// Counts what this thread asks for: the largest request, what it holds, and
/// the most it held.
struct Counting;

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
    static HELD: Cell<isize> = const { Cell::new(0) };
    static MOST: Cell<isize> = const { Cell::new(0) };
}

fn count(more: isize) {
    let _ = LARGEST.try_with(|l| l.set(l.get().max(more.max(0) as usize)));
    let _ = HELD.try_with(|h| {
        h.set(h.get() + more);
        let _ = MOST.try_with(|m| m.set(m.get().max(h.get())));
    });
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

/// What `f` answers, the largest piece of memory it asked for, and the most it
/// had at once.
fn counted<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    LARGEST.set(0);
    let before = HELD.get();
    MOST.set(before);
    let answer = f();
    (answer, LARGEST.get(), (MOST.get() - before) as usize)
}

const LOCATION: Remove = Remove { location: true, all: false };
const NOTHING: Remove = Remove { location: false, all: false };
const ALL: Remove = Remove { location: false, all: true };

/// native/target/meta, for check_meta.py.
fn kept() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("meta");
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn keep(name: &str, data: &[u8]) {
    std::fs::write(kept().join(name), data).unwrap();
}

/// What `camera`'s block is to say once it is saved with 3000 x 2000 pixels.
fn wanted(camera: &Camera, no_location: bool) -> Read {
    let o = camera.order;
    let mut want = read_all(camera);
    want.retain(|(dir, tag), _| {
        !(camera.storage.contains(tag) && matches!(*dir, "main" | "exif")) && !(no_location && (*dir == "gps" || matches!(tag, 0x927C | 0xFDE8 | 0xFDE9)))
    });
    let number = |tag, v: u16| {
        let t = o.short(tag, &[v]);
        (t.1, t.2, t.3)
    };
    for (dir, tag, v) in [("main", 0x0112, 1), ("main", 0x0213, 1), ("main", 0x0100, 3000), ("exif", 0xA002, 3000), ("interop", 0x1001, 3000), ("interop", 0x1002, 2000)] {
        assert!(want.insert((dir, tag), number(tag, v)).is_some());
    }
    // (These two were LONGs.)
    for (dir, tag) in [("main", 0x0101), ("exif", 0xA003)] {
        assert!(want.insert((dir, tag), (4, 1, o.n32(2000).to_vec())).is_some());
    }
    want
}

/// All that `camera` was made of, as `read` gives it.
fn read_all(camera: &Camera) -> Read {
    let mut all = Read::new();
    for (dir, tags) in [("main", &camera.main), ("exif", &camera.exif), ("gps", &camera.gps), ("interop", &camera.interop)] {
        all.extend(tags.iter().map(|t| ((dir, t.0), (t.1, t.2, t.3.clone()))));
    }
    let note = camera.note();
    all.insert(("exif", 0x927C), (7, note.len() as u32, note));
    all
}

/// Bytes of `block` that no directory or value covers but zeros: none may be left.
fn no_leftovers(block: &[u8], camera: &Camera) {
    assert!(!found_in(block, &[0x5A; 16]), "{}: the small picture is still there", camera.name);
    assert!(!found_in(block, b"\xFF\xD8\xFF"), "{}: the small picture is still there", camera.name);
}

#[test]
fn six_cameras() {
    for camera in cameras() {
        let name = camera.name;
        let block = camera.block();
        assert_eq!(block.starts_with(b"II"), camera.order.little);
        assert!(places_in(&block).len() >= 4, "{name}: {:?}", places_in(&block));
        let said: Vec<_> = camera.note.1.iter().map(|t| (t.0, t.3.clone())).collect();
        assert_eq!(follow(&block, &camera, camera.note_at), said, "{name}: the test's own note");
        let (saved, largest, _) = counted(|| exif::for_saving(&block, 3000, 2000, false).unwrap());
        assert!(largest <= 2 * block.len(), "{name}: {largest} bytes for {}", block.len());
        assert_eq!(&saved[..2], &block[..2]);
        assert_eq!(read(&saved), wanted(&camera, false), "{name}");
        no_leftovers(&saved, &camera);
        // The maker's note where it was, all that its offsets lead to too.
        assert_eq!(note_at(&saved), Some(camera.note_at), "{name}");
        assert_eq!(follow(&saved, &camera, camera.note_at), said, "{name}");
        assert_eq!(exif::for_saving(&saved, 3000, 2000, false).unwrap(), saved, "{name}: once more changes nothing");

        let nowhere = exif::for_saving(&block, 3000, 2000, true).unwrap();
        assert_eq!(read(&nowhere), wanted(&camera, true), "{name}");
        assert_eq!(places_in(&nowhere), [""; 0], "{name}");
        no_leftovers(&nowhere, &camera);

        // For the writer: resolution and colour space.
        for (ppi, srgb) in [(300.0, true), (72.5, false), (0.0, true)] {
            let written = exif::for_writer(Some(&saved), ppi, srgb).unwrap();
            let mut want = wanted(&camera, false);
            let o = camera.order;
            want.retain(|k, _| !(k.0 == "main" && matches!(k.1, 0x011A | 0x011B | 0x0128)));
            let mut set = |dir, t: blocks::Tag| want.insert((dir, t.0), (t.1, t.2, t.3));
            if ppi > 0.0 {
                set("main", o.ratio(0x011A, &[((ppi * 1000.0) as u32, 1000)]));
                set("main", o.ratio(0x011B, &[((ppi * 1000.0) as u32, 1000)]));
                set("main", o.short(0x0128, &[2]));
            }
            if srgb {
                set("exif", o.short(0xA001, &[1]));
            }
            assert_eq!(read(&written), want, "{name} {ppi} {srgb}");
            assert_eq!(note_at(&written), Some(camera.note_at));
        }
        let file = name.replace(' ', "_");
        for (kind, data) in [("before", &block), ("saved", &saved), ("nowhere", &nowhere)] {
            keep(&format!("{file}.{kind}.exif"), data);
        }
        // Without its IFD0's place behind it, the same after a turn of phrase
        // that many files have: "Exif\0\0" first.
        assert_eq!(exif::for_saving(&[b"Exif\0\0", &block[..]].concat(), 3000, 2000, false).unwrap(), saved);
    }
}

/// The block that `export::jpeg` writes today is the one made from nothing.
#[test]
fn a_new_block_is_the_writers() {
    for ppi in [0.001, 72.0, 96.0, 254.13, 300.0, 1_000_000.0, 5_000_000_000.0] {
        let old = dfv_engine::export::jpeg::exif_resolution(ppi);
        assert_eq!(exif::for_writer(None, ppi, true).unwrap(), old[6..], "{ppi}");
    }
    assert_eq!(exif::for_writer(None, 0.0, true), None);
    assert_eq!(exif::for_writer(Some(b"nonsense"), 0.0, true), None);
}

/// Adobe RGB photos say so by the interoperability index alone.
#[test]
fn colour_space_follows_the_samples() {
    let mut camera = cameras().remove(3);
    camera.interop[0] = camera.order.text(1, "R03");
    let block = camera.block();
    let index = |srgb| read(&exif::for_writer(Some(&block), 300.0, srgb).unwrap())[&("interop", 1)].2.clone();
    assert_eq!((index(true), index(false)), (b"R98\0".to_vec(), b"R03\0".to_vec()));
}

/// A note that can't stay: moved, with the distance noted, or left out.
/// A comment in letters of two bytes stands in the block's byte order, and in a TIFF in the file's.
#[test]
fn a_comment_in_the_files_byte_order() {
    let text = |little: bool| ["UNICODE\0".as_bytes().to_vec(), "Brücke".encode_utf16().flat_map(|c| if little { c.to_le_bytes() } else { c.to_be_bytes() }).collect()].concat();
    for camera in cameras() {
        let mut camera = camera;
        let o = camera.order;
        camera.exif.retain(|t| t.0 != 0x9286);
        camera.exif.push(o.raw(0x9286, &text(o.little)));
        camera.exif.sort_by_key(|t| t.0);
        camera.gps.retain(|t| t.0 != 0x1B);
        camera.gps.push(o.raw(0x1B, &text(o.little)));
        camera.gps.sort_by_key(|t| t.0);
        let block = camera.block();
        let kept = read(&exif::for_saving(&block, 60, 40, false).unwrap());
        assert_eq!((&kept[&("exif", 0x9286)].2, &kept[&("gps", 0x1B)].2), (&text(o.little), &text(o.little)), "{}", camera.name);
        let (_, data) = exif::for_tiff(&block, 8, false).unwrap();
        let count = |what: &[u8]| data.windows(what.len()).filter(|w| *w == what).count();
        assert_eq!((count(&text(true)), count(&text(false))), (2, 0), "{}", camera.name);
    }
}

#[test]
fn notes_that_move() {
    let distance = |b: &[u8], o: Order| {
        let (typ, count, v) = read(b).get(&("exif", 0xEA1D))?.clone();
        assert_eq!((typ, count), (9, 1));
        let v = i32::from_le_bytes(v.try_into().unwrap());
        Some(if o.little { v } else { v.swap_bytes() })
    };
    for mut camera in cameras() {
        let said: Vec<_> = camera.note.1.iter().map(|t| (t.0, t.3.clone())).collect();
        let own = camera.note.2 != blocks::Base::Block;
        for at in [6_000, 20_000, 65_536, 65_538, 200_000] {
            camera.note_at = at;
            let block = camera.block();
            let saved = exif::for_saving(&block, 3000, 2000, false).unwrap();
            let now = note_at(&saved).unwrap();
            // One that counts from its own start goes where there is room.
            let stays = at <= 65_536 && (!own || at <= 6_000);
            assert_eq!(now == at, stays, "{} {at}: {now}", camera.name);
            assert_eq!(distance(&saved, camera.order), (!stays && !own).then_some(now as i32 - at as i32), "{} {at}", camera.name);
            let mut want = wanted(&camera, false);
            if let Some(d) = distance(&saved, camera.order) {
                want.insert(("exif", 0xEA1D), (9, 1, camera.order.n32(d as u32).to_vec()));
            }
            assert_eq!(read(&saved), want, "{} {at}", camera.name);
            if stays || own {
                assert_eq!(follow(&saved, &camera, now), said, "{} {at}", camera.name);
            }
            assert!(saved.len() <= block.len());
            // For a JPEG: closer, and it is said how far in all.
            let small = exif::within(&saved, saved.len() - 1);
            if let Some(d) = small.as_deref().and_then(|s| distance(s, camera.order)) {
                assert_eq!(note_at(small.as_deref().unwrap()).unwrap() as i32 - at as i32, d, "{} {at}", camera.name);
            }
        }
    }
}

#[test]
fn a_block_made_to_fit() {
    for mut camera in cameras() {
        let o = camera.order;
        camera.exif.push(o.raw(0x9999, &[0x33; 9_000]));
        camera.exif.push(o.raw(0x9998, &[0x34; 70_000]));
        camera.exif.sort_by_key(|t| t.0);
        let block = camera.block();
        let full = exif::for_saving(&block, 1, 1, false).unwrap();
        let all = read(&full);
        assert!(all.contains_key(&("exif", 0x9998)));
        assert_eq!(exif::within(&full, full.len()).unwrap(), full);
        for most in [65_527, 9_500, 4_000, 1_800, 900] {
            let small = exif::within(&full, most).unwrap();
            assert!(small.len() <= most, "{} {most}: {}", camera.name, small.len());
            let left = read(&small);
            // What is left is as it was, and it is what is short.
            assert!(left.iter().all(|(k, v)| all[k] == *v), "{} {most}", camera.name);
            assert!(left.contains_key(&("main", 0x0112)) && !left.contains_key(&("exif", 0x927C)));
            assert_eq!(left.contains_key(&("exif", 0x9999)), most == 65_527);
        }
        // (Its entries alone take over 700 bytes.)
        assert_eq!(exif::within(&full, 600), None);
    }
    // As many entries as there can be, each of a size of its own: the largest go,
    // and no more of them than must.
    let o = Order { little: true };
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    let mut tags: Vec<_> = (0..1000u16).map(|i| o.raw(0x5000 + i, &vec![1; 8 + 2 * ((i as usize * 7919) % 1000)])).collect();
    tags.push(o.long(0x8769, &[8 + 2 + 12 * 1001 + 4 + 1_100_000]));
    o.dir(&mut out, &tags, 0);
    out.resize(8 + 2 + 12 * 1001 + 4 + 1_100_000, 0);
    o.dir(&mut out, &(0..1000u16).map(|i| o.raw(0x9500 + i, &vec![2; 9 + 2 * ((i as usize * 7919) % 1000)])).collect::<Vec<_>>(), 0);
    let full = exif::for_saving(&out, 1, 1, false).unwrap();
    let mut small = Vec::new();
    quick("within", 0, 2 * full.len(), || small = exif::within(&full, 65_527).unwrap());
    let sizes = |b: &[u8]| read(b).into_values().map(|v| v.2.len()).collect::<Vec<_>>();
    let (all, left) = (sizes(&full), sizes(&small));
    let most = *left.iter().max().unwrap();
    assert_eq!((all.len(), left.len()), (2000, all.iter().filter(|&&n| n <= most).count()));
    assert!((65_527 - 12 * 2000..=65_527).contains(&small.len()), "{}", small.len());
}

/// The block as a TIFF has it: put into a file, big and small, it is the block
/// again.
#[test]
fn as_a_tiffs_own_directories() {
    for camera in cameras() {
        let saved = exif::for_saving(&camera.block(), 3000, 2000, false).unwrap();
        let meta = Meta { exif: Some(saved.clone()), xmp: Some(packet().into_bytes()), iptc: Some(records()) };
        for big in [false, true] {
            let file = tiff_file(&meta, big);
            let name = camera.name;
            keep(&format!("{}.{}", name.replace(' ', "_"), if big { "big.tif" } else { "tif" }), &file);
            let found = Meta::read(Kind::Tiff, &file);
            assert_eq!(found.xmp, meta.xmp);
            assert_eq!(found.iptc, meta.iptc);
            let block = exif::for_writer(found.exif.as_deref(), 72.0, camera.order.little).unwrap();
            // Its order is the TIFF's; the note's own bytes stay in the camera's.
            let mut want = wanted(&camera, false);
            want.retain(|k, _| k.0 != "main" || !matches!(k.1, 0x0100 | 0x0101 | 0x0213 | 0x011A | 0x011B | 0x0128));
            let numbers = |v: &(u16, u32, Vec<u8>)| {
                let mut v = v.clone();
                let n = [1, 1, 1, 2, 4, 4, 1, 1, 2, 4, 4, 4, 8].get(v.0 as usize).copied().unwrap_or(1);
                if !camera.order.little {
                    v.2.chunks_exact_mut(n).for_each(|c| c.reverse());
                }
                v
            };
            let got = read(&block);
            for (k, v) in &want {
                assert_eq!(got.get(k), Some(&numbers(v)), "{name} {big} {k:?}");
            }
            assert_eq!(got.len(), want.len() + 5, "{name}"); // (sizes, resolution)
            if !big {
                assert_eq!((note_at(&file), note_at(&block)), (Some(camera.note_at), Some(camera.note_at)), "{name}");
            }
        }
    }
}

/// A TIFF of 4 x 2 grey pixels with the blocks in it, as M2 is told to write one.
fn tiff_file(meta: &Meta, big: bool) -> Vec<u8> {
    let start = if big { 16 } else { 8 };
    let (more, data) = wrap::tiff(meta, start as u64, big);
    let pixels = start + data.len().next_multiple_of(16);
    let ifd = pixels + 16;
    let o = Order { little: true };
    let one = |tag, v: u32| (tag, 4u16, 1u64, v.to_le_bytes().to_vec());
    let mut tags = vec![one(0x0100, 4), one(0x0101, 2), one(0x0102, 8), one(0x0103, 1), one(0x0106, 1), one(0x0111, pixels as u32), one(0x0115, 1), one(0x0116, 2), one(0x0117, 8)];
    tags.extend([0x011A, 0x011B].map(|t| (t, 5, 1, [o.n32(72), o.n32(1)].concat())));
    tags.push((0x0128, 3, 1, vec![2, 0]));
    tags.extend(more.into_iter().map(|t| (t.tag, t.kind, t.count, t.value)));
    tags.sort_by_key(|t| t.0);
    let mut out = if big { b"II+\0\x08\0\0\0".to_vec() } else { b"II*\0".to_vec() };
    if big { out.extend((ifd as u64).to_le_bytes()) } else { out.extend((ifd as u32).to_le_bytes()) }
    out.extend(data);
    out.resize(pixels, 0);
    out.extend([0, 40, 80, 120, 160, 200, 240, 255]);
    out.resize(ifd, 0);
    let (head, entry, inline) = if big { (8, 20, 8) } else { (2, 12, 4) };
    let mut at = ifd + head + entry * tags.len() + inline;
    let mut tail = Vec::new();
    out.extend(&(tags.len() as u64).to_le_bytes()[..head]);
    for (tag, kind, count, mut value) in tags {
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(&count.to_le_bytes()[..inline]);
        if value.len() <= inline {
            value.resize(inline, 0);
            out.extend(value);
        } else {
            out.extend(&(at as u64).to_le_bytes()[..inline]);
            value.resize(value.len().next_multiple_of(2), 0);
            at += value.len();
            tail.extend(value);
        }
    }
    out.extend(&[0; 8][..inline]);
    out.extend(tail);
    out
}

/// Every kind that can hold a block, each with the three.
#[test]
fn found_in_every_kind() {
    let mut table = String::new();
    for camera in cameras() {
        let (block, xmp, iptc) = (camera.block(), packet(), records());
        let saved = exif::for_saving(&block, 3000, 2000, false).unwrap();
        for (name, kind, file) in files(&block, xmp.as_bytes(), &iptc) {
            // (A RAW is known by its name, not by its bytes alone.)
            if !matches!(kind, Kind::Raw | Kind::Psd) {
                assert_eq!(sniff(&file, name), Some(kind), "{name}");
            }
            let start = Instant::now();
            let (meta, _, most) = counted(|| Meta::read(kind, &file));
            let time = start.elapsed();
            // (200 KB for unpacking.)
            assert!(most <= 3 * file.len() + 200_000, "{name}: {most} bytes for a file of {}", file.len());
            let has = |what: &str| match (what, name) {
                ("exif", "PNG, iTXt compressed" | "PNG, ImageMagick's APP1" | "GIF") => false,
                ("xmp", "WebP, Exif first" | "Minolta MRW") => false,
                ("iptc", "PNG, ImageMagick's texts" | "Fujifilm RAF" | "Panasonic RW2" | "Olympus ORF" | "TIFF-shaped RAW" | "JPEG XR") => true,
                ("iptc", _) => ["JPEG, ", "TIFF", "PSD", "JPEG 2000"].iter().any(|n| name.starts_with(n)),
                _ => true,
            };
            assert_eq!(meta.exif.is_some(), has("exif"), "{name}: EXIF");
            assert_eq!(meta.xmp.as_deref(), has("xmp").then_some(xmp.as_bytes()), "{name}: XMP");
            let records = meta.iptc.as_deref().map(|b| &b[..iptc.len()]);
            assert_eq!(records, has("iptc").then_some(&iptc[..]), "{name}: IPTC");
            if let Some(found) = &meta.exif {
                let after = exif::for_saving(found, 3000, 2000, false).unwrap();
                if matches!(kind, Kind::Tiff | Kind::Raw | Kind::JpegXr) && !matches!(name, "Fujifilm RAF" | "Panasonic RW2") {
                    // Put together from the directories: the same tags.
                    let mut want = wanted(&camera, false);
                    want.remove(&("main", 0x0213));
                    if name == "Canon CR3" {
                        want.retain(|k, _| k.0 != "interop");
                        want.insert(("exif", 0x927C), read(&after)[&("exif", 0x927C)].clone());
                        assert_eq!(note_at(&after), Some(8));
                    }
                    assert_eq!(read(&after), want, "{name}");
                } else {
                    assert_eq!(found, &block, "{name}");
                    assert_eq!(after, saved);
                }
            }
            // Nothing of the place in anything that is saved.
            let nowhere = meta.for_saving(3000, 2000, LOCATION);
            for (what, block) in [("EXIF", &nowhere.exif), ("XMP", &nowhere.xmp), ("IPTC", &nowhere.iptc)] {
                assert_eq!(places_in(block.as_deref().unwrap_or_default()), [""; 0], "{name}: {what}");
            }
            assert_eq!(meta.for_saving(3000, 2000, ALL), Meta::NONE);
            if camera.name.starts_with("Canon") {
                let size = |b: &Option<Vec<u8>>| b.as_ref().map_or("-".into(), |b| b.len().to_string());
                table += &format!("{name:32} {:>7} {:>7} {:>7} {:>8.1} us\n", size(&meta.exif), size(&meta.xmp), size(&meta.iptc), time.as_secs_f64() * 1e6);
            }
        }
    }
    println!("{:32} {:>7} {:>7} {:>7}\n{table}", "kind", "EXIF", "XMP", "IPTC");
}

/// XMP longer than a segment, EXIF longer than one, IPTC in pieces.
#[test]
fn a_jpegs_parts_put_together() {
    let main = packet();
    let long = "a long value, ".repeat(600);
    let rest = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/" xmlns:more="http://example.com/more/"><R:RDF xmlns:R="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><R:Description R:about="" more:Story="{long}" xmlns:e="http://ns.adobe.com/exif/1.0/"><e:GPSLatitude>51,8.968N</e:GPSLatitude><more:Kept>yes</more:Kept></R:Description></R:RDF></x:xmpmeta>"#
    );
    let parts = blocks::extended(&main, &rest);
    let file = [&b"\xFF\xD8"[..], &parts, b"\xFF\xDA\0\x02"].concat();
    let found = Meta::read(Kind::Jpeg, &file).xmp.unwrap();
    assert!(found_in(&found, long.as_bytes()) && found_in(&found, b"51,8.968N</e:GPSLatitude>"));
    let saved = String::from_utf8(xmp::for_saving(&found, 3000, 2000, false).unwrap()).unwrap();
    assert!(saved.contains(&long) && saved.contains("<more:Kept>yes</more:Kept>") && !saved.contains("HasExtendedXMP"));
    let nowhere = xmp::for_saving(&found, 3000, 2000, true).unwrap();
    assert_eq!(places_in(&nowhere), [""; 0]);
    assert!(found_in(&nowhere, long.as_bytes()));
    keep("joined.xmp", &found);
    // One part missing: the main packet alone.
    let cut = [&file[..file.len() - 4 - 500], b"\xFF\xDA\0\x02"].concat();
    let alone = Meta::read(Kind::Jpeg, &cut).xmp.unwrap();
    assert!(!found_in(&alone, b"a long value") && xmp::for_saving(&alone, 1, 1, false).is_some());

    // EXIF of 150 KB in three segments, resources in two.
    let mut camera = cameras().remove(0);
    camera.exif.push(camera.order.raw(0xFF00, &vec![0x77; 150_000]));
    let block = camera.block();
    let mut file = b"\xFF\xD8".to_vec();
    file.extend(block.chunks(65_000).flat_map(|p| blocks::segment(0xE1, &[b"Exif\0\0", p])));
    let all = [blocks::resource(1005, &[1; 70_000]), blocks::resource(1028, &records())].concat();
    file.extend(all.chunks(60_000).flat_map(|p| blocks::segment(0xED, &[b"Photoshop 3.0\0", p])));
    file.extend(b"\xFF\xDA\0\x02");
    let found = Meta::read(Kind::Jpeg, &file);
    assert_eq!(found, Meta { exif: Some(block), xmp: None, iptc: Some(records()) });
}

/// What M2 will write, read back; whole files are kept for Python's readers.
#[test]
fn wrapped_for_every_target() {
    let long = format!("<more:Long>{}</more:Long>", "0123456789 ".repeat(20_000));
    let longer = packet().replacen("<tiff:ImageLength>", &format!("<more:Second xmlns:more='http://example.com/more/'>{}</more:Second><tiff:ImageLength>", "x".repeat(40_000)), 1);
    let longer = longer.replacen("   <dc:title>", &format!("   {}\n   <dc:title>", long.replacen("more:Long", "more:Long xmlns:more=\"http://example.com/more/\"", 1)), 1);
    for (camera, xmp) in cameras().into_iter().zip([packet(), longer, packet(), packet(), packet(), packet()]) {
        let name = camera.name.replace(' ', "_");
        let meta = Meta { exif: Some(camera.block()), xmp: Some(xmp.into_bytes()), iptc: Some(records()) }.for_saving(4, 2, NOTHING);
        let meta = Meta { exif: exif::for_writer(meta.exif.as_deref(), 300.0, true), ..meta };

        let jpeg = [b"\xFF\xD8", &wrap::jpeg(&meta)[..], &small_jpeg()[2..]].concat();
        keep(&format!("{name}.jpg"), &jpeg);
        let found = Meta::read(Kind::Jpeg, &jpeg);
        assert_eq!((&found.exif, &found.iptc), (&meta.exif, &meta.iptc), "{name}");
        // (A packet in two comes back in another order, but whole.)
        let same = |a: &Option<Vec<u8>>, b: &Option<Vec<u8>>| {
            let lines = |b: &Option<Vec<u8>>| {
                let text = String::from_utf8(xmp::for_saving(b.as_deref().unwrap(), 4, 2, false).unwrap()).unwrap();
                let mut all: Vec<String> = text.split(['<', '\n']).map(|l| l.trim().to_owned()).filter(|l| l.len() > 12 && !l.contains(":Description") && !l.contains("rdf:about")).collect();
                all.sort();
                all.dedup();
                all
            };
            let (a, b) = (lines(a), lines(b));
            let odd = |a: &[String], b: &[String]| a.iter().filter(|l| !b.contains(l)).map(|l| l.chars().take(80).collect()).collect::<Vec<String>>();
            assert_eq!((odd(&a, &b), odd(&b, &a)), (vec![], vec![]));
        };
        if meta.xmp.as_ref().unwrap().len() < 65_000 {
            assert_eq!(found.xmp, meta.xmp);
        } else {
            same(&found.xmp, &meta.xmp);
        }

        let mut png = small_png();
        png.splice(33..33, wrap::png(&meta));
        keep(&format!("{name}.png"), &png);
        assert_eq!(Meta::read(Kind::Png, &png), meta, "{name}");

        let chunks = wrap::webp(meta.exif.as_deref().unwrap(), meta.xmp.as_deref()).flat_map(|(a, b, c)| [&a, b, c].concat()).collect::<Vec<_>>();
        let mut webp = [&b"RIFF\0\0\0\0WEBPVP8X\x0A\0\0\0"[..], &[12, 0, 0, 0, 3, 0, 0, 1, 0, 0], SMALL_WEBP, &chunks].concat();
        let len = webp.len() as u32 - 8;
        webp[4..8].copy_from_slice(&len.to_le_bytes());
        keep(&format!("{name}.webp"), &webp);
        assert_eq!(Meta::read(Kind::Webp, &webp), Meta { iptc: None, ..meta.clone() }, "{name}");

        let boxes = [blocks::bmff(b"JXL ", b"\r\n\x87\n"), blocks::bmff(b"ftyp", b"jxl \0\0\0\0jxl "), wrap::jxl(&meta)].concat();
        assert_eq!(Meta::read(Kind::JpegXl, &boxes), Meta { iptc: None, ..meta.clone() }, "{name}");
    }
    assert_eq!(wrap::jpeg(&Meta::NONE), b"");
    assert_eq!(wrap::png(&Meta::NONE), b"");
    assert_eq!(wrap::tiff(&Meta::NONE, 8, false), (vec![], vec![]));
}

/// 4 x 2 pixels, a lossless WebP's chunk as Pillow makes it.
const SMALL_WEBP: &[u8] = b"VP8L\x11\0\0\0\x2F\x03\x40\0\0\x07\x50\x8F\x22\xD7\xA3\xFF\x81\x88\xE8\x7F\0\0";

/// Baseline, grey: one block of nothing but zeros.
fn small_jpeg() -> Vec<u8> {
    let table = |class: u8| blocks::segment(0xC4, &[&[class, 1], &[0; 16]]);
    let parts = [blocks::segment(0xDB, &[&[0], &[1; 64]]), blocks::segment(0xC0, &[&[8, 0, 2, 0, 4, 1, 1, 0x11, 0]]), table(0), table(0x10), blocks::segment(0xDA, &[&[1, 1, 0, 0, 63, 0]])];
    [b"\xFF\xD8", &parts.concat()[..], b"\x3F\xFF\xD9"].concat()
}

fn small_png() -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1A\n".to_vec();
    let chunk = |name: &[u8], body: &[u8]| {
        let all = [name, body].concat();
        let sum = !all.iter().fold(!0u32, |c, &b| (0..8).fold(c ^ b as u32, |c, _| if c & 1 == 1 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 }));
        [&(body.len() as u32).to_be_bytes()[..], &all, &sum.to_be_bytes()].concat()
    };
    out.extend(chunk(b"IHDR", &[0, 0, 0, 4, 0, 0, 0, 2, 8, 0, 0, 0, 0]));
    out.extend(chunk(b"IDAT", b"\x78\x01\x01\x0A\0\xF5\xFF\0\0\0\0\0\0\0\0\0\0\0\x0A\0\x01"));
    out.extend(chunk(b"IEND", b""));
    out
}

#[test]
fn xmp_corrected() {
    let text = packet();
    let saved = String::from_utf8(xmp::for_saving(text.as_bytes(), 3000, 2000, false).unwrap()).unwrap();
    keep("packet.before.xmp", text.as_bytes());
    keep("packet.saved.xmp", saved.as_bytes());
    let gone = ["tiff:BitsPerSample", "crs:", "ToneCurve", "Thumbnails", "/9j/"];
    for g in gone {
        assert!(!saved.replace("xmlns:crs", "").contains(g), "{g}");
    }
    for s in [
        "tiff:Orientation=\"1\"", "tiff:ImageWidth='3000'", "exif:PixelXDimension=\"3000\"", "<tiff:ImageLength>2000</tiff:ImageLength>",
        "<q:PixelYDimension>2000</q:PixelYDimension>", "exif:GPSLatitude=\"51,8.968N\"", "q:GPSLongitude = \"10,2.939W\"",
        "photoshop:Headline=\"A &quot;bridge&quot; &gt; a road\"", "Br&#xFC;cke &amp; <![CDATA[<River>]]>", "xmp:Rating=\"5\"",
        "<ext:LocationShown><rdf:Bag><rdf:li rdf:parseType=\"Resource\"><ext:City>Newtown</ext:City></rdf:li></rdf:Bag></ext:LocationShown>",
        "<!-- taken in Newtown -->", "\u{feff}",
    ] {
        assert!(saved.contains(s), "{s}\n{saved}");
    }
    // The padding is gone, and the rest is what it was.
    assert!(saved.starts_with("<?xpacket begin=") && saved.ends_with("</x:xmpmeta>\n<?xpacket end=\"w\"?>"));
    assert!(saved.len() < text.len() - 2000);
    assert_eq!(xmp::for_saving(saved.as_bytes(), 3000, 2000, false).unwrap(), saved.as_bytes());

    let nowhere = String::from_utf8(xmp::for_saving(text.as_bytes(), 3000, 2000, true).unwrap()).unwrap();
    keep("packet.nowhere.xmp", nowhere.as_bytes());
    assert_eq!(places_in(nowhere.as_bytes()), [""; 0]);
    for s in ["GPS", "City", "State", ":Location", "CountryCode", "Altitude", "<!--"] {
        assert!(!nowhere.contains(s), "{s}\n{nowhere}");
    }
    for s in ["ext:AOTitle=\"Statue\"", "An Artist", "exif:FNumber=\"28/10\"", "Br&#xFC;cke", "photoshop:Headline"] {
        assert!(nowhere.contains(s), "{s}\n{nowhere}");
    }
}

/// Other ways to write the same: prefixes, quotes, encodings, no packet around it.
#[test]
fn xmp_written_otherwise() {
    let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    let one = |head: &str, node: &str| format!("{head}<r:RDF xmlns:r=\"{rdf}\"><r:Description {node}</r:Description></r:RDF>");
    let run = |text: &str, gone| xmp::for_saving(text.as_bytes(), 30, 20, gone).map(|b| String::from_utf8(b).unwrap());
    // tiff's namespace under another prefix; the default one for elements.
    let a = one("", "xmlns:a='http://ns.adobe.com/tiff/1.0/' a:Orientation = '8' ><Rating xmlns='http://ns.adobe.com/xap/1.0/'>3</Rating>");
    assert_eq!(run(&a, false).unwrap(), a.replace("'8'", "'1'"));
    // A prefix that means one thing outside and another inside.
    let b = one("", "xmlns:a='http://ns.adobe.com/tiff/1.0/'><a:Orientation xmlns:a='http://example.com/'>8</a:Orientation>");
    assert_eq!(run(&b, false).unwrap(), b);
    // tiff: that isn't TIFF's.
    let c = one("", "xmlns:tiff='http://example.com/'><tiff:Orientation>8</tiff:Orientation>");
    assert_eq!(run(&c, false).unwrap(), c);
    // A value with a qualifier, an empty one: left out; then nothing is left.
    for v in ["<a:Orientation xml:lang='x'>8</a:Orientation>", "<a:Orientation/>", "<a:Orientation r:parseType='Resource'><r:value>8</r:value></a:Orientation>"] {
        assert_eq!(run(&one("", &format!("xmlns:a='http://ns.adobe.com/tiff/1.0/'>{v}")), false), None, "{v}");
        assert!(run(&one("", &format!("xmlns:a='http://ns.adobe.com/tiff/1.0/' a:Make='X'>{v}")), false).unwrap().ends_with("a:Make='X'></r:Description></r:RDF>"));
    }
    // UTF-16 and UTF-32, both orders, with and without a mark; Latin-1.
    let d = one("<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>", "xmlns:a='http://ns.adobe.com/tiff/1.0/' a:Artist='J\u{f6}rg \u{1F600}'>");
    let want = run(&d, false).unwrap();
    assert!(want.contains("J\u{f6}rg \u{1F600}"));
    for mark in ["", "\u{feff}"] {
        let text = format!("{mark}{d}");
        let two: Vec<u16> = text.encode_utf16().collect();
        let four: Vec<u32> = text.chars().map(|c| c as u32).collect();
        for data in [
            two.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
            two.iter().flat_map(|v| v.to_be_bytes()).collect(),
            four.iter().flat_map(|v| v.to_le_bytes()).collect(),
            four.iter().flat_map(|v| v.to_be_bytes()).collect(),
        ] {
            assert_eq!(xmp::for_saving(&data, 30, 20, false).unwrap(), want.as_bytes(), "{:?}", &data[..8]);
        }
    }
    let latin = one("", "xmlns:a='http://ns.adobe.com/tiff/1.0/' a:Artist='J\u{f6}rg'>");
    let bytes: Vec<u8> = latin.chars().map(|c| c as u8).collect();
    assert_eq!(xmp::for_saving(&bytes, 30, 20, false).unwrap(), latin.as_bytes());
    // Not taken: a document type (entities of its own), what isn't well formed,
    // XML that isn't RDF.
    for bad in [
        one("<!DOCTYPE r [<!ENTITY a 'b'>]>", "a='b'>"),
        a.replace("</r:RDF>", ""),
        a.replace("</Rating>", "</Ratin>"),
        a.replace("'8'", "8"),
        a.replace("'8'", "'8"),
        "<svg xmlns='http://www.w3.org/2000/svg'><g/></svg>".into(),
        String::new(),
        "\0\0\0\0".into(),
    ] {
        assert_eq!(run(&bad, false), None, "{bad}");
    }
    // As deep as is allowed, and deeper; more namespaces than are.
    let deep = |n: usize| one("", &format!("xmlns:a='http://example.com/'>{}{}", "<a:b>".repeat(n), "</a:b>".repeat(n)));
    assert!(run(&deep(200), false).is_some());
    assert_eq!(run(&deep(300), false), None);
    let names: String = (0..300).map(|i| format!("xmlns:n{i}='http://example.com/{i}' ")).collect();
    assert_eq!(run(&one("", &format!("{names} n1:a='1'>")), false), None);
    // Drones', phones' and films' names for the place.
    let e = one("", "xmlns:g='http://ns.google.com/photos/1.0/camera/' xmlns:w='http://www.w3.org/2003/01/geo/wgs84_pos#' xmlns:z='http://example.com/' w:lat='51.1494' g:hdrp_makernote='SERSUA' z:GpsLongitude='-10.0489' z:Longitude='-10.0489' z:shotLocation='Newtown' g:MotionPhoto='1' z:Kept='1'>");
    let kept = run(&e, true).unwrap();
    assert!(kept.ends_with("w3.org/2003/01/geo/wgs84_pos#' xmlns:z='http://example.com/' z:Kept='1'></r:Description></r:RDF>"), "{kept}");
    let all = run(&e, false).unwrap();
    assert!(all.contains("51.1494") && all.contains("SERSUA") && !all.contains("MotionPhoto"));
    // Each by itself, as an attribute, as an element and inside another: only
    // what says something else is left.
    for (space, name, stays) in [
        ("http://www.dji.com/drone-dji/1.0/", "GpsLatitude", false),
        ("http://www.dji.com/drone-dji/1.0/", "LRFTargetLat", false),
        ("http://www.dji.com/drone-dji/1.0/", "LRFTargetAbsAlt", false),
        ("http://www.dji.com/drone-dji/1.0/", "SelfData", false),
        ("http://www.parrot.com/drone-parrot/1.0/", "TakeoffLat", false),
        ("http://example.com/", "LRFTargetLon", false),
        ("http://example.com/", "TargetLon", false),
        ("http://example.com/", "home_lat", false),
        ("http://www.w3.org/2003/01/geo/wgs84_pos", "lat", false),
        ("https://www.w3.org/2003/01/geo/wgs84_pos#", "long", false),
        ("http://developer.sonyericsson.com/cell/1.0/", "CellTowerID", false),
        ("http://purl.org/dc/terms/", "spatial", false),
        ("https://schema.org/", "contentLocation", false),
        ("https://schema.org/", "address", false),
        ("http://example.com/", "venue", false),
        ("http://purl.org/dc/terms/", "alternative", true),
        ("http://ns.adobe.com/exif/1.0/", "SpatialFrequencyResponse", true),
        ("http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/", "AltTextAccessibility", true),
        ("http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/", "CiAdrCity", true),
    ] {
        for node in [
            format!("xmlns:z='{space}' xmlns:k='http://example.com/kept/' k:a='1' z:{name}='51.1494'>"),
            format!("xmlns:z='{space}' xmlns:k='http://example.com/kept/' k:a='1'><z:{name}>51.1494</z:{name}>"),
            format!("xmlns:z='{space}' xmlns:k='http://example.com/kept/' k:a='1'><z:{name} r:parseType='Resource'><k:b>51.1494</k:b></z:{name}>"),
            format!("xmlns:z='{space}' xmlns:k='http://example.com/kept/' k:a='1'><k:b><r:Bag><r:li z:{name}='51.1494'/></r:Bag></k:b>"),
            format!("xmlns:z='{space}' xmlns:k='http://example.com/kept/' k:a='1'><k:b><r:Alt><r:li><z:{name}>51.1494</z:{name}></r:li></r:Alt></k:b>"),
        ] {
            let text = one("", &node);
            assert_eq!(run(&text, false).unwrap(), text, "{name}");
            let nowhere = run(&text, true).unwrap();
            assert!(nowhere.contains("k:a='1'"), "{name}: {nowhere}");
            assert_eq!(nowhere.contains("51.1494"), stays, "{name}: {nowhere}");
        }
    }
    // A node that is a place, beside the picture's.
    let f = format!("<r:RDF xmlns:r='{rdf}'><r:Description r:about='' xmlns:k='http://example.com/' k:a='1'/><s:Place xmlns:s='https://schema.org/'><s:name>51.1494</s:name></s:Place></r:RDF>");
    assert_eq!(run(&f, true).unwrap(), format!("<r:RDF xmlns:r='{rdf}'><r:Description r:about='' xmlns:k='http://example.com/' k:a='1'/></r:RDF>"));
}

/// What stands in the packet but not in its RDF goes with the place.
#[test]
fn xmp_outside_the_rdf() {
    let rdf = "<r:RDF xmlns:r='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><r:Description r:about='' xmlns:k='http://example.com/' k:a='1'/></r:RDF>";
    let head = "<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?>";
    let end = "\n<?xpacket end=\"w\"?>";
    let e = "xmlns:e='http://ns.adobe.com/exif/1.0/'";
    let place = "<e:GPSLatitude>51.1494</e:GPSLatitude>";
    let run = |text: &str, gone| String::from_utf8(xmp::for_saving(text.as_bytes(), 30, 20, gone).unwrap()).unwrap();
    let plain = format!("{head}\n<x:xmpmeta xmlns:x='adobe:ns:meta/' x:xmptk='Core'>\n {rdf}\n</x:xmpmeta>{end}");
    for gone in [false, true] {
        assert_eq!(run(&plain, gone), plain);
    }
    for (text, left) in [
        (format!("{head}<x {e}>{place}{rdf}{place}</x>{end}"), format!("{head}<x {e}>{rdf}</x>{end}")),
        (format!("{head}<x {e} e:GPSLatitude='51.1494'>{rdf}</x>{end}"), format!("{head}<x {e}>{rdf}</x>{end}")),
        (format!("{head}<x><y><z>51.1494</z></y><y>{rdf}<z>51.1494</z> 51.1494 </y></x>{end}"), format!("{head}<x><y>{rdf}</y></x>{end}")),
        (format!("{head}51.1494<x>51.1494{rdf}<![CDATA[51.1494]]></x>{end}"), format!("{head}<x>{rdf}</x>{end}")),
        (format!("{head}<x><?xpacket 51.1494?>{rdf}<!--51.1494--></x>{end}"), format!("{head}<x>{rdf}</x>{end}")),
        (format!("{head}<x>{}</x>{end}", rdf.replace("<r:Desc", "51.1494<r:Desc")), format!("{head}<x>{rdf}</x>{end}")),
        (format!("{head}<x>{rdf}<y>{}</y></x>{end}", rdf.replace("'1'", "'51.1494'")), format!("{head}<x>{rdf}</x>{end}")),
    ] {
        assert_eq!(run(&text, false), text);
        assert_eq!(run(&text, true), left);
    }
}

/// Nothing, a block of more than 64 KB, one of 100 MB.
#[test]
fn small_and_large_blocks() {
    for remove in [NOTHING, LOCATION] {
        let none = Meta { exif: Some(vec![]), xmp: Some(vec![]), iptc: Some(vec![]) };
        assert_eq!(none.for_saving(10, 10, remove), Meta::NONE);
    }
    for kind in [Kind::Jpeg, Kind::Png, Kind::Tiff, Kind::Raw, Kind::Webp, Kind::Avif, Kind::Heif, Kind::JpegXl, Kind::Psd, Kind::Jpeg2k, Kind::Gif, Kind::JpegXr, Kind::Bmp] {
        for data in [&b""[..], b"\0", b"\xFF\xD8", b"II*\0", b"GIF89a", &[0; 64], &[0xFF; 64]] {
            assert_eq!(Meta::read(kind, data), Meta::NONE);
        }
    }
    let camera = cameras().remove(1);
    let o = camera.order;
    for (size, fits) in [(65_536, true), (3 << 20, true), (100_000_000, false)] {
        let mut large = cameras().remove(1);
        large.exif.push(o.raw(0xFE01, &vec![0x44; size]));
        let mut records = [&[0x1C, 2, 5, 0x80, 4][..], &(size as u32).to_be_bytes()].concat();
        records.resize(records.len() + size, b'T');
        records.extend(blocks::records());
        let packet = packet().replacen("<dc:title>", &format!("<dc:long>{}</dc:long><dc:title>", " ".repeat(size)), 1).into_bytes();
        let block = large.block();
        for remove in [NOTHING, LOCATION] {
            let meta = Meta { exif: Some(block.clone()), xmp: Some(packet.clone()), iptc: Some(records.clone()) };
            let start = Instant::now();
            let (saved, largest, _) = counted(|| meta.for_saving(3000, 2000, remove));
            println!("{size} bytes, location {}: {:.1} ms, largest request {largest}", !remove.location, start.elapsed().as_secs_f64() * 1e3);
            assert!(largest <= MAX_BLOCK);
            assert_eq!(saved.xmp.is_some(), fits);
            assert_eq!(saved.iptc.is_some(), fits);
            // (Of EXIF only the value that is too large is left out.)
            let mut want = wanted(&camera, remove.location);
            if fits && !remove.location {
                want.insert(("exif", 0xFE01), (7, size as u32, vec![0x44; size]));
            }
            assert_eq!(read(saved.exif.as_deref().unwrap()), want);
            // A JPEG gets what fits, a PNG all.
            let segments = wrap::jpeg(&saved);
            let back = Meta::read(Kind::Jpeg, &[b"\xFF\xD8", &segments[..], b"\xFF\xDA\0\x02"].concat());
            assert!(back.exif.unwrap().len() <= 65_527);
            assert_eq!(back.iptc, saved.iptc);
            assert_eq!(back.xmp.is_some(), fits);
            let png = [&small_png()[..33], &wrap::png(&saved)].concat();
            assert_eq!(Meta::read(Kind::Png, &png), saved);
        }
        // Found in files too, or left out there. (A JPEG's segments don't hold
        // so much in one; and of 100 MB two files are enough.)
        let made = if fits {
            files(&camera.block(), &packet, &records)
        } else {
            vec![
                ("PNG", Kind::Png, [b"\x89PNG\r\n\x1A\n", &blocks::chunk(b"iTXt", &[b"XML:com.adobe.xmp\0\0\0\0\0", &packet[..]].concat())[..]].concat()),
                ("JPEG XL", Kind::JpegXl, [blocks::bmff(b"JXL ", b"\r\n\x87\n"), blocks::bmff(b"xml ", &packet)].concat()),
            ]
        };
        for (name, kind, file) in made.into_iter().filter(|f| !f.0.starts_with("JPEG, ") && !f.0.contains("RAF") && !f.0.contains("RW2")) {
            let (meta, largest, _) = counted(|| Meta::read(kind, &file));
            assert!(largest <= MAX_BLOCK, "{name}: {largest}");
            assert!(meta.xmp.is_none_or(|x| fits && x == packet), "{name}");
            assert!(meta.iptc.is_none_or(|i| fits && i[..records.len()] == records), "{name}");
        }
    }
}

/// xorshift64*, the same on every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// `whole` cut short, or changed at a few places: bits, bytes, lengths and
/// offsets set to what hurts, pieces doubled, moved or taken out.
fn damaged(whole: &[u8], r: &mut Random) -> Vec<u8> {
    let mut out = whole.to_vec();
    for _ in 0..1 + r.below(4) {
        if out.is_empty() {
            break;
        }
        // (Half of them near the start, where the directories are.)
        let reach = if r.below(2) == 0 { out.len().min(600) } else { out.len() };
        let at = r.below(reach);
        match r.below(7) {
            0 => out.truncate(at),
            1 => out[at] ^= 1 << r.below(8),
            2 => out[at] = r.next() as u8,
            3 | 4 => {
                let hard = [0, 1, 8, 0x7FFF_FFFF, 0x8000_0000, u32::MAX, u32::MAX - 7, 0x0001_0000, at as u32, out.len() as u32, 0x4000_0001];
                let v = hard[r.below(hard.len())];
                let v = if r.below(2) == 0 { v.to_le_bytes() } else { v.to_be_bytes() };
                let n = [2, 4][r.below(2)].min(out.len() - at);
                out[at..at + n].copy_from_slice(&v[..n]);
            }
            5 => {
                let piece = out[at..(at + 1 + r.below(200)).min(out.len())].to_vec();
                let to = r.below(out.len());
                out.splice(to..to, piece);
            }
            _ => {
                let end = (at + 1 + r.below(100)).min(out.len());
                out.drain(at..end);
            }
        }
    }
    out
}

/// `f` in under 50 ms, and without asking for more than `most`. (Again when it
/// took over 2 ms: another program may have had the processor.)
fn quick(what: &str, i: usize, most: usize, mut f: impl FnMut()) -> f64 {
    let mut time = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        let ((), largest, _) = counted(&mut f);
        time = time.min(start.elapsed().as_secs_f64() * 1e3);
        assert!(largest <= most, "{what} {i}: a request for {largest} bytes");
        if time < 2.0 {
            break;
        }
    }
    assert!(time < 50.0, "{what} {i}: {time:.0} ms");
    time
}

const ROUNDS: usize = 20_000;

/// Whatever comes out is sound: read again by the strict reader.
#[test]
fn damaged_exif() {
    let whole: Vec<Vec<u8>> = cameras().iter().map(Camera::block).collect();
    let mut r = Random(0x1234_5678_9ABC_DEF1);
    let (mut left, mut slowest) = (0, 0f64);
    for i in 0..ROUNDS {
        let block = damaged(&whole[i % whole.len()], &mut r);
        // (What is empty before the note, and the largest answer to it.)
        let most = 2 * block.len() + (1 << 17);
        slowest = slowest.max(quick("EXIF", i, most, || {
            for gone in [false, true] {
                let Some(saved) = exif::for_saving(&block, 3000, 70_000, gone) else { continue };
                left += 1;
                let tags = read(&saved);
                assert!(tags.get(&("main", 0x0112)).is_none_or(|t| t.2.iter().map(|&b| b as u32).sum::<u32>() == 1), "{i}");
                if gone {
                    assert!(!tags.keys().any(|k| k.0 == "gps" || k.1 == 0x927C), "{i}");
                }
                let written = exif::for_writer(Some(&saved), 300.0, i % 2 == 0).unwrap();
                read(&written);
                let small = exif::within(&written, 1500);
                small.iter().for_each(|s| assert!(s.len() <= 1500 && !read(s).is_empty()));
                let meta = Meta { exif: Some(written), ..Meta::NONE };
                Meta::read(Kind::Tiff, &tiff_file(&meta, i % 3 == 0)).exif.iter().for_each(|b| assert!(!read(b).is_empty()));
            }
        }));
    }
    println!("EXIF: {ROUNDS} damaged blocks, {left} of {} answers with something left, slowest {slowest:.2} ms", 2 * ROUNDS);
    assert!(left > ROUNDS);
}

#[test]
fn damaged_xmp() {
    let whole = [packet(), String::from_utf8(xmp::for_saving(packet().as_bytes(), 30, 20, false).unwrap()).unwrap()].map(String::into_bytes);
    let mut r = Random(0x0FED_CBA9_8765_4321);
    let (mut left, mut slowest) = (0, 0f64);
    for i in 0..ROUNDS {
        let block = damaged(&whole[i % whole.len()], &mut r);
        slowest = slowest.max(quick("XMP", i, 8 * block.len() + 4096, || {
            for gone in [false, true] {
                if let Some(saved) = xmp::for_saving(&block, 3000, 2000, gone) {
                    left += 1;
                    assert!(!saved.contains(&0), "{i}");
                    assert_eq!(xmp::for_saving(&saved, 3000, 2000, gone).as_ref(), Some(&saved), "{i}: once more changes something");
                    wrap::jpeg(&Meta { xmp: Some(saved), ..Meta::NONE });
                }
            }
        }));
    }
    println!("XMP: {ROUNDS} damaged packets, {left} of {} answers with something left, slowest {slowest:.2} ms", 2 * ROUNDS);
    assert!(left > ROUNDS / 10);
}

#[test]
fn damaged_iptc() {
    let whole = records();
    let mut r = Random(0x5555_AAAA_5555_AAAB);
    let (mut left, mut slowest) = (0, 0f64);
    for i in 0..ROUNDS {
        let block = damaged(&whole, &mut r);
        slowest = slowest.max(quick("IPTC", i, 2 * block.len() + 1024, || {
            for gone in [false, true] {
                if let Some(saved) = iptc::for_saving(&block, gone) {
                    left += 1;
                    assert!(saved.len() <= block.len());
                    assert_eq!(iptc::for_saving(&saved, gone).as_ref(), Some(&saved));
                }
            }
        }));
    }
    println!("IPTC: {ROUNDS} damaged blocks, {left} of {} answers with something left, slowest {slowest:.2} ms", 2 * ROUNDS);
    assert!(left > ROUNDS);
}

/// Damaged files of every kind: the way to the blocks.
#[test]
fn damaged_files() {
    let mut whole = Vec::new();
    for camera in [0, 3].map(|i| cameras().remove(i)) {
        whole.extend(files(&camera.block(), packet().as_bytes(), &records()));
    }
    let parts = blocks::extended(&packet(), &packet());
    whole.push(("JPEG, extended XMP", Kind::Jpeg, [&b"\xFF\xD8"[..], &parts, b"\xFF\xDA\0\x02"].concat()));
    let share = whole.len().div_ceil(8);
    std::thread::scope(|s| {
        for (t, part) in whole.chunks(share).enumerate() {
            s.spawn(move || {
                let mut r = Random(0x9E37_79B9_7F4A_7C15 + t as u64);
                for (name, kind, file) in part {
                    let mut slowest = 0f64;
                    let mut found = 0;
                    for i in 0..ROUNDS {
                        let data = damaged(file, &mut r);
                        slowest = slowest.max(quick(name, i, MAX_BLOCK, || {
                            let meta = Meta::read(*kind, &data);
                            found += (meta != Meta::NONE) as usize;
                            meta.for_saving(3000, 2000, LOCATION);
                        }));
                    }
                    println!("{name}: {ROUNDS} damaged, {found} with something found, slowest {slowest:.2} ms");
                    // (Packed texts have a sum, and are left out when it is wrong.)
                    assert!(found > if name.starts_with("PNG, ") { 0 } else { ROUNDS / 10 }, "{name}: {found}");
                }
            });
        }
    });
}

/// Files that ask for much more work than they are long: packed blocks that grow
/// past all bounds, a thousand of them; what is looked through again and again.
/// (Tried again while it takes longer: other programs may have the processor.)
#[test]
fn crafted_files() {
    fn timed(f: impl FnOnce()) -> Duration {
        let start = Instant::now();
        f();
        start.elapsed()
    }
    for (name, kind, file) in blocks::crafted() {
        // (Reading the boxes is isobmff's, and a file that is shown pays for it
        // anyway: measured before and after, as busy as the machine is then.)
        let boxes = || if kind == Kind::Heif { timed(|| assert!(dfv_engine::isobmff::Heif::parse(&file).is_ok())) } else { Duration::ZERO };
        let (mut held, mut found) = (0, Meta::NONE);
        tries::within(name, Duration::from_millis(50), 1, || {
            let before = boxes();
            let time = timed(|| {
                let (meta, largest, most) = counted(|| Meta::read(kind, &file));
                assert!(largest <= MAX_BLOCK, "{name}: a request for {largest} bytes");
                (held, found) = (most, meta);
            });
            let boxes = before.min(boxes());
            let own = time.saturating_sub(boxes);
            println!("{name:44} {:>9} bytes in {own:.1?} and its boxes in {boxes:.1?}, {:>5} KB held", file.len(), held >> 10);
            Some(own)
        });
        // What is sound in it is there: EXIF before the bombs, the main packet.
        assert_eq!((found.exif.is_some(), found.xmp.is_some()), (name.ends_with("behind EXIF"), kind == Kind::Jpeg), "{name}");
    }
}

/// Packets that take long: the cost follows their length, and nothing is done
/// once for every node and namespace.
#[test]
fn crafted_packets() {
    let packet = |names: usize, inside: &str| {
        let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        format!("<x:xmpmeta xmlns:x='adobe:ns:meta/'><r:RDF xmlns:r='{rdf}'{}>{inside}</r:RDF></x:xmpmeta>", blocks::namespaces(names))
    };
    // A property in each node; much in one node; elements around the RDF.
    let nodes = packet(250, &"<r:D n000:a='1'/>".repeat(60_000));
    let flat = packet(250, &format!("<r:D>{}</r:D>", "<n000:a>1</n000:a>".repeat(60_000)));
    let around = format!("<x>{}{}</x>", "<y/>".repeat(250_000), packet(250, "<r:D n000:a='1'/>"));
    for (name, text) in [("nodes", nodes), ("properties", flat), ("elements outside", around)] {
        for gone in [false, true] {
            tries::within(name, Duration::from_millis(50), 1, || {
                let start = Instant::now();
                let saved = xmp::for_saving(text.as_bytes(), 30, 20, gone).unwrap();
                wrap::jpeg(&Meta { xmp: Some(saved), ..Meta::NONE });
                let time = start.elapsed();
                println!("{name:18} {:>8} bytes, location {}: {time:.1?}", text.len(), !gone);
                Some(time)
            });
        }
    }
}

/// A packed block that is large and sound is taken, up to what is allowed.
#[test]
fn packed_blocks_that_are_sound() {
    let mut r = Random(77);
    for size in [100_000, 3 << 20] {
        // (Digits at random pack about two to one.)
        let long: String = (0..size).map(|_| (b'0' + r.below(10) as u8) as char).collect();
        let packet = packet().replacen("<dc:title>", &format!("<dc:long>{long}</dc:long><dc:title>"), 1);
        let text = [&b"XML:com.adobe.xmp\0\x01\0\0\0"[..], &blocks::deflated(packet.as_bytes())].concat();
        let png = [&b"\x89PNG\r\n\x1A\n"[..], &blocks::chunk(b"iTXt", &text), &blocks::chunk(b"IEND", b"")].concat();
        assert!(png.len() < packet.len() * 2 / 3);
        assert!(Meta::read(Kind::Png, &png).xmp.unwrap() == packet.as_bytes(), "{size}");
    }
}

/// A block longer than what is taken along is left out, or what of it is too long, and
/// that is told, however the file holds it. Of what is damaged, or of the file alone, it isn't.
#[test]
fn what_is_too_long_is_told() {
    const LONG: usize = 34 << 20;
    let (exif, xmp, iptc) = (
        Blocks { exif: true, ..Blocks::default() },
        Blocks { xmp: true, ..Blocks::default() },
        Blocks { iptc: true, ..Blocks::default() },
    );
    let with = |more: &str| packet().replacen("<dc:title>", &format!("<dc:long>{more}</dc:long><dc:title>"), 1);
    let long = with(&"0123456789abcdef".repeat(LONG / 16)).into_bytes();
    let camera = cameras().remove(1);
    let o = Order { little: true };
    let tiff = |tags: &[blocks::Tag]| {
        let mut out = b"II*\0\x08\0\0\0".to_vec();
        o.dir(&mut out, tags, 0);
        out
    };
    let png = |name: &[u8; 4], head: &[u8], body: &[u8]| {
        [&b"\x89PNG\r\n\x1A\n"[..], &blocks::chunk(b"eXIf", &camera.block()), &blocks::chunk(name, &[head, body].concat()), &blocks::chunk(b"IEND", b"")].concat()
    };
    let packed = b"XML:com.adobe.xmp\0\x01\0\0\0";
    let digits = |name: &str| [format!("\n{name}\n{LONG}\n").as_bytes(), &vec![b'0'; 2 * LONG]].concat();
    let jpeg = |segments: Vec<u8>| [&b"\xFF\xD8"[..], &segments, b"\xFF\xDA\0\x02"].concat();
    let records = [&[0x1C, 2, 5, 0x80, 4][..], &(LONG as u32).to_be_bytes(), &vec![b'T'; LONG], &records()].concat();
    let in_parts = |marker, head: &'static [u8], all: &[u8]| jpeg(all.chunks(65_000).flat_map(|p| blocks::segment(marker, &[head, p])).collect());
    let artist = || o.text(0x013B, "An Artist");
    // (UTF-16 is shorter than UTF-8 where a letter has three bytes.)
    let wide: Vec<u8> = with(&"\u{4E00}".repeat(12 << 20)).encode_utf16().flat_map(u16::to_be_bytes).collect();
    let array = format!("<?xml version=\"1.0\"?><OME {}", "x".repeat(LONG));
    let jxl = |body: Vec<u8>| [blocks::bmff(b"JXL ", b"\r\n\x87\n"), body].concat();
    // What it is, its file, what is told, and what there is all the same.
    type Make<'a> = &'a dyn Fn() -> Vec<u8>;
    let all: [(&str, Kind, Make, Blocks, Blocks); 18] = [
        ("a PNG's iTXt", Kind::Png, &|| png(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0", &long), xmp, exif),
        ("a PNG's iTXt, packed", Kind::Png, &|| png(b"iTXt", packed, &blocks::stored(&long)), xmp, exif),
        ("a PNG's iTXt, packed well", Kind::Png, &|| png(b"iTXt", packed, &blocks::deflated(&vec![b' '; LONG])), xmp, exif),
        ("a PNG's iTXt, damaged", Kind::Png, &|| png(b"iTXt", packed, &blocks::stored(&long)[..1 << 20]), Blocks::default(), exif),
        ("a PNG's profile", Kind::Png, &|| png(b"tEXt", b"Raw profile type xmp\0", &digits("xmp")), xmp, exif),
        ("a PNG's profile, packed", Kind::Png, &|| png(b"zTXt", b"Raw profile type iptc\0\0", &blocks::deflated(&digits("iptc"))), iptc, exif),
        ("a PNG's profile of what is there too", Kind::Png, &|| png(b"tEXt", b"Raw profile type exif\0", &digits("exif")), Blocks::default(), exif),
        ("a JPEG's extension", Kind::Jpeg, &|| jpeg(blocks::extended(&packet(), std::str::from_utf8(&long).unwrap())), xmp, xmp),
        ("a JPEG's parts of EXIF", Kind::Jpeg, &|| in_parts(0xE1, b"Exif\0\0", &tiff(&[artist(), o.raw(0x9C9C, &long)])), exif, Blocks::default()),
        ("a JPEG's parts of IPTC", Kind::Jpeg, &|| in_parts(0xED, b"Photoshop 3.0\0", &blocks::resource(1028, &records)), iptc, Blocks::default()),
        ("a TIFF's XMP", Kind::Tiff, &|| tiff(&[artist(), o.raw(0x02BC, &long)]), xmp, exif),
        ("a TIFF's XMP in UTF-16", Kind::Tiff, &|| tiff(&[artist(), o.raw(0x02BC, &wide)]), xmp, exif),
        ("a TIFF's IPTC", Kind::Tiff, &|| tiff(&[artist(), o.raw(0x83BB, &records)]), iptc, exif),
        ("a TIFF's text", Kind::Tiff, &|| tiff(&[(0x010E, 2, LONG as u32, vec![b'd'; LONG]), artist()]), exif, exif),
        ("a TIFF's text alone", Kind::Tiff, &|| tiff(&[(0x010E, 2, LONG as u32, vec![b'd'; LONG])]), exif, Blocks::default()),
        ("a TIFF's text about its pages", Kind::Tiff, &|| tiff(&[o.text(0x010E, &array), artist()]), Blocks::default(), exif),
        ("a JPEG XL's box", Kind::JpegXl, &|| jxl(blocks::bmff(b"xml ", &long)), xmp, Blocks::default()),
        ("a JPEG XL's box, packed", Kind::JpegXl, &|| jxl(blocks::bmff(b"brob", &[b"xml ", blocks::BROTLI_BOMB].concat())), xmp, Blocks::default()),
    ];
    for (name, kind, make, want, there) in all {
        let file = make();
        let ((meta, told), largest, _) = counted(|| Meta::read_told(kind, &file));
        assert_eq!((told, meta.blocks()), (want, there), "{name}");
        assert!(largest <= MAX_BLOCK, "{name}: {largest}");
        assert_eq!(meta, Meta::read(kind, &file), "{name}");
    }
}

/// EXIF that a TIFF has in Photoshop's resources alone, in either byte order, with what
/// the file says itself: that counts.
#[test]
fn a_tiffs_exif_in_photoshops_block() {
    for camera in cameras() {
        for little in [true, false] {
            let o = Order { little };
            let block = camera.block();
            let tiff = |id, more: &[blocks::Tag]| {
                let mut out = if little { b"II*\0\x08\0\0\0".to_vec() } else { b"MM\0*\0\0\0\x08".to_vec() };
                let all = [blocks::resource(1005, &[0; 16]), blocks::resource(id, &block)].concat();
                o.dir(&mut out, &[&[o.short(0x0100, &[3000]), o.short(0x0101, &[2000])][..], more, &[o.raw(0x8649, &all)]].concat(), 0);
                out
            };
            let name = format!("{} in a TIFF, little {little}", camera.name);
            for id in [1058, 1059] {
                let file = tiff(id, &[o.text(0x013B, "The file's own"), o.short(0x4746, &[3])]);
                let (found, told) = Meta::read_told(Kind::Tiff, &file);
                assert_eq!((found.blocks(), told), (Blocks { exif: true, ..Blocks::default() }, Blocks::default()), "{name}");
                let saved = found.for_saving(3000, 2000, NOTHING).exif.unwrap();
                let mut want = wanted(&camera, false);
                for t in [camera.order.text(0x013B, "The file's own"), camera.order.short(0x4746, &[3]), camera.order.short(0x0101, &[2000])] {
                    want.insert(("main", t.0), (t.1, t.2, t.3));
                }
                assert_eq!(read(&saved), want, "{name}");
                assert_eq!(note_at(&saved), Some(camera.note_at), "{name}");
                assert_eq!(places_in(&found.for_saving(3000, 2000, LOCATION).exif.unwrap()), [""; 0], "{name}");
            }
            // (Its own directory counts, where it has one.)
            let mut file = tiff(1058, &[o.long(0x8769, &[0])]);
            let at = o.dir(&mut file, &[o.text(0x9003, "2026:06:01 20:15:30")], 0);
            o.patch(&mut file, 8, 0x8769, at);
            let own = read(&exif::for_saving(&Meta::read(Kind::Tiff, &file).exif.unwrap(), 3000, 2000, false).unwrap());
            assert!(own.contains_key(&("exif", 0x9003)) && own.keys().all(|k| matches!(k, ("main", 0x0100 | 0x0101) | ("exif", 0x9003))), "{name}: {:?}", own.keys());
        }
    }
}

/// Loops, directories in each other, and counts that say more than there is.
#[test]
fn directories_that_lie() {
    let o = Order { little: true };
    let head = b"II*\0\x08\0\0\0";
    // Every pointer leads back to IFD0; IFD0 is itself.
    let mut out = head.to_vec();
    o.dir(&mut out, &[o.text(0x010F, "Make"), o.long(0x014A, &[8]), o.long(0x8769, &[8]), o.long(0x8825, &[8])], 0);
    let next = out.len() - 6;
    out[next - 4..next].copy_from_slice(&8u32.to_le_bytes());
    assert_eq!(read(&exif::for_saving(&out, 1, 1, false).unwrap()).keys().collect::<Vec<_>>(), [&("main", 0x010F)]);
    // EXIF, GPS and interoperability in one place.
    let mut out = head.to_vec();
    o.dir(&mut out, &[o.long(0x8769, &[50]), o.long(0x8825, &[50])], 0);
    out.resize(50, 0);
    o.dir(&mut out, &[o.text(0x9003, "2026:06:01 20:15:30"), o.long(0xA005, &[50])], 0);
    assert_eq!(read(&exif::for_saving(&out, 1, 1, false).unwrap()).keys().collect::<Vec<_>>(), [&("exif", 0x9003)]);
    // A thousand values of 60,000 bytes that are all the same bytes: as many
    // as the block is long.
    let mut out = head.to_vec();
    let tags: Vec<_> = (0..1000u16).map(|i| (0xFD00 + i % 200, 7, 60_000, vec![])).collect();
    o.dir(&mut out, &tags, 0);
    out.resize(80_000, 1);
    for i in 0..1000 {
        out[8 + 2 + 12 * i + 8..][..4].copy_from_slice(&15_000u32.to_le_bytes());
    }
    let (saved, largest, _) = counted(|| exif::for_saving(&out, 1, 1, false).unwrap());
    assert!(saved.len() < 80_000 && largest < 80_000, "{} {largest}", saved.len());
    // More entries than a directory has: left out; a long one that isn't, stays.
    for (n, there) in [(1024, true), (1025, false)] {
        let mut out = head.to_vec();
        o.dir(&mut out, &(0..n).map(|i| o.short(0x5000 + i, &[i])).collect::<Vec<_>>(), 0);
        assert_eq!(exif::for_saving(&out, 1, 1, false).is_some(), there, "{n}");
    }
    // Coordinates that another tag's value reaches over, and those that the
    // GPS directory's own bytes hold.
    let camera = cameras().remove(0);
    let mut block = camera.block();
    let at = block.windows(8).position(|w| w == [o.n32(581_234), o.n32(10_000)].concat()).unwrap();
    let model = (8 + 2..).step_by(12).find(|&e| block[e..e + 2] == [0x10, 1]).unwrap();
    block[model + 4..model + 12].copy_from_slice(&[o.n32(60), o.n32(at as u32 - 20)].concat());
    assert!(!places_in(&exif::for_saving(&block, 1, 1, false).unwrap()).is_empty());
    let nowhere = exif::for_saving(&block, 1, 1, true).unwrap();
    assert_eq!(places_in(&nowhere), [""; 0]);
    assert!(!read(&nowhere).contains_key(&("main", 0x0110)));
}

/// Of tags that hold bytes in a maker's own way none stays without the place; a
/// comment does: it is text for people, like the title.
#[test]
fn opaque_tags_go_with_the_place() {
    for little in [true, false] {
        let o = Order { little };
        let mut camera = cameras().remove(if little { 0 } else { 3 });
        camera.main.push(o.raw(0xC4A5, b"PrintIM\x000300\0\0 51.1494"));
        camera.exif.push(o.raw(0xA40B, b"\0\x01\0\x01 51.1494"));
        camera.exif.sort_by_key(|t| t.0);
        let block = camera.block();
        let kept = read(&exif::for_saving(&block, 1, 1, false).unwrap());
        assert!(kept.contains_key(&("main", 0xC4A5)) && kept.contains_key(&("exif", 0xA40B)));
        let nowhere = exif::for_saving(&block, 1, 1, true).unwrap();
        assert_eq!(places_in(&nowhere), [""; 0]);
        assert!(read(&nowhere).contains_key(&("exif", 0x9286)));
    }
}

/// Tags that hold only where the pixels are the source's.
#[test]
fn what_ties_a_map_to_the_ground() {
    let o = Order { little: false };
    let make = |turn: u16| {
        let mut out = b"MM\0*\0\0\0\x08".to_vec();
        let tags = [o.short(0x0100, &[300]), o.short(0x0101, &[200]), o.text(0x010E, "A map"), o.short(0x0112, &[turn]), o.raw(0x830E, &[7; 24]), o.raw(0x87AF, &[1; 16]), o.text(0xFDEA, "private")];
        o.dir(&mut out, &tags, 0);
        Meta::read(Kind::Tiff, &out).exif.unwrap()
    };
    let has = |block: &[u8], w, h, gone| read(&exif::for_saving(block, w, h, gone).unwrap()).contains_key(&("main", 0x830E));
    assert!(!read(&make(1)).contains_key(&("main", 0xFDEA)));
    assert!(has(&make(1), 300, 200, false));
    assert!(!has(&make(1), 150, 100, false));
    assert!(!has(&make(1), 300, 200, true));
    assert!(!has(&make(3), 300, 200, false));
}

/// A TIFF that says nothing of its picture has no block; nor does one whose
/// description is a program's own notes on its pages.
#[test]
fn a_plain_tiff_has_none() {
    let o = Order { little: true };
    for text in [None, Some("{\"shape\": [3, 200, 300]}"), Some("ImageJ=1.53t\nimages=3"), Some("<?xml version=\"1.0\"?><OME xmlns=\"x\"/>")] {
        let mut out = b"II*\0\x08\0\0\0".to_vec();
        let mut tags = vec![o.short(0x0100, &[300]), o.short(0x0101, &[200]), o.short(0x0103, &[1]), o.long(0x0111, &[8]), o.ratio(0x011A, &[(72, 1)])];
        tags.extend(text.map(|t| o.text(0x010E, t)));
        o.dir(&mut out, &tags[..], 0);
        assert_eq!(Meta::read(Kind::Tiff, &out), Meta::NONE, "{text:?}");
    }
}

fn bench_data() -> PathBuf {
    std::env::var_os("DFV_BENCH_DATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"))
}

/// The files of a folder, sorted; none where it isn't.
fn files_of(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().filter_map(|e| Some(e.ok()?.path())).filter(|p| p.is_file()).collect();
    all.sort();
    if all.is_empty() {
        eprintln!("nothing in {}: skipped", dir.display());
    }
    all
}

/// Cameras' own files, from the file itself: what is found, how large, how
/// long it takes; the blocks are kept for check_meta.py.
#[test]
fn real_files() {
    let data = bench_data();
    let made = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("meta-made");
    println!("{:34} {:>8} {:>8} {:>6} {:>9} {:>9}", "file", "EXIF", "XMP", "IPTC", "read", "corrected");
    for path in ["raw", "corpus", "corpus/open", "corpus/next20", "heic10"].iter().flat_map(|d| files_of(&data.join(d))).chain(files_of(&made)) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Ok(mut file) = std::fs::File::open(&path) else { continue };
        let mut head = vec![0; 4096];
        let n = std::io::Read::read(&mut file, &mut head).unwrap();
        let ext = format!(".{}", name.rsplit('.').next().unwrap().to_ascii_lowercase());
        let raw = [".cr2", ".cr3", ".nef", ".arw", ".dng", ".pef", ".orf", ".rw2", ".raf"].contains(&&*ext);
        let kind = if raw { Kind::Raw } else if let Some(kind) = sniff(&head[..n], &ext) { kind } else { continue };
        let (mut found, mut saved) = (Meta::NONE, Meta::NONE);
        let (mut reading, mut correcting) = (f64::MAX, f64::MAX);
        for _ in 0..5 {
            let start = Instant::now();
            found = Meta::of_file(kind, &path);
            reading = reading.min(start.elapsed().as_secs_f64() * 1e3);
            let start = Instant::now();
            saved = found.for_saving(3000, 2000, NOTHING);
            correcting = correcting.min(start.elapsed().as_secs_f64() * 1e3);
        }
        if found == Meta::NONE {
            continue;
        }
        let size = |b: &Option<Vec<u8>>| b.as_ref().map_or("-".into(), |b| b.len().to_string());
        println!("{name:34} {:>8} {:>8} {:>6} {reading:>6.2} ms {correcting:>6.2} ms", size(&found.exif), size(&found.xmp), size(&found.iptc));
        assert_eq!(found.exif.is_some(), saved.exif.is_some(), "{name}");
        assert_eq!(found.xmp.is_some(), saved.xmp.is_some(), "{name}");
        let nowhere = found.for_saving(3000, 2000, LOCATION);
        if let (Some(f), Some(s), Some(n)) = (&found.exif, &saved.exif, &nowhere.exif) {
            let (before, after, gone) = (blocks::read_with(f, true), read(s), read(n));
            // Values as they were, but for the sizes and the turn.
            for (k, v) in &after {
                let changed = matches!(k, ("main", 0x0100 | 0x0101 | 0x0112 | 0x0213) | ("exif", 0xA002 | 0xA003) | ("interop", 0x1001 | 0x1002) | (_, 0xEA1D));
                assert!(changed || before[k] == *v, "{name} {k:X?}");
            }
            assert!(gone.keys().all(|k| k.0 != "gps" && k.1 != 0x927C && after.contains_key(k)), "{name}");
            // The seconds of the coordinates, as they stand in the source.
            for tag in [2, 4] {
                if let Some(t) = before.get(&("gps", tag)) {
                    let mut turned = t.2.clone();
                    turned.chunks_exact_mut(4).for_each(|c| c.reverse());
                    assert!(found_in(s, &t.2), "{name}");
                    assert!(!found_in(n, &t.2) && !found_in(n, &turned), "{name}: the place is still there");
                }
            }
            // It fits a JPEG, and it is the same there.
            let segments = wrap::jpeg(&Meta { exif: Some(s.clone()), ..Meta::NONE });
            let back = Meta::read(Kind::Jpeg, &[b"\xFF\xD8", &segments[..], b"\xFF\xDA\0\x02"].concat()).exif.unwrap();
            assert!(read(&back).iter().all(|(k, v)| k.1 == 0xEA1D || after[k] == *v), "{name}");
            for (kind, data) in [("found", f), ("saved", s), ("nowhere", n), ("jpeg", &back)] {
                keep(&format!("real.{name}.{kind}.exif"), data);
            }
        }
        for (kind, meta) in [("found", &found), ("saved", &saved), ("nowhere", &nowhere)] {
            meta.xmp.iter().for_each(|x| keep(&format!("real.{name}.{kind}.xmp"), x));
        }
    }
}

/// How long the blocks take, from opening the file to what a JPEG is given:
/// for a quiet PC and a plain release build (`-- --ignored --nocapture how_long`).
#[test]
#[ignore = "a measurement"]
fn how_long() {
    let data = bench_data();
    let at = |name: &str| data.join(name);
    let phone = Meta::of_file(Kind::Raw, &at("raw/apple_iphone_12_pro.dng"));
    let blocks = Meta { xmp: Some(packet().into_bytes()), iptc: Some(records()), ..phone };
    // A phone's EXIF and a packet put into a photo that has none, and into a HEIC.
    let photo = std::fs::read(at("corpus/photo.jpg")).unwrap();
    let (jpeg, heic) = (kept().join("phone.jpg"), kept().join("phone.heic"));
    std::fs::write(&jpeg, [&photo[..2], &wrap::jpeg(&blocks), &photo[2..]].concat()).unwrap();
    let made = files(blocks.exif.as_deref().unwrap(), packet().as_bytes(), &records()).into_iter().find(|f| f.0 == "HEIC").unwrap().2;
    std::fs::write(&heic, [made, blocks::bmff(b"free", &photo)].concat()).unwrap();
    let list = [
        ("photo.jpg, which has none", Kind::Jpeg, at("corpus/photo.jpg")),
        ("photo.jpg with a phone's", Kind::Jpeg, jpeg),
        ("photo.CR2", Kind::Raw, at("corpus/photo.CR2")),
        ("canon_eos_r5_mark_ii.cr3", Kind::Raw, at("raw/canon_eos_r5_mark_ii.cr3")),
        ("nikon_z_8.nef, the largest", Kind::Raw, at("raw/nikon_z_8.nef")),
        ("p3_10bit_grid.heic, which has none", Kind::Heif, at("heic10/p3_10bit_grid.heic")),
        ("a HEIC with a phone's", Kind::Heif, heic),
        ("carina.png, 200 MB", Kind::Png, at("corpus/carina.png")),
    ];
    println!("{:36} {:>8} {:>8} {:>9} {:>9} {:>9} {:>9}", "medians, ms", "EXIF", "XMP", "of_file", "read", "corrected", "for JPEG");
    for (name, kind, path) in list {
        let file = std::fs::read(&path).unwrap();
        let rounds = if file.len() > 100 << 20 { 9 } else { 301 };
        let mut times = [const { Vec::new() }; 4];
        let mut size = (0, 0);
        for _ in 0..rounds {
            let mut lap = Instant::now();
            let mut next = |i: usize| {
                times[i].push(lap.elapsed().as_secs_f64() * 1e3);
                lap = Instant::now();
            };
            let meta = Meta::of_file(kind, &path);
            next(0);
            assert_eq!(Meta::read(kind, &file), meta);
            next(1);
            let saved = meta.for_saving(3000, 2000, NOTHING);
            next(2);
            let segments = wrap::jpeg(&Meta { exif: exif::for_writer(saved.exif.as_deref(), 300.0, true), ..saved });
            next(3);
            assert!(!segments.is_empty());
            size = (meta.exif.map_or(0, |b| b.len()), meta.xmp.map_or(0, |b| b.len()));
        }
        let [a, b, c, d] = times.map(|mut t: Vec<f64>| {
            t.sort_by(f64::total_cmp);
            t[t.len() / 2]
        });
        println!("{name:36} {:>8} {:>8} {a:>9.3} {b:>9.3} {c:>9.3} {d:>9.3}", size.0, size.1);
    }
    // Long packets: of text, of elements that are as short as they can be, and of
    // those where 250 namespaces are declared.
    for mb in [4, 30] {
        for (what, names, piece) in [("text", 1, "<n000:a>a hundred characters of a text that goes on and on and on until it ends, here</n000:a>"), ("elements", 1, "<n000:a>1</n000:a>"), ("250 namespaces", 250, "<r:x n000:a='1' n001:b='1' n002:c='1'/>")] {
            let head = format!("<r:RDF xmlns:r='http://www.w3.org/1999/02/22-rdf-syntax-ns#'{}><r:D>", blocks::namespaces(names));
            let text = [&head, &piece.repeat((mb << 20) / piece.len()), "</r:D></r:RDF>"].concat();
            let mut times: Vec<f64> = (0..5)
                .map(|_| {
                    let start = Instant::now();
                    assert!(xmp::for_saving(text.as_bytes(), 30, 20, true).is_some());
                    start.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!("XMP of {mb} MB, {what}: {:.1} ms", times[2]);
        }
    }
}

/// Files that other programs' libraries wrote (make_meta.py): what each is
/// said to hold is found, and says what was put in.
#[test]
fn other_writers() {
    let made = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("meta-made");
    let Ok(list) = std::fs::read_to_string(made.join("list.txt")) else {
        eprintln!("no native/target/meta-made (make_meta.py makes it): skipped");
        return;
    };
    let mut n = 0;
    for line in list.lines() {
        let (name, holds) = line.split_once('\t').unwrap();
        let data = std::fs::read(made.join(name)).unwrap();
        let ext = &name[name.rfind('.').unwrap()..];
        let kind = sniff(&data, ext).unwrap_or_else(|| panic!("{name}"));
        let meta = Meta::read(kind, &data);
        for (what, block) in [("exif", &meta.exif), ("xmp", &meta.xmp), ("iptc", &meta.iptc)] {
            assert_eq!(block.is_some(), holds.contains(what), "{name}: {what}");
        }
        if let Some(b) = &meta.exif {
            let tags = read(&exif::for_saving(b, 30, 20, false).unwrap());
            assert_eq!(tags[&("main", 0x010F)].2, b"Maker\0", "{name}");
            assert_eq!(tags[&("exif", 0x9003)].2, b"2026:06:01 20:15:30\0", "{name}");
            // (Pillow takes it out for AVIF, which turns by a box of its own.)
            assert!(tags.get(&("main", 0x0112)).is_none_or(|t| t.2.iter().map(|&b| b as u32).sum::<u32>() == 1), "{name}");
            assert!(tags.contains_key(&("gps", 2)), "{name}");
        }
        if let Some(x) = &meta.xmp {
            assert!(found_in(&xmp::for_saving(x, 30, 20, false).unwrap(), b"An Artist"), "{name}");
        }
        if let Some(i) = &meta.iptc {
            assert!(found_in(&iptc::for_saving(i, false).unwrap(), b"A bridge"), "{name}");
        }
        let nowhere = meta.for_saving(30, 20, LOCATION);
        for block in [&nowhere.exif, &nowhere.xmp, &nowhere.iptc].into_iter().flatten() {
            assert_eq!(places_in(block), [""; 0], "{name}");
        }
        n += 1;
    }
    println!("{n} files of other writers");
}
