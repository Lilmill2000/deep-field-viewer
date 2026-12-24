//! DDS: imagecodecs' reader (bcdec 0.98 behind `dds_info` and `dds_decode`)
//! and then Pillow's (`DdsImagePlugin`, BcnDecode.c), as `formats.decode`
//! tries them, both ported here: the first picture (a cube's first face, an
//! array's first layer, a volume's first slice) as each gives it.
//!
//! Not Windows' codec, as PHASE5_DESIGN 4.9 first planned: it refuses
//! uncompressed files and Pillow's own (arraysize 0), and its BC1 and BC3
//! colours differ from bcdec's by a level here and there (checked
//! 2026-12-21). bcdec's BC1 to BC5 and Pillow's BCn were each checked
//! against the .venv's imagecodecs 2026.11.11 and Pillow on random blocks,
//! odd sizes included: equal. BC6H and BC7 (imagecodecs), and Pillow's
//! BC5S, BC6H and BC7, are dropped (4.10's partial drop).

use std::path::Path;

use super::{check_room, dropped, le32, slurp_room, zeroed, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::small::{check_need, pil::Mode, said, Refused};
use crate::sniff::Kind;
use crate::text;

/// A block format of bcdec and Pillow: BC1 to BC5.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Bc {
    One,
    Two,
    Three,
    Four,
    Five,
}

impl Bc {
    pub(crate) fn size(self) -> usize {
        if matches!(self, Bc::One | Bc::Four) { 8 } else { 16 }
    }
}

/// What imagecodecs makes of the format: a block format it decodes, or one
/// read only to be dropped here.
enum Format {
    Bc(Bc),
    Bc6h,
    Bc7,
}

impl Format {
    /// (bytes a block, channels, bytes a sample) of imagecodecs' output.
    fn shape(&self) -> (usize, usize, usize) {
        match self {
            Format::Bc(b) => (b.size(), match b { Bc::Four => 1, Bc::Five => 2, _ => 4 }, 1),
            Format::Bc6h => (16, 3, 2),
            Format::Bc7 => (16, 4, 1),
        }
    }
}

/// imagecodecs' words for a format it does not know: the four bytes (or
/// the DX10 format number) as a fourcc.
fn not_supported(value: u32) -> Refused {
    let chars: Vec<u32> = value.to_le_bytes().iter().map(|&b| b as u32).collect();
    said(format!("fourcc {} ({value}) not supported", text::py_repr(&chars)))
}

/// bcdec's colour block: 16 RGBA pixels.
fn bcdec_color(b: &[u8], opaque: bool, out: &mut [[u8; 4]; 16]) {
    let (c0, c1) = (u16::from_le_bytes([b[0], b[1]]) as u32, u16::from_le_bytes([b[2], b[3]]) as u32);
    let parts = |c: u32| ((c >> 11) & 31, (c >> 5) & 63, c & 31);
    let ((r0, g0, b0), (r1, g1, b1)) = (parts(c0), parts(c1));
    let ex = |r: u32, g: u32, b: u32| [((r * 527 + 23) >> 6) as u8, ((g * 259 + 33) >> 6) as u8, ((b * 527 + 23) >> 6) as u8, 255];
    let mut refs = [ex(r0, g0, b0), ex(r1, g1, b1), [0; 4], [0; 4]];
    if c0 > c1 || opaque {
        refs[2] = [((2 * r0 + r1) * 351 + 61) >> 7, ((2 * g0 + g1) * 2763 + 1039) >> 11, ((2 * b0 + b1) * 351 + 61) >> 7, 255].map(|v| v as u8);
        refs[3] = [((r0 + 2 * r1) * 351 + 61) >> 7, ((g0 + 2 * g1) * 2763 + 1039) >> 11, ((b0 + 2 * b1) * 351 + 61) >> 7, 255].map(|v| v as u8);
    } else {
        refs[2] = [((r0 + r1) * 1053 + 125) >> 8, ((g0 + g1) * 4145 + 1019) >> 11, ((b0 + b1) * 1053 + 125) >> 8, 255].map(|v| v as u8);
    }
    let idx = u32::from_le_bytes(b[4..8].try_into().unwrap());
    for (i, p) in out.iter_mut().enumerate() {
        *p = refs[((idx >> (2 * i)) & 3) as usize];
    }
}

/// Pillow's colour block (`decode_bc1_color`).
fn pillow_color(b: &[u8], separate_alpha: bool, out: &mut [[u8; 4]; 16]) {
    let (c0, c1) = (u16::from_le_bytes([b[0], b[1]]) as u32, u16::from_le_bytes([b[2], b[3]]) as u32);
    let d565 = |x: u32| {
        let r = (x & 0xf800) >> 8;
        let g = (x & 0x7e0) >> 3;
        let b = (x & 0x1f) << 3;
        [r | r >> 5, g | g >> 6, b | b >> 5]
    };
    let (p0, p1) = (d565(c0), d565(c1));
    let mut p = [[p0[0] as u8, p0[1] as u8, p0[2] as u8, 255], [p1[0] as u8, p1[1] as u8, p1[2] as u8, 255], [0; 4], [0; 4]];
    if c0 > c1 || separate_alpha {
        for k in 0..3 {
            p[2][k] = ((2 * p0[k] + p1[k]) / 3) as u8;
            p[3][k] = ((p0[k] + 2 * p1[k]) / 3) as u8;
        }
        p[2][3] = 255;
        p[3][3] = 255;
    } else {
        for k in 0..3 {
            p[2][k] = ((p0[k] + p1[k]) / 2) as u8;
        }
        p[2][3] = 255;
    }
    let lut = u32::from_le_bytes(b[4..8].try_into().unwrap());
    for (n, px) in out.iter_mut().enumerate() {
        *px = p[((lut >> (2 * n)) & 3) as usize];
    }
}

/// The 8-value block of BC3's alpha, BC4 and BC5 (bcdec and Pillow alike).
fn smooth(b: &[u8]) -> [u8; 16] {
    let (a0, a1) = (b[0] as u32, b[1] as u32);
    let mut a = [a0, a1, 0, 0, 0, 0, 0, 255];
    if a0 > a1 {
        for k in 1..7 {
            a[k + 1] = ((7 - k as u32) * a0 + k as u32 * a1) / 7;
        }
    } else {
        for k in 1..5 {
            a[k + 1] = ((5 - k as u32) * a0 + k as u32 * a1) / 5;
        }
        a[6] = 0;
    }
    let bits = b[2..8].iter().rev().fold(0u64, |v, &x| v << 8 | x as u64);
    std::array::from_fn(|i| a[((bits >> (3 * i)) & 7) as usize] as u8)
}

/// BC2's 4-bit alpha (bcdec: `* 17`; Pillow: `av << 4 | av`, the same).
fn sharp(b: &[u8]) -> [u8; 16] {
    let v = u64::from_le_bytes(b[..8].try_into().unwrap());
    std::array::from_fn(|i| (((v >> (4 * i)) & 15) * 17) as u8)
}

/// One block's pixels as `channels` bytes each (bcdec's output, or Pillow's
/// mode: BC4 "L", BC5 "RGB" with blue 0).
fn block(bc: Bc, b: &[u8], pillow: bool, out: &mut [u8; 64]) {
    let color = |b: &[u8], flag: bool, px: &mut [[u8; 4]; 16]| if pillow { pillow_color(b, flag, px) } else { bcdec_color(b, flag, px) };
    let mut px = [[0u8; 4]; 16];
    match bc {
        Bc::One => color(b, false, &mut px),
        Bc::Two => {
            color(&b[8..], true, &mut px);
            let a = sharp(b);
            px.iter_mut().zip(a).for_each(|(p, a)| p[3] = a);
        }
        Bc::Three => {
            color(&b[8..], true, &mut px);
            let a = smooth(b);
            px.iter_mut().zip(a).for_each(|(p, a)| p[3] = a);
        }
        Bc::Four => {
            out[..16].copy_from_slice(&smooth(b));
            return;
        }
        Bc::Five => {
            let (r, g) = (smooth(b), smooth(&b[8..]));
            for i in 0..16 {
                if pillow {
                    out[i * 3..i * 3 + 3].copy_from_slice(&[r[i], g[i], 0]);
                } else {
                    out[i * 2..i * 2 + 2].copy_from_slice(&[r[i], g[i]]);
                }
            }
            return;
        }
    }
    for (i, p) in px.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(p);
    }
}

/// The first picture's blocks decoded and cut to `width` x `height`.
pub(crate) fn decode_blocks(bc: Bc, blocks: &[u8], width: usize, height: usize, channels: usize, pillow: bool) -> Result<Vec<u8>, Refused> {
    let (bw, bh) = (width.div_ceil(4), height.div_ceil(4));
    let mut out = zeroed::<u8>(width * height * channels)?;
    let mut px = [0u8; 64];
    for by in 0..bh {
        for bx in 0..bw {
            let at = (by * bw + bx) * bc.size();
            block(bc, &blocks[at..at + bc.size()], pillow, &mut px);
            for y in 0..4.min(height - by * 4) {
                for x in 0..4.min(width - bx * 4) {
                    let to = ((by * 4 + y) * width + bx * 4 + x) * channels;
                    out[to..to + channels].copy_from_slice(&px[(y * 4 + x) * channels..(y * 4 + x + 1) * channels]);
                }
            }
        }
    }
    Ok(out)
}

/// How the first picture of a DDS lies in it.
pub(crate) struct Lies {
    pub width: usize,
    pub height: usize,
    pub start: usize,
    /// Its rows come so many at a time (blocks), in so many bytes.
    pub rows: usize,
    pub bytes: usize,
}

/// What `read_codec`, or else `read_pillow`, would find in `data`.
pub(crate) fn lies(data: &[u8]) -> Option<Lies> {
    let of = |bc: Bc, w: usize| (4, w.div_ceil(4) * bc.size());
    let codec = codec_head(data, crate::big::ROOM);
    if let Ok(CodecHead { format: Format::Bc(bc), width, height, start, .. }) = codec {
        let (rows, bytes) = of(bc, width);
        return Some(Lies { width, height, start, rows, bytes });
    }
    if !matches!(codec, Err(Refused::Said(_))) {
        return None;
    }
    let PillowHead { width, height, start, tile, .. } = pillow_head(data).ok()?;
    let (rows, bytes) = match tile {
        Tile::Rgb { bitcount, .. } => (1, width * (bitcount / 8) as usize),
        Tile::Raw { bytes } => (1, width * bytes),
        Tile::Bcn(bc) => of(bc, width),
    };
    Some(Lies { width, height, start, rows, bytes })
}

struct CodecHead {
    format: Format,
    width: usize,
    height: usize,
    start: usize,
    channels: usize,
}

/// `dds_info` and `dds_decode`, then `_codec_dds`'s first picture.
pub fn read_codec(data: &[u8], budget: Budget) -> Read {
    let CodecHead { format, width: w, height: h, start, channels } = codec_head(data, budget)?;
    let bc = match format {
        Format::Bc(bc) => bc,
        Format::Bc6h => return Err(dropped(Kind::Dds, "BC6H-compressed DDS")),
        Format::Bc7 => return Err(dropped(Kind::Dds, "BC7-compressed DDS")),
    };
    let pixels = decode_blocks(bc, &data[start..], w, h, channels, false)?;
    Ok(Got::new(Array { width: w, height: h, channels, values: Values::U8(pixels) }))
}

/// All of `read_codec` but the decoding.
fn codec_head(data: &[u8], budget: Budget) -> Result<CodecHead, Refused> {
    slurp_room(data, budget, "DDS")?;
    if data.len() <= 128 {
        return Err(said(format!("input size {} out of bounds", data.len())));
    }
    if &data[..4] != b"DDS " {
        return Err(said(format!("not a DDS data stream {}", crate::small::pnm::bytes_repr(&data[..4]))));
    }
    let at = |i: usize| le32(data, i).unwrap();
    // The depth counts only with the header's DDSD_DEPTH flag, and then
    // as width and height do (checked against imagecodecs 2026.11.11,
    // 2026-12-21: `dds_depth_noflag.dds`, `dds_depth_huge.dds`).
    let (height, width, mips) = (at(12), at(16), at(28));
    let depth = if at(8) & 0x80_0000 != 0 { at(24) } else { 1 };
    if ![width, height, depth].iter().all(|n| (1..=65536).contains(n)) {
        return Err(said(format!("depth={depth}, height={height}, or width={width} out of range")));
    }
    let fourcc = at(84);
    let caps2 = at(112);
    let mut start = 128;
    let mut array = 1u32;
    let mut faces = if caps2 & 0x200 != 0 { (caps2 & 0xFC00).count_ones().max(1) } else { 1 };
    let format = if fourcc == u32::from_le_bytes(*b"DX10") {
        if data.len() < 148 {
            return Err(said("incomplete DDS data stream"));
        }
        let (dxgi, misc) = (at(128), at(136));
        array = at(140);
        start = 148;
        let format = match dxgi {
            70..=72 => Format::Bc(Bc::One),
            73..=75 => Format::Bc(Bc::Two),
            76..=78 => Format::Bc(Bc::Three),
            79 | 80 => Format::Bc(Bc::Four),
            82 | 83 => Format::Bc(Bc::Five),
            94..=96 => Format::Bc6h,
            97..=99 => Format::Bc7,
            _ => return Err(not_supported(dxgi)),
        };
        if array == 0 {
            return Err(said("invalid arraysize=0"));
        }
        if misc & 4 != 0 {
            faces = 6;
        }
        format
    } else {
        match &fourcc.to_le_bytes() {
            b"DXT1" => Format::Bc(Bc::One),
            b"DXT3" => Format::Bc(Bc::Two),
            b"DXT5" => Format::Bc(Bc::Three),
            b"BC4U" | b"ATI1" => Format::Bc(Bc::Four),
            b"BC5U" | b"ATI2" => Format::Bc(Bc::Five),
            _ => return Err(not_supported(fourcc)),
        }
    };
    // The smaller copies matter only to step from one face or layer to the
    // next: a single picture or volume is read whatever its mipMapCount
    // says (with or without DDSD_MIPMAPCOUNT), a cube or an array refuses
    // more of them than its size has.
    let levels = 32 - width.max(height).leading_zeros();
    if array as u64 * faces as u64 > 1 && mips > levels {
        return Err(said(format!("invalid mipMapCount {mips}")));
    }
    let (size, channels, item) = format.shape();
    let (w, h) = (width as usize, height as usize);
    // `_codec_header`'s room check reads `shape` as (rows, columns,
    // channels) whatever it holds: for a cube, an array or a volume its
    // first two numbers are layers, so those are what it checks.
    let mut shape: Vec<usize> = [array, faces, depth].iter().filter(|&&n| n > 1).map(|&n| n as usize).collect();
    shape.extend([h, w]);
    if channels > 1 {
        shape.push(channels);
    }
    let native = shape.get(2).copied().unwrap_or(1) * item;
    check_room(shape[1], shape[0], native, budget, "DDS")?;
    // The data: each face or layer with its smaller copies, a volume's
    // slices together, all but the last face's smaller copies required.
    let level = |l: u32| {
        let (lw, lh, ld) = ((w >> l).max(1), (h >> l).max(1), (depth as usize >> l).max(1));
        lw.div_ceil(4) as u128 * lh.div_ceil(4) as u128 * size as u128 * ld as u128
    };
    let others = array as u128 * faces as u128 - 1;
    let stride: u128 = if others > 0 { (0..mips.max(1)).map(level).sum() } else { 0 };
    let need = others * stride + level(0);
    let have = (data.len() - start) as u128;
    if have < need {
        return Err(said(format!("incomplete DDS data stream, {} bytes missing", need - have)));
    }
    Ok(CodecHead { format, width: w, height: h, start, channels })
}

/// How Pillow's DDS reader decodes the picture.
enum Tile {
    /// `DdsRgbDecoder`: `bitcount` bits a pixel, a mask a channel.
    Rgb { bitcount: u32, masks: Vec<u32> },
    /// The raw decoder, `bytes` a pixel.
    Raw { bytes: usize },
    Bcn(Bc),
}

struct PillowHead {
    width: usize,
    height: usize,
    start: usize,
    mode: Mode,
    tile: Tile,
    palette: Vec<[u8; 3]>,
}

/// Pillow's `DdsImageFile._open`.
fn pillow_head(data: &[u8]) -> Result<PillowHead, Refused> {
    let raise = |s: String| Err(said(s));
    let header_size = le32(data, 4).unwrap_or(0);
    if data.len() < 8 {
        return Err(Refused::Unidentified); // struct.error: Pillow tries the others
    }
    if header_size != 124 {
        return raise(format!("Unsupported header size {header_size}"));
    }
    let header = &data[8..data.len().min(128)];
    if header.len() != 120 {
        return raise(format!("Incomplete header: {} bytes", header.len()));
    }
    let at = |i: usize| le32(header, i).unwrap();
    let (height, width) = (at(4) as usize, at(8) as usize);
    let (pfflags, fourcc, bitcount) = (at(72), at(76), at(80));
    let mut pos = 128usize;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let (mode, tile) = if pfflags & 0x40 != 0 {
        let alpha = pfflags & 0x1 != 0;
        let masks = (0..if alpha { 4 } else { 3 }).map(|i| at(84 + 4 * i)).collect();
        (if alpha { Mode::Rgba } else { Mode::Rgb }, Tile::Rgb { bitcount, masks })
    } else if pfflags & 0x20000 != 0 {
        if bitcount == 8 {
            (Mode::L, Tile::Raw { bytes: 1 })
        } else if bitcount == 16 && pfflags & 0x1 != 0 {
            (Mode::La, Tile::Raw { bytes: 2 })
        } else {
            return raise(format!("Unsupported bitcount {bitcount} for {pfflags}"));
        }
    } else if pfflags & 0x20 != 0 {
        let p = &data[pos..data.len().min(pos + 1024)];
        pos += p.len();
        palette = p.chunks_exact(4).map(|c| [c[0], c[1], c[2]]).collect();
        (Mode::P, Tile::Raw { bytes: 1 })
    } else if pfflags & 0x4 != 0 {
        let bcn = |bc: Bc| (match bc { Bc::Four => Mode::L, Bc::Five => Mode::Rgb, _ => Mode::Rgba }, Tile::Bcn(bc));
        match &fourcc.to_le_bytes() {
            b"DXT1" => bcn(Bc::One),
            b"DXT3" => bcn(Bc::Two),
            b"DXT5" => bcn(Bc::Three),
            b"BC4U" | b"ATI1" => bcn(Bc::Four),
            b"BC5U" | b"ATI2" => bcn(Bc::Five),
            b"BC5S" => return Err(dropped(Kind::Dds, "BC5S-compressed DDS")),
            b"DX10" => {
                let dxgi = le32(data, 128);
                pos = data.len().min(148);
                match dxgi {
                    Some(70 | 71) => bcn(Bc::One),
                    Some(73 | 74) => bcn(Bc::Two),
                    Some(76 | 77) => bcn(Bc::Three),
                    Some(79 | 80) => bcn(Bc::Four),
                    Some(82 | 83) => bcn(Bc::Five),
                    Some(84) => return Err(dropped(Kind::Dds, "BC5S-compressed DDS")),
                    Some(95 | 96) => return Err(dropped(Kind::Dds, "BC6H-compressed DDS")),
                    Some(97..=99) => return Err(dropped(Kind::Dds, "BC7-compressed DDS")),
                    Some(27..=29) => (Mode::Rgba, Tile::Raw { bytes: 4 }),
                    Some(n) => return raise(format!("Unimplemented DXGI format {n}")),
                    None => return Err(Refused::Unidentified), // struct.error
                }
            }
            _ => return raise(format!("Unimplemented pixel format {fourcc}")),
        }
    } else {
        return raise(format!("Unknown pixel format flags {pfflags}"));
    };
    if width == 0 || height == 0 {
        return Err(Refused::Unidentified); // "not identified by this driver"
    }
    Ok(PillowHead { width, height, start: pos.min(data.len()), mode, tile, palette })
}

/// That and `ImageFile.load`, with `_read_pillow`'s memory check between.
pub fn read_pillow(_file: &Path, data: &[u8], budget: Budget) -> Read {
    let raise = |s: String| Err(said(s));
    let PillowHead { width, height, start, mode, tile, palette } = pillow_head(data)?;
    check_need(width, height, mode.per_pixel(), 16, budget, "DDS")?;
    let src = &data[start..];
    let truncated = |left: usize| said(format!("image file is truncated ({left} bytes not processed)"));
    let (channels, pixels) = match tile {
        Tile::Rgb { bitcount, masks } => {
            let bytecount = (bitcount / 8) as usize;
            let n = width * height;
            if bytecount == 0 || src.len() / bytecount < n {
                return raise("not enough image data".into());
            }
            let shift: Vec<u32> = masks.iter().map(|&m| if m == 0 { 0 } else { m.trailing_zeros() }).collect();
            let total: Vec<u32> = masks.iter().zip(&shift).map(|(&m, &s)| m >> s).collect();
            let c = masks.len();
            let mut out = zeroed::<u8>(n * c)?;
            for i in 0..n {
                let v = src[i * bytecount..(i + 1) * bytecount].iter().rev().fold(0u64, |v, &b| v << 8 | b as u64);
                for k in 0..c {
                    out[i * c + k] = if total[k] == 0 {
                        0
                    } else {
                        ((((v & masks[k] as u64) >> shift[k]) as f64 / total[k] as f64) * 255.0) as u8
                    };
                }
            }
            (c, out)
        }
        Tile::Raw { bytes } => {
            let line = width * bytes;
            if src.len() < line * height {
                return Err(truncated(src.len() % line));
            }
            let raw = &src[..line * height];
            if mode == Mode::P {
                let mut out = zeroed::<u8>(width * height * 3)?;
                for (o, &i) in out.chunks_exact_mut(3).zip(raw) {
                    o.copy_from_slice(&palette.get(i as usize).copied().unwrap_or([0; 3]));
                }
                (3, out)
            } else {
                (bytes, raw.to_vec())
            }
        }
        Tile::Bcn(bc) => {
            let need = width.div_ceil(4) * height.div_ceil(4) * bc.size();
            if src.len() < need {
                return Err(truncated(src.len() % bc.size()));
            }
            let c = match bc {
                Bc::Four => 1,
                Bc::Five => 3,
                _ => 4,
            };
            (c, decode_blocks(bc, src, width, height, c, true)?)
        }
    };
    let mut got = Got::new(Array { width, height, channels, values: Values::U8(pixels) });
    got.kind = Some("DDS".into());
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bc1_colours_as_bcdec_and_pillow() {
        // c0 = pure red (0xF800), c1 = black; indices 0, 1, 2, 3 in the first row.
        let b = [0x00, 0xF8, 0x00, 0x00, 0b1110_0100, 0, 0, 0];
        let mut px = [[0u8; 4]; 16];
        bcdec_color(&b, false, &mut px);
        assert_eq!(&px[..4], &[[255, 0, 0, 255], [0, 0, 0, 255], [170, 0, 0, 255], [85, 0, 0, 255]]);
        pillow_color(&b, false, &mut px);
        assert_eq!(&px[..4], &[[255, 0, 0, 255], [0, 0, 0, 255], [170, 0, 0, 255], [85, 0, 0, 255]]);
    }

    #[test]
    fn alpha_steps_truncate() {
        let mut b = [0u8; 8];
        b[1] = 35;
        let bits: u64 = (0..8).map(|k| (k as u64) << (3 * k)).sum();
        b[2..8].copy_from_slice(&bits.to_le_bytes()[..6]);
        assert_eq!(&smooth(&b)[..8], &[0, 35, 7, 14, 21, 28, 0, 255]);
    }
}
