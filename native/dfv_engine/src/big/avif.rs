//! AVIF: the rows asked for, from the tiles they lie in (`avif::strips`).

use std::sync::atomic::AtomicI32;

use super::{tiled, At, Found, Rows, Source, UNIT};
use crate::avif::strips::Strips;
use crate::budget::usable_cpus;
use crate::error::Error;
use crate::store::Order;

struct Avif {
    strips: Strips,
    holds: u64,
}

pub(super) fn find(from: &Source) -> Option<Found> {
    let mut strips = Strips::open(&from.data, usable_cpus().unwrap_or(1), &|w, h| from.wants(w, h))?;
    let size = strips.size();
    let one = !strips.tiled();
    let holds = tiled(from, size, ("AVIF", one), &mut |slack| strips.holds(UNIT, slack))?;
    let (bits, grey, alpha, more, icc, (moves, apart)) = (strips.bits(), strips.grey(), strips.alpha(), strips.more(), strips.icc(), strips.others());
    let found = Found::new(size, Order::Down, At::Byte(0, 0, 0), 1, Box::new(Avif { strips, holds }), "AVIF");
    Some(Found { unit: UNIT, bits, grey, alpha, more, icc, moves, apart, ..found })
}

impl Rows for Avif {
    fn rows(&self, _at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        self.strips.rows(y0, y1, out, cancel)
    }

    fn alone(&self) -> bool {
        true
    }

    fn holds(&self) -> u64 {
        self.holds
    }

    fn opaque(&self) -> bool {
        self.strips.opaque()
    }

    /// (A picture in one piece stays decoded.)
    fn dear(&self) -> bool {
        self.strips.tiled()
    }
}
