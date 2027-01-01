//! Sun raster (.ras): Pillow's `SunImagePlugin` and `SunRleDecode.c`, but for
//! where they go wrong (GATE1 1.4 item 43): of 32 bits the first byte is the one
//! that means nothing, the rows of a packed file are filled up to an even length
//! as those of the others are, and a 1-bit picture may have two colours of its own.

use std::sync::Arc;

use super::super::{incomplete, Read};
use super::rows::{at_a_time, be32, indexed, later, planar_palette, room, BLACK_WHITE};
use crate::budget::Budget;
use crate::mapped::Mapped;
use crate::small::said;

pub const READY: bool = true;
const NAME: &str = "Sun raster";
const HEAD: usize = 32;

pub fn read(file: &Arc<Mapped>, budget: Budget) -> Read {
    let data: &[u8] = file;
    let field = |i: usize| be32(data, i * 4).ok_or_else(|| incomplete(NAME, data.len() as u64, HEAD as u128));
    let (w, h, depth, layout, map, map_len) = (field(1)?, field(2)?, field(3)?, field(5)?, field(6)?, field(7)?);
    if !matches!(depth, 1 | 4 | 8 | 24 | 32) || layout > 5 {
        return Err(said(format!("{depth} bits a pixel, layout {layout}")));
    }
    // Rows of whole 16-bit numbers. A packed run makes 256 bytes of 3.
    let line = (w * depth).div_ceil(16) * 2;
    let packed = layout == 2;
    let at = (HEAD + map_len).min(data.len());
    let need = line as u128 * h as u128;
    let need = if packed { need.div_ceil(86) } else { need };
    room(w, h, 3, budget, NAME, data.len() - at, need)?;
    let own = if map == 1 && depth <= 8 { planar_palette(&data[HEAD..at]) } else { Vec::new() };
    let grey = own.is_empty() && matches!(depth, 4 | 8);

    let row = move |from: &[u8], out: &mut [u8]| {
        match depth {
            8 if grey => out.copy_from_slice(&from[..w]),
            4 if grey => return indexed(from, 4, &std::array::from_fn::<_, 16, _>(|i| [i as u8 * 17]), out),
            1 if own.is_empty() => return indexed(from, 1, &[BLACK_WHITE[1], BLACK_WHITE[0]], out),
            1 | 4 | 8 => return indexed(from, depth, &own, out),
            24 if layout == 3 => out.copy_from_slice(&from[..w * 3]),
            24 => turned(from.as_chunks::<3>().0, out, |&[b, g, r]| [r, g, b]),
            _ if layout == 3 => turned(from.as_chunks::<4>().0, out, |&[_, r, g, b]| [r, g, b]),
            _ => turned(from.as_chunks::<4>().0, out, |&[_, b, g, r]| [r, g, b]),
        }
        true
    };
    // Where each thread begins in a packed file: the rows before are passed over.
    let (some, mut from) = (at_a_time(w * 3), Packed { at, left: 0, value: 0 });
    let mut starts = vec![from];
    for _ in 1..if packed { h.div_ceil(some) } else { 1 } {
        from.pull(data, line * some, None);
        starts.push(from);
    }
    let file = file.clone();
    let begin = move |first: usize| (starts[if packed { first / some } else { 0 }], vec![0; if packed { line } else { 0 }]);
    Ok(later((w, h, grey), begin, move |(from, unpacked), y, out| {
        if packed {
            return from.pull(&file, line, Some(unpacked)) & row(unpacked, out);
        }
        row(&file[at + y * line..][..line], out)
    }))
}

fn turned<const N: usize>(from: &[[u8; N]], out: &mut [u8], turn: impl Fn(&[u8; N]) -> [u8; 3]) {
    out.as_chunks_mut::<3>().0.iter_mut().zip(from).for_each(|(px, from)| *px = turn(from));
}

/// Where one is in a packed file: 80 n v is n + 1 times v, 80 00 is 80, and all
/// else is itself.
#[derive(Clone, Copy)]
struct Packed {
    at: usize,
    /// What was left of a run.
    left: usize,
    value: u8,
}

impl Packed {
    /// The next `n` bytes, into `out` or passed over; whether there were as many.
    fn pull(&mut self, data: &[u8], n: usize, mut out: Option<&mut [u8]>) -> bool {
        let mut x = 0;
        while x < n {
            if self.left == 0 {
                (self.left, self.value, self.at) = match data[self.at..] {
                    [0x80, 0, ..] => (1, 0x80, self.at + 2),
                    [0x80, n, value, ..] => (n as usize + 1, value, self.at + 3),
                    [0x80, ..] | [] => {
                        out.into_iter().for_each(|out| out[x..].fill(0));
                        return false;
                    }
                    _ => (0, 0, self.at),
                };
            }
            let (run, plain) = (self.left.min(n - x), &data[self.at..data.len().min(self.at + n - x)]);
            let plain = if run > 0 { &[] } else { &plain[..plain.iter().position(|&b| b == 0x80).unwrap_or(plain.len())] };
            let to = x + run + plain.len();
            match out.as_mut().map(|out| &mut out[x..to]) {
                Some(out) if run > 0 => out.fill(self.value),
                Some(out) => out.copy_from_slice(plain),
                None => {}
            }
            (x, self.left, self.at) = (to, self.left - run, self.at + plain.len());
        }
        true
    }
}
