//! P4-13 (PHASE4_DESIGN 9, decision 27): a picture too big for memory,
//! opened by the viewer (`Store::open_held`), is held from level `top` down
//! and is not refused (no TOO_BIG_FOR_ROWS); the held
//! frame equals level `top` built from the whole picture; a region of level
//! 0 read again from the file (`region_reader`) equals the file's pixels.
//! `Store::open` (convert, decode: they need level 0) still refuses it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;

use dfv_engine::budget::LevelPlan;
use dfv_engine::{Budget, ErrorKind, Frame, RowSink, Store};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dfv_reduced_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A little-endian classic TIFF: header, the pieces' bytes, then one IFD
/// with `tags` (code, type, values) plus the offsets and counts (LONG
/// arrays under `offsets_tag` and its counts tag).
fn tiff_le(pieces: &[Vec<u8>], offsets_tag: u16, tags: &[(u16, u16, Vec<u32>)]) -> Vec<u8> {
    let mut f = b"II*\0\0\0\0\0".to_vec();
    let mut offsets = Vec::new();
    for p in pieces {
        offsets.push(f.len() as u32);
        f.extend_from_slice(p);
    }
    let counts: Vec<u32> = pieces.iter().map(|p| p.len() as u32).collect();
    let counts_tag = if offsets_tag == 324 { 325 } else { 279 };
    let mut all: Vec<(u16, u16, Vec<u32>)> = tags.to_vec();
    all.push((offsets_tag, 4, offsets));
    all.push((counts_tag, 4, counts));
    all.sort_by_key(|t| t.0);
    if f.len() % 2 == 1 {
        f.push(0);
    }
    let mut fields = Vec::new();
    for (code, typ, values) in &all {
        let each = if *typ == 3 { 2 } else { 4 };
        let mut bytes = Vec::new();
        for v in values {
            if each == 2 {
                bytes.extend_from_slice(&(*v as u16).to_le_bytes());
            } else {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        let field = if bytes.len() <= 4 {
            bytes.resize(4, 0);
            bytes
        } else {
            let at = f.len() as u32;
            f.extend_from_slice(&bytes);
            if f.len() % 2 == 1 {
                f.push(0);
            }
            at.to_le_bytes().to_vec()
        };
        fields.push((*code, *typ, values.len() as u32, field));
    }
    let ifd = f.len() as u32;
    f[4..8].copy_from_slice(&ifd.to_le_bytes());
    f.extend_from_slice(&(fields.len() as u16).to_le_bytes());
    for (code, typ, count, field) in fields {
        f.extend_from_slice(&code.to_le_bytes());
        f.extend_from_slice(&typ.to_le_bytes());
        f.extend_from_slice(&count.to_le_bytes());
        f.extend_from_slice(&field);
    }
    f.extend_from_slice(&0u32.to_le_bytes());
    f
}

fn tags(w: u32, h: u32, bits: Vec<u32>, photometric: u32, compression: u32) -> Vec<(u16, u16, Vec<u32>)> {
    let spp = bits.len() as u32;
    let mut t = vec![
        (256, 4, vec![w]),
        (257, 4, vec![h]),
        (258, 3, bits),
        (259, 3, vec![compression]),
        (262, 3, vec![photometric]),
        (277, 3, vec![spp]),
    ];
    if spp == 4 {
        t.push((338, 3, vec![2])); // ExtraSamples: unassociated alpha
    }
    t
}

fn pattern(n: usize) -> Vec<u8> {
    let mut s = 0x2545_f491u32;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s >> 24) as u8
        })
        .collect()
}

/// An uncompressed 8-bit RGB picture in strips of `rows` rows (one strip:
/// shown from the file's mapping, `Plan::View`; more: read band by band).
fn rgb_file(dir: &Path, w: u32, h: u32, rows: u32) -> (PathBuf, Vec<u8>) {
    let px = pattern((w * h * 3) as usize);
    let mut t = tags(w, h, vec![8, 8, 8], 2, 1);
    t.push((278, 4, vec![rows]));
    let row = w as usize * 3;
    let pieces: Vec<Vec<u8>> = px.chunks(rows as usize * row).map(|c| c.to_vec()).collect();
    let path = dir.join(format!("rgb_{w}x{h}_{rows}.tif"));
    fs::write(&path, tiff_le(&pieces, 273, &t)).unwrap();
    (path, px)
}

fn level(px: &[u8], w: u32, h: u32, k: u32) -> Vec<u8> {
    let mut f = Frame::new(w, h).unwrap();
    f.put(0, px, w as usize * 3).unwrap();
    let levels = f.build_levels(k).unwrap();
    levels[k as usize - 1].data.clone()
}

#[test]
fn a_picture_too_big_for_memory_is_held_reduced_and_read_again_by_region() {
    let s = Scratch::new("held");
    let (w, h) = (1203u32, 901u32);
    for rows in [16u32, h] {
        let (path, px) = rgb_file(&s.0, w, h, rows);
        // Room for a sixth of the levels: held at least one level down,
        // also with level 0 left out of the count (the one-strip file's view).
        let ram = (LevelPlan::new(w, h, u64::MAX, false).held_bytes() / 6) as u64;
        let budget = Budget { ram, workers: 3 };
        let e = Store::open(&path, budget).err().expect("open refuses it");
        assert_eq!((e.kind, e.final_), (ErrorKind::TooBig, true));
        assert!(e.reason.starts_with(&format!("This picture is {w} \u{d7} {h} px")) || e.reason.contains("1,203"), "{e}");
        let store = Store::open_held(&path, budget).unwrap_or_else(|e| panic!("strips of {rows}: {e:?}"));
        let top = store.header().top as u32;
        assert!(top >= 1, "strips of {rows}: top {top}");
        assert_eq!(store.held_size(), (w >> top, h >> top));
        let mut frame = store.frame().unwrap();
        store.load(&frame).unwrap();
        assert!(store.status().error().is_none() && store.status().bands_left() == 0);
        assert_eq!(frame.rows(), &level(&px, w, h, top)[..], "strips of {rows}: level {top}");
        // Level 0 again, a region at a time: the file's pixels.
        let reader = store.region_reader().expect("a region reader");
        assert_eq!(reader.size(), (w, h));
        let cancel = AtomicI32::new(0);
        for (x0, y0, x1, y1) in [(0, 0, 300, 200), (900, 700, w, h), (17, 130, 1111, 131), (0, 0, w, h)] {
            let got = reader.read(x0, y0, x1, y1, &cancel, 3).unwrap();
            let want: Vec<u8> = (y0..y1)
                .flat_map(|y| px[(y * w + x0) as usize * 3..(y * w + x1) as usize * 3].iter().copied())
                .collect();
            assert!(got == want, "strips of {rows}: region ({x0}, {y0}) to ({x1}, {y1})");
        }
    }
}

#[test]
fn a_picture_held_whole_has_no_region_reader() {
    let s = Scratch::new("whole");
    let (path, _) = rgb_file(&s.0, 300, 200, 16);
    let store = Store::open_held(&path, Budget { ram: 64 << 30, workers: 2 }).unwrap();
    assert_eq!(store.header().top, 0);
    assert!(store.region_reader().is_err());
}
