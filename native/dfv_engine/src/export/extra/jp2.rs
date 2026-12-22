//! JPEG 2000, on OpenJPEG: item W4 fills this in; E6 adds RGBA and 16 bit.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// W4 turns this on.
pub const READY: bool = false;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("jp2"))
}
