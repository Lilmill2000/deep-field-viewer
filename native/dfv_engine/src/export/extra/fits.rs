//! FITS, an 8-bit RGB cube: item W1 fills this in.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// W1 turns this on.
pub const READY: bool = false;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("fits"))
}
