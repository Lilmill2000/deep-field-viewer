//! The tiles of a JPEG 2000 picture on the engine's threads: their code
//! blocks decoded, and their resolutions put together up to the last step,
//! whose rows [`Lines`] gives one by one.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::ops::Range;
use std::sync::{Arc, Mutex};

use super::block::{self, Block, Decoder};
use super::codestream::Tile;
use super::wave::{zeroes, Cells, Exact, Level, Plain, Rows, Smooth, Store, Wavelet};
use crate::clib::openjpeg::{self as lib, Band, CodeBlock, TileComponent};
use crate::error::Error;
use crate::messages;
use crate::room;
use crate::work::run_tasks;

/// Code blocks a thread takes at once: about half a millisecond's work.
const BLOCKS: usize = 8;
/// Rows of a band on either side that the 9/7 wavelet makes a row of, the wider one.
const REACH_ONE: i64 = 3;
/// And of the lowest resolution, for all the steps up.
pub const REACH: i64 = 7;
/// Rows of a resolution a thread puts together at once.
const LEVEL_ROWS: usize = 96;

/// The dropped-kind message for a JPEG 2000 file that needs `what`.
pub fn unsupported(what: &str) -> Error {
    Error::unreadable(messages::dropped_kind("JPEG 2000", what), Vec::<String>::new()).final_()
}

fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

/// The numbers a component is worked out in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Numbers {
    /// 16 and 32-bit whole numbers.
    Small,
    Large,
    /// The 9/7 wavelet's floats.
    Smooth,
}

/// Rows put together already, packed.
pub enum Plane {
    Small(Vec<i16>),
    Large(Vec<i32>),
    Smooth(Vec<f32>),
}

/// A component of a tile.
pub struct Component {
    pub head: TileComponent,
    pub numbers: Numbers,
    /// LL, then HL, LH and HH of every resolution above it.
    bands: Vec<Cells>,
    /// The resolution put together last, and its number.
    plane: Plane,
    reached: Option<usize>,
    /// Nothing shows it: it is not decoded.
    pub idle: bool,
}

impl Component {
    fn new(head: TileComponent, bands: Vec<Cells>, precision: u32, transformed: bool) -> Component {
        let planes = bands.iter().map(|b| b.band.bitplanes).max().unwrap_or(0);
        let numbers = if head.reversible == 0 {
            Numbers::Smooth
        } else if planes <= 15 && precision + transformed as u32 <= 11 {
            // (No sum of two numbers on the way back comes near 32768.)
            Numbers::Small
        } else {
            Numbers::Large
        };
        let plane = Plane::Small(Vec::new());
        Component { head, numbers, bands, plane, reached: None, idle: false }
    }

    /// Whether anything is coded for the resolutions from `from` on.
    pub fn has_detail(&self, from: usize) -> bool {
        self.bands.iter().enumerate().any(|(i, b)| i.div_ceil(3) >= from && b.band.blocks > 0)
    }

    pub fn resolutions(&self) -> usize {
        self.head.resolutions as usize
    }

    /// Nothing of it is needed any more.
    pub fn let_go(&mut self) {
        self.plane = Plane::Small(Vec::new());
        self.bands.iter_mut().for_each(|b| b.store = Store::Small(Vec::new()));
    }

    /// The corners of a resolution on its own grid: x0, y0, x1, y1.
    pub fn corners(&self, resolution: usize) -> [i32; 4] {
        let down = self.resolutions() - 1 - resolution;
        let halved = |v: i32| ((v as i64 + (1 << down) - 1) >> down) as i32;
        [halved(self.head.x0), halved(self.head.y0), halved(self.head.x1), halved(self.head.y1)]
    }

    pub fn size(&self, resolution: usize) -> (usize, usize) {
        let [x0, y0, x1, y1] = self.corners(resolution);
        ((x1 - x0).max(0) as usize, (y1 - y0).max(0) as usize)
    }

    /// The bands of a resolution, by number.
    fn bands_of(resolution: usize) -> std::ops::Range<usize> {
        if resolution == 0 {
            0..1
        } else {
            resolution * 3 - 2..resolution * 3 + 1
        }
    }

    fn level<'a, W: Wavelet>(&'a self, resolution: usize, below: &'a [W::Value]) -> Level<'a, W> {
        let [x0, y0, x1, y1] = self.corners(resolution);
        Level { x0, y0, x1, y1, below, bands: &self.bands[Self::bands_of(resolution)] }
    }

    /// The rows of `resolution`, which is the one reached or the one above
    /// it, from row `from` on.
    pub fn lines(&self, resolution: usize, from: usize) -> Result<Lines<'_>, Error> {
        if self.reached == Some(resolution) {
            let w = self.size(resolution).0;
            return Ok(Lines::Plain { plane: &self.plane, w, y: from });
        }
        debug_assert_eq!(self.reached.map(|r| r + 1), Some(resolution));
        Ok(match &self.plane {
            Plane::Small(below) => Lines::Small(Rows::new(self.level(resolution, below), from).ok_or_else(no_memory)?),
            Plane::Large(below) => Lines::Large(Rows::new(self.level(resolution, below), from).ok_or_else(no_memory)?),
            Plane::Smooth(below) => Lines::Smooth(Rows::new(self.level(resolution, below), from).ok_or_else(no_memory)?),
        })
    }
}

/// A row of a component.
#[derive(Clone, Copy)]
pub enum Line<'a> {
    Small(&'a [i16]),
    Large(&'a [i32]),
    Smooth(&'a [f32]),
}

/// The rows of a component one after the other.
pub enum Lines<'a> {
    Plain { plane: &'a Plane, w: usize, y: usize },
    Small(Rows<'a, Exact<i16>>),
    Large(Rows<'a, Exact<i32>>),
    Smooth(Rows<'a, Smooth>),
}

impl Lines<'_> {
    pub fn next(&mut self) -> Line<'_> {
        match self {
            Lines::Plain { plane, w, y } => {
                let row = *y * *w..(*y + 1) * *w;
                *y += 1;
                match plane {
                    Plane::Small(v) => Line::Small(&v[row]),
                    Plane::Large(v) => Line::Large(&v[row]),
                    Plane::Smooth(v) => Line::Smooth(&v[row]),
                }
            }
            Lines::Small(rows) => Line::Small(rows.next_row()),
            Lines::Large(rows) => Line::Large(rows.next_row()),
            Lines::Smooth(rows) => Line::Smooth(rows.next_row()),
        }
    }
}

/// A tile at work.
pub struct Work {
    tile: Arc<Tile>,
    blocks: Vec<CodeBlock>,
    pub comps: Vec<Component>,
    /// Which cell of which band each of the tile's blocks fills, and where
    /// its segments and chunks begin.
    places: Vec<Place>,
    /// The colour transform of the first three components is to be undone.
    mixed: bool,
}

#[derive(Clone, Copy)]
struct Place {
    cell: u32,
    segment: u32,
    chunk: u32,
}

impl Work {
    /// `precisions`: of the picture's components; `needed`: those shown.
    pub fn new(mut tile: Tile, precisions: &[u32], needed: &[bool]) -> Result<Work, Error> {
        let mut comps = Vec::with_capacity(tile.comps.len());
        let mut places = Vec::new();
        places.try_reserve_exact(tile.blocks.len()).map_err(|_| no_memory())?;
        let (mut segment, mut chunk) = (0, 0);
        let mut blocks = tile.blocks.iter();
        let mut bands = tile.bands.iter();
        for (i, head) in tile.comps.iter().enumerate() {
            let cells: Vec<Cells> = bands.by_ref().take(head.bands as usize).map(|&band| Cells::new(band)).collect();
            for cells in &cells {
                for b in blocks.by_ref().take(cells.band.blocks as usize) {
                    let size = |a: i32, b: i32| (b - a).max(0) as usize;
                    // (A block that doesn't lie on the grid can't come from OpenJPEG.)
                    let cell = cells.cell(b.x0, b.y0, size(b.x0, b.x1), size(b.y0, b.y1)).unwrap_or(usize::MAX);
                    places.push(Place { cell: cell as u32, segment, chunk });
                    segment += b.segments;
                    chunk += b.chunks;
                }
            }
            let mut c = Component::new(*head, cells, precisions.get(i).copied().unwrap_or(31), tile.counts.mct != 0 && i < 3);
            c.idle = !needed.get(i).copied().unwrap_or(false);
            comps.push(c);
        }
        let mut mixed = false;
        if let (1.., [a, b, c, ..]) = (tile.counts.mct, &mut comps[..]) {
            let three = [&*a, &*b, &*c];
            let corners = |c: &Component| (c.head.x0, c.head.y0, c.head.x1, c.head.y1, c.head.resolutions);
            // (As OpenJPEG has it, components of different sizes stay as they are.)
            if three.iter().any(|c| !c.idle) && three.iter().all(|c| corners(c) == corners(a)) {
                if tile.counts.mct != 1 || three.iter().any(|c| c.head.reversible != a.head.reversible) {
                    return Err(unsupported("a colour transform of the file's own"));
                }
                mixed = true;
                let large = three.iter().any(|c| c.numbers == Numbers::Large);
                for c in [a, b, c] {
                    c.idle = false;
                    if large {
                        c.numbers = Numbers::Large;
                    }
                }
            }
        }
        tile.bands = Vec::new();
        let blocks = std::mem::take(&mut tile.blocks);
        Ok(Work { tile: Arc::new(tile), blocks, comps, places, mixed })
    }

    /// The part of an undecoded tile that rows `y` of the reference grid are made of, to
    /// be decoded by itself; `steps`: of the components' rows on that grid.
    ///
    /// Each component becomes one of fewer rows: those, and above and below them as many
    /// as its wavelets reach over, down to the lowest resolution. (What is worked out near
    /// a cut is wrong, as there the rows are mirrored. It is never looked at.)
    /// `shown`: the components that are wanted.
    pub fn part(&self, y: &Range<i64>, steps: &[u32], shown: &dyn Fn(usize) -> bool) -> Result<Work, Error> {
        let (mut comps, mut blocks, mut places) = (Vec::with_capacity(self.comps.len()), Vec::new(), Vec::new());
        let mut at = 0;
        for (index, (c, &step)) in self.comps.iter().zip(steps).enumerate() {
            let idle = !shown(index);
            let (n, top, end) = (c.resolutions() as u32, c.head.y0 as i64, c.head.y1 as i64);
            // Its rows that are looked at, one more on both sides.
            let first = (y.start.div_euclid(step as i64) - 1).min(end - 1).max(top);
            let last = (y.end.div_euclid(step as i64) + 2).clamp(first, end);
            let unit = 1i64 << (n - 1).min(32);
            let y0 = ((first - REACH * unit).div_euclid(unit) * unit).max(top);
            let y1 = ((last + REACH * unit + unit - 1).div_euclid(unit) * unit).min(end);
            // Those of each resolution that they are made of.
            let mut seen = vec![first..last; n as usize];
            for r in (1..n as usize).rev() {
                seen[r - 1] = (seen[r].start >> 1) - REACH_ONE..(seen[r].end >> 1) + REACH_ONE + 1;
            }
            let head = TileComponent { y0: y0 as i32, y1: y1 as i32, ..c.head };
            let mut bands = Vec::with_capacity(c.bands.len());
            for (i, cells) in c.bands.iter().enumerate() {
                let (from, r) = (at, i.div_ceil(3));
                at += cells.band.blocks as usize;
                let (band, down) = (cells.band, n - (r as u32).max(1));
                let (b0, b1) = (band.y0 as i64, band.y1 as i64);
                let b_from = if y0 == top { b0 } else { (y0 >> down).clamp(b0, b1) };
                let b_to = if y1 == end { b1 } else { (y1 >> down).clamp(b_from, b1) };
                // (Whole rows of code blocks.)
                let grid = 1i64 << band.block_h;
                let g0 = (b_from.div_euclid(grid) * grid).max(b0);
                let g1 = ((b_to + grid - 1).div_euclid(grid) * grid).clamp(g0, b1);
                let wanted = if r == 0 { g0..g1 } else { seen[r - 1].clone() };
                let mut part = Cells::new(Band { y0: g0 as i32, y1: g1 as i32, blocks: 0, ..band });
                part.skip = (b_from - g0) as usize;
                for k in from..if idle || b_from == b_to { from } else { at } {
                    let b = self.blocks[k];
                    let (t, e) = (b.y0 as i64, b.y1 as i64);
                    if t < g1.min(wanted.end) && e > g0.max(wanted.start) {
                        let cell = part.cell(b.x0, b.y0, (b.x1 - b.x0).max(0) as usize, (b.y1 - b.y0).max(0) as usize);
                        room::more(&mut blocks, 1)?;
                        room::more(&mut places, 1)?;
                        blocks.push(b);
                        places.push(Place { cell: cell.unwrap_or(usize::MAX) as u32, ..self.places[k] });
                        part.band.blocks += 1;
                    }
                }
                bands.push(part);
            }
            comps.push(Component { head, numbers: c.numbers, bands, plane: Plane::Small(Vec::new()), reached: None, idle });
        }
        Ok(Work { tile: self.tile.clone(), blocks, comps, places, mixed: self.mixed })
    }

    #[cfg(test)]
    pub fn reads_the_file(&self) -> bool {
        self.tile.lies.is_some()
    }

    pub fn is_mixed(&self) -> bool {
        self.mixed
    }

    /// On the reference grid: x0, y0, x1, y1.
    pub fn corners(&self) -> [i32; 4] {
        let t = &self.tile.counts;
        [t.x0, t.y0, t.x1, t.y1]
    }

    /// Resolutions that every component shown has.
    pub fn resolutions(&self) -> usize {
        self.comps.iter().filter(|c| !c.idle).map(Component::resolutions).min().unwrap_or(1)
    }

    /// Samples shown.
    pub fn samples(&self) -> usize {
        self.comps.iter().filter(|c| !c.idle).map(|c| c.size(c.resolutions() - 1)).map(|(w, h)| w.saturating_mul(h)).sum()
    }
}

/// What a thread needs to decode code blocks.
struct Bench {
    decoder: Decoder,
    joined: Vec<u8>,
    fast: Option<Fast>,
}

/// OpenJPEG's decoder of high-throughput blocks.
struct Fast(*mut std::ffi::c_void);

// SAFETY: the handle belongs to no thread.
unsafe impl Send for Fast {}

impl Drop for Fast {
    fn drop(&mut self) {
        // SAFETY: ours, and used by nothing any more.
        unsafe { lib::dfv_opj_ht_destroy(self.0) }
    }
}

/// A cell to fill.
enum Cell<'a> {
    Small(&'a mut [i16]),
    Large(&'a mut [i32]),
}

struct Job<'a> {
    tile: &'a Tile,
    head: &'a TileComponent,
    band: lib::Band,
    cell_w: usize,
    block: CodeBlock,
    place: Place,
    cell: Cell<'a>,
}

impl Job<'_> {
    /// Decodes the block into its cell; false when it is damaged.
    fn run(&mut self, bench: &mut Bench) -> Result<bool, Error> {
        let (b, place) = (self.block, self.place);
        let segments = &self.tile.segments[place.segment as usize..(place.segment + b.segments) as usize];
        let chunks = &self.tile.chunks[place.chunk as usize..(place.chunk + b.chunks) as usize];
        let part = |c: &lib::Chunk| self.tile.bytes(c);
        let Bench { decoder, joined, fast } = bench;
        let high = self.head.block_style & block::HIGH_THROUGHPUT != 0;
        let data = match chunks {
            [one] if !high => match part(one) {
                Some(data) => data,
                None => return Ok(false),
            },
            _ => {
                joined.clear();
                for c in chunks {
                    let Some(data) = part(c) else { return Ok(false) };
                    joined.try_reserve(data.len()).map_err(|_| no_memory())?;
                    joined.extend_from_slice(data);
                }
                &joined[..]
            }
        };
        let (w, h) = ((b.x1 - b.x0) as usize, (b.y1 - b.y0) as usize);
        let halve = self.head.reversible as u32;
        if high {
            let len = data.len();
            let fast = match fast {
                Some(fast) => fast,
                // SAFETY: gives a handle, or null.
                None => match unsafe { lib::dfv_opj_ht_create() } {
                    p if p.is_null() => return Err(no_memory()),
                    p => fast.insert(Fast(p)),
                },
            };
            if len == 0 || self.head.roi_shift != 0 {
                return Ok(false);
            }
            // SAFETY: a live handle; the bytes, and segments that are part of
            // them (OpenJPEG looks at their lengths). It gives `w * h` numbers
            // that live in the handle until the next call.
            let got = unsafe {
                let (bytes, count) = (joined.as_mut_ptr(), segments.len() as u32);
                let p = lib::dfv_opj_ht_decode(
                    fast.0,
                    bytes,
                    len as u32,
                    segments.as_ptr(),
                    count,
                    w as u32,
                    h as u32,
                    b.bitplanes,
                    self.band.bitplanes.max(0) as u32,
                    self.head.block_style,
                );
                if p.is_null() {
                    return Ok(false);
                }
                std::slice::from_raw_parts(p, w * h)
            };
            for (row, from) in got.chunks_exact(w).enumerate() {
                let to = row * self.cell_w..row * self.cell_w + w;
                match &mut self.cell {
                    Cell::Small(cell) => cell[to].iter_mut().zip(from).for_each(|(t, &v)| {
                        *t = if halve == 1 { v / 2 } else { v }.clamp(-0x7FFF, 0x7FFF) as i16;
                    }),
                    Cell::Large(cell) => cell[to].iter_mut().zip(from).for_each(|(t, &v)| *t = if halve == 1 { v / 2 } else { v }),
                }
            }
            return Ok(true);
        }
        let block = Block {
            w,
            h,
            orient: self.band.orient as usize,
            bitplanes: b.bitplanes,
            roi_shift: self.head.roi_shift.max(0) as u32,
            style: self.head.block_style,
            segments,
            data,
        };
        if !decoder.decode(&block) {
            return Ok(false);
        }
        // From the sign in the top bit to a whole number.
        for (row, from) in decoder.rows().enumerate() {
            let to = row * self.cell_w..row * self.cell_w + w;
            match &mut self.cell {
                Cell::Small(cell) => {
                    for (t, &v) in cell[to].iter_mut().zip(from) {
                        let size = ((v & 0x7FFF_FFFF) >> halve).min(0x7FFF) as i32;
                        let sign = v as i32 >> 31;
                        *t = ((size ^ sign) - sign) as i16;
                    }
                }
                Cell::Large(cell) => {
                    for (t, &v) in cell[to].iter_mut().zip(from) {
                        let size = ((v & 0x7FFF_FFFF) >> halve) as i32;
                        let sign = v as i32 >> 31;
                        *t = (size ^ sign) - sign;
                    }
                }
            }
        }
        Ok(true)
    }
}

/// Decodes the blocks of every component's resolutions in `wanted` (told the
/// component's own count of them); gives whether one was damaged.
pub fn decode_blocks(works: &mut [Work], wanted: &dyn Fn(usize) -> Range<usize>, workers: usize, cancel: &AtomicI32) -> Result<bool, Error> {
    let mut jobs: Vec<Job> = Vec::new();
    let damaged = AtomicBool::new(false);
    for work in works.iter_mut() {
        let Work { tile, blocks, comps, places, .. } = work;
        let tile = &**tile;
        let mut at = 0;
        for c in comps.iter_mut() {
            let Component { head, numbers, bands, idle, .. } = c;
            let head = &*head;
            let wanted = if *idle { 0..0 } else { wanted(head.resolutions as usize) };
            for (i, cells) in bands.iter_mut().enumerate() {
                let first = at;
                at += cells.band.blocks as usize;
                if !wanted.contains(&i.div_ceil(3)) || cells.band.blocks == 0 {
                    continue;
                }
                let (n, area) = (cells.len(), (cells.cell_w * cells.cell_h).max(1));
                let small = match numbers {
                    Numbers::Small => true,
                    Numbers::Large => false,
                    // (Twice the number of steps: a bit more. Of most files the
                    // smallest bands alone have so many.)
                    Numbers::Smooth => cells.band.bitplanes <= 14,
                };
                cells.store = if small {
                    Store::Small(zeroes(n).ok_or_else(no_memory)?)
                } else {
                    Store::Large(zeroes(n).ok_or_else(no_memory)?)
                };
                let mut room: Vec<Option<Cell>> = match &mut cells.store {
                    Store::Small(v) => room::collected(n.div_ceil(area), v.chunks_mut(area).map(|c| Some(Cell::Small(c))))?,
                    Store::Large(v) => room::collected(n.div_ceil(area), v.chunks_mut(area).map(|c| Some(Cell::Large(c))))?,
                };
                jobs.try_reserve(at - first).map_err(|_| no_memory())?;
                for k in first..at {
                    let place = places[k];
                    let Some(cell) = room.get_mut(place.cell as usize).and_then(Option::take) else {
                        damaged.store(true, Ordering::Relaxed);
                        continue;
                    };
                    jobs.push(Job { tile, head, band: cells.band, cell_w: cells.cell_w, block: blocks[k], place, cell });
                }
            }
        }
    }
    let benches: Mutex<Vec<Bench>> = Mutex::new(Vec::new());
    let parts: Vec<Mutex<&mut [Job]>> = jobs.chunks_mut(BLOCKS).map(Mutex::new).collect();
    run_tasks(parts.len(), workers, cancel, |i| {
        let used = benches.lock().unwrap_or_else(|p| p.into_inner()).pop();
        let mut bench = match used {
            Some(bench) => bench,
            None => Bench { decoder: Decoder::new().ok_or_else(no_memory)?, joined: Vec::new(), fast: None },
        };
        for job in parts[i].lock().unwrap_or_else(|p| p.into_inner()).iter_mut() {
            if !job.run(&mut bench)? {
                damaged.store(true, Ordering::Relaxed);
            }
        }
        benches.lock().unwrap_or_else(|p| p.into_inner()).push(bench);
        Ok(())
    })?;
    Ok(damaged.load(Ordering::Relaxed))
}

/// The lowest resolution: its band's coefficients as they are.
fn lowest<W: Wavelet>(cells: &Cells, w: usize, h: usize) -> Result<Vec<W::Value>, Error> {
    let mut plane = zeroes(w * h).ok_or_else(no_memory)?;
    if w > 0 {
        for (y, row) in plane.chunks_exact_mut(w).enumerate() {
            W::take(cells, y, row);
        }
    }
    Ok(plane)
}

/// Puts every component together up to the resolution `target` gives (told
/// the component's own count of them; never below the lowest).
pub fn raise(works: &mut [Work], target: &dyn Fn(usize) -> usize, workers: usize, cancel: &AtomicI32) -> Result<(), Error> {
    for c in works.iter_mut().flat_map(|w| &mut w.comps).filter(|c| !c.idle) {
        if c.reached.is_none() {
            let (w, h) = c.size(0);
            c.plane = match c.numbers {
                Numbers::Small => Plane::Small(lowest::<Exact<i16>>(&c.bands[0], w, h)?),
                Numbers::Large => Plane::Large(lowest::<Exact<i32>>(&c.bands[0], w, h)?),
                Numbers::Smooth => Plane::Smooth(lowest::<Smooth>(&c.bands[0], w, h)?),
            };
            c.reached = Some(0);
        }
    }
    /// Rows to fill, `at` of them above.
    type Task<'a> = Box<dyn FnOnce() -> Result<(), Error> + Send + 'a>;
    fn tasks<'a, W: Wavelet>(c: &'a Component, below: &'a [W::Value], to: &'a mut [W::Value], w: usize, list: &mut Vec<Mutex<Option<Task<'a>>>>)
    where
        W::Value: Plain,
    {
        let next = c.reached.unwrap_or(0) + 1;
        for (i, rows) in to.chunks_mut((LEVEL_ROWS * w).max(1)).enumerate() {
            let level = c.level::<W>(next, below);
            list.push(Mutex::new(Some(Box::new(move || {
                let mut from = Rows::new(level, i * LEVEL_ROWS).ok_or_else(no_memory)?;
                for row in rows.chunks_exact_mut(w) {
                    row.copy_from_slice(from.next_row());
                }
                Ok(())
            }))));
        }
    }
    loop {
        let mut next: Vec<(usize, usize, Plane)> = Vec::new();
        for (t, work) in works.iter().enumerate() {
            for (i, c) in work.comps.iter().enumerate() {
                let reached = c.reached.unwrap_or(0);
                if c.idle || reached >= target(c.resolutions()) {
                    continue;
                }
                let (w, h) = c.size(reached + 1);
                let plane = match c.plane {
                    Plane::Small(_) => Plane::Small(zeroes(w * h).ok_or_else(no_memory)?),
                    Plane::Large(_) => Plane::Large(zeroes(w * h).ok_or_else(no_memory)?),
                    Plane::Smooth(_) => Plane::Smooth(zeroes(w * h).ok_or_else(no_memory)?),
                };
                next.push((t, i, plane));
            }
        }
        if next.is_empty() {
            return Ok(());
        }
        let mut list = Vec::new();
        for (t, i, plane) in &mut next {
            let c = &works[*t].comps[*i];
            let w = c.size(c.reached.unwrap_or(0) + 1).0;
            match (&c.plane, plane) {
                (Plane::Small(below), Plane::Small(to)) => tasks::<Exact<i16>>(c, below, to, w, &mut list),
                (Plane::Large(below), Plane::Large(to)) => tasks::<Exact<i32>>(c, below, to, w, &mut list),
                (Plane::Smooth(below), Plane::Smooth(to)) => tasks::<Smooth>(c, below, to, w, &mut list),
                _ => return Err(Error::internal("a component changed its numbers")),
            }
        }
        run_tasks(list.len(), workers, cancel, |i| match list[i].lock().unwrap_or_else(|p| p.into_inner()).take() {
            Some(task) => task(),
            None => Ok(()),
        })?;
        drop(list);
        for (t, i, plane) in next {
            let c = &mut works[t].comps[i];
            let reached = c.reached.map_or(0, |r| r + 1);
            (c.plane, c.reached) = (plane, Some(reached));
            // What is below is not needed any more.
            for cells in &mut c.bands[Component::bands_of(reached)] {
                cells.store = Store::Small(Vec::new());
            }
        }
    }
}
