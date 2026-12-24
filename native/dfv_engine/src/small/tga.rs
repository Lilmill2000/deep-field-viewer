//! TGA, as Python reads it first (`_read_codec("tga")` and `_codec_tga`,
//! formats.py:660-668, 772-792): its size check against the header, then
//! imagecodecs' `tga_info` and `tga_decode`, a port of imagecodecs'
//! 3rdparty/tga/tga.c (0BSD; version 2026.11.11): grey (with alpha),
//! colour-mapped (15/16/24/32-bit maps), true colour (15/16/24/32-bit),
//! their RLE forms, any corner of origin. A last channel the header says is
//! no alpha, or that is clear everywhere, is dropped (`_codec_tga`).

use super::{check_room, said, Decoded, Read, Refused, Samples};
use crate::budget::Budget;

const HEADER: usize = 18;

fn u16le(b: &[u8]) -> usize {
    u16::from_le_bytes([b[0], b[1]]) as usize
}

#[derive(Clone, Debug)]
pub(crate) struct Info {
    pub width: usize,
    pub height: usize,
    pub samples: usize,
    pub pixel_size: usize,
    pub pixel_offset: usize,
    colormap_offset: usize,
    cmap_entry_size: usize,
    pub alpha_bits: u8,
    pub topdown: bool,
    righttoleft: bool,
    pub rle: bool,
    colormapped: bool,
    colormap_origin: usize,
    colormap_length: usize,
}

/// tga.c's refusal, as imagecodecs' TgaError words it (the two fields 0
/// when the file is too short for its header).
fn refused(what: &str, src: &[u8]) -> Refused {
    let (t, d) = if src.len() < HEADER { (0, 0) } else { (src[2], src[16]) };
    said(format!("tga_info returned {what} (image_type={t}, pixel_depth={d})"))
}

/// `tga_info`.
pub(crate) fn info(src: &[u8]) -> Result<Info, Refused> {
    if src.len() < HEADER {
        return Err(refused("TGA_DATA_TRUNCATED", src));
    }
    let (id_length, colormap_type, image_type) = (src[0] as usize, src[1], src[2]);
    let (colormap_origin, colormap_length, colormap_depth) = (u16le(&src[3..]), u16le(&src[5..]), src[7]);
    let (width, height, pixel_depth, descriptor) = (u16le(&src[12..]), u16le(&src[14..]), src[16], src[17]);
    if colormap_type > 1 {
        return Err(refused("TGA_UNSUPPORTED_FORMAT", src));
    }
    let rle = match image_type {
        1..=3 => false,
        9..=11 => true,
        _ => return Err(refused("TGA_UNSUPPORTED_FORMAT", src)),
    };
    if width == 0 || height == 0 {
        return Err(refused("TGA_INVALID_HEADER", src));
    }
    let alpha_bits = descriptor & 0xF;
    let colormapped = image_type == 1 || image_type == 9;
    if colormapped && colormap_type != 1 {
        return Err(refused("TGA_INVALID_HEADER", src));
    }
    let cmap_entry_size = if colormap_type == 1 { (colormap_depth as usize + 7) / 8 } else { 0 };
    let colormap_offset = HEADER + id_length;
    let pixel_offset = colormap_offset + colormap_length * cmap_entry_size;
    if pixel_offset > src.len() {
        return Err(refused("TGA_DATA_TRUNCATED", src));
    }
    let (samples, pixel_size) = if image_type == 3 || image_type == 11 {
        match (pixel_depth, alpha_bits) {
            (8, _) => (1, 1),
            (16, 8) => (2, 2),
            _ => return Err(refused("TGA_UNSUPPORTED_FORMAT", src)),
        }
    } else if colormapped {
        if pixel_depth != 8 {
            return Err(refused("TGA_UNSUPPORTED_FORMAT", src));
        }
        match colormap_depth {
            15 | 16 | 24 => (3, 1),
            32 => (4, 1),
            _ => return Err(refused("TGA_UNSUPPORTED_FORMAT", src)),
        }
    } else {
        match pixel_depth {
            15 | 16 => (if pixel_depth == 16 && alpha_bits == 1 { 4 } else { 3 }, 2),
            24 => (3, 3),
            32 => (4, 4),
            _ => return Err(refused("TGA_UNSUPPORTED_FORMAT", src)),
        }
    };
    let npixels = width * height;
    if !rle && pixel_offset + npixels * pixel_size > src.len() {
        return Err(refused("TGA_DATA_TRUNCATED", src));
    }
    Ok(Info {
        width,
        height,
        samples,
        pixel_size,
        pixel_offset,
        colormap_offset,
        cmap_entry_size,
        alpha_bits,
        topdown: descriptor & 0x20 != 0,
        righttoleft: descriptor & 0x10 != 0,
        rle,
        colormapped,
        colormap_origin,
        colormap_length,
    })
}

fn rgb555(dst: &mut [u8], src: &[u8]) {
    let v = u16le(src);
    let (r, g, b) = (((v >> 10) & 0x1F) as u8, ((v >> 5) & 0x1F) as u8, (v & 0x1F) as u8);
    dst[0] = (r << 3) | (r >> 2);
    dst[1] = (g << 3) | (g >> 2);
    dst[2] = (b << 3) | (b >> 2);
}

/// `tga_pixel`: BGR(A) to RGB(A); one or two samples as they are.
fn pixel(dst: &mut [u8], src: &[u8], samples: usize) {
    if samples < 3 {
        dst[0] = src[0];
        if samples == 2 {
            dst[1] = src[1];
        }
    } else {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        if samples == 4 {
            dst[3] = src[3];
        }
    }
}

fn convert(info: &Info, palette: &[u8; 1024], dst: &mut [u8], src: &[u8]) {
    if info.colormapped {
        let at = src[0] as usize * 4;
        dst[..info.samples].copy_from_slice(&palette[at..at + info.samples]);
    } else if info.pixel_size == 2 && info.samples > 2 {
        rgb555(dst, src);
        if info.samples == 4 {
            dst[3] = if src[1] & 0x80 != 0 { 255 } else { 0 };
        }
    } else {
        pixel(dst, src, info.samples);
    }
}

/// Where the n-th pixel in file order goes (`tga_writer_next`).
fn place(info: &Info, n: usize) -> usize {
    let (row, col) = (n / info.width, n % info.width);
    let row = if info.topdown { row } else { info.height - 1 - row };
    let col = if info.righttoleft { info.width - 1 - col } else { col };
    (row * info.width + col) * info.samples
}

/// `tga_decode`.
pub(crate) fn decode(src: &[u8], info: &Info) -> Result<Vec<u8>, Refused> {
    let (samples, pixel_size) = (info.samples, info.pixel_size);
    let npixels = info.width * info.height;
    let truncated = || said(format!("tga_decode returned TGA_DATA_TRUNCATED (image_type={}, pixel_depth={})", src[2], src[16]));
    if info.rle && npixels > (src.len() - info.pixel_offset) / (1 + pixel_size) * 128 {
        return Err(truncated());
    }
    let mut palette = [0u8; 1024];
    if info.colormapped {
        for i in 0..256usize {
            let Some(ci) = i.checked_sub(info.colormap_origin) else { continue };
            if ci >= info.colormap_length {
                continue;
            }
            let entry = &src[info.colormap_offset + ci * info.cmap_entry_size..];
            if info.cmap_entry_size == 2 {
                rgb555(&mut palette[i * 4..], entry);
            } else {
                pixel(&mut palette[i * 4..], entry, info.cmap_entry_size);
            }
        }
    }
    let mut dst = vec![0u8; npixels * samples];
    if !info.rle {
        let s = &src[info.pixel_offset..];
        for n in 0..npixels {
            let at = place(info, n);
            convert(info, &palette, &mut dst[at..at + samples], &s[n * pixel_size..]);
        }
        return Ok(dst);
    }
    let mut i = info.pixel_offset;
    let mut total = 0usize;
    let mut px = [0u8; 4];
    while total < npixels && i < src.len() {
        let hdr = src[i];
        i += 1;
        let count = ((hdr & 0x7F) as usize + 1).min(npixels - total);
        if hdr & 0x80 != 0 {
            if i + pixel_size > src.len() {
                break;
            }
            convert(info, &palette, &mut px, &src[i..]);
            for k in 0..count {
                let at = place(info, total + k);
                dst[at..at + samples].copy_from_slice(&px[..samples]);
            }
            i += pixel_size;
        } else {
            if i + count * pixel_size > src.len() {
                break;
            }
            for k in 0..count {
                let at = place(info, total + k);
                convert(info, &palette, &mut dst[at..at + samples], &src[i..]);
                i += pixel_size;
            }
        }
        total += count;
    }
    if total < npixels {
        return Err(truncated());
    }
    Ok(dst)
}

/// `_read_codec("tga")`'s look at the header before the file is slurped:
/// a TGA has no signature, only a plausible header, so the file can't be
/// much bigger than its pixels.
pub fn size_check(data: &[u8]) -> Result<(), Refused> {
    if data.len() < HEADER {
        return Err(said("the file is too short to be a TGA picture"));
    }
    let (w, h) = (u16le(&data[12..]) as u64, u16le(&data[14..]) as u64);
    if data.len() as u64 > 2 * w * h * (data[16] as u64).div_ceil(8) + (1 << 20) {
        return Err(said("the file is far bigger than a TGA picture of the size its header gives"));
    }
    Ok(())
}

/// `_read_codec("tga")` and `_codec_tga`, after `size_check`.
pub fn read(data: &[u8], budget: Budget) -> Read {
    size_check(data)?;
    let info = info(data)?;
    check_room(info.width, info.height, info.samples, budget, "TGA")?;
    let mut pixels = decode(data, &info)?;
    let mut channels = info.samples;
    if channels == 2 || channels == 4 {
        let clear = pixels.chunks_exact(channels).all(|p| p[channels - 1] == 0);
        if info.alpha_bits == 0 || clear {
            // The header says those bits are unused, or every one is clear: not transparency.
            pixels = pixels.chunks_exact(channels).flat_map(|p| p[..channels - 1].to_vec()).collect();
            channels -= 1;
        }
    }
    Ok(Decoded { width: info.width, height: info.height, channels, samples: Samples::U8(pixels), warning: None })
}
