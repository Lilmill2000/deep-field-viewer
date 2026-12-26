//! HEIC: the rows asked for, from the tiles they lie in (`small::heic_strips`).

use std::sync::atomic::AtomicI32;

use super::{tiled, At, Found, Rows, Source, UNIT};
use crate::budget::usable_cpus;
use crate::error::Error;
use crate::small::heic_strips::Strips;
use crate::store::Order;

struct Heic {
    strips: Strips,
    holds: u64,
}

pub(super) fn find(from: &Source) -> Option<Found> {
    let mut strips = Strips::open(&from.data, &from.file, usable_cpus().unwrap_or(1), &|w, h| from.wants(w, h)).filter(|s| !s.doubtful)?;
    let size = strips.size();
    let holds = tiled(from, size, ("HEIC", false), &mut |slack| strips.holds(UNIT, slack))?;
    let h = strips.header.clone();
    let found = Found::new(size, Order::Down, At::Byte(0, 0, 0), 1, Box::new(Heic { strips, holds }), &h.how);
    Some(Found { unit: UNIT, bits: h.bits, grey: h.grey, alpha: h.alpha, more: h.more, icc: h.icc, ..found })
}

impl Rows for Heic {
    fn rows(&self, _at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        self.strips.rows(y0, y1, out, cancel)
    }

    fn alone(&self) -> bool {
        true
    }

    fn holds(&self) -> u64 {
        self.holds
    }

    fn dear(&self) -> bool {
        true
    }

    fn opaque(&self) -> bool {
        self.strips.opaque()
    }

    fn warning(&self) -> Option<String> {
        self.strips.warning.map(String::from)
    }
}
