//! ICO, a square 256 px icon as 1.1.0 makes it: item W2 fills this in.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// W2 turns this on.
pub const READY: bool = false;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("ico"))
}
