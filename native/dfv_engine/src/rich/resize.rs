//! The rich road's resizer: item E2 fills this in. One general one, in 32-bit
//! float on all cores, with the colours multiplied by the opacity while it
//! works, so that see-through edges get no dark rims.

use std::sync::atomic::AtomicI32;

use super::Picture;
use crate::error::Error;

/// The part `[x, y, w, h]` of `from`, in its pixels and parts of pixels (as
/// `geometry::ResizeCall::crop`), as `out_w` x `out_h` pixels of the same kind
/// of samples. `linear`: in linear light, as the plain road's resizer.
/// `cancel` other than 0: stop, with the Cancelled error.
pub fn resize(
    from: &Picture,
    part: [f64; 4],
    out_w: u32,
    out_h: u32,
    linear: bool,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<Picture, Error> {
    let _ = (from, part, out_w, out_h, linear, threads, cancel);
    Err(Error::value("this resizer isn't built yet"))
}
