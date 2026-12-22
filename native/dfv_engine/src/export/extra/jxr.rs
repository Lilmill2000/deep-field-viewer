//! JPEG XR, by the library that F9 chooses: item F12 fills this in.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// F12 turns this on.
pub const READY: bool = false;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("jxr"))
}
