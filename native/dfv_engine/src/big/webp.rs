//! WebP: a still picture's rows, or those of a first frame that is as large as its
//! animation, from its start on (`small::webp::rows`).
//!
//! What its rows need of those before them is megabytes, far too much to be left at
//! every band. So the decoder that made the last rows is kept for the next (`last`),
//! and a few of its places as copies: a mark is the row, and the copy before it.

use std::sync::atomic::AtomicI32;
use std::sync::{Arc, Mutex};

use super::{damaged, going_on, left_out, lock, At, Found, Rows, Source};
use crate::error::Error;
use crate::mapped::Mapped;
use crate::small::webp::{rows::{Still, Walk}, HOW};
use crate::store::Order;
use crate::BAND;

/// Where a band's rows begin.
#[derive(Clone)]
pub(super) struct Mark {
    row: usize,
    copy: Arc<Walk>,
}

struct Webp {
    data: Arc<Mapped>,
    still: Still,
    /// Rows from one copy to the next.
    every: usize,
    last: Mutex<Option<Walk>>,
}

pub(super) fn find(from: &Source) -> Option<Found> {
    let still = Still::open(&from.data, |w, h| from.wants(w, h))?;
    let ((width, height), (turn, icc, alpha)) = (still.size(), still.look(&from.data));
    let (work, copy) = still.holds();
    let copies = (from.ram / 32 / copy as u64).clamp(2, 16) as usize;
    let every = height.div_ceil(copies).next_multiple_of(BAND as usize);
    let bytes = (work + copies * copy).div_ceil((1 << 18).max(width));
    let start = At::Webp(Mark { row: 0, copy: Arc::new(still.start()) });
    let moves = still.moves();
    let rows = Webp { data: from.data.clone(), still, every, last: Mutex::new(None) };
    let found = Found::new((width, height), Order::Down, start, bytes, Box::new(rows), HOW);
    Some(Found { unit: 16, alpha, moves, more: left_out(alpha, 8), icc, turn, ..found })
}

impl Webp {
    fn go(&self, at: &mut At, rows: usize, out: Option<&mut [u8]>, cancel: &AtomicI32) -> Result<(), Error> {
        let At::Webp(at) = at else { return Err(damaged()) };
        let last = lock(&self.last).take().filter(|w| (at.copy.row()..=at.row).contains(&w.row()));
        let mut walk = match last {
            Some(walk) => walk,
            None => self.still.copy(&at.copy)?,
        };
        while walk.row() < at.row {
            going_on(cancel)?;
            let rows = (at.row - walk.row()).min(16);
            self.still.go(&self.data, &mut walk, rows, None, cancel)?;
        }
        self.still.go(&self.data, &mut walk, rows, out, cancel)?;
        at.row = walk.row();
        if at.row - at.copy.row() >= self.every {
            at.copy = Arc::new(self.still.copy(&walk)?);
        }
        *lock(&self.last) = Some(walk);
        Ok(())
    }
}

impl Rows for Webp {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        self.go(at, y1 - y0, Some(out), cancel)
    }

    fn pass(&self, at: &mut At, rows: usize, cancel: &AtomicI32) -> Result<(), Error> {
        self.go(at, rows, None, cancel)
    }

    fn slow(&self) -> bool {
        true
    }

    fn alone(&self) -> bool {
        true
    }
}
