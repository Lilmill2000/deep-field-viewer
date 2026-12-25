//! IFF ILBM, the pictures of the Amiga, and PBM, those of Deluxe Paint on the
//! PC: 1 to 8 planes with a table of colours, the half-bright and the hold-and-
//! modify kind of them too, or 24 or 32 planes of red, green, blue and an opacity;
//! plain or packed (ByteRun1). A mask that has a plane of its own is an opacity.
//! A colour that is only said to be see-through is shown: paint programs named one
//! in every picture. As EA IFF 85's "ILBM" has it, but for colours whose lower
//! four bits are all 0, which the first Amigas couldn't show: 15 of 15 is white.

use super::super::legacy::rows::{be16, be32, Page};
use super::super::{zeroed, Read};
use crate::budget::Budget;
use crate::small::said;

const NAME: &str = "IFF";

pub fn is(head: &[u8]) -> bool {
    head.starts_with(b"FORM") && matches!(head.get(8..12), Some(b"ILBM" | b"PBM "))
}

/// What `CAMG` says of how the Amiga showed it.
const HALF_BRIGHT: usize = 0x80;
const HOLD_AND_MODIFY: usize = 0x800;

pub fn read(data: &[u8], budget: Budget) -> Read {
    let (mut head, mut table, mut body, mut mode, mut at) = (None, &data[..0], None, 0, 12);
    while let (Some(name), Some(len), None) = (data.get(at..at + 4), be32(data, at + 4), body) {
        let part = &data[at + 8..data.len().min(at + 8 + len)];
        match name {
            b"BMHD" => head = part.first_chunk::<20>(),
            b"CMAP" => table = part,
            b"CAMG" => mode = be32(part, 0).unwrap_or(0),
            b"BODY" => body = Some(part),
            _ => {}
        }
        at += 8 + len.next_multiple_of(2);
    }
    let (Some(head), Some(body)) = (head, body) else { return Err(said("it has no picture")) };
    let chunky = &data[8..12] == b"PBM ";
    let (w, h) = (be16(head, 0).unwrap_or(0), be16(head, 2).unwrap_or(0));
    let (planes, masked, packed) = (head[8] as usize, head[9] == 1 && !chunky, head[10]);
    if !matches!(planes, 1..=8 | 24 | 32) || chunky && planes != 8 || packed > 1 {
        return Err(said(format!("{planes} planes, packed in the way {packed}")));
    }
    let colours = colours(table, planes, mode);
    let hold = (mode & HOLD_AND_MODIFY != 0 && (5..=8).contains(&planes) && !table.is_empty()).then_some(if planes > 6 { 6 } else { 4 });

    let line = if chunky { w.next_multiple_of(2) } else { w.div_ceil(16) * 2 * (planes + masked as usize) };
    let need = line as u128 * h as u128;
    let need = if packed == 1 { need.div_ceil(64) } else { need };
    let see_through = masked || planes == 32;
    // (Of a packed one, what is there is shown.)
    let page = Page::new(w, h, 3 + see_through as usize, budget, NAME, body.len(), need)?;
    let (mut from, mut row, mut numbers) = (ByteRun { data: body, left: 0, value: None }, zeroed::<u8>(line)?, zeroed::<u32>(w)?);
    page.rows_in_order(&mut |y, out| {
        let whole = if packed == 1 {
            from.fill(&mut row)
        } else {
            row.copy_from_slice(&body[y * line..][..line]);
            true
        };
        if chunky {
            numbers.iter_mut().zip(&row).for_each(|(n, v)| *n = *v as u32);
        } else {
            numbers.fill(0);
            for (p, plane) in row.chunks_exact(w.div_ceil(16) * 2).take(planes).enumerate() {
                for (eight, bits) in numbers.chunks_mut(8).zip(plane) {
                    eight.iter_mut().enumerate().for_each(|(x, n)| *n |= ((bits >> (7 - x) & 1) as u32) << p);
                }
            }
        }
        let size = 3 + see_through as usize;
        let mut last = colours[0];
        for (px, &n) in out.chunks_exact_mut(size).zip(&numbers) {
            last = match hold {
                _ if planes > 8 => [n as u8, (n >> 8) as u8, (n >> 16) as u8],
                Some(bits) if n >> bits > 0 => {
                    let v = ((n & ((1 << bits) - 1)) << (8 - bits)) as u8;
                    let mut held = last;
                    held[[2, 0, 1][(n >> bits) as usize - 1]] = v | v >> bits;
                    held
                }
                _ => colours[n as usize],
            };
            px[..3].copy_from_slice(&last);
            if planes == 32 {
                px[3] = (n >> 24) as u8;
            }
        }
        if masked {
            let mask = &row[w.div_ceil(16) * 2 * planes..];
            out.chunks_exact_mut(size).enumerate().filter(|(x, _)| mask[x / 8] >> (7 - x % 8) & 1 == 0).for_each(|(_, px)| px[3] = 0);
            if planes != 32 {
                out.chunks_exact_mut(size).enumerate().filter(|(x, _)| mask[x / 8] >> (7 - x % 8) & 1 == 1).for_each(|(_, px)| px[3] = 255);
            }
        }
        whole
    })
}

/// The colours of all numbers there can be; greys when there is no table.
fn colours(table: &[u8], planes: usize, mode: usize) -> [[u8; 3]; 256] {
    let own = table.as_chunks::<3>().0;
    let mut all = [[0; 3]; 256];
    if own.is_empty() {
        let most = (1usize << planes.min(8)) - 1;
        all.iter_mut().enumerate().for_each(|(i, c)| *c = [(i.min(most) * 255 / most) as u8; 3]);
        return all;
    }
    all.iter_mut().zip(own).for_each(|(c, own)| *c = *own);
    if table.iter().all(|v| v & 15 == 0) {
        all.as_flattened_mut().iter_mut().for_each(|v| *v |= *v >> 4);
    }
    // Numbers from 32 on are the first 32 at half their brightness.
    if planes == 6 && mode & HOLD_AND_MODIFY == 0 && (mode & HALF_BRIGHT != 0 || own.len() <= 32) {
        for i in 32..64 {
            all[i] = all[i - 32].map(|v| v >> 1);
        }
    }
    all
}

/// ByteRun1, as a Macintosh packs its pictures too: 0 to 127, and one more bytes
/// than that as they are; 129 to 255, and the next one 257 less that many times.
pub struct ByteRun<'a> {
    pub data: &'a [u8],
    /// What is left of a run, and what is repeated in it.
    pub left: usize,
    pub value: Option<u8>,
}

impl ByteRun<'_> {
    /// The next bytes; false, and zeroes, where they end.
    pub fn fill(&mut self, mut out: &mut [u8]) -> bool {
        while !out.is_empty() {
            if self.left == 0 {
                (self.left, self.value, self.data) = match *self.data {
                    [n, ref rest @ ..] if n < 128 => (n as usize + 1, None, rest),
                    [128, ref rest @ ..] => (0, None, rest),
                    [n, v, ref rest @ ..] => (257 - n as usize, Some(v), rest),
                    _ => {
                        out.fill(0);
                        return false;
                    }
                };
                continue;
            }
            let some = self.left.min(out.len());
            let (now, later) = out.split_at_mut(some);
            match self.value {
                Some(v) => now.fill(v),
                None => {
                    let there = some.min(self.data.len());
                    now[..there].copy_from_slice(&self.data[..there]);
                    self.data = &self.data[there..];
                    if there < some {
                        now[there..].fill(0);
                        later.fill(0);
                        self.left = 0;
                        return false;
                    }
                }
            }
            (self.left, out) = (self.left - some, later);
        }
        true
    }
}
