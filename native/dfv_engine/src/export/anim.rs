//! Several pictures in one file: item F15 fills this in. A GIF, WebP or APNG
//! that moves, a TIFF or PDF of many pages.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;

use super::{NotYet, Refusal, Request, Saved};
use crate::anim::Frames;
use crate::how::How;

/// Where the pictures come from.
pub enum Source<'a> {
    /// One moving picture, from its first frame on.
    Frames(&'a mut dyn Frames),
    /// Pages of one file or of many, each opened when its turn comes.
    Pages(&'a [(PathBuf, How)]),
}

/// Write them all to `out` in `req`'s format, whose row in `extra::TABLE`
/// says what it `keeps` of several. Size, colour and quality in `req` hold for
/// each picture. (The other way, pages to files, is one `export` a page.)
pub fn export_many(from: Source, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    let _ = (from, out, cancel);
    Err(Refusal::NotYet(NotYet::Format(req.fmt.name())))
}
