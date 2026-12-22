//! The PPM family, uncompressed: item W1 fills this in; 16 bit, float and
//! RGBA (PAM) come with E5.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// W1 turns this on, for all four.
pub const READY: bool = false;

pub fn ppm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("ppm"))
}

/// Grey: the picture's brightness.
pub fn pgm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("pgm"))
}

pub fn pam(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("pam"))
}

/// Float samples, 1.0 for white.
pub fn pfm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("pfm"))
}
