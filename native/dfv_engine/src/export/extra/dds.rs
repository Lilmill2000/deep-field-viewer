//! DDS (Microsoft's "Programming Guide for DDS"), uncompressed and without
//! smaller copies: 24 bits a pixel, or 32 with opacity, the top row first.

use super::bmp::swap;
use super::pnm::{start, write_rows, Picture};
use super::{Out, Page};
use crate::export::Refusal;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, true)?;
    let pixels = p.bytes()?;
    let row = p.w * p.channels;
    let alpha = p.channels == 4;
    let mut head = [0; 128];
    head[..4].copy_from_slice(b"DDS ");
    let fields = [
        // The header's length; what is said in it: the sides, a row's bytes, how a pixel is made.
        (4, 124),
        (8, 0x100f),
        (12, p.h),
        (16, p.w as u32),
        (20, row as u32),
        // The same for how a pixel is made: red, green and blue (and opacity), and which bits are whose.
        (76, 32),
        (80, if alpha { 0x41 } else { 0x40 }),
        (88, p.channels as u32 * 8),
        (92, 0x00ff_0000),
        (96, 0x0000_ff00),
        (100, 0x0000_00ff),
        (104, if alpha { 0xff00_0000 } else { 0 }),
        // A picture.
        (108, 0x1000),
    ];
    for (at, v) in fields {
        head[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    start(out, &head)?;
    // (Its pixels are ready long before the disk has them: more threads only hold more.)
    let page = &Page { threads: page.threads.min(2), ..*page };
    write_rows(page, out, p.h, row, false, &|y, dst| {
        if alpha { swap::<4>(p.row(pixels, y), dst) } else { swap::<3>(p.row(pixels, y), dst) }
    })
}
