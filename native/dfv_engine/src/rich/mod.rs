//! The rich road (PHASE6_DESIGN 6.3): pictures with transparency or more than
//! 8 bits, taken only when the source has it and the target keeps it.
//! Everything else goes the plain road, 8-bit RGB, which this doesn't touch.
//! Item E2 fills in `picture` and `resize`, E4 `read`; E5 chooses the road.

pub(crate) mod change;
pub mod picture;
pub(crate) mod rare;
pub mod read;
pub mod resize;

pub use picture::{Picture, Samples};
pub(crate) use read::Got;
pub use read::More;
