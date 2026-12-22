//! Saving a picture that is held reduced (`Store::open_held`, `Header::top`
//! over 0): item E1 fills this in. Its full pixels are read again from the
//! file, in bands through `Store::region_reader`, or unpacked to a scratch
//! file by a reader that can't give bands; `export` calls this for such a store.
#![allow(dead_code)] // (until E1 calls it)

use std::path::Path;
use std::sync::atomic::AtomicI32;

use super::{NotYet, Refusal, Request, Saved};
use crate::store::Store;

/// `export` for a store held reduced: the box and the size in `req` are in the
/// picture's own pixels, as there.
pub(super) fn export(store: &Store, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    let _ = (store, req, out, cancel);
    Err(Refusal::NotYet(NotYet::Memory))
}
