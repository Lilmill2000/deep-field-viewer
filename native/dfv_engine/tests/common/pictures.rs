//! Pictures of any samples, and a TIFF of them made by hand.

use dfv_engine::meta::{wrap, Meta};
use dfv_engine::rich::{Picture, Samples};

/// A picture of slopes and waves, with opacity from nothing to all, soft.
pub fn soft(w: u32, h: u32, alpha: bool, bits: u8) -> Picture {
    let mut v = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f64 / w as f64, y as f64 / h as f64);
            let wave = |a: f64, b: f64| 0.5 + 0.45 * (a * fx * 9.0 + b * fy * 7.0).sin();
            v.extend([wave(1.0, 0.3), wave(-0.4, 1.0), wave(0.7, -0.8)]);
            if alpha {
                v.push((0.5 + 0.7 * (fx * 6.0 - fy * 4.0).cos()).clamp(0.0, 1.0));
            }
        }
    }
    let samples = match bits {
        8 => Samples::U8(v.iter().map(|v| (v * 255.0 + 0.5) as u8).collect()),
        16 => Samples::U16(v.iter().map(|v| (v * 65535.0 + 0.5) as u16).collect()),
        _ => Samples::F32(v.iter().map(|&v| v as f32).collect()),
    };
    Picture { width: w, height: h, alpha, samples }
}

/// The file of `p` with `icc`, and with `details` in its own directories: one
/// strip, as it lies.
pub fn tiff(p: &Picture, icc: Option<&[u8]>, details: &Meta) -> Vec<u8> {
    one_more(Vec::new(), p, icc, details)
}

/// `file`, one of these, with another page behind its last; empty: a new one.
pub fn one_more(mut file: Vec<u8>, p: &Picture, icc: Option<&[u8]>, details: &Meta) -> Vec<u8> {
    let (px, kind): (Vec<u8>, u16) = match &p.samples {
        Samples::U8(v) => (v.clone(), 1),
        Samples::U16(v) => (v.iter().flat_map(|v| v.to_le_bytes()).collect(), 1),
        Samples::F32(v) => (v.iter().flat_map(|v| v.to_le_bytes()).collect(), 3),
    };
    let n = p.channels() as u32;
    let each = |v: u16| (0..n).flat_map(|_| v.to_le_bytes()).collect::<Vec<u8>>();
    // (Each ends with its directory, and that with the place of the next one.)
    let link = if file.is_empty() { 4 } else { file.len() - 4 };
    if file.is_empty() {
        file.extend(b"II*\0\0\0\0\0");
    }
    file.resize(file.len().next_multiple_of(4), 0);
    let start = file.len() as u32;
    let mut out = file;
    out.extend(&px);
    out.resize(out.len().next_multiple_of(4), 0);
    let mut entries: Vec<(u16, u16, u32, Vec<u8>)> = vec![
        (256, 4, 1, p.width.to_le_bytes().into()),
        (257, 4, 1, p.height.to_le_bytes().into()),
        (258, 3, n, each(p.bits() as u16)),
        (259, 3, 1, vec![1, 0]),
        (262, 3, 1, vec![2, 0]),
        (273, 4, 1, start.to_le_bytes().into()),
        (277, 3, 1, vec![n as u8, 0]),
        (278, 4, 1, p.height.to_le_bytes().into()),
        (279, 4, 1, (px.len() as u32).to_le_bytes().into()),
        (339, 3, n, each(kind)),
    ];
    entries.extend(p.alpha.then(|| (338, 3, 1, vec![2, 0])));
    entries.extend(icc.map(|icc| (34675, 7, icc.len() as u32, icc.into())));
    let (tags, more) = wrap::tiff(details, out.len() as u64, false);
    out.extend(more);
    entries.retain(|e| tags.iter().all(|t| t.tag != e.0));
    entries.extend(tags.into_iter().map(|t| (t.tag, t.kind, t.count as u32, t.value)));
    entries.sort_by_key(|e| e.0);
    let mut ifd = (entries.len() as u16).to_le_bytes().to_vec();
    for (tag, kind, count, mut value) in entries {
        ifd.extend(tag.to_le_bytes());
        ifd.extend(kind.to_le_bytes());
        ifd.extend(count.to_le_bytes());
        if value.len() > 4 {
            out.resize(out.len().next_multiple_of(4), 0);
            ifd.extend((out.len() as u32).to_le_bytes());
            out.extend(value);
        } else {
            value.resize(4, 0);
            ifd.extend(value);
        }
    }
    ifd.extend([0; 4]);
    out.resize(out.len().next_multiple_of(4), 0);
    let at = out.len() as u32;
    out[link..link + 4].copy_from_slice(&at.to_le_bytes());
    out.extend(ifd);
    out
}
