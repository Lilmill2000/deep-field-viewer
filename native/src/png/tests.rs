//! PNG: what is written reads back, through this crate's slab reader and
//! through a from-the-book decoder that knows nothing about slabs; damage is
//! an error, never wrong pixels.

use super::filter::Pixels;
use super::scan::Scan;
use super::*;
use crate::ERR_IO;
use crate::cpu::{self, Level};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u32
    }
}

/// A picture with something for every filter and both coders: noise, flat
/// colour, gradients along and down, and repeating texture.
fn picture(w: usize, h: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed * 2654435761 + 88172645463325252);
    let mut px = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let zone = (x * 5 / w.max(1) + y * 5 / h.max(1) + seed as usize) % 5;
            for c in 0..3 {
                px[(y * w + x) * 3 + c] = match zone {
                    0 => rng.next() as u8,
                    1 => 200 - 40 * c as u8,
                    2 => (x * 3 + c * 50) as u8,
                    3 => (y * 7 + x + c) as u8,
                    _ => ((x % 7) * 30 + (y % 3) * 11 + (rng.next() % 3) as usize) as u8,
                };
            }
        }
    }
    px
}

/// Rows `pitch` bytes apart with junk between them, as a crop of a bigger image has.
fn with_pitch(px: &[u8], w: usize, h: usize, pitch: usize) -> Vec<u8> {
    let mut out = vec![0xEEu8; pitch * h];
    for y in 0..h {
        out[y * pitch..y * pitch + w * 3].copy_from_slice(&px[y * w * 3..(y + 1) * w * 3]);
    }
    out
}

fn encode_to_vec(px: &[u8], w: usize, h: usize, pitch: usize, opts: &encode::Options) -> (Vec<u8>, encode::Stats) {
    encode_kind(Pixels::Rgb8, px, w, h, pitch, opts)
}

fn encode_kind(kind: Pixels, px: &[u8], w: usize, h: usize, pitch: usize, opts: &encode::Options) -> (Vec<u8>, encode::Stats) {
    let src = encode::Source { px: kind, ptr: px.as_ptr(), pitch: pitch as isize, w, h };
    let mut file = Vec::new();
    let mut sink = |b: &[u8]| {
        file.extend_from_slice(b);
        Ok(())
    };
    let stats = encode::encode(&src, opts, &mut sink, &mut |_| true).expect("encode");
    assert_eq!(stats.bytes as usize, file.len());
    (file, stats)
}

fn opts(filter: u8, codec: encode::Codec, rows_per: usize) -> encode::Options<'static> {
    encode::Options { filter, codec, rows_per, threads: 4, ..encode::Options::default() }
}

/// Read a slab file back through the exported functions, into rows `pitch` bytes apart.
fn read_back(file: &[u8], pitch: usize) -> Result<(PngInfo, Vec<u8>), i32> {
    let mut info = PngInfo::default();
    let code = unsafe { dfv_png_scan(file.as_ptr(), file.len(), &mut info, std::ptr::null_mut(), 0) };
    if code != OK {
        return Err(code);
    }
    let mut slabs = vec![0u64; 2 * info.n_slabs as usize];
    assert_eq!(unsafe { dfv_png_scan(file.as_ptr(), file.len(), &mut info, slabs.as_mut_ptr(), info.n_slabs as usize) }, OK);
    let (w, h) = (info.width as usize, info.height as usize);
    assert!(pitch >= w * 3);
    let mut out = vec![0xC3u8; pitch * h];
    for i in 0..info.n_slabs as usize {
        let y0 = i * info.rows_per as usize;
        let rows = (h - y0).min(info.rows_per as usize);
        let code = unsafe {
            dfv_png_read_slab(file.as_ptr(), file.len(), slabs[2 * i], slabs[2 * i + 1], (i == 0) as i32, rows as i32,
                              w as i32, out.as_mut_ptr().add(y0 * pitch), pitch as isize)
        };
        if code != OK {
            return Err(code);
        }
    }
    for y in 0..h {
        assert!(out[y * pitch + w * 3..(y + 1) * pitch].iter().all(|&v| v == 0xC3), "wrote past the end of row {y}");
    }
    Ok((info, out))
}

fn rows_of(buf: &[u8], w: usize, h: usize, pitch: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        out.extend_from_slice(&buf[y * pitch..y * pitch + w * 3]);
    }
    out
}

/// (tag, data offset, data length) of every chunk, checking each CRC.
fn chunks(file: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    assert_eq!(&file[..8], b"\x89PNG\r\n\x1a\n");
    let mut list = Vec::new();
    let mut at = 8;
    while at < file.len() {
        let size = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        let tag: [u8; 4] = file[at + 4..at + 8].try_into().unwrap();
        let crc = u32::from_be_bytes(file[at + 8 + size..at + 12 + size].try_into().unwrap());
        assert_eq!(zl::crc32(0, &file[at + 4..at + 8 + size]), crc, "CRC of a {} chunk", String::from_utf8_lossy(&tag));
        list.push((tag, at + 8, size));
        at += 12 + size;
    }
    assert_eq!(at, file.len());
    assert_eq!(&list.last().unwrap().0, b"IEND");
    list
}

/// Inflate a whole zlib stream (header, any number of blocks, Adler-32) the
/// way any PNG reader would, knowing its size.
fn zlib_inflate(stream: &[u8], size: usize) -> Vec<u8> {
    use libz_rs_sys as z;
    let mut out = vec![0u8; size + 1];
    unsafe {
        let mut s: z::z_stream = std::mem::zeroed();
        assert_eq!(z::inflateInit2_(&mut s, 15, z::zlibVersion(), std::mem::size_of::<z::z_stream>() as i32), z::Z_OK);
        s.next_in = stream.as_ptr() as *mut u8;
        s.avail_in = stream.len() as u32;
        s.next_out = out.as_mut_ptr();
        s.avail_out = out.len() as u32;
        let r = z::inflate(&mut s, z::Z_FINISH);
        assert_eq!(r, z::Z_STREAM_END, "the joined IDATs are one complete zlib stream with a good Adler-32");
        assert_eq!(s.avail_in, 0);
        assert_eq!(s.total_out as usize, size, "the stream holds exactly the image");
        z::inflateEnd(&mut s);
    }
    out.truncate(size);
    out
}

/// PNG unfiltering straight from the specification, one byte at a time.
fn unfilter_by_the_book(lines: &[u8], w: usize, h: usize, bpp: usize) -> (Vec<u8>, Vec<u8>) {
    let stride = w * bpp;
    let mut px = vec![0u8; stride * h];
    let mut kinds = Vec::new();
    for y in 0..h {
        let line = &lines[y * (stride + 1)..(y + 1) * (stride + 1)];
        kinds.push(line[0]);
        for i in 0..stride {
            let a = if i >= bpp { px[y * stride + i - bpp] } else { 0 } as i32;
            let b = if y > 0 { px[(y - 1) * stride + i] } else { 0 } as i32;
            let c = if y > 0 && i >= bpp { px[(y - 1) * stride + i - bpp] } else { 0 } as i32;
            let predict = match line[0] {
                0 => 0,
                1 => a,
                2 => b,
                3 => (a + b) / 2,
                4 => {
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
                }
                k => panic!("filter type {k}"),
            };
            px[y * stride + i] = (line[1 + i] as i32 + predict) as u8;
        }
    }
    (px, kinds)
}

/// Decode a PNG file as a program that has never heard of slabs would.
/// Returns the pixels and the filter type of every row.
fn decode_by_the_book(file: &[u8]) -> (usize, usize, Vec<u8>, Vec<u8>) {
    decode_kind(Pixels::Rgb8, file)
}

/// The same for a file of another kind: its pixels are the file's bytes.
fn decode_kind(kind: Pixels, file: &[u8]) -> (usize, usize, Vec<u8>, Vec<u8>) {
    let list = chunks(file);
    let (tag, at, size) = list[0];
    assert_eq!((&tag, size), (b"IHDR", 13));
    let w = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    let h = u32::from_be_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
    let ihdr = match kind {
        Pixels::Rgb8 => [8, 2, 0, 0, 0],
        Pixels::Rgba8 => [8, 6, 0, 0, 0],
        Pixels::Rgb16 => [16, 2, 0, 0, 0],
        Pixels::Rgba16 => [16, 6, 0, 0, 0],
    };
    assert_eq!(file[at + 8..at + 13], ihdr);
    let mut stream = Vec::new();
    for (tag, at, size) in &list {
        if tag == b"IDAT" {
            stream.extend_from_slice(&file[*at..*at + *size]);
        }
    }
    let lines = zlib_inflate(&stream, h * (w * kind.size() + 1));
    let (px, kinds) = unfilter_by_the_book(&lines, w, h, kind.size());
    (w, h, px, kinds)
}

fn check_round_trip(w: usize, h: usize, filter: u8, codec: encode::Codec, rows_per: usize, pad: usize, seed: u64) {
    let what = format!("{w}x{h} filter {filter} {codec:?} rows_per {rows_per} pad {pad}");
    let px = picture(w, h, seed);
    let pitch = w * 3 + pad;
    let padded = with_pitch(&px, w, h, pitch);
    let (file, stats) = encode_to_vec(&padded, w, h, pitch, &opts(filter, codec, rows_per));

    // Any decoder: one zlib stream, valid CRCs, the right pixels.
    let (dw, dh, decoded, kinds) = decode_by_the_book(&file);
    assert_eq!((dw, dh), (w, h), "{what}");
    assert!(decoded == px, "{what}: a standard decoder gets other pixels");

    // The slab reader, into a buffer with its own row distance.
    let (info, out) = read_back(&file, pitch + 5).unwrap_or_else(|code| panic!("{what}: read failed with {code}"));
    assert_eq!((info.width as usize, info.height as usize), (w, h), "{what}");
    assert_eq!(info.version, if filter == filter::SUB { 1 } else { 2 }, "{what}: dfSL version");
    assert_eq!(info.rows_per as usize, stats.rows_per, "{what}");
    assert_eq!(info.n_slabs as usize, stats.slabs, "{what}");
    assert!(rows_of(&out, w, h, pitch + 5) == px, "{what}: the slab reader gets other pixels");

    // Slabs stand alone: their first row never leans on the row above, and
    // version 1 files hold nothing but Sub.
    for (y, kind) in kinds.iter().enumerate() {
        if y % stats.rows_per == 0 {
            assert!(*kind <= 1, "{what}: row {y} opens a slab with filter {kind}");
        }
        match filter {
            filter::SUB => assert_eq!(*kind, 1, "{what}: row {y}"),
            filter::NONE => assert_eq!(*kind, 0, "{what}: row {y}"),
            f if f < filter::ADAPTIVE && y % stats.rows_per != 0 => assert_eq!(*kind, f, "{what}: row {y}"),
            _ => assert!(*kind <= 4),
        }
    }
}

// ---------------------------------------------------------------------------
// Write, then read
// ---------------------------------------------------------------------------

#[test]
fn smallest_and_thinnest_pictures() {
    for filter in 0..=6u8 {
        for (w, h) in [(1, 1), (1, 2), (2, 1), (1, 300), (300, 1), (3, 3)] {
            for rows_per in [0, 1, 7] {
                check_round_trip(w, h, filter, encode::Codec::Auto, rows_per, 0, 1);
            }
        }
    }
}

/// The vectorised filter loops change their step at 16 and 32 bytes; sweep
/// row lengths across those, with rows packed and spread out.
#[test]
fn widths_around_the_simd_boundaries() {
    let widths = (1usize..=24).chain([31, 32, 33, 42, 43, 44, 63, 64, 65, 85, 86, 127, 128, 129, 170, 171, 257]);
    for (n, w) in widths.enumerate() {
        for filter in [1u8, 5, 6, (n % 5) as u8] {
            check_round_trip(w, 9, filter, encode::Codec::Auto, 4, if n % 2 == 0 { 0 } else { 7 }, n as u64);
        }
    }
}

#[test]
fn every_filter_with_every_coder() {
    for filter in 0..=6u8 {
        for codec in [encode::Codec::Auto, encode::Codec::Huffman, encode::Codec::Zlib, encode::Codec::Stored] {
            for (w, h, rows_per) in [(97, 61, 16), (640, 50, 0), (5, 200, 64)] {
                check_round_trip(w, h, filter, codec, rows_per, 3, filter as u64 + 10);
            }
        }
    }
}

/// The sampled adaptive filter only differs from the full one on rows of
/// 4096 bytes or more; the default slab height is in play here too.
#[test]
fn wide_rows_and_default_slabs() {
    for filter in [5u8, 6] {
        check_round_trip(1500, 300, filter, encode::Codec::Auto, 0, 0, 3);
        check_round_trip(1500, 70, filter, encode::Codec::Auto, 32, 11, 4);
    }
}

#[test]
fn every_effort_and_plain_zlib_levels() {
    let (w, h) = (200, 120);
    let px = picture(w, h, 9);
    let mut sizes = Vec::new();
    for effort in 1..=9 {
        let o = opts(filter::ADAPTIVE, encode::Codec::Zlib, 32).effort(effort);
        let (file, _) = encode_to_vec(&px, w, h, w * 3, &o);
        assert!(decode_by_the_book(&file).2 == px, "effort {effort}");
        assert!(rows_of(&read_back(&file, w * 3).unwrap().1, w, h, w * 3) == px, "effort {effort}");
        sizes.push(file.len());
    }
    assert!(sizes[8] <= sizes[0], "effort 9 is no bigger than effort 1: {sizes:?}");
    for level in 1..=9 {
        let o = encode::Options { level, strategy: zl::Z_DEFAULT_STRATEGY, tune: [0; 4], ..opts(filter::SUB, encode::Codec::Zlib, 16) };
        let (file, _) = encode_to_vec(&px, w, h, w * 3, &o);
        assert!(decode_by_the_book(&file).2 == px, "zlib level {level}");
    }
}

/// Noise goes to the Huffman-only coder and flat colour to zlib, slab by slab.
#[test]
fn the_coder_is_chosen_per_slab() {
    let (w, h) = (256, 512);
    let mut rng = Rng(77);
    let mut px = vec![60u8; w * h * 3];
    for v in px[..w * 256 * 3].iter_mut() {
        *v = rng.next() as u8;
    }
    let (file, stats) = encode_to_vec(&px, w, h, w * 3, &opts(filter::ADAPTIVE, encode::Codec::Auto, 128));
    assert_eq!(stats.slabs, 4);
    assert_eq!(stats.lz_slabs, 2, "the two flat slabs, and only those, went to zlib");
    assert!(decode_by_the_book(&file).2 == px);
    assert!(file.len() < w * 256 * 3 + 8192, "noise costs its own size, flat colour next to nothing");
}

#[test]
fn the_filter_loops_agree_at_every_cpu_level() {
    for stride in [3usize, 6, 9, 15, 30, 33, 48, 63, 96, 99, 129, 255, 258, 4500] {
        let rows = 6;
        let pitch = stride + 4;
        let mut rng = Rng(stride as u64);
        let src: Vec<u8> = (0..pitch * rows)
            .map(|i| if (i / 40) % 2 == 0 { rng.next() as u8 } else { (i / 7) as u8 })
            .collect();
        for mode in 0..=6u8 {
            let mut want: Option<Vec<u8>> = None;
            for level in cpu::available() {
                let mut out = vec![0u8; rows * (stride + 1)];
                let mut sc = filter::Scratch::new(Pixels::Rgb8, stride);
                unsafe { filter::filter_slab(level, Pixels::Rgb8, mode, src.as_ptr(), pitch as isize, stride, rows, &mut out, &mut sc, &AtomicBool::new(false)) };
                match &want {
                    None => {
                        assert_eq!(level, Level::Sse2);
                        want = Some(out);
                    }
                    Some(w) => assert!(*w == out, "stride {stride} filter {mode}: {level:?} differs from the plain loop"),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Transparency and 16 bits
// ---------------------------------------------------------------------------

const RICH: [Pixels; 3] = [Pixels::Rgba8, Pixels::Rgb16, Pixels::Rgba16];

/// Samples as this computer holds them, of noise, flat colour, slopes (over
/// all 16 bits, or all 8) and repeating texture.
fn rich_picture(kind: Pixels, w: usize, h: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed * 2654435761 + 88172645463325252);
    let (wide, channels) = match kind {
        Pixels::Rgb8 => (false, 3),
        Pixels::Rgba8 => (false, 4),
        Pixels::Rgb16 => (true, 3),
        Pixels::Rgba16 => (true, 4),
    };
    let mut px = Vec::with_capacity(w * h * kind.size());
    for i in 0..w * h * channels {
        let (x, y, c) = (i / channels % w, i / channels / w, i % channels);
        let v = match (x * 5 / w + y * 5 / h + seed as usize) % 5 {
            0 => rng.next() as u16,
            1 => [50_000, 300, 65_535, 0][c],
            2 => (x * 611 + c * 9_000) as u16,
            3 => (y * 1_777 + x * 3 + c) as u16,
            _ => ((x % 7) * 7_000 + (y % 3) * 2_801) as u16 + (rng.next() % 3) as u16,
        };
        if wide {
            px.extend_from_slice(&v.to_ne_bytes());
        } else {
            px.push((v >> 8) as u8);
        }
    }
    px
}

/// Those samples as a PNG has them.
fn as_filed(kind: Pixels, px: &[u8]) -> Vec<u8> {
    match kind {
        Pixels::Rgb8 | Pixels::Rgba8 => px.to_vec(),
        _ => px.chunks_exact(2).flat_map(|s| u16::from_ne_bytes([s[0], s[1]]).to_be_bytes()).collect(),
    }
}

fn rich_round_trip(kind: Pixels, w: usize, h: usize, o: &encode::Options, pad: usize, seed: u64) {
    let what = format!("{kind:?} {w}x{h} filter {} {:?} rows_per {} pad {pad}", o.filter, o.codec, o.rows_per);
    let px = rich_picture(kind, w, h, seed);
    let (row, pitch) = (w * kind.size(), w * kind.size() + pad);
    let mut spread = vec![0xEEu8; pitch * h];
    for (to, from) in spread.chunks_exact_mut(pitch).zip(px.chunks_exact(row)) {
        to[..row].copy_from_slice(from);
    }
    let (file, stats) = encode_kind(kind, &spread, w, h, pitch, o);
    let (dw, dh, decoded, filters) = decode_kind(kind, &file);
    assert_eq!((dw, dh), (w, h), "{what}");
    assert!(decoded == as_filed(kind, &px), "{what}: other pixels");
    // Slabs stand alone here too, and are written down, but the slab reader
    // knows 8-bit RGB only: it leaves these files to the ordinary one.
    assert!(filters.iter().step_by(stats.rows_per).all(|k| *k <= 1), "{what}: {filters:?}");
    let dfsl = chunks(&file).into_iter().find(|c| &c.0 == b"dfSL").expect("dfSL");
    assert_eq!(file[dfsl.1 + 1..dfsl.1 + 5], (stats.rows_per as u32).to_be_bytes(), "{what}");
    assert!(matches!(scan::scan(&file), Scan::NotOurs(_)), "{what}");
}

#[test]
fn transparency_and_16_bits_come_back_exactly() {
    for kind in RICH {
        for filter in 0..=6u8 {
            for (w, h, rows_per) in [(1, 1, 0), (1, 300, 7), (300, 1, 0), (3, 3, 1), (2, 5, 0)] {
                rich_round_trip(kind, w, h, &opts(filter, encode::Codec::Auto, rows_per), 0, 1);
            }
            for codec in [encode::Codec::Auto, encode::Codec::Huffman, encode::Codec::Zlib, encode::Codec::Stored] {
                rich_round_trip(kind, 97, 61, &opts(filter, codec, 16), 6, filter as u64);
            }
        }
        // Rows of every length up to and around the steps of the loops.
        for (n, w) in (1usize..=36).chain([63, 64, 65, 127, 128, 129]).enumerate() {
            rich_round_trip(kind, w, 9, &opts(filter::ADAPTIVE, encode::Codec::Auto, 4), 2 * (n % 3), n as u64);
        }
        // The app's own slab rule; wide and tall; one picture of each sort of zone.
        for seed in 0..5 {
            rich_round_trip(kind, 701, 300, &opts(filter::ADAPTIVE, encode::Codec::Auto, 0), 0, seed);
        }
        rich_round_trip(kind, 30_011, 3, &opts(filter::ADAPTIVE, encode::Codec::Auto, 0), 0, 5);
        rich_round_trip(kind, 5, 9_001, &opts(filter::ADAPTIVE, encode::Codec::Auto, 0), 0, 6);
        for effort in 1..=9 {
            rich_round_trip(kind, 200, 120, &opts(filter::ADAPTIVE, encode::Codec::Zlib, 32).effort(effort), 0, 9);
        }
    }
}

#[test]
fn transparency_and_16_bits_are_one_file_on_every_cpu_and_any_threads() {
    for kind in RICH {
        for w in [1usize, 2, 5, 8, 11, 16, 21, 33, 64, 65, 700] {
            let (rows, stride) = (6, w * kind.size());
            let px = rich_picture(kind, w, rows, w as u64);
            for mode in 0..=6u8 {
                let mut want: Option<Vec<u8>> = None;
                for level in cpu::available() {
                    let mut out = vec![0u8; rows * (stride + 1)];
                    let mut sc = filter::Scratch::new(kind, stride);
                    unsafe { filter::filter_slab(level, kind, mode, px.as_ptr(), stride as isize, stride, rows, &mut out, &mut sc, &AtomicBool::new(false)) };
                    let want = want.get_or_insert_with(|| out.clone());
                    assert!(*want == out, "{kind:?} {w} filter {mode}: {level:?} differs from the plain loop");
                }
            }
        }
        // Whatever the threads and the room, the bytes are the same.
        let (w, h) = (300usize, 2000usize);
        let px = rich_picture(kind, w, h, 9);
        let o = encode::Options { threads: 6, ..opts(filter::ADAPTIVE, encode::Codec::Auto, 64) };
        let (file, _) = encode_kind(kind, &px, w, h, w * kind.size(), &o);
        for other in [encode::Options { threads: 1, ..o.clone() }, encode::Options { in_flight: 1, ..o.clone() }] {
            assert!(encode_kind(kind, &px, w, h, w * kind.size(), &other).0 == file, "{kind:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// Colour profile, resolution, progress, cancel, files
// ---------------------------------------------------------------------------

#[test]
fn icc_profile_and_resolution_are_stored() {
    let (w, h) = (40, 30);
    let px = picture(w, h, 5);
    let mut rng = Rng(4);
    let icc: Vec<u8> = (0..3000).map(|i| if i % 3 == 0 { rng.next() as u8 } else { 7 }).collect();
    let o = encode::Options { icc: Some(&icc), ppm: 11811, ..opts(filter::ADAPTIVE, encode::Codec::Auto, 8) };
    let (file, _) = encode_to_vec(&px, w, h, w * 3, &o);
    let (info, out) = read_back(&file, w * 3).unwrap();
    assert!(out == px);
    assert_eq!((info.phys_x, info.phys_y, info.phys_unit), (11811, 11811, 1));
    assert!(info.icc_len > 0);
    let stream = &file[info.icc_offset as usize..(info.icc_offset + info.icc_len) as usize];
    assert!(zlib_inflate(stream, icc.len()) == icc, "the profile comes back byte for byte");
    let tags: Vec<[u8; 4]> = chunks(&file).iter().map(|c| c.0).collect();
    assert_eq!(&tags[..4], &[*b"IHDR", *b"iCCP", *b"pHYs", *b"dfSL"]);

    // Without a profile the file says sRGB, and without a resolution nothing.
    let (file, _) = encode_to_vec(&px, w, h, w * 3, &opts(filter::SUB, encode::Codec::Auto, 8));
    let info = read_back(&file, w * 3).unwrap().0;
    assert_eq!((info.phys_x, info.phys_unit, info.icc_len), (0, 0, 0));
    let tags: Vec<[u8; 4]> = chunks(&file).iter().map(|c| c.0).collect();
    assert_eq!(&tags[..3], &[*b"IHDR", *b"sRGB", *b"dfSL"]);
}

fn temp_file(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("dfv_core_tests_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name).to_str().unwrap().to_owned()
}

#[allow(clippy::too_many_arguments)]
unsafe fn write_file(path: &str, px: &[u8], w: i32, h: i32, ppi: f64, filter: i32, rows_per: i32, cancel: *const i32,
                     progress: Option<crate::pool::Progress>, user: *mut c_void) -> (i32, u64) {
    let c_path = CString::new(path).unwrap();
    let mut bytes = 0u64;
    let mut lz = 0u32;
    let code = dfv_png_write(c_path.as_ptr(), px.as_ptr(), w as isize * 3, w, h, std::ptr::null(), 0, ppi, filter, 0, 0,
                             rows_per, 4, cancel, progress, user, &mut bytes, &mut lz);
    (code, bytes)
}

#[test]
fn files_with_unicode_names_and_odd_resolutions() {
    let (w, h) = (64, 48);
    let px = picture(w, h, 6);
    // (pixels per inch, pixels per metre expected in pHYs; 0 = no chunk)
    for (i, (ppi, ppm)) in [(300.0, 11811u32), (0.0, 0), (-5.0, 0), (f64::NAN, 0), (f64::INFINITY, 0), (4294967295.0, 0), (1e300, 0)]
        .into_iter()
        .enumerate()
    {
        let path = temp_file(&format!("Mond \u{263E} \u{0416}\u{4e2d} {i}.png"));
        let (code, bytes) = unsafe { write_file(&path, &px, w as i32, h as i32, ppi, 5, 16, std::ptr::null(), None, std::ptr::null_mut()) };
        assert_eq!(code, OK, "ppi {ppi}");
        let file = std::fs::read(&path).unwrap();
        assert_eq!(file.len() as u64, bytes);
        let (info, out) = read_back(&file, w * 3).unwrap();
        assert!(out == px);
        assert_eq!((info.phys_x, info.phys_unit), (ppm, (ppm != 0) as u32), "ppi {ppi}");
        std::fs::remove_file(&path).unwrap();
    }
}

unsafe extern "C" fn record(user: *mut c_void, percent: f64) -> i32 {
    (*(user as *mut Vec<f64>)).push(percent);
    0
}

unsafe extern "C" fn stop_at_half(user: *mut c_void, percent: f64) -> i32 {
    (*(user as *mut Vec<f64>)).push(percent);
    (percent >= 50.0) as i32
}

struct Late {
    flag: AtomicI32,
    seen: Vec<f64>,
}

/// Goes on itself, but sets the cancel flag, as another thread would.
unsafe extern "C" fn set_the_flag(user: *mut c_void, percent: f64) -> i32 {
    let late = user as *mut Late;
    (*late).seen.push(percent);
    (*late).flag.store(1, Ordering::SeqCst);
    0
}

#[test]
fn progress_rises_to_100_and_cancel_removes_the_file() {
    let (w, h) = (200, 400);
    let px = picture(w, h, 8);
    let null = std::ptr::null_mut();

    // Progress: one call a slab at least, never falling, ending on 100.
    let path = temp_file("progress.png");
    let mut seen: Vec<f64> = Vec::new();
    let (code, _) = unsafe { write_file(&path, &px, w as i32, h as i32, 0.0, 5, 8, std::ptr::null(), Some(record), &mut seen as *mut _ as *mut c_void) };
    assert_eq!(code, OK);
    assert!(seen.len() >= 50 && seen.windows(2).all(|p| p[0] <= p[1]), "{seen:?}");
    assert_eq!(*seen.last().unwrap(), 100.0);
    std::fs::remove_file(&path).unwrap();

    // The flag set before the call: nothing is left behind.
    let path = temp_file("cancel-flag.png");
    let flag = AtomicI32::new(1);
    let (code, _) = unsafe { write_file(&path, &px, w as i32, h as i32, 0.0, 5, 8, flag.as_ptr(), None, null) };
    assert_eq!(code, CANCELLED);
    assert!(!std::path::Path::new(&path).exists(), "a cancelled file is deleted");

    // The flag set while a write runs: from the first progress call, so that it
    // does not depend on how fast or how busy the PC is.
    let path = temp_file("cancel-late.png");
    let mut late = Late { flag: AtomicI32::new(0), seen: Vec::new() };
    let big = picture(1200, 2400, 2);
    let c_path = CString::new(path.clone()).unwrap();
    let late_ptr = &mut late as *mut Late;
    let code = unsafe {
        dfv_png_write(c_path.as_ptr(), big.as_ptr(), 3600, 1200, 2400, std::ptr::null(), 0, 0.0, 5, 2, 9, 0, 1,
                      (*late_ptr).flag.as_ptr(), Some(set_the_flag), late_ptr as *mut c_void, null as *mut u64, null as *mut u32)
    };
    assert_eq!(code, CANCELLED);
    assert!(late.seen.first().is_some_and(|p| *p < 100.0) && late.seen.last().is_some_and(|p| *p < 100.0), "{:?}", late.seen);
    assert!(!std::path::Path::new(&path).exists());

    // The callback asking to stop.
    let path = temp_file("cancel-callback.png");
    let mut seen: Vec<f64> = Vec::new();
    let (code, _) = unsafe { write_file(&path, &px, w as i32, h as i32, 0.0, 5, 8, std::ptr::null(), Some(stop_at_half), &mut seen as *mut _ as *mut c_void) };
    assert_eq!(code, CANCELLED);
    assert!(*seen.last().unwrap() >= 50.0 && *seen.last().unwrap() < 100.0, "{seen:?}");
    assert!(!std::path::Path::new(&path).exists());

    // A stop request on the very last slab changes nothing: the file is whole.
    let path = temp_file("cancel-at-the-end.png");
    let mut seen: Vec<f64> = Vec::new();
    let (code, _) = unsafe { write_file(&path, &px, w as i32, 8, 0.0, 5, 8, std::ptr::null(), Some(stop_at_half), &mut seen as *mut _ as *mut c_void) };
    assert_eq!(code, OK);
    assert!(read_back(&std::fs::read(&path).unwrap(), w * 3).is_ok());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_file_that_cannot_be_created_is_an_error() {
    let px = picture(8, 8, 1);
    let path = temp_file("no such folder/inside/x.png");
    let (code, _) = unsafe { write_file(&path, &px, 8, 8, 0.0, 5, 0, std::ptr::null(), None, std::ptr::null_mut()) };
    assert_eq!(code, ERR_IO);
}

#[test]
fn the_writer_refuses_impossible_arguments() {
    let px = picture(8, 8, 1);
    let p = px.as_ptr();
    let null = std::ptr::null_mut();
    let call = |pixels: *const u8, pitch: isize, w: i32, h: i32, filter: i32, codec: i32, level: i32, rows_per: i32, icc: *const u8, icc_len: usize| unsafe {
        dfv_png_write(std::ptr::null(), pixels, pitch, w, h, icc, icc_len, 0.0, filter, codec, level, rows_per, 2,
                      std::ptr::null(), None, null, null as *mut u64, null as *mut u32)
    };
    assert_eq!(call(p, 24, 8, 8, 5, 0, 0, 0, std::ptr::null(), 0), OK);
    assert_eq!(call(std::ptr::null(), 24, 8, 8, 5, 0, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 24, 0, 8, 5, 0, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 24, 8, -8, 5, 0, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 23, 8, 8, 5, 0, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, -24, 8, 8, 5, 0, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, isize::MAX / 4, 8, 8, 5, 0, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 24, 8, 8, 7, 0, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 24, 8, 8, -1, 0, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 24, 8, 8, 5, 4, 0, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 24, 8, 8, 5, 0, -10, 0, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 24, 8, 8, 5, 0, 0, -1, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(p, 24, 8, 8, 5, 0, 0, 0, std::ptr::null(), 5), ERR_ARGS);
    // A slab must stay under 2 GB of filtered bytes.
    assert_eq!(call(p, 24, 8, 8, 5, 0, 0, i32::MAX, std::ptr::null(), 0), ERR_ARGS);
    // A file name that is not UTF-8.
    let bad = [0xFFu8, 0xFE, 0];
    let code = unsafe {
        dfv_png_write(bad.as_ptr() as *const c_char, p, 24, 8, 8, std::ptr::null(), 0, 0.0, 5, 0, 0, 0, 2,
                      std::ptr::null(), None, null, null as *mut u64, null as *mut u32)
    };
    assert_eq!(code, ERR_ARGS);
}

// ---------------------------------------------------------------------------
// Damage
// ---------------------------------------------------------------------------

fn sample_file() -> (Vec<u8>, Vec<u8>, usize, usize) {
    let (w, h) = (90, 40);
    let px = picture(w, h, 12);
    let (file, _) = encode_to_vec(&px, w, h, w * 3, &opts(filter::ADAPTIVE, encode::Codec::Auto, 8));
    (file, px, w, h)
}

/// Slabs have no checksum of their own, so most flipped bits used to decode
/// to wrong pixels without complaint. The IDAT's CRC now catches every one.
#[test]
fn a_damaged_slab_is_an_error_not_wrong_pixels() {
    let (file, px, w, _) = sample_file();
    let slabs: Vec<(usize, usize)> = chunks(&file).iter().filter(|c| &c.0 == b"IDAT").map(|c| (c.1, c.2)).collect();
    assert_eq!(slabs.len(), 6);
    let mut rng = Rng(3);
    let mut tried = 0;
    for (at, size) in &slabs[..5] {
        for _ in 0..60 {
            let mut bad = file.clone();
            let byte = at + rng.next() as usize % size;
            bad[byte] ^= 1 << (rng.next() % 8);
            assert_eq!(read_back(&bad, w * 3).err(), Some(ERR_DATA), "a flipped bit at byte {byte} went unnoticed");
            tried += 1;
        }
        // The length, the type and the CRC itself are covered too.
        for delta in [-8isize, -4, *size as isize] {
            let mut bad = file.clone();
            bad[(*at as isize + delta) as usize] ^= 0x10;
            assert!(read_back(&bad, w * 3).is_err());
        }
    }
    assert_eq!(tried, 300);
    assert!(read_back(&file, w * 3).unwrap().1 == px, "the undamaged file still reads");
    let mut buf = [0 as c_char; 300];
    let mut bad = file.clone();
    bad[slabs[2].0 + 5] ^= 0x40;
    assert_eq!(read_back(&bad, w * 3).err(), Some(ERR_DATA));
    unsafe { crate::dfv_last_error(buf.as_mut_ptr(), buf.len()) };
    let text = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
    assert!(text.contains("damaged"), "{text}");
}

/// Past the CRC: a slab that holds more or fewer rows than the header says,
/// leans on the slab above, or uses a filter that does not exist.
#[test]
fn a_slab_of_the_wrong_size_or_filter_is_an_error() {
    let (w, rows) = (50usize, 8usize);
    let line = w * 3 + 1;
    let px = picture(w, rows, 2);
    let mut lines = vec![0u8; rows * line];
    let mut sc = filter::Scratch::new(Pixels::Rgb8, w * 3);
    unsafe { filter::filter_slab(Level::Sse2, Pixels::Rgb8, filter::ADAPTIVE, px.as_ptr(), (w * 3) as isize, w * 3, rows, &mut lines, &mut sc, &AtomicBool::new(false)) };
    let deflate = |lines: &[u8], last: bool| {
        let mut out = Vec::new();
        huff::deflate_literals(lines, 4096, last, &mut out).unwrap();
        out
    };
    let read = |data: &[u8], top: bool, rows: usize| {
        let mut out = vec![0u8; rows * w * 3];
        let r = unsafe { decode::read_slab(data, top, rows, w, out.as_mut_ptr(), (w * 3) as isize) };
        r.map(|()| out)
    };
    for last in [false, true] {
        let data = deflate(&lines, last);
        assert!(read(&data, false, rows).unwrap() == px);
        // The header claims fewer rows than the slab holds: it would overrun.
        assert_eq!(read(&data, false, rows - 1).err(), Some(decode::SlabError::Inflate));
        // ... or more rows than it holds.
        assert_eq!(read(&data, false, rows + 1).err(), Some(decode::SlabError::Inflate));
        // Junk after the end of the stream.
        if last {
            let mut longer = data.clone();
            longer.extend_from_slice(&[1, 2, 3]);
            assert_eq!(read(&longer, false, rows).err(), Some(decode::SlabError::Inflate));
        }
        // Cut short.
        assert_eq!(read(&data[..data.len() - 12], false, rows).err(), Some(decode::SlabError::Inflate));
        assert_eq!(read(&[], false, rows).err(), Some(decode::SlabError::Inflate));
    }
    // A slab that would inflate to far more than its rows costs nothing: the output is bounded.
    let mut bomb = Vec::new();
    zl::Deflater::new(9, zl::Z_DEFAULT_STRATEGY, 8).run(&vec![0u8; 64 << 20], true, &mut bomb, None);
    assert!(bomb.len() < 1 << 20);
    assert_eq!(read(&bomb, true, rows).err(), Some(decode::SlabError::Inflate));

    // A first row that leans on the row above is only right at the top of the image.
    let mut leaning = lines.clone();
    leaning[0] = 2;
    assert_eq!(read(&deflate(&leaning, false), false, rows).err(), Some(decode::SlabError::Filter));
    assert!(read(&deflate(&leaning, false), true, rows).is_ok());
    let mut unknown = lines.clone();
    unknown[3 * line] = 5;
    assert_eq!(read(&deflate(&unknown, false), false, rows).err(), Some(decode::SlabError::Filter));

    // Sizes that cannot be.
    assert_eq!(read(&deflate(&lines, false), false, 0).err(), Some(decode::SlabError::Args));
    let mut out = [0u8; 8];
    let r = unsafe { decode::read_slab(&[0], false, 1 << 20, 1 << 20, out.as_mut_ptr(), 1 << 22) };
    assert_eq!(r.err(), Some(decode::SlabError::Args));
}

/// Every filter type undone by the slab reader, against the book.
#[test]
fn unfiltering_matches_the_specification() {
    let (w, h) = (37usize, 12usize);
    let line = w * 3 + 1;
    let mut rng = Rng(21);
    let mut lines = vec![0u8; h * line];
    for y in 0..h {
        lines[y * line] = if y == 0 { 1 } else { (y % 5) as u8 };
        for v in lines[y * line + 1..(y + 1) * line].iter_mut() {
            *v = rng.next() as u8;
        }
    }
    for top_kind in 0..=4u8 {
        lines[0] = top_kind;
        let (want, _) = unfilter_by_the_book(&lines, w, h, 3);
        let mut out = vec![0u8; h * w * 3];
        unsafe { decode::unfilter_slab(&lines, true, h, w, out.as_mut_ptr(), (w * 3) as isize) }.unwrap();
        assert!(out == want, "first row filter {top_kind}");
    }
}

#[test]
fn a_truncated_file_is_never_read_as_slabs() {
    let (file, px, w, _) = sample_file();
    let whole = file.len();
    for cut in 0..whole {
        let part = &file[..cut];
        match scan::scan(part) {
            // Only the closing IEND chunk (12 bytes) may be missing: every pixel is still there.
            Scan::Slabs(..) => {
                assert_eq!(cut, whole - 12, "a file cut to {cut} of {whole} bytes passed for whole");
                assert!(read_back(part, w * 3).unwrap().1 == px);
            }
            Scan::NotOurs(_) => assert_ne!(cut, whole - 12),
        }
        let mut info = PngInfo::default();
        let code = unsafe { dfv_png_scan(part.as_ptr(), part.len(), &mut info, std::ptr::null_mut(), 0) };
        assert_eq!(code, if cut == whole - 12 { OK } else { NOT_SLABBED });
    }
}

#[test]
fn files_that_are_not_ours_are_left_to_others() {
    let (file, _, _, _) = sample_file();
    let list = chunks(&file);
    let not_ours = |bytes: &[u8]| matches!(scan::scan(bytes), Scan::NotOurs(_));
    let rebuild = |edit: &dyn Fn(&[u8; 4], &[u8]) -> Option<Vec<u8>>| {
        let mut out = file[..8].to_vec();
        for (tag, at, size) in &list {
            if let Some(data) = edit(tag, &file[*at..*at + *size]) {
                out.extend_from_slice(&(data.len() as u32).to_be_bytes());
                out.extend_from_slice(tag);
                out.extend_from_slice(&data);
                let crc = zl::crc32(0, &out[out.len() - data.len() - 4..]);
                out.extend_from_slice(&crc.to_be_bytes());
            }
        }
        out
    };
    assert!(!not_ours(&rebuild(&|_, d| Some(d.to_vec()))), "the rebuilt file is the same file");
    assert!(not_ours(b""));
    assert!(not_ours(b"\x89PNG\r\n\x1a\n"));
    assert!(not_ours(&[0u8; 4096]));
    // An ordinary PNG: no dfSL chunk.
    assert!(not_ours(&rebuild(&|t, d| (t != b"dfSL").then(|| d.to_vec()))));
    // A dfSL version from the future, or a slab height of zero.
    assert!(not_ours(&rebuild(&|t, d| Some(if t == b"dfSL" { vec![3, d[1], d[2], d[3], d[4]] } else { d.to_vec() }))));
    assert!(not_ours(&rebuild(&|t, d| Some(if t == b"dfSL" { vec![2, 0, 0, 0, 0] } else { d.to_vec() }))));
    assert!(not_ours(&rebuild(&|t, d| Some(if t == b"dfSL" { vec![2] } else { d.to_vec() }))));
    // A slab height that does not match the number of IDATs (an editor rewrote the pixels).
    assert!(not_ours(&rebuild(&|t, d| Some(if t == b"dfSL" { vec![2, 0, 0, 0, 7] } else { d.to_vec() }))));
    // A wrong slab height that happens to give the right number: the slabs then fail to unpack.
    let lying = rebuild(&|t, d| Some(if t == b"dfSL" { vec![2, 0, 0, 0, 9] } else { d.to_vec() }));
    assert_eq!(read_back(&lying, 90 * 3).err(), Some(ERR_DATA));
    // The Adler-32 chunk missing.
    assert!(not_ours(&rebuild(&|t, d| (!(t == b"IDAT" && d.len() == 4)).then(|| d.to_vec()))));
    // Sizes of zero, 16 bits, interlaced, grey.
    let ihdr = |edit: &dyn Fn(&mut Vec<u8>)| {
        rebuild(&|t, d| {
            let mut d = d.to_vec();
            if t == b"IHDR" {
                edit(&mut d);
            }
            Some(d)
        })
    };
    assert!(not_ours(&ihdr(&|d| d[..4].copy_from_slice(&[0; 4]))));
    assert!(not_ours(&ihdr(&|d| d[4..8].copy_from_slice(&[0; 4]))));
    assert!(not_ours(&ihdr(&|d| d[0] = 0x80)));
    assert!(not_ours(&ihdr(&|d| d[8] = 16)));
    assert!(not_ours(&ihdr(&|d| d[9] = 0)));
    assert!(not_ours(&ihdr(&|d| d[12] = 1)));
    // A chunk that claims to be longer than the file.
    let mut lying = file.clone();
    lying[33..37].copy_from_slice(&[0x7F, 0xFF, 0xFF, 0xFF]); // the length of the chunk after IHDR
    assert!(not_ours(&lying));
}

#[test]
fn the_reader_refuses_impossible_arguments() {
    let (file, _, w, _) = sample_file();
    let (at, size) = chunks(&file).iter().find(|c| &c.0 == b"IDAT").map(|c| (c.1 as u64, c.2 as u64)).unwrap();
    let mut out = vec![0u8; w * 3 * 8];
    let (f, n, o) = (file.as_ptr(), file.len(), out.as_mut_ptr());
    let pitch = (w * 3) as isize;
    unsafe {
        assert_eq!(dfv_png_read_slab(f, n, at, size, 1, 8, w as i32, o, pitch), OK);
        assert_eq!(dfv_png_read_slab(std::ptr::null(), n, at, size, 1, 8, w as i32, o, pitch), ERR_ARGS);
        assert_eq!(dfv_png_read_slab(f, n, at, size, 1, 8, w as i32, std::ptr::null_mut(), pitch), ERR_ARGS);
        assert_eq!(dfv_png_read_slab(f, n, at, size, 1, 0, w as i32, o, pitch), ERR_ARGS);
        assert_eq!(dfv_png_read_slab(f, n, at, size, 1, 8, -1, o, pitch), ERR_ARGS);
        assert_eq!(dfv_png_read_slab(f, n, at, size, 1, 8, w as i32, o, pitch - 1), ERR_ARGS);
        // An index that points somewhere else, or past the end of the file.
        assert_eq!(dfv_png_read_slab(f, n, at + 1, size, 1, 8, w as i32, o, pitch), ERR_DATA);
        assert_eq!(dfv_png_read_slab(f, n, at, size - 1, 1, 8, w as i32, o, pitch), ERR_DATA);
        assert_eq!(dfv_png_read_slab(f, n, 0, size, 1, 8, w as i32, o, pitch), ERR_DATA);
        assert_eq!(dfv_png_read_slab(f, n, n as u64, size, 1, 8, w as i32, o, pitch), ERR_DATA);
        assert_eq!(dfv_png_read_slab(f, n, u64::MAX - 2, 8, 1, 8, w as i32, o, pitch), ERR_DATA);
        assert_eq!(dfv_png_read_slab(f, n, at, u64::MAX, 1, 8, w as i32, o, pitch), ERR_DATA);
        // The first slab read as a later one (its zlib header is then in the way), and the other way round.
        assert_eq!(dfv_png_read_slab(f, n, at, size, 0, 8, w as i32, o, pitch), ERR_DATA);
        // The wrong number of rows.
        assert_eq!(dfv_png_read_slab(f, n, at, size, 1, 7, w as i32, o, pitch), ERR_DATA);

        let mut info = PngInfo::default();
        assert_eq!(dfv_png_scan(std::ptr::null(), n, &mut info, std::ptr::null_mut(), 0), ERR_ARGS);
        assert_eq!(dfv_png_scan(f, n, std::ptr::null_mut(), std::ptr::null_mut(), 0), ERR_ARGS);
        assert_eq!(dfv_png_scan(f, n, &mut info, std::ptr::null_mut(), 3), ERR_ARGS);
        // Room for fewer pairs than there are slabs: only those are written.
        let mut pairs = [0u64, 0, 99, 99];
        assert_eq!(dfv_png_scan(f, n, &mut info, pairs.as_mut_ptr(), 1), OK);
        assert_eq!((pairs[0], pairs[1], pairs[2], pairs[3]), (at, size, 99, 99));
        assert_eq!(info.n_slabs, 5);
    }
    dfv_png_release_scratch();
}

// ---------------------------------------------------------------------------
// What the reviews of version 0.2.0 found
// ---------------------------------------------------------------------------

/// The slab reader's scratch memory follows what the caller says the slab
/// unpacks to. A slab far too small for that is refused before any memory
/// is taken, and after any refusal none is kept.
#[test]
fn a_slab_that_cannot_hold_its_rows_takes_no_memory() {
    std::thread::spawn(|| {
        let (file, px, w, _) = sample_file();
        let mut info = PngInfo::default();
        assert_eq!(unsafe { dfv_png_scan(file.as_ptr(), file.len(), &mut info, std::ptr::null_mut(), 0) }, OK);
        let mut slabs = vec![0u64; 2 * info.n_slabs as usize];
        assert_eq!(unsafe { dfv_png_scan(file.as_ptr(), file.len(), &mut info, slabs.as_mut_ptr(), info.n_slabs as usize) }, OK);
        assert_eq!(decode::scratch_held(), 0);
        let read = |i: usize, rows: usize, width: usize, out: &mut Vec<u8>| unsafe {
            dfv_png_read_slab(file.as_ptr(), file.len(), slabs[2 * i], slabs[2 * i + 1], (i == 0) as i32, rows as i32, width as i32,
                              out.as_mut_ptr(), width as isize * 3)
        };
        // 270 MB of rows from a slab of a few hundred bytes: no
        let (rows, width) = (30_000usize, 3_000usize);
        let mut out = vec![0u8; rows * width * 3];
        for i in [0, 1] {
            assert_eq!(read(i, rows, width, &mut out), ERR_DATA);
            assert_eq!(decode::scratch_held(), 0, "memory was set aside for a slab that cannot be that big");
        }
        // what a slab of this size could hold, but this one does not: no, and nothing kept
        let mut out = vec![0u8; 100 * w * 3];
        assert_eq!(read(1, 100, w, &mut out), ERR_DATA);
        assert_eq!(decode::scratch_held(), 0, "memory was kept after a refused slab");
        // the real thing still reads (and its scratch is kept for the next slab)
        let mut out = vec![0u8; 8 * w * 3];
        assert_eq!(read(1, 8, w, &mut out), OK);
        assert!(out == px[8 * w * 3..16 * w * 3]);
        assert!(decode::scratch_held() >= 8 * (w * 3 + 1));
        assert_eq!(read(1, 9, w, &mut vec![0u8; 9 * w * 3]), ERR_DATA);
        assert_eq!(decode::scratch_held(), 0);
    })
    .join()
    .unwrap();
}

struct Nest {
    px: Vec<u8>,
    calls: u32,
    got: Vec<(i32, u64)>,
}

unsafe extern "C" fn write_inside(user: *mut c_void, _percent: f64) -> i32 {
    let nest = &mut *(user as *mut Nest);
    nest.calls += 1;
    if nest.calls % 16 == 1 {
        assert!(crate::pool::in_callback());
        let null = std::ptr::null_mut();
        let mut bytes = 0u64;
        let code = dfv_png_write(std::ptr::null(), nest.px.as_ptr(), 600, 200, 400, std::ptr::null(), 0, 0.0, 5, 0, 0, 4, 32,
                                 std::ptr::null(), None, null, &mut bytes, null as *mut u32);
        nest.got.push((code, bytes));
    }
    0
}

/// A progress callback may write a PNG itself. The write it is called from
/// has pool threads waiting for this very thread, so the inner one must not
/// wait for the pool: it packs its slabs on the calling thread.
#[test]
fn a_write_from_inside_a_progress_callback_keeps_off_the_pool() {
    let (w, h) = (200usize, 400usize);
    let px = picture(w, h, 8);
    let null = std::ptr::null_mut();
    let mut alone = 0u64;
    let code = unsafe {
        dfv_png_write(std::ptr::null(), px.as_ptr(), 600, 200, 400, std::ptr::null(), 0, 0.0, 5, 0, 0, 4, 32, std::ptr::null(), None, null,
                      &mut alone, null as *mut u32)
    };
    assert_eq!(code, OK);
    let mut nest = Nest { px: px.clone(), calls: 0, got: Vec::new() };
    let path = temp_file("nested.png");
    let (code, _) = unsafe { write_file(&path, &px, w as i32, h as i32, 0.0, 5, 4, std::ptr::null(), Some(write_inside), &mut nest as *mut Nest as *mut c_void) };
    assert_eq!(code, OK);
    assert!(nest.got.len() >= 6, "{} calls", nest.calls);
    assert!(nest.got.iter().all(|&g| g == (OK, alone)), "{:?} against {alone} bytes", nest.got);
    assert!(!crate::pool::in_callback());
    assert!(read_back(&std::fs::read(&path).unwrap(), w * 3).unwrap().1 == px);
    std::fs::remove_file(&path).unwrap();

    // The inline path by itself: the same file as the pool makes, cancel included.
    let _inside = crate::pool::InCallback::enter();
    for (pw, ph, rows_per) in [(1usize, 1usize, 0usize), (90, 40, 8), (333, 250, 7), (64, 64, 64)] {
        let px = picture(pw, ph, 3);
        let o = opts(filter::ADAPTIVE, encode::Codec::Auto, rows_per);
        let (inline, stats) = encode_to_vec(&px, pw, ph, pw * 3, &o);
        assert!(read_back(&inline, pw * 3).unwrap().1 == px);
        let pooled = std::thread::scope(|s| s.spawn(|| encode_to_vec(&px, pw, ph, pw * 3, &o)).join().unwrap());
        assert!(inline == pooled.0 && stats.slabs == pooled.1.slabs && stats.lz_slabs == pooled.1.lz_slabs, "{pw} x {ph}");
    }
    let px = picture(90, 400, 3);
    let src = encode::Source { px: Pixels::Rgb8, ptr: px.as_ptr(), pitch: 270, w: 90, h: 400 };
    let mut polls = 0;
    let stopped = encode::encode(&src, &opts(filter::ADAPTIVE, encode::Codec::Auto, 8), &mut |_| Ok(()), &mut |_| {
        polls += 1;
        polls < 10
    });
    assert!(matches!(stopped, Err(encode::Stop::Cancelled)) && polls == 10);
}

/// The writer's memory: what it cannot get is an error, and how much it may
/// hold at once is bounded without changing a byte of what it writes.
#[test]
fn the_writer_holds_its_memory_in_bounds_and_asks_for_it() {
    // Room that is not there is NoMemory, not the end of the process.
    let mut pieces = encode::Pieces::new(100);
    pieces.put(b"abc").unwrap();
    assert!(zl::Sink::spare(&mut pieces, usize::MAX / 2).is_err());
    assert!(zl::Sink::spare(&mut pieces, 1usize << 46).is_err());
    assert_eq!((pieces.len(), pieces.iter().flatten().copied().collect::<Vec<u8>>()), (3, b"abc".to_vec()));
    let mut v = vec![1u8, 2];
    assert!(zl::Sink::spare(&mut v, usize::MAX / 2).is_err() && v == [1, 2]);
    assert!(huff::deflate_literals(&[0u8; 10], 4096, true, &mut Vec::with_capacity(0)).is_ok());

    // Pieces hold what was written in pieces of a few megabytes, not the worst case.
    let mut big = encode::Pieces::new(64 << 20);
    for k in 0..9000u32 {
        big.put(&k.to_le_bytes().repeat(256)).unwrap();
    }
    assert_eq!(big.len(), 9000 * 1024);
    assert!(big.held() < big.len() + (2 << 20) + 4096, "{} held for {}", big.held(), big.len());
    let joined: Vec<u8> = big.iter().flatten().copied().collect();
    assert!(joined.chunks(1024).enumerate().all(|(k, c)| c == (k as u32).to_le_bytes().repeat(256)));

    // Held to one slab in flight, the file is the same, byte for byte, and
    // only one slab was ever being made. (With room, how many were made at
    // once depends on how busy the pool is: never more than asked for.)
    let (w, h) = (300usize, 2000usize);
    let px = picture(w, h, 9);
    for codec in [encode::Codec::Auto, encode::Codec::Huffman, encode::Codec::Zlib, encode::Codec::Stored] {
        let roomy = encode::Options { threads: 6, ..opts(filter::ADAPTIVE, codec, 64) };
        let (free, free_stats) = encode_to_vec(&px, w, h, w * 3, &roomy);
        let (tight, tight_stats) = encode_to_vec(&px, w, h, w * 3, &encode::Options { in_flight: 1, ..roomy.clone() });
        assert!(free == tight, "{codec:?}: the limit changed the file");
        assert_eq!(tight_stats.most_busy, 1, "{codec:?}");
        assert!((1..=6).contains(&free_stats.most_busy), "{codec:?}: {}", free_stats.most_busy);
        assert!(read_back(&free, w * 3).unwrap().1 == px, "{codec:?}");
    }
    // Huffman slabs much bigger than a run of blocks read back too (empty
    // stored blocks between the runs).
    let (w, h) = (1500usize, 300usize);
    let noise: Vec<u8> = { let mut r = Rng(5); (0..w * h * 3).map(|_| r.next() as u8).collect() };
    let (file, _) = encode_to_vec(&noise, w, h, w * 3, &opts(filter::NONE, encode::Codec::Huffman, 256));
    assert!(read_back(&file, w * 3).unwrap().1 == noise);
}

/// P6-E1: rows that come as they are asked for. The buffer holds noise until
/// `need`, and again once the slab has been read; the file is the plain one's.
#[test]
fn the_watcher_gives_the_rows_and_is_told_of_every_byte() {
    use std::sync::atomic::AtomicUsize;
    struct Rows<'a> {
        from: &'a [u8],
        to: usize,
        row: usize,
        stop_at: usize,
        done: AtomicUsize,
        read: AtomicUsize,
    }
    impl encode::Watch for Rows<'_> {
        fn need(&self, y0: usize, y1: usize) -> bool {
            for y in y0..y1 {
                // SAFETY: inside the buffer the test holds; every writer writes the same bytes.
                unsafe { std::ptr::copy_nonoverlapping(self.from[y * self.row..].as_ptr(), (self.to as *mut u8).add(y * self.row), self.row) };
            }
            y1 <= self.stop_at
        }
        fn read(&self, y0: usize, y1: usize) {
            self.read.fetch_add(y1 - y0, Ordering::Relaxed);
        }
        fn done(&self, bytes: usize) {
            assert!(bytes <= 256 << 10);
            self.done.fetch_add(bytes, Ordering::Relaxed);
        }
    }
    let (w, h) = (900, 1100);
    let px = picture(w, h, 5);
    let encode = |src: *const u8, watch: Option<&dyn encode::Watch>, codec| {
        let opts = encode::Options { codec, rows_per: 128, watch, ..encode::Options::default() };
        let mut out = Vec::new();
        encode::encode(&encode::Source { px: Pixels::Rgb8, ptr: src, pitch: (w * 3) as isize, w, h }, &opts, &mut |b| { out.extend_from_slice(b); Ok(()) }, &mut |_| true)
            .map(|_| out)
    };
    for codec in [encode::Codec::Zlib, encode::Codec::Huffman, encode::Codec::Stored] {
        let want = encode(px.as_ptr(), None, codec).unwrap();
        let mut held = vec![0x55u8; px.len()];
        let rows = |stop_at, to| Rows { from: &px, to, row: w * 3, stop_at, done: AtomicUsize::new(0), read: AtomicUsize::new(0) };
        let all = rows(h, held.as_mut_ptr() as usize);
        assert!(encode(held.as_ptr(), Some(&all), codec).unwrap() == want);
        assert_eq!((all.done.into_inner(), all.read.into_inner()), (h * (w * 3 + 1), h));
        let some = rows(500, held.as_mut_ptr() as usize);
        assert!(matches!(encode(held.as_ptr(), Some(&some), codec), Err(encode::Stop::Failed)));
    }
}
