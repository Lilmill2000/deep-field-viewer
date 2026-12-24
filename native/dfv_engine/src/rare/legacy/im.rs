//! IM, the pictures of IFUNC and LabEye: Pillow's `ImImagePlugin`, the first
//! picture of a file or the one asked for. Lines of text (`key: value`), up to a
//! byte 1A, and the rows, the bottom one first.
//!
//! Whole numbers of 16 or 32 bits and floats are shown as 1.1.0 showed Pillow's
//! (`formats._read_pillow`): as they are, if 16 bits hold them, else stretched
//! from the darkest to the brightest. Beyond Pillow (GATE1 1.4 item 49): a table
//! (`Lut`) of greys is used as one of colours is, 2 and 4 bits without a table are
//! greys, and "L 32 F" holds floats. Its numbers of odd sizes (L*2 to L*31) aren't
//! read.

use std::path::Path;

use super::super::{incomplete, Read};
use super::rows::{cover, from_planes, indexed, planar_palette, steps, Page, BLACK_WHITE};
use crate::budget::Budget;
use crate::colour::cmyk;
use crate::how;
use crate::small::{said, Refused};

pub const READY: bool = true;

/// How a row lies in the file.
#[derive(Clone, Copy)]
enum Layout {
    /// Numbers of so many bits.
    Bits(usize),
    /// A row of each of these, one after the other.
    Rows(&'static str),
    /// RGB pixel by pixel.
    Pixels,
    /// All of the green, the red, and the blue.
    Planes,
    /// Grey numbers of so many bytes, and whether they are floats.
    Numbers(usize, fn(&[u8]) -> f64, bool),
}

fn layout(kind: &str) -> Option<Layout> {
    fn num<const N: usize>(b: &[u8]) -> [u8; N] {
        std::array::from_fn(|i| b[i])
    }
    Some(match kind.replace('*', " ").strip_suffix(" image")? {
        "0 1" | "L 1" | "B1" => Layout::Bits(1),
        "B2" => Layout::Bits(2),
        "B4" => Layout::Bits(4),
        "Greyscale" | "Grayscale" | "L 8" => Layout::Rows("L"),
        "LA" | "PA" => Layout::Rows("LA"),
        "RGB" => Layout::Rows("RGB"),
        "RGBA" => Layout::Rows("RGBA"),
        "RGBX" => Layout::Rows("RGBX"),
        "CMYK" => Layout::Rows("CMYK"),
        "YCC" => Layout::Rows("YCC"),
        "X 24" => Layout::Pixels,
        "RGB3" | "RYB3" => Layout::Planes,
        "L 8S" => Layout::Numbers(1, |b| b[0] as i8 as f64, false),
        "L 16" | "L 16L" => Layout::Numbers(2, |b| u16::from_le_bytes(num(b)) as f64, false),
        "L 16B" => Layout::Numbers(2, |b| u16::from_be_bytes(num(b)) as f64, false),
        "L 16S" => Layout::Numbers(2, |b| i16::from_le_bytes(num(b)) as f64, false),
        "L 32" => Layout::Numbers(4, |b| u32::from_le_bytes(num(b)) as f64, false),
        "L 32S" | "L 32 S" => Layout::Numbers(4, |b| i32::from_le_bytes(num(b)) as f64, false),
        "L 32F" | "L 32 F" => Layout::Numbers(4, |b| f32::from_le_bytes(num(b)) as f64, true),
        _ => return None,
    })
}

pub fn read(_file: &Path, data: &[u8], budget: Budget) -> Read {
    let (mut at, mut size, mut frames, mut kind, mut table) = (0, (512, 512), 1, "Greyscale image".to_string(), false);
    let mut known = false;
    // (Some of its programs end a line with \n\r.)
    while let Some(&b) = data.get(at).filter(|b| !matches!(b, 0 | 0x1A)) {
        if b == b'\r' {
            at += 1;
            continue;
        }
        let line = data[at..].iter().take(100).position(|&b| b == b'\n').map(|n| &data[at..at + n]);
        let line = line.ok_or_else(|| said("it doesn't begin as an IM file does"))?;
        at += line.len() + 1;
        let line = String::from_utf8_lossy(line);
        let (key, value) = line.split_once(':').ok_or_else(|| said(format!("a line that isn't one of an IM file: {}", line.escape_debug())))?;
        let numbers = || value.split(['*', ',']).map(|n| n.trim().parse::<f64>().unwrap_or(0.0) as usize);
        match key {
            "Image type" => kind = value.trim().to_string(),
            "Image size (x*y)" => size = (numbers().next().unwrap_or(0), numbers().nth(1).unwrap_or(0)),
            "File size (no of images)" => frames = numbers().next().unwrap_or(1).max(1),
            "Lut" => table = true,
            "Comment" | "Date" | "Digitalization equipment" | "Name" | "Scale (x,y)" => {}
            _ => continue,
        }
        known = true;
    }
    if !known {
        return Err(said("it doesn't begin as an IM file does"));
    }
    let cut = |need: u128| incomplete("IM", data.len() as u64, need);
    at += data[at..].iter().position(|&b| b == 0x1A).ok_or_else(|| cut(data.len() as u128 + 1))? + 1;
    let mut lut = Vec::new();
    if table {
        lut = planar_palette(data.get(at..at + 768).ok_or_else(|| cut(at as u128 + 768))?);
        at += 768;
        if lut.iter().enumerate().all(|(i, c)| *c == [i as u8; 3]) {
            lut.clear();
        }
    }
    let coloured = lut.iter().any(|c| c[0] != c[1] || c[1] != c[2]);

    let layout = layout(&kind).ok_or_else(|| said(format!("pictures of the type {kind:?}")))?;
    let (w, h) = size;
    let line = match layout {
        Layout::Bits(n) => (w as u128 * n as u128).div_ceil(8),
        Layout::Rows(names) => w as u128 * names.len() as u128,
        Layout::Pixels | Layout::Planes => w as u128 * 3,
        Layout::Numbers(n, ..) => w as u128 * n as u128,
    };
    let (asked, pages) = (how::asked().page, frames.min(u32::MAX as usize) as u32);
    if asked >= pages {
        return Err(Refused::Error(how::no_such_page(asked, pages)));
    }
    let (frame, left) = (line.saturating_mul(h as u128), (data.len() - at) as u128);
    let grey = matches!(layout, Layout::Rows("L" | "LA") | Layout::Numbers(..)) && !coloured;
    let need = frame.saturating_mul(asked as u128 + 1);
    let page = Page::new(w, h, if grey { 1 } else { 3 }, budget, "IM", left as usize, need)?;
    let line = line as usize;
    let pixels = &data[at + asked as usize * line * h..][..line * h];
    let place = |y: usize| &pixels[(h - 1 - y) * line..][..line];

    let mut got = match layout {
        Layout::Numbers(bytes, get, floats) => {
            let all = pixels.chunks_exact(bytes).map(get).filter(|v| !v.is_nan());
            let (lo, hi) = all.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
            let as_is = !floats && lo >= 0.0 && hi <= 65535.0;
            let k = 65535.0 / (hi - lo).max(1e-12);
            page.rows(budget, &|y, out| {
                for (o, v) in out.iter_mut().zip(place(y).chunks_exact(bytes).map(get)) {
                    let v = match (as_is, floats) {
                        (true, _) => v,
                        (_, true) => ((v as f32 - lo as f32) * k as f32) as f64,
                        _ => (v - lo) * k,
                    };
                    // (Shown are the high 8 of the 16 bits: `tone::to_rgb8`.)
                    *o = (v as i64 as u16 >> 8) as u8;
                }
                true
            })?
        }
        Layout::Bits(n) => {
            let greys = |i: usize| [(i * 255 / ((1 << n) - 1)) as u8; 3];
            let own = if n == 1 { BLACK_WHITE.to_vec() } else if lut.is_empty() { (0..1 << n).map(greys).collect() } else { lut };
            page.rows(budget, &|y, out| indexed(place(y), n, &own, out))?
        }
        Layout::Rows("L") if coloured => page.rows(budget, &|y, out| indexed(place(y), 8, &lut, out))?,
        Layout::Rows("LA") => page.rows(budget, &|y, out| {
            let (v, alphas) = place(y).split_at(w);
            if coloured {
                indexed(v, 8, &lut, out);
                cover(out, alphas);
                return true;
            }
            let v: Vec<u8> = v.iter().map(|&v| lut.get(v as usize).map_or(v, |c| c[0])).collect();
            from_planes(&[&v, alphas], out)
        })?,
        Layout::Rows("CMYK") => page.rows(budget, &|y, out| {
            let rows: Vec<&[u8]> = place(y).chunks_exact(w).collect();
            out.chunks_exact_mut(3).enumerate().for_each(|(x, px)| px.copy_from_slice(&cmyk::pillow([0, 1, 2, 3].map(|c| rows[c][x]))));
            true
        })?,
        Layout::Rows("YCC") => {
            // Pillow's tables (its ConvertYCbCr.c), 64 to a step.
            let [red, green_r, green_b, blue] = [1.402, -0.71414, -0.34414, 1.772].map(|k| steps(k * 64.0, 128.0));
            page.rows(budget, &|y, out| {
                let rows: Vec<&[u8]> = place(y).chunks_exact(w).collect();
                for (x, px) in out.chunks_exact_mut(3).enumerate() {
                    let [y, b, r] = [0, 1, 2].map(|c| rows[c][x] as usize);
                    let more = [red[r], green_b[b] + green_r[r], blue[b]];
                    px.copy_from_slice(&more.map(|d| (y as i32 + (d >> 6)).clamp(0, 255) as u8));
                }
                true
            })?
        }
        _ => page.rows(budget, &|y, out| {
            let whole = match layout {
                Layout::Rows(names) => {
                    let rows: Vec<&[u8]> = place(y).chunks_exact(w).collect();
                    from_planes(&rows[..names.trim_end_matches('X').len()], out)
                }
                Layout::Planes => {
                    let plane = |p: usize| &pixels[(p * h + h - 1 - y) * w..][..w];
                    from_planes(&[plane(1), plane(0), plane(2)], out)
                }
                _ => {
                    out.copy_from_slice(place(y));
                    true
                }
            };
            if !lut.is_empty() {
                out.chunks_exact_mut(line / w.max(1)).for_each(|px| px.iter_mut().zip(0..).for_each(|(v, k)| *v = lut[*v as usize][k % 3]));
            }
            whole
        })?,
    };
    got.bits = Some(if matches!(layout, Layout::Numbers(..)) { 16 } else { 8 });
    got.pages = pages;
    Ok(got)
}
