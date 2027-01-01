//! TGA: true colour, uncompressed, 24 bits a pixel, or 32 with opacity, and
//! the footer of TGA 2.0. The bottom row comes first and the "top down" flag
//! is clear: the format's own order, which readers that don't look at the flag
//! get right too. A 24-bit file is the one 1.1.0 writes, byte for byte.

use super::bmp::swap;
use super::pnm::{start, write_rows, Picture};
use super::{Out, Page};
use crate::export::formats::{check_size, save};
use crate::export::Refusal;

pub const READY: bool = true;

/// No extension area, no developer area, and the signature.
const FOOTER: &[u8; 26] = b"\0\0\0\0\0\0\0\0TRUEVISION-XFILE.\0";

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, true)?;
    let samples = p.bytes()?;
    // (The sides are held in 16 bits.)
    check_size(save("tga").expect("a save format"), p.w as u64, p.h as u64, None).map_err(Refusal::Words)?;
    let alpha = p.channels == 4;
    let ([w0, w1], [h0, h1]) = ((p.w as u16).to_le_bytes(), (p.h as u16).to_le_bytes());
    let (bits, flags) = if alpha { (32, 8) } else { (24, 0) };
    // No name, no palette, type 2 (true colour), the origin at 0, 0.
    start(out, &[0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, w0, w1, h0, h1, bits, flags])?;
    write_rows(page, out, p.h, p.w * p.channels, true, &|y, dst| {
        let src = p.row(samples, y);
        if alpha {
            swap::<4>(src, dst)
        } else {
            swap::<3>(src, dst)
        }
    })?;
    start(out, FOOTER)
}
