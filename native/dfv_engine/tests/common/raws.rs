//! Camera RAW for tests: small DNGs made here, and the cameras' files where
//! they are. A module by itself (`#[path = "common/raws.rs"] mod raws;`).
#![allow(dead_code)]

use std::path::PathBuf;

/// A DNG of w x h RGGB samples in 16 bits: red light in the stored picture's
/// top left quarter, green top right, blue bottom left, grey bottom right.
/// `askew`: every other row lies half a sample to the side (CFALayout 4), the
/// rows two samples apart (DefaultScale).
pub fn dng(w: u32, h: u32, orientation: u16, askew: bool) -> Vec<u8> {
    dng_of(w, h, orientation, askew, None)
}

/// The same with soft light and some noise, in lossless JPEGs of `tile` samples, as cameras
/// write them: tiles, or one that is as large as the picture.
pub fn packed_dng(w: u32, h: u32, tile: (u32, u32)) -> Vec<u8> {
    dng_of(w, h, 1, false, Some(tile))
}

/// A lossless JPEG of w x h samples of 16 bits, each foretold by the one on its left.
fn lossless(w: u32, h: u32, sample: impl Fn(u32, u32) -> u16) -> Vec<u8> {
    let two = |v: u32| [(v >> 8) as u8, v as u8];
    // (17 lengths of a difference, each a code of 5 bits.)
    let mut out = [&[0xFF, 0xD8, 0xFF, 0xC4, 0, 36, 0, 0, 0, 0, 0, 17, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..], &(0..17).collect::<Vec<u8>>()].concat();
    out.extend([&[0xFF, 0xC3, 0, 11, 16][..], &two(h), &two(w), &[1, 1, 0x11, 0, 0xFF, 0xDA, 0, 8, 1, 1, 0, 1, 0, 0]].concat());
    let (mut bits, mut n) = (0u64, 0);
    let mut put = |v: u32, len: u32, out: &mut Vec<u8>| {
        (bits, n) = (bits << len | v as u64, n + len);
        while n >= 8 {
            n -= 8;
            let byte = (bits >> n) as u8;
            out.push(byte);
            if byte == 0xFF {
                out.push(0);
            }
        }
    };
    for y in 0..h {
        for x in 0..w {
            let before = match (x, y) {
                (0, 0) => 1 << 15,
                (0, _) => sample(0, y - 1),
                _ => sample(x - 1, y),
            };
            let by = sample(x, y).wrapping_sub(before) as i16 as i32;
            let len = 32 - by.unsigned_abs().leading_zeros();
            put(len, 5, &mut out);
            if len < 16 {
                put((if by < 0 { by - 1 } else { by }) as u32 & ((1 << len) - 1), len, &mut out);
            }
        }
    }
    put(0x7F, 7, &mut out);
    out.extend([0xFF, 0xD9]);
    out
}

fn dng_of(w: u32, h: u32, orientation: u16, askew: bool, tile: Option<(u32, u32)>) -> Vec<u8> {
    let soft = |x: u32, y: u32| (2500 + (x / 5 + y / 3) % 7000 + (x * 7919 ^ y * 104_729) % 61 + (x % 2 + y % 2 * 2) * 900) as u16;
    let packed: Vec<Vec<u8>> = tile.map_or(Vec::new(), |(tw, th)| {
        let at = (0..h.div_ceil(th)).flat_map(|r| (0..w.div_ceil(tw)).map(move |c| (c * tw, r * th)));
        at.map(|(x0, y0)| lossless(tw, th, |x, y| soft((x0 + x).min(w - 1), (y0 + y).min(h - 1)))).collect()
    });
    let short = |v: &[u16]| (3u16, v.len() as u32, v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>());
    let long = |v: &[u32]| (4u16, v.len() as u32, v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>());
    let ratio = |kind: u16, v: &[(i32, i32)]| {
        (kind, v.len() as u32, v.iter().flat_map(|(a, b)| [a.to_le_bytes(), b.to_le_bytes()].concat()).collect::<Vec<u8>>())
    };
    let bytes = |kind: u16, v: &[u8]| (kind, v.len() as u32, v.to_vec());
    let len = w * h * 2;
    let mut tags = vec![
        (254u16, long(&[0])),
        (256, long(&[w])),
        (257, long(&[h])),
        (258, short(&[16])),
        (259, short(&[if tile.is_some() { 7 } else { 1 }])),
        (262, short(&[32803])),
        (271, bytes(2, b"DFV\0")),
        (272, bytes(2, b"Test\0")),
        (274, short(&[orientation])),
        (277, short(&[1])),
        // (Where the samples lie is put in below.)
        (33421, short(&[2, 2])),
        (33422, bytes(1, &[0, 1, 1, 2])),
        (50706, bytes(1, &[1, 4, 0, 0])),
        (50708, bytes(2, b"DFV Test\0")),
    ];
    if let Some((tw, th)) = tile {
        tags.extend([(322, long(&[tw])), (323, long(&[th])), (324, long(&vec![0; packed.len()]))]);
        tags.push((325, long(&packed.iter().map(|t| t.len() as u32).collect::<Vec<_>>())));
    } else {
        tags.extend([(273, long(&[0])), (278, long(&[h])), (279, long(&[len]))]);
    }
    if askew {
        tags.push((50711, short(&[4])));
    }
    tags.push((50714, long(&[1000])));
    tags.push((50717, long(&[15000])));
    if askew {
        tags.push((50718, ratio(5, &[(1, 1), (2, 1)])));
    }
    // XYZ to camera: sRGB's own primaries, so that colours stay pure.
    let xyz: [i32; 9] = [32405, -15371, -4985, -9693, 18760, 416, 556, -2040, 10572];
    tags.push((50721, ratio(10, &xyz.map(|v| (v, 10000)))));
    tags.push((50728, ratio(5, &[(1, 1); 3])));
    tags.push((50778, short(&[21])));
    tags.sort_by_key(|t| t.0);
    let ifd = 8 + 2 + 12 * tags.len() + 4;
    let extra: usize = tags.iter().map(|(_, (_, _, v))| if v.len() > 4 { v.len().next_multiple_of(2) } else { 0 }).sum();
    let data_at = (ifd + extra) as u32;
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend_from_slice(&(tags.len() as u16).to_le_bytes());
    let mut after = Vec::new();
    for (tag, (kind, count, mut value)) in tags {
        if tag == 273 {
            value = data_at.to_le_bytes().to_vec();
        }
        if tag == 324 {
            let mut at = data_at;
            value = packed.iter().flat_map(|t| { at += t.len() as u32; (at - t.len() as u32).to_le_bytes() }).collect();
        }
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        if value.len() > 4 {
            out.extend_from_slice(&((ifd + after.len()) as u32).to_le_bytes());
            value.resize(value.len().next_multiple_of(2), 0);
            after.extend(value);
        } else {
            value.resize(4, 0);
            out.extend(value);
        }
    }
    out.extend_from_slice(&[0; 4]);
    out.extend(after);
    assert_eq!(out.len(), data_at as usize);
    if tile.is_some() {
        out.extend(packed.concat());
        return out;
    }
    for y in 0..h {
        for x in 0..w {
            let sample = match (y % 2, x % 2) {
                (0, 0) => 0,
                (1, 1) => 2,
                _ => 1,
            };
            let lit = match (y < h / 2, x < w / 2) {
                (true, true) => sample == 0,
                (true, false) => sample == 1,
                (false, true) => sample == 2,
                _ => true,
            };
            out.extend_from_slice(&(if lit { 6000u16 } else { 1000 }).to_le_bytes());
        }
    }
    out
}

/// A camera's file of dfv-bench-data (22 CC0 files in `raw`, and the corpus'
/// photo.CR2), where that is.
pub fn sample(name: &str) -> Option<PathBuf> {
    let data = std::env::var_os("DFV_BENCH_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"));
    let p = if name == "photo.CR2" { data.join("corpus").join(name) } else { data.join("raw").join(name) };
    if !p.is_file() {
        eprintln!("{name} not in dfv-bench-data: skipped");
    }
    p.is_file().then_some(p)
}
