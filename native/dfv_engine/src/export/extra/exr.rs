//! OpenEXR (openexr.com, "OpenEXR File Layout"): scan lines, 16 rows packed
//! at a time (ZIP), each block on any core.
//!
//! The file holds light, 1.0 for white, as every reader takes it. 8-bit
//! pixels are written through sRGB's curve in half floats, which hold them
//! exactly; 16-bit ones in 32-bit floats, which a half float can't hold.
//! Float pixels are taken for light already and written as they are, in half
//! floats when all of them fit (a picture that came from such a file). The
//! colours of a picture that can be seen through are multiplied by its
//! opacity, as the format wants them.
//!
//! The file says that its red, green and blue are sRGB's (`chromaticities`).
//! Most readers never look there, ours neither: that is why a picture in other
//! colours is brought to sRGB first (`SaveFormat::icc` is off) and not only
//! labelled.

use std::io::SeekFrom;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use dfv_core::api::CoreError;
use libz_rs_sys as z;

use super::pnm::{channel, in_order, light, room, start, too_big, Picture, Values};
use super::{io_refusal, quant, Out, Page};
use crate::export::jpeg::Stop;
use crate::export::{cancelled, Refusal};
use crate::room::filled;

/// The rows of a ZIP block.
const ROWS: usize = 16;
/// zlib's effort. (OpenEXR's own is 4: a photo 1.2 % smaller, for a quarter
/// more time.)
const LEVEL: i32 = 3;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, true)?;
    let halves = match p.samples {
        Values::U8(_) => true,
        Values::U16(_) => false,
        Values::F32(v) => p.channels == 3 && all_halves(&p, v, page)?,
    };
    let sample = if halves { 2 } else { 4 };
    let line = p.w * sample;
    let row = line * p.channels;
    // (A block's bytes are held in 32 bits, with a sign.)
    if row > i32::MAX as usize / ROWS {
        return Err(too_big(&p, "OpenEXR can't hold rows of more than 128 MB"));
    }

    let blocks = p.h.div_ceil(ROWS as u32) as usize;
    let head = header(&p, halves);
    start(out, &head)?;
    // Where each block begins is known once it is written.
    let mut table = filled(blocks * 8).map_err(Refusal::Words)?;
    let mut at = (head.len() + blocks * 8) as u64;
    start(out, &table)?;
    table.clear();

    let put = samples(&p, halves);
    let make = |k: usize, buf: &mut Vec<u8>| {
        let first = k as u32 * ROWS as u32;
        let end = (first + ROWS as u32).min(p.h);
        let mut raw = Vec::new();
        room(&mut raw, (end - first) as usize * row)?;
        raw.resize((end - first) as usize * row, 0);
        for (y, raw) in (first..end).zip(raw.chunks_exact_mut(row)) {
            // By the names of the channels: (A,) B, G, R.
            for (i, dst) in raw.chunks_exact_mut(line).enumerate() {
                put(y, p.channels - 1 - i, dst);
            }
        }
        buf.clear();
        room(buf, 8 + raw.len())?;
        buf.extend_from_slice(&(first as i32).to_le_bytes());
        buf.extend_from_slice(&[0; 4]);
        if !pack(&guessed(&raw)?, buf, page.cancel)? {
            buf.truncate(8);
            buf.extend_from_slice(&raw);
        }
        let len = (buf.len() - 8) as i32;
        buf[4..8].copy_from_slice(&len.to_le_bytes());
        Ok(end)
    };
    in_order(page, blocks, 2 * page.threads.max(1), &make, &mut |buf, rows| {
        out.write_all(buf).map_err(Stop::Io)?;
        table.extend_from_slice(&at.to_le_bytes());
        at += buf.len() as u64;
        (page.rows_done)(rows);
        Ok(())
    })?;
    out.seek(SeekFrom::Start(head.len() as u64)).map_err(io_refusal)?;
    out.write_all(&table).map_err(io_refusal)
}

/// All up to the table of the blocks.
fn header(p: &Picture, halves: bool) -> Vec<u8> {
    let mut head = vec![0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0];
    let mut attribute = |name: &str, kind: &str, value: &[u8]| {
        for text in [name, kind] {
            head.extend_from_slice(text.as_bytes());
            head.push(0);
        }
        head.extend_from_slice(&(value.len() as i32).to_le_bytes());
        head.extend_from_slice(value);
    };
    let floats = |v: &[f32]| Vec::from_iter(v.iter().flat_map(|v| v.to_le_bytes()));
    let mut channels = Vec::new();
    for name in &b"ABGR"[4 - p.channels..] {
        // Its name, 1 for half floats or 2, no more to say, at every pixel.
        channels.extend_from_slice(&[*name, 0, if halves { 1 } else { 2 }, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
    }
    channels.push(0);
    let mut window = [0; 16];
    window[8..12].copy_from_slice(&(p.w as i32 - 1).to_le_bytes());
    window[12..].copy_from_slice(&(p.h as i32 - 1).to_le_bytes());
    attribute("channels", "chlist", &channels);
    // Red, green, blue and white of sRGB.
    attribute("chromaticities", "chromaticities", &floats(&[0.64, 0.33, 0.30, 0.60, 0.15, 0.06, 0.3127, 0.3290]));
    attribute("compression", "compression", &[3]);
    attribute("dataWindow", "box2i", &window);
    attribute("displayWindow", "box2i", &window);
    attribute("lineOrder", "lineOrder", &[0]);
    attribute("pixelAspectRatio", "float", &floats(&[1.0]));
    attribute("screenWindowCenter", "v2f", &floats(&[0.0, 0.0]));
    attribute("screenWindowWidth", "float", &floats(&[1.0]));
    head.push(0);
    head
}

/// Fills a row (the first number) of a channel (the second) with its samples.
type Put<'a> = Box<dyn Fn(u32, usize, &mut [u8]) + Sync + 'a>;

fn samples<'a>(p: &Picture<'a>, halves: bool) -> Put<'a> {
    let p = *p;
    let table = |most: u32| Vec::from_iter((0..most + 1).map(|v| light(v as f64 / most as f64)));
    match p.samples {
        Values::U8(v) if p.channels == 3 => {
            let t = Vec::from_iter(table(255).into_iter().map(|v| half(v).to_le_bytes()));
            Box::new(move |y, c, dst| channel(p.row(v, y), 3, dst, |s| t[s[c] as usize]))
        }
        Values::U8(v) => {
            let t = table(255);
            let opacity = |s: &[u8]| s[3] as f32 / 255.0;
            Box::new(move |y, c, dst| match c {
                3 => channel(p.row(v, y), 4, dst, |s| half(opacity(s)).to_le_bytes()),
                _ => channel(p.row(v, y), 4, dst, |s| half(t[s[c] as usize] * opacity(s)).to_le_bytes()),
            })
        }
        Values::U16(v) => {
            let t = table(65535);
            let opacity = move |s: &[u16]| if p.channels == 4 { s[3] as f32 / 65535.0 } else { 1.0 };
            Box::new(move |y, c, dst| {
                channel(p.row(v, y), p.channels, dst, |s| if c == 3 { opacity(s) } else { t[s[c] as usize] * opacity(s) }.to_le_bytes())
            })
        }
        Values::F32(v) if halves => Box::new(move |y, c, dst| channel(p.row(v, y), 3, dst, |s| half(s[c]).to_le_bytes())),
        Values::F32(v) if p.channels == 3 => Box::new(move |y, c, dst| channel(p.row(v, y), 3, dst, |s| s[c].to_le_bytes())),
        Values::F32(v) => Box::new(move |y, c, dst| {
            channel(p.row(v, y), 4, dst, |s| if c == 3 { s[3] } else { s[c] * s[3] }.to_le_bytes())
        }),
    }
}

/// Whether half floats hold every sample exactly.
fn all_halves(p: &Picture, v: &[f32], page: &Page) -> Result<bool, Refusal> {
    let all = AtomicBool::new(true);
    quant::each(p.h.div_ceil(ROWS as u32) as usize, page.threads, page.cancel, &|k| {
        for y in (0..p.h).skip(k * ROWS).take(ROWS) {
            if !all.load(Ordering::Relaxed) {
                break;
            }
            if !p.row(v, y).iter().all(|v| whole(half(*v)).to_bits() == v.to_bits()) {
                all.store(false, Ordering::Relaxed);
            }
        }
        Ok(())
    })?;
    Ok(all.into_inner())
}

/// The half float nearest to `v`; of two as near, the even one.
fn half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = (bits >> 16 & 0x8000) as u16;
    let size = bits & 0x7fff_ffff;
    sign | match size {
        // Not a number stays that, with the bits there is room for.
        0x7f80_0001.. => 0x7e00 | (size >> 13 & 0x3ff) as u16,
        // From halfway between the largest one and 65,536 on: infinite.
        0x477f_f000.. => 0x7c00,
        // The exponent counts from 15, not 127; a carry goes up into it.
        0x3880_0000.. => {
            let v = size - (112 << 23);
            ((v + 0xfff + (v >> 13 & 1)) >> 13) as u16
        }
        // Whole numbers of the smallest one, 2 to the -24.
        _ => (f32::from_bits(size) * 16_777_216.0).round_ties_even() as u16,
    }
}

/// The number a half float stands for.
fn whole(h: u16) -> f32 {
    let (sign, size) = ((h as u32 & 0x8000) << 16, h as u32 & 0x7fff);
    let v = match size {
        0x7c00.. => 0x7f80_0000 | (size & 0x3ff) << 13,
        0x0400.. => (size << 13) + (112 << 23),
        _ => (size as f32 / 16_777_216.0).to_bits(),
    };
    f32::from_bits(sign | v)
}

/// What is packed in place of a block: the first byte of every two, then the
/// second ones, each as its difference from the byte before (and 128).
fn guessed(raw: &[u8]) -> Result<Vec<u8>, CoreError> {
    let mut out = Vec::new();
    room(&mut out, raw.len())?;
    out.resize(raw.len(), 0);
    let (low, high) = out.split_at_mut(raw.len() / 2);
    for ((l, h), v) in low.iter_mut().zip(high.iter_mut()).zip(raw.as_chunks::<2>().0) {
        [*l, *h] = *v;
    }
    // (The first one stays.)
    let mut last = 128u8;
    for v in out.iter_mut() {
        let this = *v;
        *v = this.wrapping_sub(last).wrapping_add(128);
        last = this;
    }
    Ok(out)
}

/// `data` packed by zlib, after what is in `out`: false when it wouldn't
/// become smaller.
fn pack(data: &[u8], out: &mut Vec<u8>, cancel: &AtomicI32) -> Result<bool, CoreError> {
    let failed = |code: i32| CoreError {
        code: if code == z::Z_MEM_ERROR { dfv_core::ERR_MEMORY } else { dfv_core::ERR_INTERNAL },
        message: format!("zlib refused ({code})"),
    };
    let at = out.len();
    out.resize(at + data.len(), 0);
    // SAFETY: a z_stream of zeros is one that zlib may set up.
    let mut s: z::z_stream = unsafe { std::mem::zeroed() };
    // SAFETY: a live stream, the version and the size the library asks for.
    let code = unsafe { z::deflateInit_(&mut s, LEVEL, z::zlibVersion(), size_of::<z::z_stream>() as i32) };
    if code != z::Z_OK {
        return Err(failed(code));
    }
    s.next_out = out[at..].as_mut_ptr();
    s.avail_out = data.len() as u32;
    // (A little at a time, so that a cancel isn't kept waiting by a wide picture.)
    let mut code = z::Z_OK;
    let mut pieces = data.chunks(64 << 10).peekable();
    while let Some(piece) = pieces.next() {
        if cancelled(cancel) {
            code = z::Z_BUF_ERROR;
            break;
        }
        s.next_in = piece.as_ptr();
        s.avail_in = piece.len() as u32;
        let flush = if pieces.peek().is_some() { z::Z_NO_FLUSH } else { z::Z_FINISH };
        // SAFETY: both ends are live and as long as said.
        code = unsafe { z::deflate(&mut s, flush) };
        if s.avail_out == 0 {
            break;
        }
    }
    let (len, full) = (s.total_out as usize, s.avail_out == 0);
    // SAFETY: the stream set up above.
    unsafe { z::deflateEnd(&mut s) };
    if cancelled(cancel) {
        return Err(CoreError { code: dfv_core::CANCELLED, message: "cancelled".into() });
    }
    if full {
        return Ok(false);
    }
    if code != z::Z_STREAM_END {
        return Err(failed(code));
    }
    out.truncate(at + len);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_there_and_back() {
        for h in 0..=u16::MAX {
            let v = whole(h);
            if v.is_nan() {
                assert!(whole(half(v)).is_nan());
            } else {
                assert_eq!(half(v), h, "{v}");
            }
        }
        // Between two neighbours: the nearer one, and the even one halfway.
        for h in 0..0x7bffu16 {
            let (a, b) = (whole(h) as f64, whole(h + 1) as f64);
            let mid = ((a + b) / 2.0) as f32;
            assert_eq!(half(mid), h + (h & 1), "{mid}");
            assert_eq!((half(mid.next_down()), half(mid.next_up())), (h, h + 1), "{mid}");
        }
        assert_eq!([half(65519.9), half(65520.0), half(1e9), half(-1e9)], [0x7bff, 0x7c00, 0x7c00, 0xfc00]);
        assert_eq!([half(1e-9), half(-0.0), half(1.0)], [0, 0x8000, 0x3c00]);
    }

    /// 8-bit values are light, and stay apart: each half float leads back to its own.
    #[test]
    fn half_floats_hold_8_bits() {
        for v in 0..=255u32 {
            let l = whole(half(light(v as f64 / 255.0)));
            let shown = crate::rare::tone::srgb_curve(l as f64) * 255.0;
            // (A half float is right to one part in 4,096, which is 0.05 of these steps at 255.)
            assert!((shown - v as f64).abs() < 0.053, "{v}: {shown}");
        }
    }
}
