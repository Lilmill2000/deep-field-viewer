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
use crate::small::{pil, said, Refused};

/// How the rows of a packed PCX lie in it.
pub(crate) struct Lies {
    pub width: usize,
    pub height: usize,
    /// The bytes of a row, unpacked.
    pub line: usize,
    /// They are as many as the header says, which Pillow doesn't go by: for `read_as_said`.
    pub as_said: bool,
}

/// None: neither reader has such a file, or it isn't packed, or its header says
/// what Pillow takes for wrong and the rows don't bear out.
pub(crate) fn lies(data: &[u8]) -> Option<Lies> {
    if data.len() <= 128 || data[0] != 10 || data[2] == 0 {
        return None;
    }
    let said = said_line(data);
    if let Some((width, height, line)) = pil::pcx_lies(data) {
        let as_said = line != said;
        return (!as_said || filled_up(data)).then_some(Lies { width, height, line: said, as_said });
    }
    let le = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]) as usize;
    let (width, height) = ((le(8) + 1).checked_sub(le(4))?, (le(10) + 1).checked_sub(le(6))?);
    let across = (said * 8).checked_div(data[3] as usize * data[65] as usize)?;
    (said > 0).then_some(Lies { width: width.min(across), height, line: said, as_said: true })
}

/// The bytes of a row of all its planes, as the header of a file of 128 bytes
/// or more says.
fn said_line(data: &[u8]) -> usize {
    data[65] as usize * u16::from_le_bytes([data[66], data[67]]) as usize
}

/// Whether the rows of a packed file are filled up to more bytes than Pillow takes
/// them for (to 4 or 16, say; it doesn't trust the header further than to an even
/// number), as the header says. Then Pillow's picture is sheared, or it fails, when a
/// run goes over the end of what it takes for a row. (P6-F20a, 2026-12-22: noise of
/// 2,001 x 1,501 in rows of 2,016 bytes a plane was shown sheared.) A lie would show
/// in runs over the ends of the first rows, as an encoder ends one with its row.
fn filled_up(data: &[u8]) -> bool {
    let line = if data.len() > 128 && data[2] != 0 { said_line(data) } else { 0 };
    if pil::pcx_lies(data).is_none_or(|(_, _, pillow)| line <= pillow) {
        return false;
    }
    let (mut at, mut x) = (128, 0);
    let mut rows = 0;
    while let (Some(&b), true) = (data.get(at), rows < 64) {
        (x, at) = if b >= 0xC0 { (x + (b & 0x3F) as usize, at + 2) } else { (x + 1, at + 1) };
        if x >= line {
            if x > line {
                return false;
            }
            (x, rows) = (0, rows + 1);
        }
    }
    true
}

/// `read` for a file whose rows are as long as its header says.
pub(crate) fn read_as_said(data: &[u8], budget: Budget) -> Read {
    let (mut got, whole) = read_codec(data, budget)?;
    got.via = Some("imagecodecs");
    got.warning = (!whole).then(|| messages::INCOMPLETE.to_string());
    Ok(got)
}

/// `_read_pcx`: Pillow, then imagecodecs. The second's failures are this
/// reader's (Python's label for it is "Pillow").
pub fn read(file: &Path, data: &[u8], budget: Budget) -> Read {
    if filled_up(data) {
        return read_as_said(data, budget);
    }
    let words = match pil::read(file, data, budget) {
        Ok((d, format)) => {
            let mut got = Got::from(d);
            got.kind = Some(format.into());
            return Ok(got);
        }
        Err(Refused::Error(e)) if matches!(e.kind, crate::ErrorKind::TooBig | crate::ErrorKind::Memory) => return Err(Refused::Error(e)),
        Err(Refused::Said(w)) | Err(Refused::Later(w)) => w,
        Err(Refused::Unidentified) => pil::cannot_identify(file),
        Err(Refused::Error(e)) => e.reason,
    };
    let cut = words.contains("truncated");
    let (mut got, _) = read_codec(data, budget)?;
    got.via = Some("imagecodecs");
    got.warning = cut.then(|| messages::INCOMPLETE.to_string());
    Ok(got)
}

/// imagecodecs' words for a header it refuses.
fn info_error(what: &str, bits: u8, planes: u8) -> Refused {
    said(format!("pcx_info returned {what} (index=0, bits_per_pixel={bits}, nplanes={planes})"))
}

/// `_read_codec("pcx")`: `pcx_info`'s checks, `_codec_header`'s room check,
/// `_codec_pcx`'s size check and `pcx_decode(data, index=0)`. And whether all of
/// the rows are there.
fn read_codec(data: &[u8], budget: Budget) -> Result<(Got, bool), Refused> {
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
    let mut o = 0usize;
    if data[2] == 0 {
        o = total.min(end.saturating_sub(128));
        buf[..o].copy_from_slice(&data[128..128 + o]);
    } else {
        let mut i = 128usize;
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
    Ok((got, o == total))
}
