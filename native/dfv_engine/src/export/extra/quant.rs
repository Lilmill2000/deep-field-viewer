//! A picture's colours brought down to a palette, for GIF, XPM and the like:
//! item W2 fills this in (its own choice of colours, with dithering, on all
//! cores).

use std::sync::atomic::AtomicI32;

use crate::export::geometry::View;
use crate::export::{NotYet, Refusal};

/// A picture of at most 256 colours.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indexed {
    pub palette: Vec<[u8; 3]>,
    /// One number into `palette` a pixel, rows packed.
    pub pixels: Vec<u8>,
}

/// `view` with at most `colours` colours (2 to 256). `cancel` other than 0:
/// stop, with `Refusal::Cancelled`.
pub fn to_palette(view: &View, colours: usize, threads: usize, cancel: &AtomicI32) -> Result<Indexed, Refusal> {
    let _ = (view, colours, threads, cancel);
    Err(Refusal::NotYet(NotYet::Format("GIF")))
}
