//! A HEIC picture that is too large for the memory, a few rows at a time (`big`;
//! PHASE6_DESIGN 6.3, note of P6-F20b's second half): only the tiles are decoded
//! that the rows asked for need, upright rows at once, and they stay while the rows
//! come near them. By whom, and in what order, is `heif::plan`'s choice, and the
//! pixels are those of the whole picture. The system's codec takes files only, and
//! decodes all of one: it is given a few tiles as a file of their own (`Heif::cut`).

use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use super::heic::{self, Stopped};
use super::heif::{after, first, heic_facts, Failed, Own, NOBODY, OWN, TAKES_ALL};
use super::hevc_decoder::{roads, Format, Road};
use super::place::{tiles_under, Canvas, Kept, Place};
use super::{heic_any, system, whole_from_decoded};
use crate::budget::Budget;
use crate::colour::adobe_rgb;
use crate::error::{Error, ErrorKind};
use crate::isobmff::{Heif, Property};
use crate::mapped::Mapped;
use crate::messages;
use crate::room::{filled, leave_out, profile};
use crate::sniff::Kind;
use crate::store::{Header, Opaque, Plan};
use crate::work::stopping;

/// The tiles of a picture, and where its pixels go.
#[derive(Clone, Copy)]
pub(super) struct Shape {
    pub grid: (usize, usize),
    pub tile: (usize, usize),
    /// The size of the picture they make.
    pub coded: (usize, usize),
    pub place: Place,
}

/// Who may read the picture, with the tiles kept so far.
enum Way {
    Tiles(heic::Picture, heic::Cells),
    Any(Box<heic_any::Picture>, heic_any::Cells),
    /// RGB, on white.
    System(Shape, Kept<Vec<u8>>),
}


pub(crate) struct Strips {
    data: Arc<Mapped>,
    /// As the whole picture's (`heif::plan`).
    pub header: Header,
    pub warning: Option<&'static str>,
    /// Whether the whole picture may be of another size.
    pub doubtful: bool,
    size: (usize, usize),
    /// The first that can, for every few rows anew.
    ways: Mutex<Vec<Way>>,
    slack: usize,
    workers: usize,
    /// Something of the rows made so far can be seen through, or nobody looked.
    clear: AtomicBool,
}

impl Strips {
    /// The picture of `data`, the file `path`, if one of its size is `wanted`; None:
    /// `heif::plan` is to read it, or to say why nobody can.
    pub fn open(data: &Arc<Mapped>, path: &Path, workers: usize, wanted: &dyn Fn(usize, usize) -> bool) -> Option<Strips> {
        // (None: a sequence of pictures.)
        let boxes = Heif::parse(data).ok();
        let facts = boxes.as_ref().and_then(heic_facts);
        let size = facts.as_ref().map(|f| (f.width as usize, f.height as usize));
        if size.is_some_and(|(w, h)| !wanted(w, h)) {
            return None;
        }
        // (With a size foreseen that is asked for already.)
        let any = |_: usize, _: usize| true;
        let alone = heic_any::Picture::read_if(data, None, if size.is_some() { &any } else { wanted }).ok();
        let foreseen = size.or(alone.as_ref().map(heic_any::Picture::size))?;
        let (own, adobe) = first(data, boxes.as_ref(), facts.as_ref());
        let mut header = Header::new(path, Kind::Heif);
        header.icc = match &boxes {
            _ if adobe => Some(adobe_rgb::PROFILE.to_vec()),
            Some(b) => b.primary.and_then(|p| b.icc(p)).map(profile),
            None => None,
        };
        let by_system = alone.as_ref().map(heic_any::Picture::shape).filter(|s| {
            system::ready() && s.grid != (1, 1) && (TAKES_ALL || !matches!(own, Some(Own::Any(_)))) && s.place.size == foreseen
        });
        // (A crop that is not one of whole pixels: this engine leaves it out, the system's
        // codec has its own way.)
        let doubtful = by_system.is_some_and(|s| {
            let clap = |b: &Heif| b.primary.is_some_and(|p| b.properties_of(p).iter().any(|(p, _)| matches!(p, Property::Clap { .. })));
            own.is_none() && s.place.crop == [0, 0, s.coded.0, s.coded.1] && boxes.as_ref().is_some_and(clap)
        });
        let mut by_system = match by_system {
            Some(s) => Some(Way::System(s, Kept::new(s.grid, s.tile).ok()?)),
            None => None,
        };
        let mut ways = Vec::new();
        if let (Some(Way::System(shape, _)), true) = (&by_system, own.is_none()) {
            // (Whether it can: else the picture is another's, and called so.)
            let [l, t, r, b] = shape.place.crop;
            let corner = [l, t, r.min((l / shape.tile.0 + 1) * shape.tile.0), b.min((t / shape.tile.1 + 1) * shape.tile.1)];
            let tile = cut(data, shape, corner).and_then(|file| {
                // (Refused memory, it is no codec that can't.)
                let read = system::heic_at_open(&Arc::new(Mapped::from_vec(file)), &header, Budget { ram: u64::MAX, workers }).map_err(|e| (e.kind == ErrorKind::Memory).then(leave_out)).ok()?;
                header.how = super::heif::how(&read.1);
                Some(whole_from_decoded(header.clone(), read.0).ok()?.0)
            });
            match tile {
                Some(of) => {
                    (header.bits, header.grey, header.alpha, header.more) = (of.bits, of.grey, of.alpha, of.more);
                    if let Some(p) = &alone {
                        (header.bits, header.grey) = (p.bits(), p.grey());
                    }
                    ways.extend(by_system.take());
                }
                None => by_system = None,
            }
        }
        let own = own.or_else(|| alone.filter(|p| !p.roads().is_empty()).map(|p| Own::Any(Box::new(p))));
        let mut warning = None;
        let mut size = None;
        if ways.is_empty() {
            header.how = super::heif::kind_from_ext(&crate::sniff::extension(&header.file)).unwrap_or("HEIC").to_string();
            if let Some(Own::Any(p)) = &own {
                (header.bits, header.grey, header.alpha) = (p.bits(), p.grey(), p.alpha());
                header.icc = p.icc.as_deref().map(profile);
                warning = p.warning;
            }
        }
        if let Some(own) = own {
            size = Some(own.size());
            ways.push(match own {
                Own::Tiles(p) => {
                    let cells = p.cells().ok()?;
                    Way::Tiles(p, cells)
                }
                Own::Any(p) => {
                    let cells = p.cells().ok()?;
                    Way::Any(p, cells)
                }
            });
        }
        ways.extend(by_system);
        if let Some(Way::System(s, _)) = ways.first() {
            size = Some(s.place.size);
        }
        Some(Strips { data: Arc::clone(data), header, warning, doubtful, size: size?, ways: Mutex::new(ways), slack: 0, workers, clear: AtomicBool::new(false) })
    }

    /// The upright picture's size.
    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// Whether nothing of the rows made so far can be seen through.
    pub fn opaque(&self) -> bool {
        !self.clear.load(Ordering::Acquire)
    }

    /// Bytes of the tiles kept, at most, and of what is taken to decode them, if `rows`
    /// are asked for at a time; and keep `slack` rows of tiles more from now on.
    /// (By the first that may read it: the others come when it fails.)
    pub fn holds(&mut self, rows: usize, slack: usize) -> u128 {
        self.slack = slack;
        let ways = self.ways.get_mut().unwrap_or_else(|p| p.into_inner());
        match ways.first() {
            Some(Way::Tiles(p, cells)) => {
                let Shape { tile, place, .. } = p.shape();
                let road = roads(&[Format::PLAIN]).first().map_or(0, |&r| p.holds(r, self.workers));
                cells.most(place.col[1] == 0, rows, slack) as u128 * (tile.0 * tile.1 * 3 / 2) as u128 + u128::from(road)
            }
            Some(Way::Any(p, cells)) => {
                let side = p.shape().place.col[1] == 0;
                let kept: u128 = cells.iter().zip(p.each()).map(|(c, one)| c.most(side, rows, slack) as u128 * one).sum();
                kept + u128::from(p.holds(self.workers))
            }
            Some(Way::System(s, cells)) => {
                let one = s.tile.0 as u128 * s.tile.1 as u128;
                let side = s.place.col[1] == 0;
                // (What it gives and what is made of that; its own: `heif::decoder_memory`.)
                // (Two rows of tiles, see `few`.)
                let at_once = 2 * if side { s.grid.1 } else { s.grid.0 } as u128;
                cells.most(side, rows, slack) as u128 * one * 3 + at_once * one * 7 + (one * 86).max(60 << 20)
            }
            None => 0,
        }
    }

    /// Rows `y0..y1` of the upright picture as RGB on white, into `out`, packed.
    pub fn rows(&self, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let mut said = Vec::new();
        let mut last = None;
        for way in self.ways.lock().unwrap_or_else(|p| p.into_inner()).iter_mut() {
            let who = match way {
                Way::Tiles(..) => roads(&[Format::PLAIN]),
                Way::Any(p, _) => p.roads(),
                Way::System(shape, cells) => {
                    match after(&said, || stopping(cancel, || self.by_system(shape, cells, y0..y1, out, cancel))) {
                        Err(e) if matches!(e.kind, ErrorKind::Unreadable | ErrorKind::Internal) => last = Some(e),
                        done => return done,
                    }
                    crate::work::next_reader();
                    continue;
                }
            };
            for road in who {
                match self.by(road, way, y0..y1, out, cancel) {
                    Ok(()) => return Ok(()),
                    Err(Stopped::Cancelled) => return Err(Error::cancelled()),
                    Err(Stopped::Failed(Failed::Memory)) => return Err(Error::memory(messages::NO_MEMORY_TO_READ)),
                    Err(Stopped::Failed(f)) => {
                        crate::work::next_reader();
                        said.push(format!("{OWN}: {f}"));
                    }
                }
            }
        }
        if said.is_empty() && last.is_none() {
            said.push(format!("{OWN}: {NOBODY}"));
        }
        Err(match last {
            Some(mut e) => {
                e.said.append(&mut said);
                e
            }
            None => system::heic_unreadable(said),
        })
    }

    fn by(&self, road: Road, way: &mut Way, y: Range<usize>, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Stopped> {
        match way {
            Way::Tiles(p, cells) => p.strip(cells, self.slack, road, &self.data, y, out, cancel, self.workers),
            Way::Any(p, cells) => {
                self.clear.store(true, Ordering::Release);
                p.strip(cells, self.slack, road, &self.data, y, out, cancel, self.workers)
            }
            Way::System(..) => Ok(()),
        }
    }

    fn by_system(&self, shape: &Shape, cells: &mut Kept<Vec<u8>>, y: Range<usize>, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let place = shape.place.rows(y);
        let (cols, tile) = (shape.grid.0, shape.tile);
        let mut todo = Vec::new();
        cells.turn_over(place.crop, (0, 0), self.slack, |i| todo.push((i % cols, i / cols)));
        while let Some(&(x, y)) = todo.first() {
            if cancel.load(Ordering::Acquire) != 0 {
                return Err(Error::cancelled());
            }
            let (rgb, few) = self.few(shape, (x, y))?;
            let side = place.col[1] == 0;
            todo.retain(|t| if side { t.0 != x } else { t.1 != y });
            let these = if side { (x..x + 1, 0..shape.grid.1) } else { (0..cols, y..y + 1) };
            for (x, y) in these.1.flat_map(|y| these.0.clone().map(move |x| (x, y))) {
                let (left, top) = (x * tile.0, y * tile.1);
                let w = tile.0.min(shape.coded.0 - left);
                let [l, t, r, b] = few.crop;
                let mut own = filled(w * tile.1.min(shape.coded.1 - top) * 3)?;
                for y in top.max(t)..(top + tile.1).min(b) {
                    for x in left.max(l)..(left + w).min(r) {
                        let (col, row) = few.at(x, y);
                        let from = (row as usize * few.size.0 + col as usize) * 3;
                        own[((y - top) * w + x - left) * 3..][..3].copy_from_slice(&rgb[from..from + 3]);
                    }
                }
                let _ = cells.tiles[y * cols + x].set(own);
            }
        }
        let canvas = Canvas::new(out, place);
        for (i, rgb) in cells.tiles.iter().enumerate() {
            let Some(rgb) = rgb.get() else { continue };
            let (x, y) = (i % cols * tile.0, i / cols * tile.1);
            let w = tile.0.min(shape.coded.0 - x);
            // SAFETY: this thread alone draws.
            unsafe { canvas.put(x..x + w, y..y + rgb.len() / 3 / w, |row, line| line.copy_from_slice(&rgb[(row - y) * w * 3..][..w * 3])) }
        }
        Ok(())
    }

    /// The system's picture of those tiles that lie beside `tile` in the upright one, on
    /// white, and where the coded pixels are in it.
    ///
    /// All that lie side by side, turned and cropped as the picture is: Windows' codec
    /// makes chroma whole along the upright picture's rows, and a narrower picture's
    /// colours are rounded otherwise, by a level. The same happens to rows that aren't as
    /// far from the upper edge as in the whole picture, counted in whole tiles: so where
    /// a cut tile lies there, as much of the tile above comes too. (Measured 2026-12-25;
    /// so every turn and crop gives the whole picture's pixels.)
    fn few(&self, shape: &Shape, tile: (usize, usize)) -> Result<(Vec<u8>, Place), Error> {
        let place = shape.place;
        let k = usize::from(place.col[1] != 0);
        let (at, one) = ([tile.0, tile.1][k], [shape.tile.0, shape.tile.1][k]);
        let (from, to) = (place.crop[k], place.crop[k + 2]);
        let mut crop = place.crop;
        (crop[k], crop[k + 2]) = if place.row[1] + place.row[2] > 0 {
            let start = if from % one > 0 { (at * one + from % one).saturating_sub(one) } else { at * one };
            (start.max(from), ((at + 1) * one).min(to))
        } else {
            ((at * one).max(from), ((at + 1) * one + to % one).min(to))
        };
        let file = cut(&self.data, shape, crop).ok_or_else(|| Error::internal("tiles of a HEIC picture can't be cut out"))?;
        let (w, h) = (crop[2] - crop[0], crop[3] - crop[1]);
        let mut few = Place { crop, size: if k == 0 { (h, w) } else { (w, h) }, ..place };
        // (Its first column and row are 0.)
        (few.col[0], few.row[0]) = (0, 0);
        let (a, b) = (few.at(crop[0], crop[1]), few.at(crop[2] - 1, crop[3] - 1));
        (few.col[0], few.row[0]) = (-a.0.min(b.0), -a.1.min(b.1));
        let (decoded, _) = system::heic_at_open(&Arc::new(Mapped::from_vec(file)), &self.header, Budget { ram: u64::MAX, workers: self.workers })?;
        if (decoded.width, decoded.height) != few.size {
            return Err(Error::internal("the system gives a HEIC picture's tiles in another size"));
        }
        let (header, plan) = whole_from_decoded(Header { opaque: Opaque::default(), ..self.header.clone() }, decoded)?;
        let Plan::Whole { decode, .. } = plan else { return Err(Error::internal("a decoded picture is whole")) };
        let mut rgb = filled(w * h * 3)?;
        decode.decode(&mut rgb, &AtomicI32::new(0), 1)?;
        self.clear.fetch_or(!header.opaque.is(), Ordering::AcqRel);
        Ok((rgb, few))
    }
}

/// `Heif::cut` of the tiles that the coded pixels `[left, top, right, bottom]` are in.
fn cut(data: &[u8], s: &Shape, crop: [usize; 4]) -> Option<Vec<u8>> {
    let [l, t, r, b] = crop;
    let [across, down] = tiles_under(s.grid, s.tile, crop, (0, 0));
    let (x, y) = (across.start * s.tile.0, down.start * s.tile.1);
    // (No larger than what it shows, if the picture itself is not cropped.)
    let whole = s.place.crop == [0, 0, s.coded.0, s.coded.1];
    let (right, bottom) = if whole { (r, b) } else { ((across.end * s.tile.0).min(s.coded.0), (down.end * s.tile.1).min(s.coded.1)) };
    let boxes = Heif::parse(data).ok()?;
    boxes.cut(boxes.primary?, across, down, ((right - x) as u32, (bottom - y) as u32), [l - x, t - y, r - x, b - y])
}

/// `heif::heic_own` by rows, `step` at a time: by those who are to read the picture
/// here (`who` 0), by this engine as where the system has no codec (1), or by the
/// system's codec (2). For tests.
#[doc(hidden)]
pub fn heic_rows(data: &[u8], workers: usize, who: u8, step: usize) -> Option<Result<(usize, usize, Vec<u8>), String>> {
    let data = Arc::new(Mapped::from_vec(data.to_vec()));
    let mut strips = Strips::open(&data, Path::new("picture.heic"), workers, &|_, _| true)?;
    let ways = strips.ways.get_mut().unwrap_or_else(|p| p.into_inner());
    match who {
        1 => {
            let p = Box::new(heic_any::Picture::read(&data, None).ok()?);
            (strips.size, *ways) = (p.size(), vec![Way::Any(p.clone(), p.cells().ok()?)]);
        }
        2 => ways.retain(|w| matches!(w, Way::System(..))),
        _ => {}
    }
    if ways.is_empty() {
        return None;
    }
    let (w, h) = strips.size;
    let mut out = vec![0; w * h * 3];
    for (k, rows) in out.chunks_mut(w * 3 * step).enumerate() {
        if let Err(e) = strips.rows(k * step, (k * step + step).min(h), rows, &AtomicI32::new(0)) {
            return Some(Err(format!("{}: {}", e.reason, e.said.join("; "))));
        }
    }
    Some(Ok((w, h, out)))
}
