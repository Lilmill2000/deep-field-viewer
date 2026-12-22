//! Pictures read for the rich road: PNG and TIFF by item E4, WebP, AVIF, JPEG
//! XL and JPEG 2000 by E6.

use std::path::Path;
use std::sync::atomic::AtomicI32;

use super::Picture;
use crate::budget::Budget;
use crate::error::Error;
use crate::how::How;
use crate::sniff::Kind;

/// The file's picture with its transparency and all its bits, upright; None
/// when it has no more than the plain road carries, or must be brightened to
/// be seen at all (then it is saved as shown).
pub fn read(path: &Path, kind: Kind, how: How, budget: Budget, cancel: &AtomicI32) -> Result<Option<Picture>, Error> {
    let _ = (path, kind, how, budget, cancel);
    Ok(None)
}
