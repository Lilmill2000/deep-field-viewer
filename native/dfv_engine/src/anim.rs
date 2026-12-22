//! The frames of a moving picture, one after the other: GIF and WebP by item
//! F8, APNG, AVIF and JPEG XL by F8b. The player (V14) shows them and F15
//! writes them. Only the frame shown and the one before it are held.

use std::path::Path;

use crate::budget::Budget;
use crate::error::Error;
use crate::sniff::Kind;

/// What is known of a moving picture before its first frame is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    /// How many frames there are, when the file says it without being decoded.
    pub frames: Option<u32>,
    /// How often it plays; 0: for ever.
    pub loops: u32,
    /// Some pixels may be see-through.
    pub alpha: bool,
    pub icc: Option<Vec<u8>>,
}

/// A moving picture, read from its first frame to its last.
pub trait Frames: Send {
    fn info(&self) -> &Info;

    /// Draw the next frame over all of `canvas` (RGBA, 8 bit, not
    /// premultiplied, `width * height * 4` bytes) and give how long it is
    /// shown, in milliseconds; None after the last one. The reader keeps what
    /// it needs of the frame before: `canvas` may be another buffer each time.
    fn next(&mut self, canvas: &mut [u8]) -> Result<Option<u32>, Error>;

    /// Back to before the first frame.
    fn rewind(&mut self) -> Result<(), Error>;
}

/// The frames of the file, or None when it holds a single picture (or is of a
/// kind whose frames aren't read yet).
pub fn open(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Box<dyn Frames>>, Error> {
    let _ = (path, kind, budget);
    Ok(None)
}
