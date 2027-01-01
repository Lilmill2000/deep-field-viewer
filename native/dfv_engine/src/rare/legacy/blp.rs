//! BLP, the textures of Blizzard's games, 1 and 2: Pillow's `BlpImagePlugin`, the
//! largest of the sizes a file holds. A colour table, blocks (DXT, by `dds.rs`), a
//! JPEG that keeps blue, green, red and the opacity as if they were four inks, or
//! plain pixels.
//!
//! Beside Pillow (GATE1 1.4 item 48): the opacities behind the pixels of a colour
//! table are used, a JPEG's are laid on the page and only where the file says that
//! it has some, blocks have the colours every other reader gives them, and plain
//! pixels are read.

use std::path::Path;

use super::super::dds::{decode_blocks, Bc};
use super::super::{check_room, Read, Values};
use super::rows::{cover, indexed, le32, Page};
use crate::budget::Budget;
use crate::error::Error;
use crate::jpeg::turbo::{Layout, Turbo};
use crate::messages;
use crate::room;
use crate::small::{bmp::turbo_layout, said, Refused};

pub const READY: bool = true;
const NAME: &str = "BLP";

pub fn read(_file: &Path, data: &[u8], budget: Budget) -> Read {
    let field = |at: usize| le32(data, at).unwrap_or(0);
    let old = data.starts_with(b"BLP1");
    let of2 = |i: usize| data.get(8 + i).map_or(0, |&b| b as usize);
    // How it is packed, the bits of an opacity, their kind, and where the places
    // and lengths of the pictures are.
    let (how, bits, blocks, lists) = if old { (1, field(8), 0, 28) } else { (of2(0), of2(1), of2(2), 20) };
    let (w, h, head) = (field(12), field(16), lists + 128);
    let (at, len) = (field(lists), field(lists + 64));
    // (The BLP1 files that Pillow writes say 8 bytes too little: never within the table.)
    let table = if field(4) == 1 && how == 1 { head + 1024 } else { 0 };
    let pixels = data.get(at.max(table)..).unwrap_or(&[]);
    if field(4) == 0 {
        let shared = data.get(head + 4..head + 4 + field(head)).ok_or_else(damaged)?;
        let pixels = &pixels[..len.min(pixels.len())];
        let mut jpeg = Vec::new();
        room::more(&mut jpeg, shared.len() + pixels.len())?;
        jpeg.extend_from_slice(shared);
        jpeg.extend_from_slice(pixels);
        return from_jpeg(&jpeg, (w, h), bits > 0, budget);
    }
    if field(4) != 1 {
        return Err(said(format!("compression {}", field(4))));
    }
    let count = w as u128 * h as u128;
    let page = |need: u128| Page::new(w, h, 3, budget, NAME, pixels.len(), need);
    match how {
        1 => {
            let table: Vec<[u8; 4]> = data.get(head..head + 1024).ok_or_else(damaged)?.chunks_exact(4).map(|c| [c[2], c[1], c[0], c[3]]).collect();
            let colours: Vec<[u8; 3]> = table.iter().map(|c| [c[0], c[1], c[2]]).collect();
            let page = page(count)?;
            let (numbers, behind) = pixels.split_at(w * h);
            // (Pillow writes them in the table, and none behind.)
            let there = (w * h * bits).div_ceil(8);
            let own = matches!(bits, 1 | 4 | 8) && len >= w * h + there && behind.len() >= there;
            page.rows(budget, &|y, out| {
                let row = &numbers[y * w..(y + 1) * w];
                indexed(row, 8, &colours, out);
                let alpha = |x: usize| {
                    let bit = (y * w + x) * bits;
                    (behind[bit / 8] as usize >> (bit % 8) & ((1 << bits) - 1)) * 255 / ((1 << bits) - 1)
                };
                if own {
                    cover(out, &(0..w).map(|x| alpha(x) as u8).collect::<Vec<_>>());
                } else if bits > 0 {
                    cover(out, &row.iter().map(|&i| table[i as usize][3]).collect::<Vec<_>>());
                }
                true
            })
        }
        2 => {
            let bc = match blocks {
                0 => Bc::One,
                1 => Bc::Two,
                7 => Bc::Three,
                n => return Err(said(format!("opacities of the kind {n}"))),
            };
            check_room(w, h, 7, budget, NAME)?;
            let page = page(w.div_ceil(4) as u128 * h.div_ceil(4) as u128 * bc.size() as u128)?;
            let Values::U8(rgba) = decode_blocks(bc, pixels, w, h, false, budget.workers)?.values else { return Err(damaged()) };
            page.rows(budget, &|y, out| plain(&rgba[y * w * 4..], [0, 1, 2], bits > 0, out))
        }
        3 => page(count * 4)?.rows(budget, &|y, out| plain(&pixels[y * w * 4..], [2, 1, 0], bits > 0, out)),
        n => Err(said(format!("encoding {n}"))),
    }
}

/// A row of pixels of four bytes, the last their opacity.
fn plain(from: &[u8], order: [usize; 3], see_through: bool, out: &mut [u8]) -> bool {
    out.chunks_exact_mut(3).zip(from.chunks_exact(4)).for_each(|(px, from)| {
        px.copy_from_slice(&order.map(|k| from[k]));
        if see_through {
            cover(px, &from[3..]);
        }
    });
    true
}

fn damaged() -> Refused {
    Refused::Error(Error::damaged(messages::INCOMPLETE))
}

fn from_jpeg(file: &[u8], size: (usize, usize), see_through: bool, budget: Budget) -> Read {
    let mut turbo = Turbo::new().map_err(said)?;
    let facts = turbo.header(file).map_err(said)?;
    let layout = turbo_layout(facts.colorspace).filter(|_| facts.precision == 8).ok_or_else(|| said("a JPEG of another kind"))?;
    let (w, h, c) = (facts.width as usize, facts.height as usize, layout.channels());
    if (w, h) != size {
        return Err(damaged());
    }
    check_room(w, h, 3 + c, budget, NAME)?;
    let page = Page::new(w, h, 3, budget, NAME, 0, 0)?;
    let mut px = super::super::zeroed::<u8>(w * h * c)?;
    let warned = turbo.decode8(file, &mut px, w * c, layout).map_err(said)?;
    let mut got = page.rows(budget, &|y, out| {
        let row = &px[y * w * c..(y + 1) * w * c];
        match layout {
            Layout::Cmyk => plain(row, [2, 1, 0], see_through, out),
            _ => {
                out.chunks_exact_mut(3).zip(row.chunks_exact(c)).for_each(|(px, from)| px.copy_from_slice(&[from[c - 1], from[c / 2], from[0]]));
                true
            }
        }
    })?;
    got.warning = warned.map(|_| messages::DAMAGED_PART.to_string());
    Ok(got)
}
