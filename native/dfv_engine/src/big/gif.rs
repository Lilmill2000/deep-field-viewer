//! GIF (`super`): the colour indices of the first frame, unpacked from its start.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::sync::Arc;

use super::{damaged, left_out, said, At, Found, Rows, Source};
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages::{damaged_read, DAMAGED_PART};
use crate::rare::zeroed;
use crate::small::nsgif::{self, Lzw, Stop};
use crate::store::Order;

/// The next row of the file, and what its indices go by. None: the data is over.
#[derive(Clone)]
pub(super) struct Mark {
    row: usize,
    lzw: Option<Lzw>,
}

struct Gif {
    data: Arc<Mapped>,
    width: usize,
    /// The frame's place on the canvas.
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    lut: [[u8; 3]; 256],
    /// The data ended before the picture, or is damaged.
    cut: AtomicBool,
    note: Option<String>,
}

pub(super) fn find(from: &Source) -> Option<Found> {
    let data = &from.data;
    let side = |at: usize| Some(u16::from_le_bytes([*data.get(at)?, *data.get(at + 1)?]) as usize);
    // (The size of the screen; one that is smaller than its first frame grows.)
    from.wants(side(6)?, side(8)?).then_some(())?;
    let scan = nsgif::scan(data);
    let (scan, cut) = match scan.open(true) {
        Ok(scan) => (scan, false),
        Err(_) => (scan.open(false).ok()?, true),
    };
    let (width, height, f) = (scan.width as usize, scan.height as usize, scan.frames[0].clone());
    let (x, y, w, h) = (f.x as usize, f.y as usize, f.w as usize, f.h as usize);
    // (The rows of one that is laced and doesn't fill the screen have no place in `Order`.)
    if f.start == 0 || x + w > width || y + h > height || w == 0 || (f.interlaced && h != height) {
        return None;
    }
    // (A code of 12 bits stands for 4,096 pixels at most. A screen over 2,048 a side is
    // no bigger than its frame.)
    from.holds(w, h, 5462)?;
    let mut lzw = Lzw::new(data, f.start);
    let lzw = match lzw.clear_codes(data) {
        Ok(()) => Some(lzw),
        Err(Stop::End) => None,
        Err(Stop::Bad) => return None,
    };
    let alpha = scan.see_through();
    let rows = Gif { width, x, y, w, h, lut: nsgif::lut(data, &scan), data: data.clone(), cut: AtomicBool::new(cut), note: scan.warning.map(damaged_read) };
    let order = if f.interlaced { Order::Laced } else { Order::Down };
    let start = At::Gif(Box::new(Mark { row: 0, lzw }));
    Some(Found { alpha, moves: scan.count > 1, more: left_out(alpha, 8), ..Found::new((width, height), order, start, 1, Box::new(rows), "GIF via libvips") })
}

impl Gif {
    /// The indices of the next row into `row`, and how many it has.
    fn next(&self, at: &mut Mark, row: &mut [u8]) -> usize {
        let y = at.row;
        at.row += 1;
        let Some(lzw) = at.lzw.as_mut().filter(|_| (self.y..self.y + self.h).contains(&y)) else { return 0 };
        let n = lzw.fill(&self.data, row);
        if n < row.len() {
            at.lzw = None;
            self.cut.store(true, Relaxed);
        }
        n
    }

    fn go(&self, at: &mut At, rows: usize, mut to: impl FnMut(usize, &[u8])) -> Result<(), Error> {
        let At::Gif(mark) = at else { return Err(damaged()) };
        let from = mark.lzw.as_ref().map_or(0, Lzw::at);
        let mut row = zeroed::<u8>(self.w).map_err(said)?;
        for y in 0..rows {
            let n = self.next(mark, &mut row);
            to(y, &row[..n]);
        }
        let end = mark.lzw.as_ref().map_or(self.data.len(), Lzw::at);
        self.data.release(from, end.saturating_sub(from));
        Ok(())
    }
}

impl Rows for Gif {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], _cancel: &AtomicI32) -> Result<(), Error> {
        let line = self.width * 3;
        self.go(at, y1 - y0, |y, row| {
            let to = &mut out[y * line..(y + 1) * line];
            if row.len() < self.width {
                to.chunks_exact_mut(3).for_each(|px| px.copy_from_slice(&crate::PAGE));
            }
            for (px, &i) in to[self.x * 3..].chunks_exact_mut(3).zip(row) {
                px.copy_from_slice(&self.lut[i as usize]);
            }
        })
    }

    fn pass(&self, at: &mut At, rows: usize, _cancel: &AtomicI32) -> Result<(), Error> {
        self.go(at, rows, |_, _| ())
    }

    fn slow(&self) -> bool {
        true
    }

    fn warning(&self) -> Option<String> {
        if self.cut.load(Relaxed) { Some(DAMAGED_PART.to_string()) } else { self.note.clone() }
    }
}
