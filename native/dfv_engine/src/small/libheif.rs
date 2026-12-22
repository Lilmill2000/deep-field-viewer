//! HEIC by the system's own libheif, loaded at run time when it is there:
//! item F11 fills this in (PHASE6_DESIGN 5.1: the road of Linux while no HEVC
//! decoder may come with the program). `heif.rs` says what it offers.

use std::sync::atomic::AtomicI32;

use super::heif::HeicFacts;
use super::Decoded;
use crate::budget::Budget;
use crate::error::Error;
use crate::messages;
use crate::store::{Header, RowsDone};

/// What `how` calls the reader.
pub(super) const NAME: &str = "libheif";

/// Whether it can be used on this PC: with F11, whether the library could be
/// loaded, looked up once.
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
    Error::unreadable(messages::not_here_yet("HEIC", "Linux", "it can't use the system's libheif"), Vec::<String>::new()).final_()
}
