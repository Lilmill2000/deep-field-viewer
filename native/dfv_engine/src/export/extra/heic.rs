//! HEIC, where the system has an encoder (macOS; Windows with the extension):
//! item W5 fills this in. `READY` stays off where there is none.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// W5 turns this on.
pub const READY: bool = false;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("heic"))
}
