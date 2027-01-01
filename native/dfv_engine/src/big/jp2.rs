//! JPEG 2000: the rows asked for, from what they are made of (`rare::jp2::ByRows`).

use std::sync::atomic::AtomicI32;

use super::{left_out, At, Found, Rows, Source};
use crate::budget::usable_cpus;
use crate::error::Error;
use crate::rare::jp2::ByRows;
use crate::store::Order;
use crate::RAM_SHARE;

pub(super) fn find(from: &Source) -> Option<Found> {
    let rows = ByRows::open(&from.data, from.ram, |w, h| from.wants(w, h))?;
    let look = rows.look();
    let (size, bits, grey, alpha) = ((look.width as usize, look.height as usize), look.bits, look.grey(), look.alpha());
    let spare = (from.ram as f64 * (1.0 - RAM_SHARE)) as u128;
    let (unit, takes) = rows.unit(spare, usable_cpus().unwrap_or(1))?;
    let bytes = takes.div_ceil((unit.min(size.1) * size.0) as u128) as usize;
    let more = look.more().and_then(|(alpha, bits)| left_out(alpha, bits));
    let (how, (icc, ppi)) = (rows.how(), rows.icc_and_ppi());
    let found = Found::new(size, Order::Any, At::Byte(0, 0, 0), bytes, Box::new(rows), how);
    Some(Found { unit, bits, grey, alpha, more, icc, ppi, ..found })
}

impl Rows for ByRows {
    fn rows(&self, _at: &mut At, y0: usize, _y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        self.rows(y0, out, cancel)
    }

    fn holds(&self) -> u64 {
        self.keeps() as u64
    }

    fn dear(&self) -> bool {
        true
    }

    fn warning(&self) -> Option<String> {
        self.warning()
    }
}
