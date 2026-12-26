//! Saving a picture that is too big for the memory (PHASE6_DESIGN 4.4, note of
//! P6-E1): one that the viewer holds reduced (`Store::open_held`, `Header::top`
//! over 0), or that was opened with `Store::open_to_save` and doesn't fit.
//!
//! One whose file can be read in bands, and is stored upright, is never held
//! at all: what is looked at of it is read as the new file is written
//! (`parts`). So is a small part cut out of a big one, however much memory there
//! is: that takes half the time and a tenth of the memory (a crop of 54 out of
//! 604 megapixels, 2026-12-22). Any other is loaded into a scratch file and saved
//! from there as from memory (`Store::frame_to_save`). Either way the file is let
//! go of before the new one takes its place, which may be the same.

use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use super::geometry::{is_level, radians};
use super::made::Whole;
use super::parts::Rows;
use super::progress::Stage;
use super::{steps, target, Job, Lost, Refusal, Request, Road, Saved};
use crate::budget::{ram_for_an_open, Budget};
use crate::error::Error;
use crate::store::{Fill, Header, Store};

/// `save` for a store that holds its picture reduced: the box and the size in
/// `req` are in the picture's own pixels, as there. It is opened anew, for its
/// full pixels.
pub(super) fn save(store: &Store, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    let budget = Budget { ram: req.ram.unwrap_or_else(ram_for_an_open), workers: req.threads.max(2) };
    let again = store.again_to_save(budget).map_err(Refusal::Load)?;
    super::save(&Arc::new(again), req, out, cancel)
}

/// Bytes of pixels from which a picture isn't loaded for less than half its rows.
const BIG: u64 = 64 << 20;

/// Whether `req` cuts a small part out of a big picture.
pub(super) fn small_part(h: &Header, req: &Request) -> bool {
    let rows = match req.box_ {
        None => return false,
        Some([_, _, _, high]) if is_level(req.angle) => high,
        Some([_, _, wide, high]) => {
            let turn = radians(req.angle);
            wide * turn.sin().abs() + high * turn.cos().abs()
        }
    };
    h.width as u64 * h.height as u64 * 3 > BIG && rows * 2.0 < h.height as f64
}

/// `save` for a picture that is read from its file as the new one is written,
/// if it can be.
pub(super) fn by_parts(store: &Store, req: &Request, out: &Path, cancel: &AtomicI32) -> Option<Result<Saved, Refusal>> {
    let written = store.by_parts(|fill| from_parts(store, fill, req, out, cancel))?;
    Some(written.and_then(|job| {
        let resampler = job.phases.resample_ms.map(|_| "dfv_core");
        job.finish(resampler)
    }))
}

/// All of it but for putting the new file in its place.
fn from_parts<'a>(store: &'a Store, fill: &dyn Fill, req: &'a Request, out: &'a Path, cancel: &'a AtomicI32) -> Result<Job<'a>, Refusal> {
    let h = store.header();
    let s = steps(h, req, out, req.ram, None)?;
    let mut job = Job::new(store, req, out, &s, cancel)?;
    job.phases.road = Road::Parts;
    let whole = Whole::Rows(Rows { fill, size: (h.width, h.height), unit: fill.unit(h.band_h).max(1) });
    let mut refused = None;
    let read = store.reading(|| {
        refused = job.make_and_write(&s, &whole, h.grey, Stage::all(req.progress.as_deref())).err();
        store.still(Ok::<(), Error>(()))
    });
    match (refused, read) {
        (Some(Refusal::Cancelled), _) => Err(Refusal::Cancelled),
        // (The file itself was cut short while it was read.)
        (None, Err(e)) => {
            target::remove(&job.part);
            Err(Refusal::Load(e))
        }
        (_, Err(e)) => Err(Refusal::Load(e)),
        (Some(refusal), _) => Err(refusal),
        (None, Ok(())) => {
            // (Of the rows that this save needed. What isn't there isn't lost.)
            if fill.opaque() {
                job.lost.retain(|l| *l != Lost::Transparency);
            }
            Ok(job)
        }
    }
}
