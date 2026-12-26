//! A WebP too big for the memory, some rows at a time (P6-F20b; `big::webp`): one
//! decoder goes through the file once, and can be copied where it stands.

use std::ops::Range;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

use image_webp::dfv::{MbInfo, Opacity, OpacitySpot, Parser, Parts, Place, Spot, MB_COEFFS};

use super::{cant_read, colours, demux, first_look, lay_on_page, mb_two, on_page, on_the_way, rgb_rows, undecoded};
use super::{Demuxed, Geo, Lay, Slot, Work};
use crate::error::Error;
use crate::messages;
use crate::rare;

/// What a file's headers say.
pub(crate) struct Still {
    d: Demuxed,
    /// The frame's opacity counts.
    alpha: bool,
    packed: Option<Parts>,
    opacity: Option<(Range<usize>, Opacity)>,
}

/// How far a picture is decoded.
pub(crate) struct Walk {
    row: usize,
    colours: Colours,
    opacity: Option<OpacitySpot>,
    /// The opacity of the last row.
    above: Vec<u8>,
}

enum Colours {
    Packed(Spot),
    /// The parser's place (None: before the first row), and the last three rows of
    /// macroblocks that went through stage two, `done` in all.
    Two { place: Option<Place>, ring: Vec<Slot>, done: usize },
}

fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

impl Walk {
    /// The next row.
    pub(crate) fn row(&self) -> usize {
        self.row
    }
}

impl Still {
    /// The file, if its first frame is a picture that is wanted (by its size).
    pub(crate) fn open(data: &[u8], wants: impl Fn(usize, usize) -> bool) -> Option<Still> {
        let d = demux(data)?;
        let f = &d.first;
        if (f.width, f.height) != (d.width, d.height) || !wants(f.width as usize, f.height as usize) {
            return None;
        }
        let packed = f.lossless.then(|| Parts::new(&data[f.data.clone()], f.width, f.height, false)).transpose().ok()?;
        let alpha = d.alpha_flag || d.animated;
        let opacity = match &f.alpha {
            Some(r) if alpha => Some((r.clone(), Opacity::new(&data[r.clone()], f.width, f.height).ok()?)),
            _ => None,
        };
        // (As `WholeWebp`: any other is refused there.)
        if packed.is_none() {
            let parser = Parser::new(&data[f.data.clone()]).ok()?;
            if (u32::from(parser.width), u32::from(parser.height)) != (f.width, f.height) {
                return None;
            }
        }
        Some(Still { alpha, packed, opacity, d })
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        (self.d.width as usize, self.d.height as usize)
    }

    pub(crate) fn moves(&self) -> bool {
        self.d.animated && self.d.frames > 1
    }

    /// The way up, the profile, and whether some of it may be seen through.
    pub(crate) fn look(&self, data: &[u8]) -> (u8, Option<Vec<u8>>, bool) {
        first_look(data, &self.d)
    }

    fn geo(&self) -> Geo {
        Geo::new(self.d.width as usize, self.d.height as usize)
    }

    /// About the bytes that a decoder holds, and a copy of it.
    pub(crate) fn holds(&self) -> (usize, usize) {
        // (Of lossless pixels, twice and once what a copy in the file can reach back.)
        let of = |packed: bool| if packed { (9 << 20, 4 << 20) } else { (0, 0) };
        let w = self.d.width as usize;
        let two = if self.packed.is_some() { (0, 0) } else { (on_the_way(w) / 4, w * 100) };
        let (a, b) = (of(self.packed.is_some()), of(self.opacity.is_some()));
        (a.0 + b.0 + two.0, a.1 + b.1 + two.1)
    }

    /// Before the first row.
    pub(crate) fn start(&self) -> Walk {
        let colours = match &self.packed {
            Some(parts) => Colours::Packed(parts.start()),
            None => Colours::Two { place: None, ring: Vec::new(), done: 0 },
        };
        Walk { row: 0, colours, opacity: self.opacity.as_ref().map(|(_, o)| o.start()), above: Vec::new() }
    }

    /// Another one that stands where `walk` does.
    pub(crate) fn copy(&self, walk: &Walk) -> Result<Walk, Error> {
        let colours = match &walk.colours {
            Colours::Packed(spot) => Colours::Packed(spot.copy().map_err(undecoded)?),
            Colours::Two { place, ring, done } => {
                let g = self.geo();
                let ring = ring.iter().map(|s| s.copy(&g)).collect::<Result<_, Error>>()?;
                Colours::Two { place: place.clone(), ring, done: *done }
            }
        };
        let opacity = walk.opacity.as_ref().map(OpacitySpot::copy).transpose().map_err(undecoded)?;
        Ok(Walk { row: walk.row, colours, opacity, above: walk.above.clone() })
    }

    /// Take `walk` over its next `rows` rows, a multiple of 16 or the last; `out`: to
    /// have them there, as RGB laid on PAGE. After an error it is of no more use.
    pub(crate) fn go(&self, data: &[u8], walk: &mut Walk, rows: usize, mut out: Option<&mut [u8]>, cancel: &AtomicI32) -> Result<(), Error> {
        let (w, first) = (self.d.width as usize, walk.row);
        let to = first + rows;
        let bits = &data[self.d.first.data.clone()];
        let going_on = || cancel.load(Relaxed) == 0;
        let mut went_on = true;
        match &mut walk.colours {
            Colours::Packed(spot) => {
                let parts = self.packed.as_ref().ok_or_else(cant_read)?;
                went_on = parts
                    .rows(bits, spot, to, &mut |y, rgba| {
                        if let Some(out) = &mut out {
                            let out = &mut out[(y - first) * w * 3..][..rgba.len() / 4 * 3];
                            if self.alpha { on_page(rgba, out) } else { colours(rgba, out) };
                        }
                        going_on()
                    })
                    .map_err(undecoded)?;
            }
            Colours::Two { place, ring, done } => {
                let g = self.geo();
                let mut parser = Parser::new(bits).map_err(|_| cant_read())?;
                if let Some(place) = place {
                    parser.go_to(place);
                }
                while ring.len() < 3 {
                    ring.push(Slot::planes(&g)?);
                }
                let mut work = Work::new(&g);
                let mut mbs = vec![MbInfo::default(); g.mb_w];
                let mut coeffs = rare::zeroed::<i16>(g.mb_w * MB_COEFFS).map_err(|_| no_memory())?;
                for r in first / 16..to.div_ceil(16) {
                    while *done < g.mb_h.min(r + 2) {
                        if !going_on() {
                            return Err(Error::cancelled());
                        }
                        let y = *done;
                        parser.parse_row(&mut mbs, &mut coeffs).map_err(|_| cant_read())?;
                        let (cur, prev) = (&ring[y % 3], (y > 0).then(|| &ring[(y - 1) % 3]));
                        for (x, (mb, coeffs)) in mbs.iter().zip(coeffs.chunks_exact_mut(MB_COEFFS)).enumerate() {
                            // SAFETY: one thread, rows in order.
                            unsafe { mb_two(&g, parser.filter, cur, prev, mb, coeffs, &mut work, x, y) };
                        }
                        *done += 1;
                    }
                    if let Some(out) = &mut out {
                        let from = (r * 16 - first) * w * 3;
                        let end = out.len().min(from + 16 * w * 3);
                        // SAFETY: one thread; rows r - 1 to r + 1 are the ring's.
                        unsafe { rgb_rows(&g, r, |k| &ring[k % 3], &mut out[from..end], Lay::Page(None)) };
                    }
                }
                *place = Some(parser.place());
            }
        }
        if let (Some((r, plane)), Some(spot)) = (&self.opacity, &mut walk.opacity) {
            let mut a = std::mem::take(&mut walk.above);
            let above = a.len();
            a.try_reserve_exact(rows * w).map_err(|_| no_memory())?;
            a.resize(above + rows * w, 0);
            went_on &= plane.rows(&data[r.clone()], spot, to, &mut a, &going_on).map_err(undecoded)?;
            if let Some(out) = out {
                lay_on_page(out, &a[above..]);
            }
            walk.above = a.split_off(a.len() - w);
        }
        walk.row = to;
        if went_on { Ok(()) } else { Err(Error::cancelled()) }
    }
}
