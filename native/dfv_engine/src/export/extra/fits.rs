//! FITS: an 8-bit cube of three planes, red, green and blue, each with its
//! bottom row first as the format has it; the file 1.1.0 writes
//! (`formats.write_fits`), byte for byte.

use super::pnm::{each, start, write_pieces, Cut, Picture};
use super::{Out, Page};
use crate::export::Refusal;

pub const READY: bool = true;

/// Header and pixels each fill whole blocks of this many bytes.
const BLOCK: u64 = 2880;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    let (pixels, w, h) = (p.bytes()?, p.w, p.h);
    // Cards of 80 characters, filled up with spaces to a block.
    let head = format!(
        "{:80}{:80}{:80}NAXIS1  = {w:>20}{:50}NAXIS2  = {h:>20}{:50}{:80}{:80}{:2320}",
        "SIMPLE  =                    T / conforms to the FITS standard",
        "BITPIX  =                    8 / 8-bit unsigned",
        "NAXIS   =                    3",
        "",
        "",
        "NAXIS3  =                    3 / red, green, blue",
        // Said outright, for the readers that otherwise have to guess.
        "ROWORDER= 'BOTTOM-UP'          / the first row stored is the bottom one",
        "END",
    );
    start(out, head.as_bytes())?;
    // Plane by plane, each in the same bands.
    let cut = Cut::new(h, w);
    let bands = cut.bands();
    write_pieces(page, out, 3 * bands, cut.rows() * w, &|k, buf| {
        let (plane, band) = (k / bands, cut.band(k % bands));
        let done = (plane as u64 * h as u64 + band.end as u64) / 3;
        buf.resize(band.len() * w, 0);
        for (y, dst) in band.zip(buf.chunks_exact_mut(w)) {
            // (A shift, since it is made for many pixels at once; an index isn't.)
            each(p.row(pixels, h - 1 - y).as_chunks::<3>().0, dst, |[r, g, b]| {
                [(u32::from_le_bytes([r, g, b, 0]) >> (8 * plane)) as u8]
            });
        }
        done as u32
    })?;
    let size = 3 * w as u64 * h as u64;
    start(out, &vec![0; (size.next_multiple_of(BLOCK) - size) as usize])
}
