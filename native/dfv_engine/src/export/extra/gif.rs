//! GIF, one frame: item W2 fills this in, with the colours of `quant`. F15 adds
//! the frames of an animation.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// W2 turns this on.
pub const READY: bool = false;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("gif"))
}
