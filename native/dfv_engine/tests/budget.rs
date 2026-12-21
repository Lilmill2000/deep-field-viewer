//! T6: the PNG size claim on real files (design §4.4; formats.py:2110-2123,
//! imaging.py:754-759). The level plan, worker count and work fit are unit
//! tests in `src/budget.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;

use dfv_engine::budget::{png_size_impossible, refuse_impossible_png};
use dfv_engine::paths::long_path;
use dfv_engine::{ErrorKind, PAGE};

/// A fresh folder under %TEMP%, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dfv_t6_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        fs::write(&p, bytes).unwrap();
        long_path(&p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in bytes {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    b << 16 | a
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = crc32(&png[start..]);
    png.extend(crc.to_be_bytes());
}

fn ihdr(w: u32, h: u32, depth: u8, colour: u8) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(w.to_be_bytes());
    v.extend(h.to_be_bytes());
    v.extend([depth, colour, 0, 0, 0]);
    v
}

/// A real 8-bit RGB PNG of `w` x `h` (zlib with stored blocks) and its pixels.
fn real_png(w: u32, h: u32) -> (Vec<u8>, Vec<u8>) {
    let mut rgb = Vec::new();
    let mut raw = Vec::new();
    for y in 0..h {
        raw.push(0); // filter: none
        for x in 0..w {
            let px = [(x * 7) as u8, (y * 5) as u8, (x ^ y) as u8];
            raw.extend(px);
            rgb.extend(px);
        }
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, block) in blocks.iter().enumerate() {
        z.push((i + 1 == blocks.len()) as u8);
        let n = block.len() as u16;
        z.extend(n.to_le_bytes());
        z.extend((!n).to_le_bytes());
        z.extend(*block);
    }
    z.extend(adler32(&raw).to_be_bytes());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, b"IHDR", &ihdr(w, h, 8, 2));
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", b"");
    (png, rgb)
}

/// A PNG header claiming `w` x `h` RGB, padded with zeros to `size` bytes.
fn claim(w: u32, h: u32, size: usize) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, b"IHDR", &ihdr(w, h, 8, 2));
    png.resize(size, 0);
    png
}

const CLAIM_20000: &str = "The file says the picture is 20,000 x 20,000 px, but the file is far too small to hold that many pixels. It is damaged or only partly downloaded: get a fresh copy of it.";

#[test]
fn claim_of_20000_square_in_1_kb_is_impossible() {
    let s = Scratch::new("claim");
    let f = s.file("big.png", &claim(20_000, 20_000, 1024));
    assert_eq!(fs::metadata(&f).unwrap().len(), 1024);
    assert_eq!(png_size_impossible(&f).unwrap(), Some((20_000, 20_000)));
    let e = refuse_impossible_png(&f).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Damaged);
    assert_eq!(e.reason, CLAIM_20000);
    assert_eq!(e.to_string(), CLAIM_20000);
    assert!(e.to_string().contains("20,000 x 20,000 px"));
    assert!(e.said.is_empty() && !e.final_ && !e.needs_fallback && e.errno.is_none());
}

#[test]
fn real_png_is_possible() {
    let (png, rgb) = real_png(300, 200);
    // It really is a PNG: dfv_core decodes it, cleanly, to the pixels written.
    let mut out = vec![0u8; rgb.len()];
    let done = dfv_core::api::png_decode(&png, &mut out, 300 * 3, 300, 200, PAGE, 1, 64, &AtomicI32::new(0), &mut |_, _| false)
        .unwrap();
    assert_eq!(done, dfv_core::api::PngDone::Clean);
    assert!(out == rgb);

    let s = Scratch::new("real");
    let f = s.file("real.png", &png);
    assert_eq!(png_size_impossible(&f).unwrap(), None);
    refuse_impossible_png(&f).unwrap();
    // Its stored blocks hold the pixels at about 1 to 1: far from 1,032 to 1.
    // Cut to its first 26 bytes, the same header is impossible.
    let cut = s.file("cut.png", &png[..26]);
    assert_eq!(png_size_impossible(&cut).unwrap(), Some((300, 200)));
}

#[test]
fn files_that_are_not_pngs_are_none() {
    let s = Scratch::new("other");
    let jpeg = s.file("photo.jpg", &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(png_size_impossible(&jpeg).unwrap(), None);
    let short = s.file("short.png", &claim(20_000, 20_000, 1024)[..25]);
    assert_eq!(png_size_impossible(&short).unwrap(), None);
    let empty = s.file("empty.png", b"");
    assert_eq!(png_size_impossible(&empty).unwrap(), None);
    let mut cgbi = claim(20_000, 20_000, 1024);
    cgbi[12..16].copy_from_slice(b"CgBI");
    let cgbi = s.file("iphone.png", &cgbi);
    assert_eq!(png_size_impossible(&cgbi).unwrap(), None);
}

#[test]
fn a_missing_file_is_an_os_error() {
    let s = Scratch::new("missing");
    let f = long_path(&s.0.join("gone.png"));
    let e = png_size_impossible(Path::new(&f)).unwrap_err();
    // In the first look's words, as identify puts them.
    assert_eq!(e.kind, ErrorKind::FileNotFound);
    assert_eq!(e.to_string(), dfv_engine::messages::GONE);
}
