//! A camera RAW: some rows of the sensor's samples at a time, in any order, where its file
//! gives them so (uncompressed, strips, tiles); else all samples are held once, two bytes
//! each, and developed some rows at a time (flashraw's `Bands`, which is DFV's own). The
//! pixels are those of the whole development, with the lens correction that has.

use std::sync::atomic::AtomicI32;

use super::{At, Found, Rows, Source};
use crate::error::Error;
use crate::raw::{self, ByRows};
use crate::store::Order;

pub(super) fn find(from: &Source) -> Option<Found> {
    let shape = raw::shape_of(&from.data, &crate::sniff::extension(&from.file))?;
    let (w, h) = (shape.width, shape.height);
    if !from.wants(w, h) {
        return None;
    }
    // As many rows at a time as keep every thread busy, or as there is room for.
    let most = (from.threads * 64).next_power_of_two().clamp(128, 512);
    // (Before the samples are unpacked by one thread, which takes longer; and that before
    // fewer threads develop them. Each has room of its own, so with few of them a large
    // sensor fits where it doesn't with many.)
    let threads = std::iter::successors(Some(from.threads), |n| (*n > 1).then_some(n / 2));
    let ways = threads.flat_map(|n| [false, true].into_iter().flat_map(move |sparing| [512, 256, 128, 64].map(|unit| (n, sparing, unit))));
    let mut ways = ways.filter(|&(_, _, unit)| unit <= most);
    let (threads, sparing, unit, bytes) =
        ways.find_map(|(n, sparing, unit)| Some((n, sparing, unit, from.each((w, h), unit, shape.takes(unit, n, sparing))?)))?;
    let turn = shape.turn;
    let rows = ByRows::new(from.data.clone(), shape, threads, sparing);
    let found = Found::new((w, h), Order::Down, At::Byte(0, 0, 0), bytes, Box::new(rows), raw::HOW);
    Some(Found { unit, turn, ..found })
}

impl Rows for ByRows {
    fn rows(&self, _at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        self.rows(y0, y1, out, cancel)
    }

    fn alone(&self) -> bool {
        true
    }

    fn dear(&self) -> bool {
        true
    }

    fn warning(&self) -> Option<String> {
        self.warning()
    }
}
