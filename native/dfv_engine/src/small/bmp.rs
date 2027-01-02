//! BMP, as Python reads it first (`_read_codec("bmp")`, formats.py:772-792):
//! imagecodecs' `bmp_info` (its room check) and `bmp_decode`, a port of
//! imagecodecs' 3rdparty/bmp/bmp.c (0BSD; version 2026.11.11, the one in
//! the app's environment) with `asrgb=None`:
//! - 1, 4 and 8-bit palettes (grey when the palette is the identity ramp),
//!   RLE8 and RLE4, 16 and 32-bit bit fields (alpha when there is a mask
//!   for it), 24-bit; bottom-up and top-down; OS/2 core headers;
//! - an embedded JPEG or PNG (BI_JPEG, BI_PNG): imagecodecs decodes the
//!   bytes from the pixel offset on with its own JPEG and PNG decoders, at
//!   their size (not the header's); here zune-jpeg (within 2 levels of
//!   libjpeg-turbo, design 11) and dfv_core's PNG decoder. A JPEG of a kind
//!   zune-jpeg does not take (12- and 16-bit, lossless, arithmetic-coded,
//!   CMYK or YCCK) is decoded by libjpeg-turbo itself (`jpeg/turbo.rs`,
//!   P5-7, PHASE5_DESIGN 4.8), as imagecodecs decodes it: its samples as
//!   libjpeg gives them, 8 or 16-bit (a 12-bit one's numbers as they are,
//!   which `to_rgb8` then takes as 16-bit: `>> 8`), four channels for CMYK
//!   (taken as RGBA by `to_rgb8`, the P5-6 review notes), and libjpeg's
//!   warnings unsaid. One libjpeg refuses (hierarchical, two components) or
//!   can't decode is Pillow's to try, as is one whose stream they can't
//!   read (imagecodecs' words for those are its libraries' own).
//! - Everything bmp.c refuses gets its words, as Python's `plain` gives
//!   them: "bmp_info returned BMP_INVALID_HEADER (bitcount=8,
//!   compression=0)", the two fields 0 when the refusal comes before the
//!   header is read; then Pillow tries (`pil.rs`).

use super::{check_room, fits_room, said, Decoded, Read, Refused, Samples};
use crate::budget::Budget;
use crate::error::Error;
use crate::{messages, room};

const RGB: u32 = 0;
pub(crate) const RLE8: u32 = 1;
pub(crate) const RLE4: u32 = 2;
const BITFIELDS: u32 = 3;
const JPEG: u32 = 4;
const PNG: u32 = 5;

fn u16le(b: &[u8]) -> u32 {
    u16::from_le_bytes([b[0], b[1]]) as u32
}

fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// bmp.c's `bmp_info_t`, as far as decoding needs it.
#[derive(Clone, Debug)]
pub struct Info {
    pub width: usize,
    pub height: usize,
    pub samples: usize,
    pub(crate) rowstride: usize,
    pub(crate) topdown: bool,
    pub(crate) offbits: u32,
    pub(crate) compression: u32,
    pub(crate) size_image: u32,
    clr_used: u32,
    bitcount: u16,
    masks: [u32; 4],
    shifts: [u32; 4],
    bits: [u32; 4],
    palette: Vec<u8>,
    /// BI_JPEG or BI_PNG: the stream from `offbits` on, read by its own decoder.
    pub(crate) embedded: Option<Embedded>,
}

/// What an embedded stream's header says.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Embedded {
    png: bool,
    /// 16-bit samples (a PNG's, or a JPEG's of more than 8 bits).
    wide: bool,
    /// A JPEG zune-jpeg does not take: libjpeg-turbo decodes it.
    turbo: bool,
}

/// What the first frame header (SOF) of an embedded JPEG says, when it is a
/// kind the engine's JPEG road refuses (`jpeg/whole.rs`'s `check_frame`):
/// not baseline, extended or progressive Huffman, not 8-bit, or not 1 or 3
/// components. libjpeg-turbo itself (`jpeg/turbo.rs`, P5-7), as imagecodecs'
/// does, reads the 12-bit, lossless and CMYK ones (the P5-6 review's
/// fixtures), and has no hierarchical mode.
/// None: baseline or progressive; or the header walk fails, or finds no frame
/// (zune-jpeg's own check follows).
fn jpeg_kind_for_turbo(stream: &[u8]) -> Option<String> {
    let f = crate::jpeg::segments::read_header(stream).ok()?.frame?;
    let process = match f.sof {
        0xC0..=0xC2 => None,
        0xC3 => Some("lossless"),
        0xC9 | 0xCA => Some("arithmetic-coded"),
        0xCB => Some("lossless arithmetic-coded"),
        _ => Some("hierarchical"), // SOF5-7, SOF13-15
    };
    if let Some(process) = process {
        return Some(format!("an embedded {process} JPEG (SOF{})", f.sof - 0xC0));
    }
    if f.precision != 8 {
        return Some(format!("an embedded {}-bit JPEG", f.precision));
    }
    match f.bands {
        1 | 3 => None,
        4 => Some("an embedded JPEG of 4 components (CMYK or YCCK)".into()),
        n => Some(format!("an embedded JPEG of {n} components")),
    }
}

/// `bmp_info` for BI_JPEG and BI_PNG: the embedded stream's header (its
/// size and channels, as imagecodecs' `jpeg8_decode` and `png_decode` give
/// them: grey as one channel, a palette as RGB, or RGBA with transparency).
fn embedded_info(src: &[u8], offbits: u32, compression: u32, bitcount: u16) -> Result<Info, Refused> {
    let stream = &src[offbits as usize..];
    let (width, height, samples, wide) = if compression == PNG {
        let p = dfv_core::api::png_probe(stream).map_err(|_| said("an embedded PNG whose header can't be read"))?;
        let trns = p.has_trns != 0;
        let samples = match p.color_type {
            0 => 1 + trns as usize,
            2 | 3 => 3 + trns as usize,
            4 => 2,
            _ => 4,
        };
        (p.width as usize, p.height as usize, samples, p.bit_depth == 16)
    } else {
        if stream.len() >= 2 && stream[..2] != [0xFF, 0xD8] {
            // libjpeg's JERR_NO_SOI, as imagecodecs' JpegError gives it
            return Err(said(format!("Not a JPEG file: starts with 0x{:02x} 0x{:02x}", stream[0], stream[1])));
        }
        if let Some(what) = jpeg_kind_for_turbo(stream) {
            let (width, height, samples, wide) = turbo_info(stream).ok_or_else(|| said(format!("{what}, which libjpeg-turbo refuses")))?;
            let mut info = embedded_info_of(width, height, samples, offbits, compression, bitcount)?;
            info.embedded = Some(Embedded { png: false, wide, turbo: true });
            return Ok(info);
        }
        let mut dec = zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(stream), crate::jpeg::whole::options());
        dec.decode_headers()
            .map_err(|e| said(format!("an embedded JPEG whose header zune-jpeg refuses ({})", crate::jpeg::whole::zune_words(&e))))?;
        let (w, h) = dec.dimensions().ok_or_else(|| said("an embedded JPEG whose size zune-jpeg does not give"))?;
        let samples = match dec.input_colorspace().map(|c| c.num_components()) {
            Some(1) => 1,
            Some(3) => 3,
            _ => return Err(said("an embedded JPEG of other than 1 or 3 components")),
        };
        (w, h, samples, false)
    };
    let mut info = embedded_info_of(width, height, samples, offbits, compression, bitcount)?;
    info.embedded = Some(Embedded { png: compression == PNG, wide, turbo: false });
    Ok(info)
}

/// The `Info` of an embedded stream of this size and channels.
fn embedded_info_of(width: usize, height: usize, samples: usize, offbits: u32, compression: u32, bitcount: u16) -> Result<Info, Refused> {
    if width == 0 || height == 0 {
        return Err(said("an embedded stream of no pixels"));
    }
    Ok(Info {
        width,
        height,
        samples,
        rowstride: 0,
        topdown: false,
        offbits,
        compression,
        size_image: 0,
        clr_used: 0,
        bitcount,
        masks: [0; 4],
        shifts: [0; 4],
        bits: [0; 4],
        palette: Vec::new(),
        embedded: None,
    })
}

/// libjpeg's header of an embedded JPEG zune-jpeg does not take: its size,
/// channels (grey 1, colour 3, CMYK or YCCK 4) and whether its samples are
/// wider than 8 bits. None when libjpeg-turbo refuses it or has no output
/// for its colour space (two components).
fn turbo_info(stream: &[u8]) -> Option<(usize, usize, usize, bool)> {
    use crate::jpeg::turbo::Turbo;
    let f = Turbo::new().ok()?.header(stream).ok()?;
    let layout = turbo_layout(f.colorspace)?;
    Some((f.width as usize, f.height as usize, layout.channels(), f.precision > 8))
}

/// TurboJPEG's colour space as the layout libjpeg decodes it to.
pub(crate) fn turbo_layout(colorspace: i32) -> Option<crate::jpeg::turbo::Layout> {
    use crate::jpeg::turbo::Layout;
    use turbojpeg_sys as tj;
    match colorspace {
        c if c == tj::TJCS_TJCS_GRAY as i32 => Some(Layout::Grey),
        c if c == tj::TJCS_TJCS_RGB as i32 || c == tj::TJCS_TJCS_YCbCr as i32 => Some(Layout::Rgb),
        c if c == tj::TJCS_TJCS_CMYK as i32 || c == tj::TJCS_TJCS_YCCK as i32 => Some(Layout::Cmyk),
        _ => None,
    }
}

/// An embedded JPEG decoded by libjpeg-turbo, as imagecodecs' `jpeg_decode`
/// gives it: libjpeg's samples, 8 or 16-bit, in as many channels as the
/// header said; libjpeg's warnings unsaid.
fn turbo_decode(stream: &[u8], info: &Info) -> Read {
    use crate::jpeg::turbo::Turbo;
    let bad = |_| said("an embedded JPEG that libjpeg-turbo does not decode");
    let mut t = Turbo::new().map_err(bad)?;
    let f = t.header(stream).map_err(bad)?;
    let layout = turbo_layout(f.colorspace).ok_or_else(|| said("an embedded JPEG of a colour space libjpeg has no name for"))?;
    let (w, h, c) = (info.width, info.height, layout.channels());
    if (f.width as usize, f.height as usize, c) != (w, h, info.samples) {
        return Err(said("an embedded JPEG whose header changed"));
    }
    let samples = if f.precision <= 8 {
        let mut px = room::filled::<u8>(w * h * c)?;
        t.decode8(stream, &mut px, w * c, layout).map_err(bad)?;
        Samples::U8(px)
    } else if f.precision <= 12 {
        let mut px = room::filled::<i16>(w * h * c)?;
        t.decode12(stream, &mut px, w * c, layout).map_err(bad)?;
        Samples::U16(px.into_iter().map(|v| v.max(0) as u16).collect())
    } else {
        let mut px = room::filled::<u16>(w * h * c)?;
        t.decode16(stream, &mut px, w * c, layout).map_err(bad)?;
        Samples::U16(px)
    };
    Ok(Decoded { width: w, height: h, channels: c, samples, warning: None })
}

/// The embedded stream decoded: dfv_core's PNG decoder (transparency laid
/// on PAGE as `to_rgb8` lays it) or zune-jpeg, to 8-bit RGB, then as many
/// channels as the header said (grey as one; 16-bit samples as 16-bit
/// numbers whose top byte is the 8-bit value, which `to_rgb8` takes).
fn embedded_decode(src: &[u8], info: &Info, e: Embedded) -> Read {
    let stream = &src[info.offbits as usize..];
    if e.turbo {
        return turbo_decode(stream, info);
    }
    let (w, h) = (info.width, info.height);
    let mut rgb = room::filled::<u8>(w * h * 3)?;
    if e.png {
        let never = std::sync::atomic::AtomicI32::new(0);
        let done = dfv_core::api::png_decode(stream, &mut rgb, w * 3, w as u32, h as u32, crate::PAGE, 1, 64, &never, &mut |_, _| false);
        if !matches!(done, Ok(dfv_core::api::PngDone::Clean)) {
            return Err(said("an embedded PNG that does not decode cleanly"));
        }
    } else {
        let mut dec = zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(stream), crate::jpeg::whole::options());
        let px = dec.decode().map_err(|_| said("an embedded JPEG that does not decode"))?;
        if px.len() != rgb.len() {
            return Err(said("an embedded JPEG that does not decode"));
        }
        rgb = px;
    }
    // Transparency is laid on the page already: what is left is grey or colour.
    let channels = if info.samples <= 2 { 1 } else { 3 };
    let pixels: Vec<u8> = if channels == 1 { room::collected(w * h, rgb.chunks_exact(3).map(|p| p[0]))? } else { rgb };
    let samples = if e.wide { Samples::U16(room::collected(pixels.len(), pixels.iter().map(|&v| (v as u16) << 8))?) } else { Samples::U8(pixels) };
    Ok(Decoded { width: w, height: h, channels, samples, warning: None })
}

fn mask_shift(mask: u32) -> (u32, u32) {
    if mask == 0 {
        return (0, 0);
    }
    (mask.trailing_zeros(), mask.count_ones())
}

/// `bmp_scale(v, bits)`: a bit field's value on 0..255.
fn scale(v: u32, bits: u32) -> u8 {
    if bits == 0 || bits == 8 {
        return v as u8;
    }
    let s = v as u64 * 255 / ((1u64 << bits) - 1);
    s.min(255) as u8
}

/// bmp.c's refusal, as imagecodecs' BmpError words it.
fn refused(what: &str, bitcount: u16, compression: u32) -> Refused {
    said(format!("bmp_info returned {what} (bitcount={bitcount}, compression={compression})"))
}

/// `bmp_info(src, srcsize, asrgb=-1, &info)`.
pub fn info(src: &[u8]) -> Result<Info, Refused> {
    info_of(src, false)
}

/// `info`; `to_the_end`: a picture packed run by run that doesn't say how long it is
/// goes on to the file's end, as Pillow has it. (`bmp_info` refuses it.)
pub(crate) fn info_of(src: &[u8], to_the_end: bool) -> Result<Info, Refused> {
    let size = src.len() as u64;
    if size > u32::MAX as u64 {
        return Err(refused("BMP_IMAGE_TOO_LARGE", 0, 0));
    }
    if src.len() < 26 {
        return Err(refused("BMP_DATA_TRUNCATED", 0, 0));
    }
    if &src[..2] != b"BM" {
        return Err(refused("BMP_INVALID_HEADER", 0, 0));
    }
    let filesize = u32le(&src[2..]);
    let offbits = u32le(&src[10..]);
    if filesize as u64 > size {
        return Err(refused("BMP_DATA_TRUNCATED", 0, 0));
    }
    if offbits as u64 >= size {
        return Err(refused("BMP_INVALID_HEADER", 0, 0));
    }
    let hs = u32le(&src[14..]);
    if (hs != 12 && hs < 16) || hs > 124 || hs as u64 + 14 > size {
        return Err(refused("BMP_INVALID_HEADER", 0, 0));
    }
    let hdr = &src[14..];
    let hdr32 = |off: u32| if off + 4 <= hs { u32le(&hdr[off as usize..]) } else { 0 };
    let mut palsize = 4u64;
    let (width, height, bitcount, compression, size_image, clr_used);
    if hs == 12 {
        width = u16le(&hdr[4..]) as i32;
        height = u16le(&hdr[6..]) as i32;
        bitcount = u16le(&hdr[10..]) as u16;
        compression = 0;
        size_image = 0;
        clr_used = 0;
        palsize = 3;
    } else {
        width = u32le(&hdr[4..]) as i32;
        height = u32le(&hdr[8..]) as i32;
        bitcount = u16le(&hdr[14..]) as u16;
        compression = hdr32(16);
        size_image = hdr32(20);
        clr_used = hdr32(32);
    }
    let offset = 14 + hs as u64;
    let topdown = height < 0;
    let height64 = (height as i64).unsigned_abs();
    if compression == JPEG || compression == PNG {
        return embedded_info(src, offbits, compression, bitcount);
    }
    if width <= 0 || height == 0 {
        return Err(refused("BMP_INVALID_HEADER", bitcount, compression));
    }
    if compression == BITFIELDS {
        if bitcount != 16 && bitcount != 32 {
            return Err(refused("BMP_INVALID_HEADER", bitcount, compression));
        }
    } else if compression > RLE4 {
        return Err(refused("BMP_UNSUPPORTED_FORMAT", bitcount, compression));
    }
    if (compression == RLE8 && bitcount != 8) || (compression == RLE4 && bitcount != 4) {
        return Err(refused("BMP_INVALID_HEADER", bitcount, compression));
    }
    if !matches!(bitcount, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(refused("BMP_UNSUPPORTED_FORMAT", bitcount, compression));
    }
    let mut clr_used = clr_used;
    if clr_used == 0 && bitcount < 16 {
        clr_used = 1 << bitcount;
    }
    if clr_used > 256 {
        return Err(refused("BMP_UNSUPPORTED_FORMAT", bitcount, compression));
    }
    if clr_used as u64 * palsize + offset > offbits as u64 {
        return Err(refused("BMP_INVALID_HEADER", bitcount, compression));
    }
    let rowstride = (width as u64 * bitcount as u64).div_ceil(32) * 4;
    if rowstride > u32::MAX as u64 {
        return Err(refused("BMP_IMAGE_TOO_LARGE", bitcount, compression));
    }
    let mut size_image = size_image;
    if size_image == 0 {
        let packed = compression != RGB && compression != BITFIELDS;
        if packed && !to_the_end {
            return Err(refused("BMP_INVALID_HEADER", bitcount, compression));
        }
        let s = if packed { size - offbits as u64 } else { height64 * rowstride };
        if s > u32::MAX as u64 {
            return Err(refused("BMP_IMAGE_TOO_LARGE", bitcount, compression));
        }
        size_image = s as u32;
    }
    if size_image as u64 + offbits as u64 > size {
        return Err(refused("BMP_DATA_TRUNCATED", bitcount, compression));
    }
    if compression != RLE8 && compression != RLE4 && height64 * rowstride + offbits as u64 > size {
        return Err(refused("BMP_DATA_TRUNCATED", bitcount, compression));
    }
    let mut info = Info {
        width: width as usize,
        height: height64 as usize,
        samples: 3,
        rowstride: rowstride as usize,
        topdown,
        offbits,
        compression,
        size_image,
        clr_used,
        bitcount,
        masks: [0; 4],
        shifts: [0; 4],
        bits: [0; 4],
        palette: vec![0u8; 768],
        embedded: None,
    };
    if bitcount <= 8 {
        for i in 0..clr_used as usize {
            let pal = &src[offset as usize + i * palsize as usize..];
            info.palette[i * 3] = pal[2];
            info.palette[i * 3 + 1] = pal[1];
            info.palette[i * 3 + 2] = pal[0];
        }
        // asrgb None: grey when every entry is (i, i, i)
        let identity = (0..clr_used as usize).all(|i| info.palette[i * 3..i * 3 + 3] == [i as u8; 3] && i < 256);
        info.samples = if identity { 1 } else { 3 };
    } else if bitcount == 16 || bitcount == 32 {
        if compression == BITFIELDS {
            if hs >= 52 {
                info.masks = [hdr32(40), hdr32(44), hdr32(48), hdr32(52)];
            } else if offset + 12 <= offbits as u64 {
                let o = offset as usize;
                info.masks[0] = u32le(&src[o..]);
                info.masks[1] = u32le(&src[o + 4..]);
                info.masks[2] = u32le(&src[o + 8..]);
                if bitcount == 32 && offset + 16 <= offbits as u64 {
                    info.masks[3] = u32le(&src[o + 12..]);
                }
            }
        } else if bitcount == 16 {
            info.masks = [0x7C00, 0x03E0, 0x001F, 0];
        } else {
            info.masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0];
        }
        for k in 0..4 {
            (info.shifts[k], info.bits[k]) = mask_shift(info.masks[k]);
        }
        info.samples = if info.masks[3] != 0 { 4 } else { 3 };
    }
    if (height64 as u128) * (width as u128) * (info.samples as u128) > isize::MAX as u128 {
        return Err(refused("BMP_IMAGE_TOO_LARGE", bitcount, compression));
    }
    Ok(info)
}

fn rle_put(info: &Info, dst: &mut [u8], x: usize, y: usize, index: u8) {
    let row = if info.topdown { y } else { info.height - 1 - y };
    let pos = row * info.width + x;
    if info.samples == 3 {
        let i = index as usize * 3;
        dst[pos * 3..pos * 3 + 3].copy_from_slice(&info.palette[i..i + 3]);
    } else {
        dst[pos] = index;
    }
}

/// `bmp_decode_rle`.
fn decode_rle(src: &[u8], info: &Info, dst: &mut [u8]) {
    let (width, height) = (info.width, info.height);
    let rle4 = info.compression == RLE4;
    let mut s = info.offbits as usize;
    let limit = (s as u64 + info.size_image as u64).min(src.len() as u64) as usize;
    let (mut x, mut y) = (0usize, 0usize);
    while s + 1 < limit {
        let (count, code) = (src[s], src[s + 1]);
        s += 2;
        if count > 0 {
            for k in 0..count as usize {
                if x >= width || y >= height {
                    break;
                }
                let value = if rle4 { if k & 1 == 1 { code & 0xF } else { code >> 4 } } else { code };
                rle_put(info, dst, x, y, value);
                x += 1;
            }
        } else if code == 0 {
            x = 0;
            y += 1;
        } else if code == 1 {
            break;
        } else if code == 2 {
            if s + 1 >= limit {
                break;
            }
            x += src[s] as usize;
            y += src[s + 1] as usize;
            s += 2;
        } else {
            let nbytes = if rle4 { (code as usize + 1) / 2 } else { code as usize };
            for k in 0..code as usize {
                let pos = s + if rle4 { k / 2 } else { k };
                if pos >= limit {
                    break;
                }
                let value = if rle4 { if k & 1 == 1 { src[pos] & 0xF } else { src[pos] >> 4 } } else { src[pos] };
                if x < width && y < height {
                    rle_put(info, dst, x, y, value);
                    x += 1;
                }
            }
            s += nbytes + (nbytes & 1);
        }
    }
}

/// `bmp_decode`: the pixels, or bmp.c's refusal (a palette index past the
/// palette: Python's IndexError).
pub fn decode(src: &[u8], info: &Info) -> Result<Vec<u8>, Refused> {
    let (width, height, samples) = (info.width, info.height, info.samples);
    let mut dst = room::filled::<u8>(height * width * samples)?;
    if info.compression == RLE8 || info.compression == RLE4 {
        decode_rle(src, info, &mut dst);
        return Ok(dst);
    }
    if height as u64 * info.rowstride as u64 + info.offbits as u64 > src.len() as u64 {
        return Err(said(format!("bmp_decode returned BMP_DATA_TRUNCATED (bitcount={}, compression={})", info.bitcount, info.compression)));
    }
    for i in 0..height {
        let srow = &src[info.offbits as usize + i * info.rowstride..];
        let r = if info.topdown { i } else { height - 1 - i };
        let drow = &mut dst[r * width * samples..(r + 1) * width * samples];
        match info.bitcount {
            1 | 4 | 8 => {
                for j in 0..width {
                    let index = match info.bitcount {
                        8 => {
                            let index = srow[j] as u32;
                            if samples == 1 {
                                drow[j] = index as u8;
                                continue;
                            }
                            index
                        }
                        4 => (if j & 1 == 1 { srow[j >> 1] & 0xF } else { srow[j >> 1] >> 4 }) as u32,
                        _ => ((srow[j >> 3] >> (7 - (j & 7))) & 1) as u32,
                    };
                    if index >= info.clr_used {
                        return Err(said(format!("palette index >= {}", info.clr_used)));
                    }
                    let p = index as usize * 3;
                    if samples == 3 {
                        drow[j * 3..j * 3 + 3].copy_from_slice(&info.palette[p..p + 3]);
                    } else {
                        drow[j] = info.palette[p];
                    }
                }
            }
            24 => {
                for j in 0..width {
                    drow[j * 3] = srow[j * 3 + 2];
                    drow[j * 3 + 1] = srow[j * 3 + 1];
                    drow[j * 3 + 2] = srow[j * 3];
                }
            }
            _ => {
                for j in 0..width {
                    let pixel = if info.bitcount == 16 { u16le(&srow[j * 2..]) } else { u32le(&srow[j * 4..]) };
                    let d = &mut drow[j * samples..(j + 1) * samples];
                    for k in 0..samples {
                        d[k] = scale((pixel & info.masks[k]) >> info.shifts[k], info.bits[k]);
                    }
                }
            }
        }
    }
    Ok(dst)
}

/// `_read_codec("bmp")`.
pub fn read(data: &[u8], budget: Budget) -> Read {
    let info = checked(data, budget)?;
    decoded(data, &info, budget)
}

/// Whether one packed run by run is said to have gigapixels that its bytes can't make: `big`
/// asks the same of one that doesn't fit into the memory. (Where there is room, a file of
/// 1 KB took 24 GB and a minute.)
fn claims_too_much(len: usize, info: &Info) -> bool {
    let (packed, pixels) = (len.saturating_sub(info.offbits as usize), info.width as u128 * info.height as u128);
    // (255 pixels in two bytes, and rows without a colour take one code each: but a picture
    // of which all the bytes don't make one row has no such rows either.)
    let (short, no_row) = (packed / 2 < info.height, info.width as u128 * 2 > len as u128 * 255);
    matches!(info.compression, RLE8 | RLE4) && pixels > 1 << 30 && (short || no_row) && pixels * 2 > len as u128 * 255
}

/// `bmp_info` and imagecodecs' room check: what every BMP goes through
/// before its pixels are read.
pub fn checked(data: &[u8], budget: Budget) -> Result<Info, Refused> {
    let info = info(data)?;
    let native = info.samples * if info.embedded.is_some_and(|e| e.wide) { 2 } else { 1 };
    if !bands_read(&info) {
        check_room(info.width, info.height, native, budget, "BMP")?;
    } else if !crate::how::asked().held {
        fits_room(info.width, info.height, native, budget, "BMP")?;
    }
    if claims_too_much(data.len(), &info) {
        return Err(Error::damaged(messages::png_size_claim(info.width as u64, info.height as u64)).into());
    }
    Ok(info)
}

/// `bmp_decode` after `checked`: the pixels as the reader hands them back.
pub fn decoded(data: &[u8], info: &Info, _budget: Budget) -> Read {
    if let Some(e) = info.embedded {
        return embedded_decode(data, info, e);
    }
    let pixels = decode(data, info)?;
    Ok(Decoded { width: info.width, height: info.height, channels: info.samples, samples: Samples::U8(pixels), warning: None })
}

// -- Bands from the mapping (PHASE4_DESIGN 6.3, P4-9) --------------------------------
//
// An uncompressed 24 or 32-bit BMP is its rows as stored: each band of the
// picture is read straight from the file's mapping into the frame, on the
// load's workers, with no copy of the whole picture in between (before:
// `decode` into a samples Vec, `to_rgb8` into another, then the frame). The
// pixels are those `decode` and `to_rgb8` give: blue, green, red swapped to
// red, green, blue; for 32 bits with an alpha mask, the alpha laid on PAGE
// as `to_rgb8` lays it. Every other BMP keeps `decode`.

/// Whether `info` is read as bands: BI_RGB at 24 or 32 bits, or BI_BITFIELDS
/// at 32 bits with the standard masks (red 0xFF0000, green 0xFF00, blue
/// 0xFF, alpha 0xFF000000 or none). Bit fields of 8 bits scale to
/// themselves (`scale(v, 8) == v`), so these are byte copies.
pub fn bands_read(info: &Info) -> bool {
    if info.embedded.is_some() {
        return false;
    }
    match (info.compression, info.bitcount) {
        (RGB, 24) => true,
        (RGB, 32) => info.samples == 3,
        (BITFIELDS, 32) => {
            info.masks[..3] == [0x00FF_0000, 0x0000_FF00, 0x0000_00FF] && matches!(info.masks[3], 0 | 0xFF00_0000)
        }
        _ => false,
    }
}

/// Picture rows `y0..y1` (as shown, top first) into `rows`, `stride` bytes
/// apart, 8-bit RGB: from the file's bytes `src`, for a BMP `bands_read`
/// accepts. `info` has refused a file shorter than its rows, so they are
/// all in `src`.
pub fn fill_rows(src: &[u8], info: &Info, rows: &mut [u8], stride: usize, y0: usize, y1: usize) {
    let w = info.width;
    let page = crate::PAGE;
    for y in y0..y1 {
        let stored = if info.topdown { y } else { info.height - 1 - y };
        let start = info.offbits as usize + stored * info.rowstride;
        let out = &mut rows[(y - y0) * stride..(y - y0) * stride + w * 3];
        if info.bitcount == 24 {
            let srow = &src[start..start + w * 3];
            for (o, s) in out.chunks_exact_mut(3).zip(srow.chunks_exact(3)) {
                o[0] = s[2];
                o[1] = s[1];
                o[2] = s[0];
            }
        } else if info.samples == 3 {
            let srow = &src[start..start + w * 4];
            for (o, s) in out.chunks_exact_mut(3).zip(srow.chunks_exact(4)) {
                o[0] = s[2];
                o[1] = s[1];
                o[2] = s[0];
            }
        } else {
            let srow = &src[start..start + w * 4];
            for (o, s) in out.chunks_exact_mut(3).zip(srow.chunks_exact(4)) {
                // `to_rgb8`: (ink * a + page * (255 - a) + 127) // 255
                let a = s[3] as u32;
                for (k, ink) in [s[2], s[1], s[0]].into_iter().enumerate() {
                    o[k] = ((ink as u32 * a + page[k] as u32 * (255 - a) + 127) / 255) as u8;
                }
            }
        }
    }
}

/// The bytes of the file that picture rows `y0..y1` (as shown) are stored
/// in, as `(start, len)`: let go of once read.
pub fn stored_span(info: &Info, y0: usize, y1: usize) -> (usize, usize) {
    let (a, b) = if info.topdown { (y0, y1) } else { (info.height - y1, info.height - y0) };
    (info.offbits as usize + a * info.rowstride, (b - a) * info.rowstride)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_fields_scale_as_bmp_c() {
        assert_eq!(scale(31, 5), 255);
        assert_eq!(scale(16, 5), 131);
        assert_eq!(scale(63, 6), 255);
        assert_eq!(scale(200, 8), 200);
        assert_eq!(scale(1023, 10), 255);
        assert_eq!(scale(0, 0), 0);
        assert_eq!(mask_shift(0x7C00), (10, 5));
        assert_eq!(mask_shift(0xFF00_0000), (24, 8));
    }

    /// A BMP: BITMAPINFOHEADER, or a V4 header with `masks` (BI_BITFIELDS).
    fn bmp_file(w: i32, h: i32, bits: u16, masks: Option<[u32; 4]>) -> Vec<u8> {
        let hs: u32 = if masks.is_some() { 108 } else { 40 };
        let rowstride = (w as usize * bits as usize).div_ceil(32) * 4;
        let off = 14 + hs;
        let size = off as usize + rowstride * h.unsigned_abs() as usize;
        let mut f = Vec::with_capacity(size);
        f.extend(b"BM");
        f.extend((size as u32).to_le_bytes());
        f.extend([0; 4]);
        f.extend(off.to_le_bytes());
        f.extend(hs.to_le_bytes());
        f.extend(w.to_le_bytes());
        f.extend(h.to_le_bytes());
        f.extend(1u16.to_le_bytes());
        f.extend(bits.to_le_bytes());
        f.extend((if masks.is_some() { BITFIELDS } else { RGB }).to_le_bytes());
        f.extend([0; 20]); // size_image 0, resolutions, colours used and important
        if let Some(m) = masks {
            for v in m {
                f.extend(v.to_le_bytes());
            }
            f.extend([0; 108 - 56]);
        }
        // Every byte of the rows (padding too) differs.
        f.extend((0..size - off as usize).map(|i| (i * 131 % 251) as u8));
        f
    }

    /// However much memory there is.
    #[test]
    fn a_packed_one_that_says_it_has_gigapixels() {
        use crate::error::ErrorKind;
        let packed = |height: u32, len: usize| {
            let mut f = bmp_file(61, 1, 24, None);
            f.resize(len, 0);
            f[22..26].copy_from_slice(&height.to_le_bytes());
            (f[28], f[30]) = (8, RLE8 as u8);
            f[34..38].copy_from_slice(&(len as u32 - 1100).to_le_bytes());
            f[10..14].copy_from_slice(&1100u32.to_le_bytes());
            f
        };
        let much = Budget { ram: 1 << 40, workers: 1 };
        let e = checked(&packed(1 << 27, 2000), much).err();
        assert!(matches!(&e, Some(Refused::Error(e)) if e.kind == ErrorKind::Damaged && e.reason == messages::png_size_claim(61, 1 << 27)), "{e:?}");
        // One that may be: each row without a colour. And one that would be small.
        assert!(checked(&packed(18_000_000, 36_001_100), much).is_ok());
        assert!(checked(&packed(1 << 20, 2000), much).is_ok());
        let mut wide = packed(40, 2000);
        wide[18..22].copy_from_slice(&(1u32 << 27).to_le_bytes());
        assert!(matches!(checked(&wide, much), Err(Refused::Error(e)) if e.kind == ErrorKind::Damaged));
    }

    #[test]
    fn bands_equal_the_port() {
        let ram = Budget { ram: 1 << 30, workers: 1 };
        let alpha = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
        let no_alpha = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0];
        let mut cases = Vec::new();
        for (w, h) in [(1, 1), (5, 3), (61, 45), (13, 300), (64, 129)] {
            for sign in [1, -1] {
                cases.push((w, h * sign, 24, None));
                cases.push((w, h * sign, 32, None));
                cases.push((w, h * sign, 32, Some(alpha)));
                cases.push((w, h * sign, 32, Some(no_alpha)));
            }
        }
        for (w, h, bits, masks) in cases {
            let what = format!("{w}x{h} {bits}-bit masks {masks:x?}");
            let data = bmp_file(w, h, bits, masks);
            let info = checked(&data, ram).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert!(bands_read(&info), "{what}: not read as bands");
            let (want, bits8) = super::super::to_rgb8(&decoded(&data, &info, ram).unwrap()).unwrap();
            assert_eq!(bits8, 8);
            // In bands of 7 rows, at a stride wider than the row.
            let (wu, hu) = (info.width, info.height);
            let stride = wu * 3 + 5;
            let mut got = vec![0u8; stride * hu];
            for y0 in (0..hu).step_by(7) {
                let y1 = (y0 + 7).min(hu);
                fill_rows(&data, &info, &mut got[y0 * stride..], stride, y0, y1);
            }
            for y in 0..hu {
                assert_eq!(&got[y * stride..y * stride + wu * 3], &want[y * wu * 3..(y + 1) * wu * 3], "{what}: row {y}");
            }
            let (start, len) = stored_span(&info, 0, hu);
            assert_eq!((start, len), (info.offbits as usize, info.rowstride * hu), "{what}");
        }
        // Not as bands: other bit depths and masks keep the port.
        for (bits, masks) in [(16, None), (8, None), (32, Some([0xFF00_0000, 0x00FF_0000, 0x0000_FF00, 0])), (32, Some([0x3FF0_0000, 0x000F_FC00, 0x0000_03FF, 0]))] {
            let data = bmp_file(9, 4, bits, masks);
            if let Ok(info) = info(&data) {
                assert!(!bands_read(&info), "{bits}-bit {masks:x?} read as bands");
            }
        }
    }

    /// The start of a JPEG with one frame header (`sof`, `precision`,
    /// `components`) and a scan, as the header walk reads it.
    fn jpeg_head(sof: u8, precision: u8, components: u8) -> Vec<u8> {
        let mut j = vec![0xFF, 0xD8, 0xFF, sof];
        j.extend((8 + 3 * components as u16).to_be_bytes());
        j.push(precision);
        j.extend([0, 16, 0, 16, components]);
        for c in 0..components {
            j.extend([c + 1, 0x11, 0]);
        }
        j.extend([0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0x3F, 0]);
        j.extend([0; 16]);
        j
    }

    #[test]
    fn embedded_jpeg_kinds_zune_does_not_take_are_named() {
        // P5-6 review: a sound 12-bit or lossless stream is not "a header
        // that can't be read"; each kind the engine's JPEG road refuses is
        // named by its frame header, before zune-jpeg is asked.
        for (sof, precision, components, want) in [
            (0xC0, 8, 3, None),
            (0xC1, 8, 1, None),
            (0xC2, 8, 3, None),
            (0xC3, 8, 3, Some("an embedded lossless JPEG (SOF3)")),
            (0xC3, 12, 1, Some("an embedded lossless JPEG (SOF3)")),
            (0xC1, 12, 3, Some("an embedded 12-bit JPEG")),
            (0xC0, 8, 4, Some("an embedded JPEG of 4 components (CMYK or YCCK)")),
            (0xC0, 8, 2, Some("an embedded JPEG of 2 components")),
            (0xC9, 8, 3, Some("an embedded arithmetic-coded JPEG (SOF9)")),
            (0xCA, 8, 3, Some("an embedded arithmetic-coded JPEG (SOF10)")),
            (0xCB, 8, 3, Some("an embedded lossless arithmetic-coded JPEG (SOF11)")),
            (0xC5, 8, 3, Some("an embedded hierarchical JPEG (SOF5)")),
            (0xCF, 8, 3, Some("an embedded hierarchical JPEG (SOF15)")),
        ] {
            let jpeg = jpeg_head(sof, precision, components);
            assert_eq!(jpeg_kind_for_turbo(&jpeg).as_deref(), want, "SOF {sof:02X}, {precision}-bit, {components} components");
        }
        // Through bmp_info, in a BMP (BI_JPEG): libjpeg-turbo reads the
        // header of the kinds it decodes (P5-7); one it refuses is refused
        // with its name.
        let jpeg = jpeg_head(0xC5, 8, 3);
        let mut f = b"BM".to_vec();
        f.extend((54 + jpeg.len() as u32).to_le_bytes());
        f.extend([0; 4]);
        f.extend(54u32.to_le_bytes());
        f.extend(40u32.to_le_bytes());
        f.extend(16i32.to_le_bytes());
        f.extend(16i32.to_le_bytes());
        f.extend(1u16.to_le_bytes());
        f.extend(0u16.to_le_bytes());
        f.extend(JPEG.to_le_bytes());
        f.extend((jpeg.len() as u32).to_le_bytes());
        f.extend([0; 16]);
        f.extend(&jpeg);
        match info(&f) {
            Err(Refused::Said(why)) => assert_eq!(why, "an embedded hierarchical JPEG (SOF5), which libjpeg-turbo refuses"),
            other => panic!("{other:?}"),
        }
        let at = f.len() - jpeg.len();
        f.truncate(at);
        f.extend(jpeg_head(0xC1, 12, 3));
        match info(&f) {
            Ok(i) => assert_eq!((i.width, i.height, i.samples, i.embedded.map(|e| (e.wide, e.turbo))), (16, 16, 3, Some((true, true)))),
            other => panic!("{other:?}"),
        }
    }
}
