//! An AVIF picture that is too large for the memory, a few rows at a time (`big`;
//! PHASE6_DESIGN 6.3, note of P6-F20b's second half): only the tiles are decoded
//! that the rows asked for need, upright rows at once, and they stay while the rows
//! come near them. Turned into RGB by what makes the whole picture ([`Out`]), so the
//! pixels are the same. A picture that isn't a grid is one tile: its planes stay
//! for as long as rows are asked for.

use std::sync::atomic::AtomicI32;
use std::sync::{Arc, Mutex};

use super::*;
use crate::rich::More;
use crate::small::place::{parted, Kept};
use crate::work::spread_apart;

/// The picture of a file, and what of it is decoded.
pub(crate) struct Strips {
    data: Arc<Mapped>,
    p: Picture,
    kept: Mutex<[Kept<Frame>; 2]>,
    slack: usize,
    workers: usize,
    /// Something of the rows made so far can be seen through.
    clear: AtomicBool,
}

impl Strips {
    /// The picture of `data`, if one of its size is `wanted`; None: its own reader is to
    /// read it, or to say why not.
    pub fn open(data: &Arc<Mapped>, workers: usize, wanted: &dyn Fn(usize, usize) -> bool) -> Option<Strips> {
        let p = Picture::read_if(data, wanted).ok()?;
        let kept = |l: Option<&Layer>| l.map_or(Kept::new((0, 0), (1, 1)), |l| Kept::new(l.grid, l.tile)).ok();
        let kept = [kept(Some(&p.colour))?, kept(p.alpha.as_ref())?];
        Some(Strips { data: Arc::clone(data), p, kept: Mutex::new(kept), slack: 0, workers, clear: AtomicBool::new(false) })
    }

    /// The upright picture's size.
    pub fn size(&self) -> (usize, usize) {
        self.p.place.size
    }

    pub fn grey(&self) -> bool {
        matches!(self.p.colours, Colours::Grey(..))
    }

    pub fn alpha(&self) -> bool {
        self.p.alpha.is_some()
    }

    pub fn bits(&self) -> u8 {
        self.p.bits()
    }

    pub fn more(&self) -> Option<More> {
        rich::more(&self.p)
    }

    pub fn icc(&self) -> Option<Vec<u8>> {
        self.p.icc.as_deref().map(crate::room::profile)
    }

    /// `Header::moves` and `Header::apart`.
    pub fn others(&self) -> (bool, Option<Beside>) {
        (self.p.moves, self.p.apart)
    }

    /// Whether nothing of the rows made so far can be seen through.
    pub fn opaque(&self) -> bool {
        !self.clear.load(Ordering::Acquire)
    }

    /// Whether it is made of tiles.
    pub fn tiled(&self) -> bool {
        self.p.colour.data.len() > 1
    }

    /// Bytes of the tiles kept, at most, and of what their decoders take, if `rows`
    /// are asked for at a time; and keep `slack` rows of tiles more from now on.
    pub fn holds(&mut self, rows: usize, slack: usize) -> u128 {
        self.slack = slack;
        let side = self.p.place.col[1] == 0;
        let kept = self.kept.get_mut().unwrap_or_else(|p| p.into_inner());
        let layers = [Some(&self.p.colour), self.p.alpha.as_ref()].into_iter().flatten();
        layers.zip(kept).map(|(l, kept)| {
            let one = l.stream.format.bytes(l.tile.0, l.tile.1);
            // (dav1d's own masks and levels: 0.6 bytes a pixel beside 8-bit planes. Grain is
            // laid on a copy of the planes, and of a picture in layers another may stay.)
            let twice = if l.stream.grain || l.shown.is_some() { one } else { 0 };
            let busy = self.workers.min(l.data.len()) as u128 * (l.tile.0 as u128 * l.tile.1 as u128 * 3 / 5 + twice);
            kept.most(side, rows, slack) as u128 * one + busy
        }).sum()
    }

    /// Rows `y0..y1` of the upright picture as RGB on the page, into `out`, packed.
    pub fn rows(&self, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let p = &self.p;
        let place = p.place.rows(y0..y1);
        let mut kept = lock(&self.kept);
        let mut todo = Vec::new();
        for (which, (l, kept)) in [Some(&p.colour), p.alpha.as_ref()].into_iter().flatten().zip(kept.iter_mut()).enumerate() {
            kept.turn_over(place.from_even(), l.stream.format.halved(), self.slack, |i| todo.push((which, i)));
        }
        let mut make = |to: &dyn Out| {
            let mut job = Job::new(p, &self.data, to, cancel, self.workers, &Unheard)?;
            let mut swap = |job: &mut Job| job.frames.iter_mut().zip(kept.iter_mut()).for_each(|(own, kept)| std::mem::swap(own, &mut kept.tiles));
            swap(&mut job);
            let done = job.strip(&todo, &place);
            swap(&mut job);
            done
        };
        let opaque = if let Some(lit) = lit::Lit::<3>::new(p, place, out) {
            make(&lit)?;
            lit.opaque
        } else {
            let page = Page::new(out, place);
            make(&page)?;
            page.opaque
        };
        self.clear.fetch_or(!opaque.into_inner(), Ordering::AcqRel);
        Ok(())
    }
}

/// The AVIF picture of `data`, `step` rows at a time from the last ones up: its width,
/// height and RGB, and whether nothing of it can be seen through. For tests.
#[doc(hidden)]
pub fn avif_rows(data: &[u8], workers: usize, step: usize) -> Option<Result<(usize, usize, Vec<u8>, bool), String>> {
    let strips = Strips::open(&Arc::new(Mapped::from_vec(data.to_vec())), workers, &|_, _| true)?;
    let (w, h) = strips.size();
    let mut out = vec![0; w * h * 3];
    for (k, rows) in out.chunks_mut(w * 3 * step).enumerate().rev() {
        if let Err(e) = strips.rows(k * step, (k * step + step).min(h), rows, &AtomicI32::new(0)) {
            return Some(Err(e.reason));
        }
    }
    Some(Ok((w, h, out, strips.opaque())))
}

impl<'a> Job<'a> {
    /// The tiles `todo`, and then the pixels of `place`.
    fn strip(&self, todo: &[(usize, usize)], place: &Place) -> Result<(), Error> {
        let bytes: usize = todo.iter().flat_map(|&(which, i)| &self.layer(which).data[i]).map(|(from, to)| to - from).sum();
        let samples: u128 = todo.iter().map(|&(which, _)| self.layer(which)).map(|l| l.stream.format.bytes(l.tile.0, l.tile.1)).sum();
        let (n, threads) = decoders(self.workers, todo.len().max(1), samples, bytes as u128);
        spread_apart(n.min(todo.len()), n, &|_| {
            let mut open: [Option<Decoder>; 2] = [None, None];
            while let Some(&(which, i)) = todo.get(self.next.fetch_add(1, Ordering::Relaxed)).filter(|_| !self.stopped()) {
                match self.layer(which).decode(self.file, i, &mut open[which], threads, self.cancel) {
                    Ok(frame) => drop(self.frames[which][i].set(frame)),
                    Err(f) => self.fail(f),
                }
            }
        });
        self.ended()?;
        parted(place, 16, self.workers, &|x, y| self.out.convert(self, x, y));
        self.ended()
    }
}
