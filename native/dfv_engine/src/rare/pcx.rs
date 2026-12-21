//! PCX: `formats._read_pcx` (formats.py:1203-1215). Pillow's reader first
//! (`small::pil`'s port of PcxImagePlugin and PcxDecode.c); when it raises,
//! imagecodecs' (`_codec_pcx`, formats.py:725-735), ported here and checked
//! against the .venv's imagecodecs on random files of every layout it
//! reads, cut short and overrunning included (2026-12-21): it fills what a
//! file lacks with black, so its picture comes with the incomplete warning
//! when Pillow said the file was cut short.

use std::path::Path;

use super::{check_room, slurp_room, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::error::Error;
use crate::messages;
use crate::small::{pil, said, Refused, Samples};

/// `_read_pcx`: Pillow, then imagecodecs. The second's failures are this
/// reader's (Python's label for it is "Pillow").
pub fn read(file: &Path, data: &[u8], budget: Budget) -> Read {
    let words = match pil::read(file, data, budget) {
        Ok((d, format)) => {
            let values = match d.samples {
                Samples::U8(v) => Values::U8(v),
                Samples::U16(v) => Values::U16(v),
            };
            let mut got = Got::new(Array { width: d.width, height: d.height, channels: d.channels, values });
            got.kind = Some(format.into());
            return Ok(got);
        }
        Err(Refused::Error(e)) if matches!(e.kind, crate::ErrorKind::TooBig | crate::ErrorKind::Memory) => return Err(Refused::Error(e)),
        Err(Refused::Said(w)) | Err(Refused::Later(w)) => w,
        Err(Refused::Unidentified) => pil::cannot_identify(file),
        Err(Refused::Error(e)) => e.reason,
    };
    let cut = words.contains("truncated");
    let mut got = read_codec(data, budget)?;
    got.via = Some("imagecodecs");
    got.warning = cut.then(|| messages::INCOMPLETE.to_string());
    Ok(got)
}

/// imagecodecs' words for a header it refuses.
fn info_error(what: &str, bits: u8, planes: u8) -> Refused {
    said(format!("pcx_info returned {what} (index=0, bits_per_pixel={bits}, nplanes={planes})"))
}

/// `_read_codec("pcx")`: `pcx_info`'s checks, `_codec_header`'s room check,
/// `_codec_pcx`'s size check and `pcx_decode(data, index=0)`.
fn read_codec(data: &[u8], budget: Budget) -> Read {
    slurp_room(data, budget, "PCX")?;
    if data.len() < 128 {
        return Err(info_error("PCX_DATA_TRUNCATED", 0, 0));
    }
    if data[0] != 10 {
        return Err(info_error("PCX_INVALID_HEADER", 0, 0));
    }
    let le = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]) as usize;
    let (bits, planes, per_line) = (data[3], data[65], le(66));
    let (left, top, right, bottom) = (le(4), le(6), le(8), le(10));
    if !matches!((bits, planes), (1, 1..=4) | (2, 1) | (4, 1) | (8, 1) | (8, 3) | (8, 4)) {
        return Err(info_error("PCX_UNSUPPORTED_FORMAT", bits, planes));
    }
    if right < left || bottom < top || per_line == 0 {
        return Err(info_error("PCX_INVALID_HEADER", bits, planes));
    }
    let height = bottom - top + 1;
    let width = (right - left + 1).min(per_line * 8 / bits as usize);
    let palette256 = bits == 8 && planes == 1 && data.len() >= 769 + 128 && data[data.len() - 769] == 12;
    let channels = match (bits, planes) {
        (1, 1) => 1,
        (8, 1) => if palette256 { 3 } else { 1 },
        (8, 4) => 4,
        _ => 3,
    };
    check_room(width, height, channels, budget, "PCX")?;
    // "PCX packs runs of up to 63 equal bytes into two, and no tighter"
    let least = 128u128 + (height as u128 * planes as u128 * per_line as u128).div_ceil(63) * 2;
    if (data.len() as u128) < least {
        let t = |n: u128| crate::text::thousands(n as i128);
        return Err(Refused::Error(Error::damaged(format!(
            "This PCX file is incomplete: it is far too small to hold the {} x {} px picture its header describes, so it was cut short while being saved, copied or downloaded. Get a fresh copy of the file.",
            t((right - left + 1) as u128),
            t(height as u128)
        ))));
    }
    // The lines: run-length packed unless the header's encoding is 0; a
    // run that would cross the end of a scan line (all its planes) is cut
    // there, the rest of it dropped, as imagecodecs' decoder does (checked
    // against it 2026-12-21: `pcx_rle_cross.pcx`); what the file lacks stays 0.
    let line = planes as usize * per_line;
    let total = line * height;
    let mut buf = super::zeroed::<u8>(total)?;
    // (imagecodecs reads up to the palette itself: its marker byte, 12, can
    // be a picture's last sample, checked 2026-12-21: `pcx_palette_marker.pcx`)
    let end = if palette256 { data.len() - 768 } else { data.len() };
    if data[2] == 0 {
        let n = total.min(end.saturating_sub(128));
        buf[..n].copy_from_slice(&data[128..128 + n]);
    } else {
        let (mut i, mut o) = (128usize, 0usize);
        while o < total && i < end {
            let v = data[i];
            i += 1;
            if v >= 0xC0 {
                if i >= end {
                    break;
                }
                let k = ((v & 0x3F) as usize).min(line - o % line);
                buf[o..o + k].fill(data[i]);
                i += 1;
                o += k;
            } else {
                buf[o] = v;
                o += 1;
            }
        }
    }
    let n = width * height;
    let mut out = super::zeroed::<u8>(n * channels)?;
    let pal16 = |i: usize| &data[16 + 3 * i..19 + 3 * i];
    for y in 0..height {
        let row = &buf[y * line..(y + 1) * line];
        for x in 0..width {
            let to = (y * width + x) * channels;
            match bits {
                8 if planes == 1 => {
                    let v = row[x] as usize;
                    if palette256 {
                        let p = data.len() - 768 + 3 * v;
                        out[to..to + 3].copy_from_slice(&data[p..p + 3]);
                    } else {
                        out[to] = v as u8;
                    }
                }
                8 => {
                    for k in 0..planes as usize {
                        out[to + k] = row[k * per_line + x];
                    }
                }
                1 => {
                    let index: usize = (0..planes as usize).map(|k| (((row[k * per_line + (x >> 3)] >> (7 - (x & 7))) & 1) as usize) << k).sum();
                    if planes == 1 {
                        out[to] = index as u8 * 255;
                    } else {
                        out[to..to + 3].copy_from_slice(pal16(index));
                    }
                }
                _ => {
                    let per = 8 / bits as usize;
                    let b = row[x / per];
                    let index = ((b >> (8 - bits as usize * (x % per + 1))) & ((1 << bits) - 1)) as usize;
                    out[to..to + 3].copy_from_slice(pal16(index));
                }
            }
        }
    }
    let mut got = Got::new(Array { width, height, channels, values: Values::U8(out) });
    if bits == 1 && planes == 1 {
        // a boolean picture: 1 bit
        got.bits = Some(1);
    }
    Ok(got)
}
