//! Camera RAW for tests: small DNGs made here, and the cameras' files where
//! they are. A module by itself (`#[path = "common/raws.rs"] mod raws;`).
#![allow(dead_code)]

use std::path::PathBuf;

/// A DNG of w x h RGGB samples in 16 bits: red light in the stored picture's
/// top left quarter, green top right, blue bottom left, grey bottom right.
/// `askew`: every other row lies half a sample to the side (CFALayout 4), the
/// rows two samples apart (DefaultScale).
pub fn dng(w: u32, h: u32, orientation: u16, askew: bool) -> Vec<u8> {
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
        (259, short(&[1])),
        (262, short(&[32803])),
        (271, bytes(2, b"DFV\0")),
        (272, bytes(2, b"Test\0")),
        (273, long(&[0])), // (put in below)
        (274, short(&[orientation])),
        (277, short(&[1])),
        (278, long(&[h])),
        (279, long(&[len])),
        (33421, short(&[2, 2])),
        (33422, bytes(1, &[0, 1, 1, 2])),
        (50706, bytes(1, &[1, 4, 0, 0])),
        (50708, bytes(2, b"DFV Test\0")),
    ];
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
