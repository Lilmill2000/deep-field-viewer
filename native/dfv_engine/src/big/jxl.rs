//! JPEG XL: a row of its groups at a time, in any order (`jxl::rows`). One after the
//! other costs least: what lies along their edges is known then.

use std::sync::atomic::AtomicI32;

use super::{At, Found, Rows, Source};
use crate::error::Error;
use crate::jxl::rows::ByRows;
use crate::store::Order;
use crate::BAND;

pub(super) fn find(from: &Source) -> Option<Found> {
    // (`Source::room` counts the band's own RGB on top.)
    let room = |size: (usize, usize), unit: usize, takes: u128| from.each(size, unit, takes.saturating_sub((unit.next_multiple_of(BAND as usize) * size.0 * 3) as u128));
    let (rows, bytes) = match ByRows::open(&from.data, from.ram, from.threads, |w, h| from.wants(w, h), room) {
        Ok(found) => found?,
        Err(why) => {
            from.no.set(Some(why));
            return None;
        }
    };
    let (size, unit, turn, moves) = (rows.size(), rows.unit(), rows.turn(), rows.moves());
    let (bits, grey, alpha, more, icc) = rows.look();
    let found = Found::new(size, Order::Down, At::Byte(0, 0, 0), bytes, Box::new(rows), "JPEG XL via imagecodecs");
    Some(Found { unit, bits, grey, alpha, moves, more, icc, turn, ..found })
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
}
