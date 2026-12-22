//! HEIC and, where flashraw doesn't read it, camera RAW by macOS' own ImageIO:
//! item F11 fills this in (PHASE6_DESIGN 5.1 and 5.2). `heif.rs` says what it
//! offers.

use std::sync::atomic::AtomicI32;

use super::heif::HeicFacts;
use super::{later, Decoded, Refused};
use crate::budget::Budget;
use crate::error::Error;
use crate::messages;
use crate::store::{Header, RowsDone};

/// What `how` calls the reader.
pub(super) const NAME: &str = "ImageIO";

/// Whether it can be used on this PC: F11 turns it on.
pub(super) fn ready() -> bool {
    false
}

/// A picture whose boxes foresaw it, into the frame's rows, telling `rows` as
/// they are done.
pub(super) fn heic_into(_data: &[u8], _facts: &HeicFacts, _out: &mut [u8], _cancel: &AtomicI32, _rows: &dyn RowsDone) -> Result<(), Error> {
    Err(missing())
}

/// Any other picture, at open, and its label ("HEIC").
pub(super) fn heic_at_open(_data: &[u8], _header: &Header, _budget: Budget) -> Result<(Decoded, String), Error> {
    Err(missing())
}

fn missing() -> Error {
    Error::unreadable(messages::not_here_yet("HEIC", "macOS", "it can't use macOS' ImageIO"), Vec::<String>::new()).final_()
}

/// A camera RAW, and its `how`.
pub(super) fn read_raw(_data: &[u8], _ext: &str, _budget: Budget) -> Result<(Decoded, String), Refused> {
    Err(later("this version doesn't use macOS' ImageIO yet"))
}
