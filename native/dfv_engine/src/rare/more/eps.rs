//! The small picture that an EPS brings along for programs that can't draw it: a
//! TIFF beside the drawing (the DOS kind of EPS), or an EPSI's rows of hexadecimal
//! digits. ("Encapsulated PostScript File Format Specification", version 3.0.) The
//! drawing itself is a program in PostScript, which isn't run: an EPS without such
//! a picture says so.

use super::super::legacy::rows::{le32, Page};
use super::super::Read;
use super::iff::ByteRun;
use crate::budget::Budget;
use crate::messages;
use crate::small::said;
use crate::tiff::ifd::{first_ifd, layout, Numbers, Source};
use crate::tiff::lzw;

const NAME: &str = "EPS";
const DOS: &[u8] = &[0xC5, 0xD0, 0xD3, 0xC6];

pub fn is(head: &[u8], ext: &str) -> bool {
    let line = head.split(|b| matches!(b, b'\r' | b'\n')).next().unwrap_or(&[]);
    head.starts_with(DOS) || line.starts_with(b"%!PS-Adobe-") && line.windows(5).any(|w| w == b" EPSF") || line.starts_with(b"%!PS") && matches!(ext, ".eps" | ".epsf" | ".epsi")
}

pub fn read(data: &[u8], budget: Budget) -> Read {
    let mut got = preview(data, budget)?;
    (got.kind, got.note) = (Some("EPS (its preview)".into()), Some(messages::EPS_PREVIEW.into()));
    Ok(got)
}

fn preview(data: &[u8], budget: Budget) -> Read {
    if data.starts_with(DOS) {
        let [picture, other] = [20, 12].map(|i| {
            let (at, len) = (le32(data, i).unwrap_or(0), le32(data, i + 4).unwrap_or(0));
            &data[at.min(data.len())..(at + len).min(data.len())]
        });
        if !picture.is_empty() {
            return tiff(picture, budget);
        }
        if !other.is_empty() {
            return Err(said("its preview is a drawing in WMF, which isn't read"));
        }
    }
    interchange(data, budget)
}

/// `%%BeginPreview: width height bits lines`, and the lines behind a `%` each.
/// All bits set are black.
fn interchange(data: &[u8], budget: Budget) -> Read {
    const MARK: &[u8] = b"%%BeginPreview:";
    // (It stands before the drawing.)
    let mut from = &data[..data.len().min(1 << 16)];
    let at = loop {
        let Some(line) = from.iter().position(|b| matches!(b, b'\r' | b'\n')) else {
            return Err(said("it is a drawing without a preview, and drawings in PostScript aren't read"));
        };
        from = &from[line + 1..];
        if from.starts_with(MARK) {
            break from.as_ptr() as usize - data.as_ptr() as usize + MARK.len();
        }
    };
    let line = data[at..].split(|b| matches!(b, b'\r' | b'\n')).next().unwrap_or(&[]);
    let numbers: Vec<usize> = line.split(u8::is_ascii_whitespace).filter_map(|v| std::str::from_utf8(v).ok()?.parse().ok()).collect();
    let [w, h, bits @ (1 | 2 | 4 | 8), ..] = numbers[..] else { return Err(said("its preview is of an unknown kind")) };
    let row = (w as u128 * bits as u128).div_ceil(8);
    let text = &data[at + line.len()..];
    let page = Page::new(w, h, 1, budget, NAME, text.len(), row * 2 * h as u128)?;
    let mut digits = text.iter().filter(|b| !matches!(b, b'%' | b' ' | b'\t' | b'\r' | b'\n')).map_while(|b| (*b as char).to_digit(16));
    let most = (1u32 << bits) - 1;
    page.rows_in_order(&mut |_, out| {
        // (A row begins with a digit of its own, and ends with a whole byte.)
        let (per, mut left) = ((8 / bits).max(1), 0);
        for out in out.chunks_mut(per) {
            let Some(byte) = digits.next().zip(digits.next()).map(|(a, b)| a << 4 | b) else {
                left += out.len();
                out.fill(255);
                continue;
            };
            for (x, o) in out.iter_mut().enumerate() {
                *o = 255 - ((byte >> (8 - bits * (x + 1)) & most) * 255 / most) as u8;
            }
        }
        left == 0
    })
}

/// A preview's TIFF: rows of grey, a table of colours or RGB, plain or packed by
/// PackBits or LZW.
fn tiff(data: &[u8], budget: Budget) -> Read {
    let src: &dyn Source = &data;
    let bad = || said("its preview is a damaged TIFF");
    let page = layout(src).and_then(|lay| first_ifd(src, lay)).map_err(|_| bad())?;
    let all = |tag: u16| match page.numbers(src, tag) {
        Ok(Numbers::Whole(v)) => v,
        _ => Vec::new(),
    };
    let one = |tag: u16, other: usize| all(tag).first().map_or(other, |v| *v as usize);
    let (w, h, bits, packed, kind, samples) = (one(256, 0), one(257, 0), one(258, 1), one(259, 1), one(262, 0), one(277, 1));
    let turned = one(274, 1) != 1 || one(266, 1) != 1 || one(284, 1) != 1 || one(317, 1) != 1 || one(322, 0) != 0;
    if turned || !matches!((kind, samples, bits), (0 | 1 | 3, 1, 1 | 2 | 4 | 8) | (2, 3, 8)) || !matches!(packed, 1 | 5 | 32773) {
        return Err(said("its preview is a TIFF of a kind that isn't read"));
    }
    let (starts, table) = (all(273), all(320));
    if w == 0 || h == 0 || starts.is_empty() || kind == 3 && table.len() < 3 << bits {
        return Err(bad());
    }
    // How many rows lie together, and the counts of the packed bytes.
    let (strip, counts) = (one(278, h).clamp(1, h), all(279));
    let line = (w as u128 * (bits * samples) as u128).div_ceil(8);
    let need = line * h as u128 / if packed == 1 { 1 } else { 256 };
    let page = Page::new(w, h, if kind > 1 { 3 } else { 1 }, budget, NAME, data.len(), need)?;
    let line = line as usize;
    let mut rows = Vec::new();
    let mut whole = true;
    let most = (1usize << bits) - 1;
    page.rows_in_order(&mut |y, out| {
        let part = y % strip;
        if part == 0 {
            let i = y / strip;
            let at = starts.get(i).map_or(data.len(), |v| (*v as usize).min(data.len()));
            let end = counts.get(i).map_or(data.len(), |n| at.saturating_add(*n as usize).min(data.len()));
            let from = &data[at..end];
            rows.clear();
            // (Without room for them there is no picture at all.)
            if !crate::room::had(&mut rows, line * strip.min(h - y)) {
                return false;
            }
            rows.resize(line * strip.min(h - y), 0u8);
            whole = match packed {
                1 => {
                    let n = from.len().min(rows.len());
                    rows[..n].copy_from_slice(&from[..n]);
                    n == rows.len()
                }
                // (Behind what it answers for may stand anything.)
                5 => lzw::decode(from, &mut rows).is_ok_and(|n| {
                    rows[n..].fill(0);
                    n == rows.len()
                }),
                _ => ByteRun { data: from, left: 0, value: None }.fill(&mut rows),
            };
        }
        let Some(row) = rows.get(part * line..(part + 1) * line) else { return false };
        let number = |x: usize| (row[x * bits / 8] >> (8 - bits - x * bits % 8)) as usize & most;
        match kind {
            2 => out.copy_from_slice(row),
            3 => {
                for (x, px) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    *px = [0, 1, 2].map(|c| (table[(c << bits) + number(x)] >> 8) as u8);
                }
            }
            _ => out.iter_mut().enumerate().for_each(|(x, o)| {
                let v = (number(x) * 255 / most) as u8;
                *o = if kind == 0 { 255 - v } else { v };
            }),
        }
        whole
    })
}
