//! BMP: 24 bits a pixel, uncompressed, the bottom row first; the file 1.1.0
//! writes (`formats.write_raw`), byte for byte.

use super::pnm::{start, too_big, write_rows, Picture};
use super::{Out, Page};
use crate::export::Refusal;
use crate::text::round_half_even;

pub const READY: bool = true;

/// The bytes before the pixels: a BITMAPFILEHEADER and a BITMAPINFOHEADER.
const HEADER: u32 = 54;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    let pixels = p.bytes()?;
    // Every row is a multiple of four bytes. The format holds sizes in 32
    // bits (and the sides in 31: any wider picture passes 4 GB).
    let row = (p.w * 3).next_multiple_of(4);
    let Ok(size) = u32::try_from(HEADER as u64 + row as u64 * p.h as u64) else {
        return Err(too_big(&p, "BMP can't hold more than 4 GB of pixels"));
    };
    let per_metre = round_half_even(page.ppi / 0.0254).clamp(0.0, i32::MAX as f64) as u32;
    let mut head = [0; HEADER as usize];
    head[..2].copy_from_slice(b"BM");
    let fields =
        [size, 0, HEADER, 40, p.w as u32, p.h, 1 | 24 << 16, 0, size - HEADER, per_metre, per_metre, 0, 0];
    for (bytes, field) in head[2..].as_chunks_mut().0.iter_mut().zip(fields) {
        *bytes = field.to_le_bytes();
    }
    start(out, &head)?;
    write_rows(page, out, p.h, row, true, &|y, dst| {
        let (row, padding) = dst.split_at_mut(p.w * 3);
        swap::<3>(p.row(pixels, y), row);
        padding.fill(0);
    })
}

/// Red and blue changed places in pixels of `N` bytes.
#[inline(never)]
pub(super) fn swap<const N: usize>(src: &[u8], dst: &mut [u8]) {
    for (d, s) in dst.as_chunks_mut::<N>().0.iter_mut().zip(src.as_chunks::<N>().0) {
        *d = *s;
        (d[0], d[2]) = (s[2], s[0]);
    }
}
