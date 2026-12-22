//! CCITT fax pages, as TIFF holds them: item F3 fills this in, and F6 calls it
//! from the TIFF reader (PHASE6_DESIGN 5.3).

use crate::error::Error;

/// Which of the fax codings a strip is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coding {
    /// Rows of run lengths, each starting on a whole byte, with no marks
    /// between them (TIFF compression 2).
    Rle,
    /// Group 3 (TIFF compression 3); `two_d`: rows may refer to the row above
    /// (bit 0 of T4Options).
    G3 { two_d: bool },
    /// Group 4 (TIFF compression 4).
    G4,
}

/// What the tags say of a strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fax {
    pub coding: Coding,
    pub width: u32,
    pub rows: u32,
    /// The first pixel is in a byte's lowest bit (FillOrder 2).
    pub lsb_first: bool,
}

/// Decode a strip into `out`: 1 bit a pixel, the first pixel in a byte's
/// highest bit, 1 for black; `rows` rows of `width.div_ceil(8)` bytes, given
/// in white (0). Gives the rows decoded: fewer than asked for when the data
/// ends or breaks, and the caller says what that means for the picture.
pub fn decode(data: &[u8], fax: Fax, out: &mut [u8]) -> Result<u32, Error> {
    let _ = (data, fax, out);
    Err(Error::value("fax compression isn't read yet"))
}
