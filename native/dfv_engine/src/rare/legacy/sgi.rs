//! SGI (.sgi, .rgb, .bw): Pillow's `SgiImagePlugin` and `SgiRleDecode.c`, and
//! grey with an opacity (two channels), which Pillow refuses.
//!
//! The planes lie one after the other, each from its bottom row up. Packed
//! (RLE), every row of every plane has its place and length in two tables after
//! the header, and is packed on its own.

use std::sync::Arc;

use super::super::{dropped, Read};
use super::rows::{be16, be32, from_planes, later, room};
use crate::budget::Budget;
use crate::mapped::Mapped;
use crate::small::{said, Refused};
use crate::sniff::Kind;

pub const READY: bool = true;
const NAME: &str = "SGI";
const HEAD: usize = 512;

/// What the header says.
#[derive(Clone, Copy)]
struct Sgi {
    w: usize,
    h: usize,
    planes: usize,
    /// Bytes of a number.
    bytes: usize,
    rle: bool,
}

pub fn read(file: &Arc<Mapped>, budget: Budget) -> Read {
    let data: &[u8] = file;
    let field = |i: usize| be16(data, 4 + 2 * i).unwrap_or(0);
    let (rle, bytes) = (data.get(2) == Some(&1), data.get(3).map_or(0, |&b| b as usize));
    let (dim, w) = (field(0), field(1));
    let h = field(2).max((dim == 1) as usize);
    let planes = if dim < 3 { 1 } else { field(3) };
    if !(1..=2).contains(&bytes) || !(1..=4).contains(&planes) {
        return Err(said(format!("{planes} channels of {bytes} bytes")));
    }
    if be32(data, 104).is_some_and(|map| map != 0) {
        return Err(dropped(Kind::Sgi, "colour-mapped SGI"));
    }
    let sgi = Sgi { w, h, planes, bytes, rle };
    // Two tables have 4 bytes for each packed row.
    let need = if rle { HEAD + h * planes * 8 + sgi.runs() } else { HEAD + w * h * planes * bytes };
    room(w, h, 3, budget, NAME, data.len(), need as u128)?;
    if !(0..h * planes).all(|row| sgi.place(data, row).is_some()) {
        return Err(Refused::Error(crate::error::Error::damaged(crate::messages::INCOMPLETE)));
    }
    let file = file.clone();
    let mut got = later((w, h, planes < 3), move |_| vec![0; w * planes], move |high, y, out| sgi.row(&file, y, high, out));
    got.bits = Some(8 * bytes as u8);
    Ok(got)
}

impl Sgi {
    /// The least that a packed row takes: a length of up to 127 and its value for
    /// so many numbers.
    fn runs(self) -> usize {
        self.w.div_ceil(127) * 2 * self.bytes
    }

    /// A row of a plane, as the file has it.
    fn place(self, data: &[u8], row: usize) -> Option<&[u8]> {
        if !self.rle {
            let line = self.w * self.bytes;
            return data.get(HEAD + row * line..)?.get(..line);
        }
        let (at, len) = (be32(data, HEAD + row * 4)?, be32(data, HEAD + (self.h * self.planes + row) * 4)?);
        data.get(at..at + len).filter(|_| len >= self.runs())
    }

    /// A row of the picture. `high`: room for its numbers.
    fn row(self, data: &[u8], y: usize, high: &mut [u8], out: &mut [u8]) -> bool {
        let rows: [&[u8]; 4] = std::array::from_fn(|p| if p < self.planes { self.place(data, p * self.h + self.h - 1 - y).unwrap_or(&[]) } else { &[] });
        if !self.rle && self.bytes == 1 {
            return from_planes(&rows[..self.planes], out);
        }
        // What is shown of 16 bits are the high ones (`tone::to_rgb8`).
        let mut whole = true;
        for (to, from) in high.chunks_exact_mut(self.w).zip(rows) {
            if self.rle {
                to.fill(0);
                whole &= unpack(from, self.bytes, to);
            } else {
                to.iter_mut().zip(from.chunks_exact(2)).for_each(|(o, v)| *o = v[0]);
            }
        }
        let rows: [&[u8]; 4] = std::array::from_fn(|p| high.get(p * self.w..(p + 1) * self.w).unwrap_or(&[]));
        from_planes(&rows[..self.planes], out) && whole
    }
}

/// The high bytes of a packed row of numbers of `bytes` bytes: a number whose
/// low 7 bits say how many follow, as they are (with the 8th bit) or as one that
/// is repeated. Whether they fill the row.
fn unpack(from: &[u8], bytes: usize, out: &mut [u8]) -> bool {
    let (mut numbers, mut left) = (from.chunks_exact(bytes), out);
    while !left.is_empty() {
        let count = numbers.next().map_or(0, |n| n[bytes - 1]);
        let n = (count & 0x7F) as usize;
        if n == 0 || n > left.len() {
            return false;
        }
        let (run, rest) = left.split_at_mut(n);
        left = rest;
        if count & 0x80 == 0 {
            let Some(value) = numbers.next() else { return false };
            run.fill(value[0]);
        } else {
            if numbers.len() < n {
                return false;
            }
            run.iter_mut().zip(&mut numbers).for_each(|(o, v)| *o = v[0]);
        }
    }
    true
}
