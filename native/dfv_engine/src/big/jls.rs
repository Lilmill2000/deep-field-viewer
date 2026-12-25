//! JPEG-LS (`super`): its scans side by side, from their starts.

use std::sync::atomic::AtomicI32;

use super::{damaged, left_out, At, Found, Rows, Source};
use crate::budget::worker_count;
use crate::error::Error;
use crate::jls::{Few, HOW};
use crate::store::Order;
use crate::BAND;

pub(super) fn find(from: &Source) -> Option<Found> {
    let few = Few::open(from.data.clone(), worker_count().min(3), |w, h| from.wants(w, h))?;
    let (width, height) = few.size();
    // (A bit stands for 32,768 pixels at most.)
    from.holds(width, height, 1 << 19)?;
    // What its rows and all the marks take, by the pixels that are read at once.
    let (work, mark) = few.holds();
    let bytes = (work + mark * height.div_ceil(BAND as usize)).div_ceil((1 << 18).max(width));
    let ((bits, grey), (icc, ppi)) = (few.look(), few.said_besides());
    let start = At::Jls(Box::new(few.start().ok()?));
    Some(Found { bits, grey, more: left_out(false, bits), icc, ppi, ..Found::new((width, height), Order::Down, start, bytes, Box::new(few), HOW) })
}

impl Rows for Few {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let At::Jls(at) = at else { return Err(damaged()) };
        self.rows(at, y1 - y0, Some(out), cancel)
    }

    fn pass(&self, at: &mut At, rows: usize, cancel: &AtomicI32) -> Result<(), Error> {
        let At::Jls(at) = at else { return Err(damaged()) };
        self.rows(at, rows, None, cancel)
    }

    fn slow(&self) -> bool {
        true
    }

    fn warning(&self) -> Option<String> {
        self.warning()
    }
}
